//! What a client sees of bytes that the TLS layer refuses: the alert, whatever it was still sending (#141).
//!
//! Each client here writes past the buffers of both sockets before it reads, so that it can have written it all only if
//! the server read it, and a server that closed at once would reset it.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::{Duration, Instant};

use keratine::{App, Listen, Request, Response, Server, ServerConfig};

use crate::tests::{server, tls, tls_port};
use crate::tests_key_update::{connect, listener, read_record, set_buffers, Keys, SMALL, SMALL_WINDOW};

pub(crate) const ALERT: u8 = 21;
pub(crate) const APPLICATION_DATA: u8 = 23;
/// What the client sends past what was refused: more than the largest buffers that Linux gives two sockets by itself.
const MORE: usize = 16 * 1024 * 1024;
const REQUEST: &[u8] = b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n";
/// HTTP/2's preface, SETTINGS with the largest window for a stream, and WINDOW_UPDATE that adds as much to the
/// connection's as it may hold (RFC 9113, 3.4, 6.5 and 6.9).
pub(crate) const OPENING: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\
    \0\0\x06\x04\0\0\0\0\0\0\x04\x7f\xff\xff\xff\
    \0\0\x04\x08\0\0\0\0\0\x7f\xff\0\0";
/// HEADERS for `GET /large` on stream 1, with END_STREAM and END_HEADERS, in HPACK's static table and literals.
pub(crate) const GET_LARGE: &[u8] = b"\0\0\x15\x01\x05\0\0\0\x01\x82\x87\x04\x06/large\x41\x09localhost";

/// A record under the client's keys with one bit of its tag turned, which doesn't open.
fn broken(keys: &mut Keys) -> Vec<u8> {
    broken_with(keys, REQUEST)
}

fn broken_with(keys: &mut Keys, content: &[u8]) -> Vec<u8> {
    let mut record = keys.seal(APPLICATION_DATA, content);
    if let Some(last) = record.last_mut() {
        *last ^= 1;
    }
    record
}

/// Sends HTTP/2 `frames` with a PING behind them, and reads to the PING's acknowledgement, so that the server has read
/// them all. The first byte that it sends says nothing of them: it sends its SETTINGS as soon as the handshake is done,
/// before it has read any (RFC 9113, 3.4), and the client may see those first (#174).
fn send_and_wait_until_read(stream: &mut TcpStream, sealing: &mut Keys, opening: &mut Keys, frames: &[u8]) {
    let ping = b"\0\0\x08\x06\0\0\0\0\0was read";
    let answer = b"\0\0\x08\x06\x01\0\0\0\0was read";
    stream.write_all(&sealing.seal(APPLICATION_DATA, &[frames, ping].concat())).unwrap();
    let mut data = Vec::new();
    while !data.ends_with(answer) {
        let (header, body) = read_record(stream);
        let (kind, content) = opening.open(&header, &body);
        assert_eq!(kind, APPLICATION_DATA);
        data.extend_from_slice(&content);
    }
}

/// Reads to the record that has the first of a response on stream 1, and gives how many of the application's bytes came.
/// What comes before it says nothing of the request: SETTINGS, their acknowledgement and WINDOW_UPDATE (#217).
fn read_to_response(stream: &mut TcpStream, opening: &mut Keys) -> usize {
    let mut data = Vec::new();
    loop {
        let (header, body) = read_record(stream);
        let (kind, content) = opening.open(&header, &body);
        assert_eq!(kind, APPLICATION_DATA);
        data.extend_from_slice(&content);
        // Each frame is a length of three bytes, a type, flags, a stream and that many bytes (RFC 9113, 4.1).
        let mut rest = data.as_slice();
        while let Some((head, after)) = rest.split_at_checked(9) {
            if head[5..] == [0, 0, 0, 1] {
                return data.len();
            }
            let length = (head[0] as usize) << 16 | (head[1] as usize) << 8 | head[2] as usize;
            let Some((_, next)) = after.split_at_checked(length) else { break };
            rest = next;
        }
    }
}

/// Writes `MORE` bytes, no write of which may fail.
fn send_more(stream: &mut TcpStream) {
    let piece = [b'x'; 64 * 1024];
    for _ in 0..MORE / piece.len() {
        stream.write_all(&piece).unwrap();
    }
}

/// Reads to the server's end, opens each record, which only opens in its order, and gives the application's bytes; the
/// alert bad_record_mac (RFC 8446, 5.2 and 6) comes once, and nothing behind it.
fn read_to_alert(stream: &mut TcpStream, keys: &mut Keys) -> Vec<u8> {
    let mut wire = Vec::new();
    stream.read_to_end(&mut wire).unwrap();
    let mut rest = wire.as_slice();
    let mut data = Vec::new();
    while rest.len() >= 5 {
        let (header, after) = rest.split_at(5);
        let (body, after) = after.split_at((header[3] as usize) << 8 | header[4] as usize);
        rest = after;
        match keys.open(header, body) {
            (ALERT, content) => {
                assert_eq!((content, rest.len()), (vec![2, 20], 0));
                return data;
            }
            (_, content) => data.extend_from_slice(&content),
        }
    }
    panic!("no alert came");
}

#[test]
fn cleartext_past_one_read_gets_the_alert() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let mut stream = TcpStream::connect(("127.0.0.1", tls_port(&server))).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(REQUEST).unwrap();
    send_more(&mut stream);
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    // decode_error, in the clear, and no close_notify behind it.
    assert_eq!(answer, [ALERT, 3, 3, 0, 2, 2, 50]);
    server.stop();
}

/// After the handshake, a record that doesn't open, with more behind it.
fn a_broken_record_gets_the_alert(is_h2: bool) {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let (mut stream, mut sealing, mut opening) = connect(tls_port(&server), is_h2);
    // Until the server has read what comes first, so that the record that doesn't open is read alone. Over HTTP/1.1 it
    // sends nothing before its answer.
    if is_h2 {
        send_and_wait_until_read(&mut stream, &mut sealing, &mut opening, OPENING);
    } else {
        stream.write_all(&sealing.seal(APPLICATION_DATA, REQUEST)).unwrap();
        assert_eq!(stream.peek(&mut [0u8; 1]).unwrap(), 1);
    }
    stream.write_all(&broken(&mut sealing)).unwrap();
    send_more(&mut stream);
    let data = read_to_alert(&mut stream, &mut opening);
    assert!(if is_h2 { data.is_empty() } else { data.starts_with(b"HTTP/1.1 200 OK\r\n") });
    server.stop();
}

#[test]
fn a_record_that_does_not_open_gets_the_alert_over_http1() {
    a_broken_record_gets_the_alert(false);
}

#[test]
fn a_record_that_does_not_open_gets_the_alert_over_http2() {
    a_broken_record_gets_the_alert(true);
}

/// HEADERS for `POST /echo` on stream `id` with `content-length: 60`, without END_STREAM, in HPACK's static table and
/// literals that aren't indexed.
fn post_60(id: u8) -> Vec<u8> {
    let mut frame = vec![0, 0, 0x19, 1, 4, 0, 0, 0, id];
    frame.extend_from_slice(b"\x83\x87\x04\x05/echo\x01\x09localhost\x0f\x0d\x0260");
    frame
}

#[test]
fn a_connection_that_tls_ended_gives_its_bodies_room_back_before_it_lingers() {
    let config = ServerConfig { workers: 2, max_buffered_bytes: 100, max_body_bytes: 100, ..ServerConfig::default() };
    // A body with none of it come yet, and one that came whole and that no worker has begun when the record behind it
    // doesn't open: that record is longer than the server's one read, so the request comes out of the first read and the
    // failure out of the second, in the same turn.
    for is_whole in [false, true] {
        let server = server(config.clone());
        let ask = |length: usize| {
            let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(stream, "POST /echo HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", length).unwrap();
            stream.write_all(&vec![b'b'; length]).unwrap();
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer);
            String::from_utf8_lossy(answer.get(9..12).unwrap_or_default()).to_string()
        };
        let (mut stream, mut sealing, mut opening) = connect(tls_port(&server), true);
        let mut wire = Vec::new();
        if is_whole {
            send_and_wait_until_read(&mut stream, &mut sealing, &mut opening, OPENING);
            let body = [&[0, 0, 60, 0, 1, 0, 0, 0, 1][..], &[b'a'; 60]].concat();
            wire = sealing.seal(APPLICATION_DATA, &[post_60(1), body].concat());
        } else {
            // The body's room is taken as its head is read.
            send_and_wait_until_read(&mut stream, &mut sealing, &mut opening, &[OPENING, &post_60(1)].concat());
            assert_eq!(ask(60), "503");
        }
        wire.extend_from_slice(&broken_with(&mut sealing, &[b'x'; 16384]));
        stream.write_all(&wire).unwrap();
        read_to_alert(&mut stream, &mut opening);
        // The client keeps its socket, so the server lingers for a second.
        assert_eq!(ask(60), "200", "whole: {}", is_whole);
        server.stop();
    }
}

/// Waits until the server has read all that `client` sent, by what both ends of the connection still hold of it in
/// `/proc/net/tcp` (proc(5)): nothing that the server's end hasn't acknowledged, and then nothing that waits there.
fn wait_until_taken(client: &TcpStream) {
    let port = |address: SocketAddr| format!(":{:04X}", address.port());
    let (ours, theirs) = (port(client.local_addr().unwrap()), port(client.peer_addr().unwrap()));
    // The fifth field has the bytes sent and not acknowledged, and those received and not read, in hexadecimal.
    let queues = |local: &str, remote: &str| {
        let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
        let line = table.lines().map(|line| line.split_whitespace().collect::<Vec<&str>>());
        let fields = line.into_iter().find(|fields| fields[1].ends_with(local) && fields[2].ends_with(remote)).unwrap();
        fields[4].split_once(':').map(|(sent, received)| (String::from(sent), String::from(received))).unwrap()
    };
    let started = Instant::now();
    while queues(&ours, &theirs).0 != "00000000" || queues(&theirs, &ours).1 != "00000000" {
        assert!(started.elapsed() < Duration::from_secs(30), "the server reads no more");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn an_alert_over_http2_goes_behind_the_bytes_that_waited() {
    // More than the small buffers of the two sockets hold, so that some of it waits in the server, and no more than the
    // 256 KiB past which the server wouldn't read the record behind it until the client had read most of it (#217).
    const LENGTH: usize = 256 * 1024;
    let mut app = App::new();
    app.get("/large", |_: &Request| Ok(Response::bytes("application/octet-stream", vec![b'x'; LENGTH])));
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.serve(vec![Listen::tls("127.0.0.1:0", tls())]).unwrap();
    set_buffers(listener(server.port()), SMALL, SMALL);
    // The worker that answered may have written what the sockets took and not yet put the rest back among the bytes that
    // wait, which is the next test's case. It gets a moment for that, and a round in which it needs longer passes without
    // having met this test's case, so there are ten.
    for _ in 0..10 {
        let (mut stream, mut sealing, mut opening) = connect(server.port(), true);
        set_buffers(stream.as_raw_fd() as u32, SMALL, SMALL_WINDOW);
        stream.write_all(&sealing.seal(APPLICATION_DATA, &[OPENING, GET_LARGE].concat())).unwrap();
        // The server seals the whole response before it sends any of it, so once some has come, all of it is numbered
        // before the alert, however late the worker was that answered.
        let begun = read_to_response(&mut stream, &mut opening);
        thread::sleep(Duration::from_millis(5));
        stream.write_all(&broken(&mut sealing)).unwrap();
        // Nothing more is read until the server has met the record, so that the alert finds bytes that wait.
        wait_until_taken(&stream);
        let data = read_to_alert(&mut stream, &mut opening);
        assert!(begun + data.len() > LENGTH, "{} and {} bytes", begun, data.len());
    }
    server.stop();
}

#[test]
fn an_alert_over_http2_goes_behind_what_a_worker_is_writing() {
    // Workers answer twenty requests while another reads the record that doesn't open, so that now and then one of them
    // is writing outside the connection's lock just then.
    let server = server(ServerConfig { workers: 4, ..ServerConfig::default() });
    let (mut stream, mut sealing, mut opening) = connect(tls_port(&server), true);
    for round in 0..100 {
        let mut requests = OPENING.to_vec();
        for id in 0..20u8 {
            requests.extend_from_slice(&[0, 0, 0x16, 1, 5, 0, 0, 0, 2 * id + 1]);
            requests.extend_from_slice(b"\x82\x87\x04\x07/health\x41\x09localhost");
        }
        stream.write_all(&sealing.seal(APPLICATION_DATA, &requests)).unwrap();
        // From before the first answer to after the last.
        thread::sleep(Duration::from_micros(round * 20));
        stream.write_all(&broken(&mut sealing)).unwrap();
        read_to_alert(&mut stream, &mut opening);
        (stream, sealing, opening) = connect(tls_port(&server), true);
    }
    server.stop();
}

/// Sends until the server resets the connection, and gives how long after `started` that was.
fn send_until_let_go(stream: &mut TcpStream, started: Instant) -> Duration {
    let mut piece = 0;
    while stream.write_all(&[b'x'; 1000]).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(5), "still taken after {:?}", started.elapsed());
        piece += 1;
        // At times faster than the server's turns, at times not.
        if piece % 100 == 0 {
            thread::sleep(Duration::from_millis(20));
        }
    }
    started.elapsed()
}

#[test]
fn a_refused_client_that_goes_on_sending_is_let_go() {
    // What is left of `head_timeout` in the handshake, all of it on a connection that was idle, and over HTTP/2 a second.
    let head_timeout = Duration::from_millis(1500);
    let server = server(ServerConfig { workers: 4, head_timeout, idle_timeout: Duration::from_secs(60), ..ServerConfig::default() });
    let port = tls_port(&server);
    let started = Instant::now();
    let handshaking = thread::spawn(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        send_until_let_go(&mut stream, started)
    });
    let others: Vec<_> = [false, true]
        .into_iter()
        .map(|is_h2| {
            thread::spawn(move || {
                let (mut stream, mut sealing, _) = connect(port, is_h2);
                stream.write_all(&sealing.seal(APPLICATION_DATA, if is_h2 { OPENING } else { REQUEST })).unwrap();
                let mut byte = [0u8; 1];
                assert_eq!(stream.peek(&mut byte).unwrap(), 1);
                let refused = Instant::now();
                stream.write_all(&broken(&mut sealing)).unwrap();
                send_until_let_go(&mut stream, refused)
            })
        })
        .collect();
    assert!(handshaking.join().unwrap() >= Duration::from_millis(1400));
    let took: Vec<Duration> = others.into_iter().map(|thread| thread.join().unwrap()).collect();
    assert!(took[0] >= Duration::from_millis(1400) && took[1] >= Duration::from_millis(900), "{:?}", took);
    server.stop();
}

/// A connection that the server refused, whose client has read the alert and keeps its socket.
fn refused(server: &Server, is_h2: bool) -> TcpStream {
    let (mut stream, mut sealing, mut opening) = connect(tls_port(server), is_h2);
    if is_h2 {
        stream.write_all(&sealing.seal(APPLICATION_DATA, OPENING)).unwrap();
    }
    stream.write_all(&broken(&mut sealing)).unwrap();
    read_to_alert(&mut stream, &mut opening);
    stream
}

#[test]
fn a_refused_connection_counts_until_it_closes_and_does_not_hold_up_stop() {
    let threads: Vec<_> = [false, true]
        .into_iter()
        .map(|is_h2| {
            thread::spawn(move || {
                let server = server(ServerConfig { workers: 2, max_connections: 1, ..ServerConfig::default() });
                let lingering = refused(&server, is_h2);
                let mut other = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
                other.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
                other.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
                let mut answer = Vec::new();
                assert!(other.read_to_end(&mut answer).is_err() && answer.is_empty(), "a connection past the limit was served");
                drop(lingering);
                other.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                other.read_to_end(&mut answer).unwrap();
                assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n"));

                let _lingering = refused(&server, is_h2);
                let stopped = server.stop();
                assert_eq!(stopped.cut, 0);
                assert!(stopped.took < Duration::from_millis(700), "took {:?}", stopped.took);
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}
