//! What a thread does with a request that the server stops taking, or takes slowly (#230), over HTTP/1.1 and HTTP/2, in
//! cleartext and over TLS.
//!
//! The times are long, so that a busy scheduler doesn't make them up, and the servers of a test run at once.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_h2::{frame, write};

use crate::connection::Tcp;
use crate::tests::{h2_client, pattern, LEAF_KEY_PEM, LEAF_PEM};
use crate::tests_async::secure_client;
use crate::*;

/// How long the server may take nothing, in milliseconds.
const LIMIT_MS: u64 = 4000;

/// More than both sockets hold, the client's up to 4 MiB and the server's little, and what the server takes slowly.
const BODY: usize = 14 << 20;

fn limit() -> Duration {
    Duration::from_millis(LIMIT_MS)
}

/// The protocol, and whether it goes over TLS.
#[derive(Clone, Copy, Debug)]
struct Over {
    is_h2: bool,
    is_secure: bool,
}

const ALL: [Over; 4] = [
    Over { is_h2: false, is_secure: false },
    Over { is_h2: false, is_secure: true },
    Over { is_h2: true, is_secure: false },
    Over { is_h2: true, is_secure: true },
];

impl Over {
    fn client(&self) -> Client {
        let long = Duration::from_secs(60);
        let config = ClientConfig { connect_timeout: long, write_timeout: limit(), head_timeout: long, body_timeout: long, http2: self.is_h2, ..ClientConfig::default() };
        if self.is_secure {
            secure_client(config)
        } else if self.is_h2 {
            h2_client().with_config(config)
        } else {
            Client::new().with_config(config)
        }
    }

    fn url(&self, port: u16) -> String {
        format!("{}://localhost:{}/", if self.is_secure { "https" } else { "http" }, port)
    }
}

/// How a server takes the body, before it takes what is left as fast as it comes.
#[derive(Clone, Copy, Debug)]
enum Takes {
    /// Nothing, until the client has given up.
    Nothing,
    /// `bytes` after each `pause`, `times` over.
    Slowly { times: usize, pause: Duration, bytes: usize },
}

/// A server of one connection, which gives back the body that came.
fn serve(over: Over, takes: Takes) -> (u16, Sender<()>, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The connection takes its buffer over, which Linux then leaves at that size, so that the client's fills and stays full.
    let bytes = 65536u32.to_le_bytes();
    assert_eq!(std::os::linux::setsockopt_rcvbuf(listener.as_raw_fd() as u32, 1, 8, Some(&bytes), 4), 0);
    let port = listener.local_addr().unwrap().port();
    let (over_sender, is_over) = channel::<()>();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        if over.is_secure {
            let protocol: &[u8] = if over.is_h2 { kera_h2::ALPN } else { b"http/1.1" };
            let config = kera_tls::ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap().alpn_protocols(&[protocol]).unwrap();
            take(kera_tls::accept(stream, &Arc::new(config)).unwrap(), over.is_h2, takes, is_over)
        } else {
            take(stream, over.is_h2, takes, is_over)
        }
    });
    (port, over_sender, handle)
}

fn take<S: Read + Write>(mut stream: S, is_h2: bool, takes: Takes, is_over: Receiver<()>) -> Vec<u8> {
    if is_h2 {
        // The windows let all of the body go at once.
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
        write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
        stream.write_all(&out).unwrap();
    }
    let mut came = Vec::new();
    match takes {
        Takes::Nothing => {
            let _ = is_over.recv_timeout(Duration::from_secs(60));
            return came;
        }
        Takes::Slowly { times, pause, bytes } => {
            for turn in 1..=times {
                thread::sleep(pause);
                while came.len() < turn * bytes {
                    assert!(read_some(&mut stream, &mut came), "the client gave up after {} bytes", came.len());
                }
            }
        }
    }
    let body = if is_h2 { h2_body(&mut stream, &mut came) } else { http1_body(&mut stream, &mut came) };
    // Until the client closes, so that it reads the answer.
    while read_some(&mut stream, &mut came) {}
    body
}

fn read_some<S: Read>(stream: &mut S, came: &mut Vec<u8>) -> bool {
    let mut buffer = [0u8; 65536];
    match stream.read(&mut buffer) {
        Ok(0) | Err(_) => false,
        Ok(count) => {
            came.extend_from_slice(&buffer[..count]);
            true
        }
    }
}

fn http1_body<S: Read + Write>(stream: &mut S, came: &mut Vec<u8>) -> Vec<u8> {
    let start = came.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
    while came.len() < start + BODY {
        assert!(read_some(stream, came), "the client gave up after {} bytes", came.len());
    }
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
    came[start..].to_vec()
}

fn h2_body<S: Read + Write>(stream: &mut S, came: &mut Vec<u8>) -> Vec<u8> {
    let mut body = Vec::new();
    let mut at = kera_h2::PREFACE.len();
    loop {
        while let Some(found) = frame::split_frame(&came[at..], 1 << 24).unwrap() {
            at += 9 + found.header.length as usize;
            if found.header.kind != frame::DATA {
                continue;
            }
            body.extend_from_slice(found.payload);
            if found.header.flags & frame::END_STREAM != 0 {
                let mut block = Vec::new();
                kera_hpack::Encoder::new().encode(&[kera_h2::Field::new(":status", "200")], &mut block);
                let mut out = Vec::new();
                write::headers(&mut out, found.header.stream, &block, false, 16384);
                write::data(&mut out, found.header.stream, b"ok", true);
                stream.write_all(&out).unwrap();
                return body;
            }
        }
        assert!(read_some(stream, came), "the client gave up after {} bytes", came.len());
    }
}

/// Runs both checks for each protocol, all at once, since they do little but wait.
fn over_each(checks: [fn(Over); 2]) {
    let mut running = Vec::new();
    for check in checks {
        running.extend(ALL.map(|over| thread::spawn(move || check(over))));
    }
    for one in running {
        one.join().unwrap();
    }
}

fn is_given_up_in_time(over: Over, is_made: bool) {
    let (port, sender, server) = serve(over, Takes::Nothing);
    let client = over.client();
    let request = Request::put(&over.url(port)).unwrap();
    let body = vec![b'x'; BODY];
    let started = Instant::now();
    let failed = if is_made {
        client.upload(&request, RequestBody::stream(None, || Ok(Some(vec![b'x'; 65536]))))
    } else {
        client.send(&request.body(body))
    };
    let took = started.elapsed();
    assert_eq!(failed.unwrap_err(), ClientError::TimedOut(Phase::Write), "{:?}, made as it is sent: {}", over, is_made);
    // A second wait would end after twice the limit.
    assert!(took + Duration::from_millis(100) >= limit() && took < limit() * 7 / 4, "{:?}, made as it is sent: {}, took {:?}", over, is_made, took);
    drop((client, sender));
    server.join().unwrap();
}

fn in_memory(over: Over) {
    is_given_up_in_time(over, false);
}

fn made_as_it_is_sent(over: Over) {
    is_given_up_in_time(over, true);
}

#[test]
fn a_request_that_the_server_takes_none_of_is_given_up_after_one_limit() {
    over_each([in_memory, made_as_it_is_sent]);
}

fn passes(over: Over, takes: Takes) {
    let (port, sender, server) = serve(over, takes);
    let client = over.client();
    let body = pattern(BODY);
    let started = Instant::now();
    let answered = client.send(&Request::put(&over.url(port)).unwrap().body(body.clone()));
    assert_eq!(answered.map(|response| response.status()), Ok(200), "{:?} {:?} after {:?}", over, takes, started.elapsed());
    assert!(started.elapsed() > limit() * 3 / 2, "{:?}", started.elapsed());
    drop((client, sender));
    assert!(server.join().unwrap() == body, "{:?}: another body came", over);
}

/// Linux wakes a writer only once a third of its full buffer is free, which this server doesn't reach within the limit.
fn a_little_at_a_time(over: Over) {
    passes(over, Takes::Slowly { times: 17, pause: Duration::from_millis(LIMIT_MS / 10), bytes: 32768 });
}

/// The client's buffer is full again long before the limit's end, and nothing more goes until after that.
fn much_and_then_nothing(over: Over) {
    passes(over, Takes::Slowly { times: 3, pause: Duration::from_millis(LIMIT_MS * 6 / 10), bytes: 2 << 20 });
}

#[test]
fn a_server_that_takes_a_request_slowly_for_longer_than_the_limit_gets_all_of_it() {
    over_each([a_little_at_a_time, much_and_then_nothing]);
}

/// The socket stops blocking for a moment as a future begins to watch it, in which a thread's write comes back at once.
#[test]
fn a_write_that_came_back_at_once_goes_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    stream.set_nonblocking(true).unwrap();
    let shared = stream.try_clone().unwrap();
    let mut tcp = Tcp::new(stream);
    tcp.set_write_timeout(limit()).unwrap();
    let body = pattern(BODY);
    let other = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        shared.set_nonblocking(false).unwrap();
        thread::sleep(Duration::from_millis(100));
        let mut came = vec![0u8; BODY];
        server.read_exact(&mut came).unwrap();
        came
    });
    let mut gone = 0;
    assert_eq!(tcp.write_waiting(&body, &mut gone).map_err(|error| error.kind()), Ok(()));
    assert!(gone == BODY && other.join().unwrap() == body);
}
