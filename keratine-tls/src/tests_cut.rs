//! What a client sees over TLS of an HTTP/2 connection that the server cuts while bytes wait for its socket: whole
//! records, and then the end, perhaps inside a record, with nothing behind the cut (#145).
//!
//! The server's socket takes less of a response than there is, and then the client reads a little: the socket has room
//! again, but less than the third of its buffer that Linux wants free before it wakes the server, so the server's
//! last bytes would go right behind the part of a record that the socket took.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use keratine::{App, Listen, Request, Response, ServerConfig};

use crate::tests::{server, tls, tls_port};
use crate::tests_key_update::{connect, listener, set_buffers, Keys};
use crate::tests_refused::{ALERT, APPLICATION_DATA, GET_LARGE, OPENING};

const LARGE: usize = 8 * 1024 * 1024;
/// What the sockets may hold, the server's to send and the clients' to receive, which Linux doubles, and what the client
/// reads before the cut. On the loopback a segment has up to 64 KiB, and with buffers of a few of those the read often
/// gave the server's socket no room.
const SENDING: u32 = 512 * 1024;
const RECEIVING: u32 = 128 * 1024;
const A_LITTLE: usize = 128 * 1024;
/// The clients whose responses take the server past its limit.
const OTHERS: usize = 8;
const ROUNDS: usize = 3;

/// A connection whose `GET /large` the server has yet to get, with the sealed bytes that ask for it.
fn before_large(port: u16) -> (TcpStream, Vec<u8>, Keys) {
    let (mut stream, mut sealing, opening) = connect(port, true);
    set_buffers(stream.as_raw_fd() as u32, RECEIVING, RECEIVING);
    stream.write_all(&sealing.seal(APPLICATION_DATA, OPENING)).unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(stream.peek(&mut byte).unwrap(), 1);
    let asking = sealing.seal(APPLICATION_DATA, GET_LARGE);
    (stream, asking, opening)
}

/// Opens every record of `wire`, each of which only opens in its order, and gives the application's bytes, with what
/// came of the last one if it was cut, and whether close_notify (RFC 8446, 6.1) ended them.
fn opened(wire: &[u8], keys: &mut Keys) -> (Vec<u8>, bool) {
    let mut data = Vec::new();
    let mut rest = wire;
    while rest.len() >= 5 {
        let (header, after) = rest.split_at(5);
        let length = (header[3] as usize) << 8 | header[4] as usize;
        if after.len() < length {
            // AES-GCM is a keystream and a tag, so the record of as many zeros is the keystream for this one.
            let zeros = keys.seal(APPLICATION_DATA, &vec![0; length - 17]);
            data.extend(after.iter().zip(&zeros[5..5 + length - 17]).map(|(byte, key)| byte ^ key));
            return (data, false);
        }
        let (body, after) = after.split_at(length);
        rest = after;
        match keys.open(header, body) {
            (ALERT, content) => {
                assert_eq!((content, rest.len()), (vec![1, 0], 0));
                return (data, true);
            }
            (_, content) => data.extend_from_slice(&content),
        }
    }
    (data, false)
}

/// How much of the response came in `data`, HTTP/2's frames of which the last may be cut; every byte of it is an `x`.
fn response_in(data: &[u8]) -> usize {
    let mut rest = data;
    let mut count = 0;
    while rest.len() >= 9 {
        let length = (rest[0] as usize) << 16 | (rest[1] as usize) << 8 | rest[2] as usize;
        let (kind, payload) = (rest[3], &rest[9..rest.len().min(9 + length)]);
        if kind == 0 {
            let other = payload.iter().position(|byte| *byte != b'x');
            assert_eq!(other, None, "{} bytes from the end", payload.len() - other.unwrap_or(0));
            count += payload.len();
        }
        rest = &rest[9 + payload.len()..];
    }
    count
}

#[test]
fn a_client_whose_http2_connection_is_cut_sees_whole_records_and_the_cut_alone() {
    let mut app = App::new();
    // The first response of nine would wait longest, so it is the one cut, and the largest, which doesn't count against
    // the limit, so that is less than one of the others: the first of them that waits has it cut, right behind the read.
    let asked = AtomicUsize::new(0);
    app.get("/large", move |_: &Request| {
        let length = if asked.fetch_add(1, Ordering::SeqCst) % (1 + OTHERS) == 0 { LARGE } else { LARGE / 6 };
        Ok(Response::bytes("application/octet-stream", vec![b'x'; length]))
    });
    app.config(ServerConfig { workers: 4, max_unsent_bytes: LARGE / 8, ..ServerConfig::default() });
    let server = app.serve(vec![Listen::tls("127.0.0.1:0", tls())]).unwrap();
    set_buffers(listener(server.port()), SENDING, SENDING);
    // The server looks at each connection several times a second and fills its socket then, so a round in which it looks
    // between the read and the cut shows nothing.
    for _ in 0..ROUNDS {
        let (mut stream, asking, mut opening) = before_large(server.port());
        let mut others: Vec<_> = (0..OTHERS).map(|_| before_large(server.port())).collect();
        stream.write_all(&asking).unwrap();
        // The response fills both sockets; one read of it before that changed how Linux filled them, and hid the bug.
        thread::sleep(Duration::from_millis(200));
        let mut wire = vec![0u8; A_LITTLE];
        stream.read_exact(&mut wire).unwrap();
        for (other, asking, _) in &mut others {
            other.write_all(asking).unwrap();
        }
        // Each of the others has begun too, and the cut comes right behind.
        for (other, _, _) in &mut others {
            other.read_exact(&mut [0u8; 1024]).unwrap();
        }
        thread::sleep(Duration::from_millis(200));
        stream.read_to_end(&mut wire).unwrap();
        let (data, is_closed) = opened(&wire, &mut opening);
        let came = response_in(&data);
        assert!(!is_closed && came > A_LITTLE / 2 && came < LARGE, "{} bytes, close_notify: {}", came, is_closed);
    }
    server.stop();
}

#[test]
fn an_http2_connection_that_closes_with_nothing_waiting_says_close_notify() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    // The client says that it is done with close_notify, or only ends its side.
    for is_said in [true, false] {
        let (mut stream, mut sealing, mut opening) = connect(tls_port(&server), true);
        stream.write_all(&sealing.seal(APPLICATION_DATA, OPENING)).unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(stream.peek(&mut byte).unwrap(), 1);
        if is_said {
            stream.write_all(&sealing.seal(ALERT, &[1, 0])).unwrap();
        } else {
            stream.shutdown(Shutdown::Write).unwrap();
        }
        let mut wire = Vec::new();
        stream.read_to_end(&mut wire).unwrap();
        assert!(opened(&wire, &mut opening).1, "said: {}", is_said);
    }
    server.stop();
}
