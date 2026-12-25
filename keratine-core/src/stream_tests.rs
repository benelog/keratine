//! Bodies made as they are sent, over HTTP/1.1 and HTTP/2 on the loopback; `keratine-tls` has the same over TLS.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::{frame, write, ErrorCode};

use crate::h2_tests::H2Client;
use crate::tests::{hold_receive_buffer, Captured};
use crate::*;

/// Says when what holds it was dropped.
struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn wait_for(what: &str, holds: impl Fn() -> bool) {
    let started = Instant::now();
    while !holds() {
        assert!(started.elapsed() < Duration::from_secs(5), "never: {}", what);
        thread::sleep(Duration::from_millis(2));
    }
}

pub(crate) fn config() -> ServerConfig {
    ServerConfig { workers: 4, http2: true, ..ServerConfig::default() }
}

pub(crate) fn start(app: App) -> Server {
    app.start_at("127.0.0.1:0").unwrap()
}

/// An app whose `/` answers with what `make` makes, once.
pub(crate) fn serving(config: ServerConfig, response: Response) -> App {
    let mut app = App::new();
    app.get("/", move |_: &Request| Ok(response.clone()));
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.config(config);
    app
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream
}

pub(crate) fn send(port: u16, request: &str) -> TcpStream {
    let mut stream = connect(port);
    stream.write_all(request.as_bytes()).unwrap();
    stream
}

pub(crate) const GET: &str = "GET / HTTP/1.1\r\nHost: x\r\n\r\n";

/// Reads a byte at a time up to and with `end`.
pub(crate) fn read_to(stream: &mut TcpStream, end: &str) -> String {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    while !out.ends_with(end.as_bytes()) {
        match stream.read(&mut byte) {
            Ok(1) => out.push(byte[0]),
            other => panic!("{:?} before {:?}, after {:?}", other, end, String::from_utf8_lossy(&out)),
        }
    }
    String::from_utf8(out).unwrap()
}

/// The next chunk of a chunked body; empty at its end.
pub(crate) fn read_chunk(stream: &mut TcpStream) -> Vec<u8> {
    let line = read_to(stream, "\r\n");
    let size = usize::from_str_radix(line.trim(), 16).unwrap();
    let mut data = vec![0u8; size + 2];
    stream.read_exact(&mut data).unwrap();
    assert_eq!(&data[size..], b"\r\n");
    data.truncate(size);
    data
}

fn read_rest(stream: &mut TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    out
}

/// An HTTP/2 client that has asked for `/` on stream 1 and read its head.
pub(crate) fn h2_get(port: u16) -> H2Client {
    let mut client = H2Client::connect(port, &[]);
    client.get(1, "/");
    loop {
        let (header, payload) = client.frame().expect("a frame");
        if header.kind == frame::HEADERS {
            // Decoded, so that the next head's references to it are.
            client.decoder.decode(&payload).unwrap();
            return client;
        }
    }
}

/// The next DATA of stream 1 that has bytes or ends it.
pub(crate) fn h2_piece(client: &mut H2Client) -> (Vec<u8>, bool) {
    loop {
        let (header, payload) = client.frame().expect("a frame");
        assert_ne!(header.kind, frame::RST_STREAM, "{:?}", payload);
        if header.kind == frame::DATA && header.stream == 1 {
            return (payload, header.flags & frame::END_STREAM != 0);
        }
    }
}

/// A body whose pieces are made only when the test gives them.
fn given() -> (Sender<Option<Vec<u8>>>, Response) {
    let (give, take): (_, Receiver<Option<Vec<u8>>>) = channel();
    let take = Mutex::new(take);
    let response = Response::stream("text/plain", move || Ok(take.lock().unwrap().recv().unwrap_or(None)));
    (give, response)
}

#[test]
fn a_piece_goes_before_the_next_is_made_over_http1() {
    let (give, response) = given();
    let server = start(serving(config(), response));
    // Another request waits behind the body, and is answered on the same connection after it.
    let mut stream = send(server.port(), &format!("{}GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", GET));
    let head = read_to(&mut stream, "\r\n\r\n");
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n") && head.contains("\r\nTransfer-Encoding: chunked\r\n"), "{}", head);
    assert!(!head.contains("Content-Length") && !head.contains("Connection"), "{}", head);
    give.send(Some(b"one".to_vec())).unwrap();
    assert_eq!(read_chunk(&mut stream), b"one");
    // One of no bytes ends nothing.
    give.send(Some(Vec::new())).unwrap();
    give.send(Some(b"two and more".to_vec())).unwrap();
    assert_eq!(read_chunk(&mut stream), b"two and more");
    give.send(None).unwrap();
    assert_eq!(read_chunk(&mut stream), b"");
    let next = String::from_utf8(read_rest(&mut stream)).unwrap();
    assert!(next.starts_with("HTTP/1.1 200 OK\r\n") && next.ends_with("\r\n\r\nok"), "{}", next);
    server.stop();
}

#[test]
fn a_piece_goes_before_the_next_is_made_over_http2() {
    let (give, response) = given();
    let server = start(serving(config(), response));
    let mut client = h2_get(server.port());
    give.send(Some(b"one".to_vec())).unwrap();
    assert_eq!(h2_piece(&mut client), (b"one".to_vec(), false));
    give.send(Some(Vec::new())).unwrap();
    give.send(Some(b"two".to_vec())).unwrap();
    assert_eq!(h2_piece(&mut client), (b"two".to_vec(), false));
    give.send(None).unwrap();
    assert_eq!(h2_piece(&mut client), (Vec::new(), true));
    server.stop();
}

const PIECE: usize = 64 * 1024;
const PIECES: usize = 1024;

/// 64 MiB in pieces that differ, and how many were made.
fn large() -> (Arc<AtomicUsize>, Response) {
    let made = Arc::new(AtomicUsize::new(0));
    let count = made.clone();
    let response = Response::stream("application/octet-stream", move || {
        let at = count.load(Ordering::SeqCst);
        if at == PIECES {
            return Ok(None);
        }
        count.store(at + 1, Ordering::SeqCst);
        Ok(Some(vec![at as u8; PIECE]))
    });
    (made, response)
}

fn is_large(body: &[u8]) -> bool {
    body.len() == PIECE * PIECES && body.chunks(PIECE).enumerate().all(|(at, piece)| piece.iter().all(|&byte| byte == at as u8))
}

/// Waits until no more pieces are made for a while, and gives how many were.
fn settled(made: &AtomicUsize) -> usize {
    let mut seen = 0;
    loop {
        thread::sleep(Duration::from_millis(300));
        let now = made.load(Ordering::SeqCst);
        if now == seen && now > 0 {
            return now;
        }
        seen = now;
    }
}

#[test]
fn a_body_waits_for_its_client_over_http1() {
    let (made, response) = large();
    let server = start(serving(config(), response));
    let shared = server.shared();
    let mut stream = send(server.port(), GET);
    // What was made is in the sockets' buffers, a few MiB at most on the loopback, but for one piece.
    let ahead = settled(&made);
    assert!(ahead < PIECES / 2, "{} pieces were made for a client that reads none", ahead);
    assert!(shared.unsent.held() <= 2 * PIECE + 64, "{} bytes wait", shared.unsent.held());
    read_to(&mut stream, "\r\n\r\n");
    let mut body = Vec::new();
    loop {
        let chunk = read_chunk(&mut stream);
        if chunk.is_empty() {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    assert!(is_large(&body), "{} bytes", body.len());
    wait_for("nothing waits", || shared.unsent.held() == 0);
    server.stop();
}

#[test]
fn a_body_waits_for_its_client_over_http2() {
    let (made, response) = large();
    let server = start(serving(config(), response));
    let shared = server.shared();
    let mut client = h2_get(server.port());
    // The client's window is 64 KiB, so that much goes and as much waits on the stream.
    assert!(settled(&made) <= 3, "{} pieces were made", made.load(Ordering::SeqCst));
    // With windows for all of it and nothing read, what is ahead is in the socket's buffers and the output's 256 KiB.
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 1 << 30);
    write::window_update(&mut out, 1, 1 << 30);
    client.send(&out);
    let ahead = settled(&made);
    assert!(ahead < PIECES / 2, "{} pieces were made for a client that reads none", ahead);
    assert!(shared.unsent.held() <= 256 * 1024 + 4 * PIECE, "{} bytes wait", shared.unsent.held());
    let mut body = Vec::new();
    loop {
        let (piece, is_end) = h2_piece(&mut client);
        body.extend_from_slice(&piece);
        if is_end {
            break;
        }
    }
    assert!(is_large(&body), "{} bytes", body.len());
    server.stop();
}

/// A body with a first piece and then nothing, its sender, and whether its source was dropped.
fn quiet(is_endless: bool) -> (BodySender, Arc<AtomicBool>, Response) {
    struct Watched(BodyReceiver, Dropped);
    impl BodySource for Watched {
        fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError> {
            self.0.next(waker)
        }

        fn is_endless(&self) -> bool {
            self.0.is_endless()
        }
    }
    let (sender, receiver) = body_channel(1024);
    sender.try_send("first").unwrap();
    let is_dropped = Arc::new(AtomicBool::new(false));
    let receiver = if is_endless { receiver.endless() } else { receiver };
    let response = Response::from_source("text/plain", Watched(receiver, Dropped(is_dropped.clone())));
    (sender, is_dropped, response)
}

#[test]
fn a_client_that_leaves_a_quiet_body_frees_its_source() {
    let (sender, is_dropped, response) = quiet(false);
    let server = start(serving(config(), response));
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "first\r\n");
    assert!(!sender.is_closed());
    drop(stream);
    wait_for("the source goes over HTTP/1.1", || is_dropped.load(Ordering::SeqCst));
    assert_eq!(sender.send("more"), Err(SendError::Closed));
    server.stop();

    // Over HTTP/2 by a reset of the stream, and by the connection's end.
    for resets in [true, false] {
        let (sender, is_dropped, response) = quiet(false);
        let server = start(serving(config(), response));
        let mut client = h2_get(server.port());
        assert_eq!(h2_piece(&mut client).0, b"first");
        if resets {
            let mut out = Vec::new();
            write::rst_stream(&mut out, 1, ErrorCode::CANCEL.0);
            client.send(&out);
        } else {
            client.stream.shutdown(std::net::Shutdown::Both).unwrap();
        }
        wait_for("the source goes over HTTP/2", || is_dropped.load(Ordering::SeqCst));
        assert!(sender.is_closed());
        if resets {
            client.get(3, "/health");
            assert_eq!(client.answers(&[3]).0[0].body, b"ok");
        }
        server.stop();
    }
}

#[test]
fn a_client_that_takes_nothing_is_cut_and_frees_its_source() {
    let (made, _) = large();
    let is_dropped = Arc::new(AtomicBool::new(false));
    let held = Dropped(is_dropped.clone());
    let response = Response::stream("text/plain", move || {
        let _ = &held;
        made.fetch_add(1, Ordering::SeqCst);
        Ok(Some(vec![b'x'; PIECE]))
    });
    let server = start(serving(ServerConfig { write_timeout: Duration::from_millis(300), ..config() }, response));
    let stream = send(server.port(), GET);
    wait_for("the source goes", || is_dropped.load(Ordering::SeqCst));
    drop(stream);
    server.stop();
}

#[test]
fn what_a_client_may_leave_unacknowledged_follows_write_timeout() {
    let millis = |write_timeout| crate::server::unacknowledged_millis(write_timeout);
    assert_eq!(millis(ServerConfig::default().write_timeout), Some(61_000));
    assert_eq!(millis(Duration::ZERO), Some(1000));
    // Past what Linux takes by itself, its own time stays, which a longer one would replace.
    assert_eq!(millis(Duration::from_millis(449_500)), Some(900_000));
    assert_eq!(millis(Duration::from_secs(450)), None);
    assert_eq!(millis(Duration::MAX), None);
}

/// A client whose window has closed acknowledges none of the small pieces that its server's socket goes on taking, which
/// is all that a vanished one does, but for the network; `tools/vanish/run.sh` has that.
#[test]
fn a_stream_whose_pieces_nobody_acknowledges_is_ended() {
    let write_timeout = Duration::from_millis(300);
    let (sender, receiver) = body_channel(1 << 20);
    let response = Response::from_source("text/plain", receiver.endless());
    let server = start(serving(ServerConfig { write_timeout, ..config() }, response));
    let stream = connect(server.port());
    hold_receive_buffer(&stream);
    (&stream).write_all(GET.as_bytes()).unwrap();
    // Enough to fill what the client's side receives ahead, and a little now and then.
    let mut size = 256 * 1024;
    let started = Instant::now();
    while sender.send(vec![b'x'; size]).is_ok() {
        size = 16;
        assert!(started.elapsed() < Duration::from_secs(10), "the stream goes on");
        thread::sleep(Duration::from_millis(20));
    }
    // By Linux and not by the server, whose time starts again as the socket takes each piece.
    assert!(started.elapsed() >= write_timeout * 2, "after {:?}", started.elapsed());
    drop(stream);
    server.stop();
}

#[test]
fn a_client_that_rests_for_less_than_write_timeout_gets_its_whole_download() {
    const LENGTH: usize = 24 * 1024 * 1024;
    let write_timeout = Duration::from_millis(1500);
    let server = start(serving(ServerConfig { write_timeout, ..config() }, Response::text("").with_body(vec![b'x'; LENGTH])));
    let mut stream = connect(server.port());
    hold_receive_buffer(&stream);
    stream.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    // Its window is closed through each rest, which Linux counts too, and four of them last longer than Linux's time.
    let mut out = Vec::new();
    for _ in 0..4 {
        thread::sleep(write_timeout * 3 / 4);
        let mut part = vec![0u8; 4 * 1024 * 1024];
        stream.read_exact(&mut part).unwrap();
        out.extend_from_slice(&part);
    }
    stream.read_to_end(&mut out).unwrap();
    assert!(out.len() > LENGTH && out.ends_with(b"xxxx"), "{} bytes", out.len());
    server.stop();
}

#[test]
fn a_quiet_connection_is_probed_within_the_time_for_what_is_unacknowledged() {
    let seconds = |write_timeout| crate::server::probe_seconds(crate::server::unacknowledged_millis(write_timeout));
    assert_eq!(seconds(ServerConfig::default().write_timeout), (30, 10));
    // Of 11 seconds, so that a few probes fit in them.
    assert_eq!(seconds(Duration::from_secs(5)), (5, 1));
    assert_eq!(seconds(Duration::ZERO), (1, 1));
    assert_eq!(seconds(Duration::from_secs(400)), (30, 10));
    assert_eq!(seconds(Duration::MAX), (30, 10));
}

/// In how many hundredths of a second Linux probes the server's end of `client`, from `/proc/net/tcp` (proc(5)), or `None`
/// if it has no such timer.
fn next_probe(server: u16, client: &TcpStream) -> Option<u64> {
    let port = client.local_addr().unwrap().port();
    let ends = (format!(":{:04X}", server), format!(":{:04X}", port));
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
    let line = table.lines().find(|line| {
        let mut fields = line.split_whitespace().skip(1);
        fields.next().is_some_and(|local| local.ends_with(&ends.0)) && fields.next().is_some_and(|peer| peer.ends_with(&ends.1))
    });
    let (kind, left) = line.unwrap().split_whitespace().nth(5).unwrap().split_once(':').unwrap();
    // 2 is the timer of a socket that waits for no acknowledgement.
    if kind == "02" { Some(u64::from_str_radix(left, 16).unwrap()) } else { None }
}

/// One that vanished takes a network to take away, which `tools/vanish/run.sh` has.
#[test]
fn a_client_that_is_alive_keeps_a_body_that_is_quiet_for_longer_than_its_probes_take() {
    // Probed after a second, each second, and ended after 1.6 if no probe is answered.
    let config = || ServerConfig { write_timeout: Duration::from_millis(300), ..config() };
    let quiet_for = Duration::from_secs(5);

    let (sender, is_dropped, response) = quiet(false);
    let server = start(serving(config(), response));
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "first\r\n");
    let (h2_sender, h2_is_dropped, response) = quiet(false);
    let h2_server = start(serving(config(), response));
    let mut client = h2_get(h2_server.port());
    assert_eq!(h2_piece(&mut client).0, b"first");

    wait_for("a probe is due", || {
        [next_probe(server.port(), &stream), next_probe(h2_server.port(), &client.stream)].iter().all(|due| due.is_some_and(|due| due <= 110))
    });
    thread::sleep(quiet_for);
    assert!(!is_dropped.load(Ordering::SeqCst) && !h2_is_dropped.load(Ordering::SeqCst));
    sender.try_send("more").unwrap();
    sender.finish();
    assert_eq!(read_to(&mut stream, "0\r\n\r\n"), "4\r\nmore\r\n0\r\n\r\n");
    h2_sender.try_send("more").unwrap();
    assert_eq!(h2_piece(&mut client).0, b"more");
    h2_sender.finish();
    assert!(h2_piece(&mut client).1);
    server.stop();
    h2_server.stop();
}

/// An app whose body fails after a piece, and its log.
fn failing() -> (Captured, App) {
    let memory = Captured::new("%level %logger %msg");
    let mut pieces = 0;
    let response = Response::stream("text/plain", move || {
        pieces += 1;
        if pieces > 1 {
            return Err(HttpError::internal("the table went away"));
        }
        Ok(Some(b"half".to_vec()))
    });
    let mut app = serving(config(), response);
    app.logger(kera_log::Logger::builder().appender(memory.clone()).build());
    app.log_requests();
    (memory, app)
}

#[test]
fn a_source_that_fails_ends_its_body_short() {
    let said = "ERROR keratine.app keratine: GET /: its body failed after 4 bytes, and was cut: the table went away";
    let (memory, app) = failing();
    let server = start(app);
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "\r\n\r\n");
    assert_eq!(read_chunk(&mut stream), b"half");
    // No last chunk.
    assert_eq!(read_rest(&mut stream), b"");
    assert!(memory.lines().iter().any(|line| line == said), "{:?}", memory.lines());
    let line = memory.lines().into_iter().find(|line| line.contains("keratine.requests")).unwrap();
    assert!(line.starts_with("INFO keratine.requests GET / 200 ") && line.ends_with("ms streamed"), "{}", line);
    server.stop();

    let (memory, app) = failing();
    let server = start(app);
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/");
    let answer = client.answers(&[1]).0.remove(0);
    assert_eq!((answer.status.as_str(), answer.ended, answer.reset), ("200", false, Some(ErrorCode::INTERNAL_ERROR.0)));
    assert_eq!(answer.field("content-length"), None);
    assert!(memory.lines().iter().any(|line| line == said), "{:?}", memory.lines());
    // The connection goes on.
    client.get(3, "/health");
    assert_eq!(client.answers(&[3]).0[0].body, b"ok");
    server.stop();
}

/// A body of two pieces, whether its source was asked, and whether it was dropped.
fn two_pieces() -> (Arc<AtomicUsize>, Arc<AtomicBool>, Response) {
    let (asked, is_dropped) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
    let (count, held) = (asked.clone(), Dropped(is_dropped.clone()));
    let response = Response::stream("text/plain", move || {
        let _ = &held;
        Ok(match count.fetch_add(1, Ordering::SeqCst) {
            0 => Some(b"one,".to_vec()),
            1 => Some(b"two".to_vec()),
            _ => None,
        })
    });
    (asked, is_dropped, response)
}

#[test]
fn an_http10_client_gets_the_body_until_the_connection_ends() {
    let (_, _, response) = two_pieces();
    let server = start(serving(config(), response));
    let mut stream = send(server.port(), "GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n");
    let head = read_to(&mut stream, "\r\n\r\n");
    assert!(head.contains("\r\nConnection: close\r\n") && !head.contains("Transfer-Encoding") && !head.contains("Content-Length"), "{}", head);
    assert_eq!(read_rest(&mut stream), b"one,two");
    server.stop();
}

#[test]
fn a_head_makes_nothing_of_the_body() {
    let (asked, is_dropped, response) = two_pieces();
    let server = start(serving(config(), response));
    let mut stream = send(server.port(), "HEAD / HTTP/1.1\r\nHost: x\r\n\r\nGET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    let head = read_to(&mut stream, "\r\n\r\n");
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n") && !head.contains("Content-Length"), "{}", head);
    assert!(read_to(&mut stream, "\r\n\r\n").starts_with("HTTP/1.1 200 OK\r\n"));
    assert_eq!(read_rest(&mut stream), b"ok");
    assert_eq!((asked.load(Ordering::SeqCst), is_dropped.load(Ordering::SeqCst)), (0, true));
    server.stop();

    let (asked, is_dropped, response) = two_pieces();
    let server = start(serving(config(), response));
    let mut client = H2Client::connect(server.port(), &[]);
    client.headers(1, &[(":method", "HEAD"), (":scheme", "http"), (":authority", "x"), (":path", "/")], true);
    let answer = client.answers(&[1]).0.remove(0);
    assert_eq!((answer.status.as_str(), answer.ended, answer.body.len(), answer.field("content-length")), ("200", true, 0, None));
    assert_eq!((asked.load(Ordering::SeqCst), is_dropped.load(Ordering::SeqCst)), (0, true));
    server.stop();
}

#[test]
fn a_stop_ends_an_endless_body_at_once() {
    let stopping = || ServerConfig { stop_timeout: Duration::from_secs(4), ..config() };
    let (_sender, is_dropped, response) = quiet(true);
    let server = start(serving(stopping(), response));
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "first\r\n");
    let stopped = server.stop();
    assert!(stopped.cut == 0 && stopped.took < Duration::from_secs(2), "{:?}", stopped);
    assert_eq!(read_rest(&mut stream), b"0\r\n\r\n");
    assert!(is_dropped.load(Ordering::SeqCst));

    let (_sender, is_dropped, response) = quiet(true);
    let server = start(serving(stopping(), response));
    let mut client = h2_get(server.port());
    assert_eq!(h2_piece(&mut client).0, b"first");
    let stopped = server.stop();
    assert!(stopped.cut == 0 && stopped.took < Duration::from_secs(2), "{:?}", stopped);
    assert_eq!(h2_piece(&mut client), (Vec::new(), true));
    assert!(is_dropped.load(Ordering::SeqCst));
}

#[test]
fn a_stop_lets_a_body_go_on_and_then_cuts_it() {
    let stopping = || ServerConfig { stop_timeout: Duration::from_millis(500), ..config() };
    for http2 in [false, true] {
        // One that ends in time is whole.
        let (sender, _, response) = quiet(false);
        let server = start(serving(stopping(), response));
        let mut h1 = if http2 { None } else { Some(send(server.port(), GET)) };
        let mut h2 = if http2 { Some(h2_get(server.port())) } else { None };
        if let Some(stream) = h1.as_mut() {
            read_to(stream, "first\r\n");
        }
        if let Some(client) = h2.as_mut() {
            assert_eq!(h2_piece(client).0, b"first");
        }
        let ending = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            sender.send("last").unwrap();
            sender.finish();
        });
        let stopped = server.stop();
        ending.join().unwrap();
        assert!(stopped.cut == 0 && stopped.took >= Duration::from_millis(100), "{:?}", stopped);
        if let Some(stream) = h1.as_mut() {
            assert_eq!(read_rest(stream), b"4\r\nlast\r\n0\r\n\r\n");
        }
        if let Some(client) = h2.as_mut() {
            assert_eq!(h2_piece(client).0, b"last");
        }

        // One that doesn't is cut, and its source goes.
        let (sender, is_dropped, response) = quiet(false);
        let server = start(serving(stopping(), response));
        let mut h1 = if http2 { None } else { Some(send(server.port(), GET)) };
        let mut h2 = if http2 { Some(h2_get(server.port())) } else { None };
        if let Some(stream) = h1.as_mut() {
            read_to(stream, "first\r\n");
        }
        if let Some(client) = h2.as_mut() {
            assert_eq!(h2_piece(client).0, b"first");
        }
        let stopped = server.stop();
        assert!(stopped.cut == 1 && stopped.took < Duration::from_secs(2), "{:?}", stopped);
        if let Some(stream) = h1.as_mut() {
            assert_eq!(read_rest(stream), b"");
        }
        wait_for("the source goes", || is_dropped.load(Ordering::SeqCst));
        assert!(sender.is_closed());
    }
}

/// An app whose `/events` listens to what `Told` tells, and `/health`.
#[derive(Clone)]
struct Told(Arc<Mutex<Vec<BodySender>>>);

impl Told {
    fn app(&self) -> App {
        let told = self.clone();
        let mut app = App::new();
        app.get("/", move |_: &Request| {
            let (sender, receiver) = body_channel(64 * 1024);
            told.0.lock().unwrap().push(sender);
            Ok(Response::from_source("text/plain", receiver.endless()))
        });
        app.get("/health", |_: &Request| Ok(Response::text("ok")));
        app.config(ServerConfig { workers: 2, ..config() });
        app
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn tell(&self, text: &str) {
        self.0.lock().unwrap().retain(|sender| sender.try_send(text).is_ok());
    }
}

#[test]
fn quiet_bodies_hold_no_worker() {
    let told = Told(Arc::new(Mutex::new(Vec::new())));
    let server = start(told.app());
    let mut streams: Vec<TcpStream> = (0..20).map(|_| send(server.port(), GET)).collect();
    let mut client = H2Client::connect(server.port(), &[]);
    for at in 0..20 {
        client.get(2 * at + 1, "/");
    }
    wait_for("every one listens", || told.count() == 40);
    for stream in &mut streams {
        read_to(stream, "\r\n\r\n");
    }
    // With two workers, and forty bodies that wait, both protocols are answered.
    let mut other = send(server.port(), "GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(read_rest(&mut other).ends_with(b"ok"));
    client.get(101, "/health");
    assert_eq!(client.answers(&[101]).0[0].body, b"ok");
    for round in ["one", "two"] {
        told.tell(round);
        for stream in &mut streams {
            assert_eq!(read_chunk(stream), round.as_bytes());
        }
        let mut heard = 0;
        while heard < 20 {
            let (header, payload) = client.frame().unwrap();
            if header.kind == frame::DATA {
                assert_eq!(payload, round.as_bytes());
                heard += 1;
            }
        }
    }
    let stopped = server.stop();
    assert!(stopped.cut == 0, "{:?}", stopped);
}

/// Four threads send numbered lines, small ones, through a queue that is often full and often empty.
fn from_many_threads() -> Response {
    let (sender, receiver) = body_channel(256);
    for thread in 0..4 {
        let sender = sender.clone();
        thread::spawn(move || {
            for at in 0..2000 {
                if at % 50 == 0 {
                    thread::sleep(Duration::from_micros(200));
                }
                if sender.send(format!("{} {}\n", thread, at)).is_err() {
                    return;
                }
            }
            sender.send(format!("{} done\n", thread)).unwrap();
        });
    }
    // Ends once each of the four is done: the last of them drops the last sender.
    Response::from_source("text/plain", receiver.endless())
}

fn is_from_each(body: &[u8]) {
    let text = std::str::from_utf8(body).unwrap();
    for thread in 0..4 {
        let prefix = format!("{} ", thread);
        let lines: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix(prefix.as_str())).collect();
        assert_eq!(lines.len(), 2001);
        assert!(lines.iter().take(2000).enumerate().all(|(at, line)| *line == at.to_string()));
    }
}

#[test]
fn no_wake_is_lost() {
    let mut app = App::new();
    app.get("/", |_: &Request| Ok(from_many_threads()));
    app.config(config());
    let server = start(app);
    for _ in 0..5 {
        let mut stream = send(server.port(), GET);
        read_to(&mut stream, "\r\n\r\n");
        let mut body = Vec::new();
        loop {
            let chunk = read_chunk(&mut stream);
            if chunk.is_empty() {
                break;
            }
            body.extend_from_slice(&chunk);
        }
        is_from_each(&body);
        let mut client = H2Client::connect(server.port(), &[]);
        client.get(1, "/");
        let answer = client.answers(&[1]).0.remove(0);
        assert!(answer.ended);
        is_from_each(&answer.body);
    }
    server.stop();
}

/// Asks a source until it has nothing for now: what it gave, and how it ended if it did.
fn drain<S: BodySource>(source: &mut S) -> (String, Option<Result<(), String>>) {
    let waker = BodyWaker::new(|| {});
    let mut text = String::new();
    loop {
        match source.next(&waker) {
            Ok(Piece::Bytes(bytes)) => text.push_str(std::str::from_utf8(&bytes).unwrap()),
            Ok(Piece::NotYet) => return (text, None),
            Ok(Piece::End) => return (text, Some(Ok(()))),
            Err(error) => return (text, Some(Err(error.message().to_string()))),
        }
    }
}

#[test]
fn a_full_queue_says_so_or_makes_its_sender_wait() {
    let (sender, mut receiver) = body_channel(8);
    // Any piece goes into an empty queue.
    sender.try_send("0123456789").unwrap();
    assert_eq!(sender.try_send("x"), Err(SendError::Full));
    let waiting = sender.clone();
    let has_gone = Arc::new(AtomicBool::new(false));
    let gone = has_gone.clone();
    let thread = thread::spawn(move || {
        waiting.send("later").unwrap();
        gone.store(true, Ordering::SeqCst);
        // The queue has 5 of 8, so this waits until the body is gone.
        waiting.send("never")
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!has_gone.load(Ordering::SeqCst));
    assert_eq!(receiver.next(&BodyWaker::new(|| {})).unwrap(), Piece::Bytes(b"0123456789".to_vec()));
    wait_for("the sender goes on", || has_gone.load(Ordering::SeqCst));
    thread::sleep(Duration::from_millis(50));
    drop(receiver);
    assert_eq!(thread.join().unwrap(), Err(SendError::Closed));
    assert!(sender.is_closed());
}

#[test]
fn a_sent_body_ends_as_its_sender_says() {
    let (sender, mut receiver) = body_channel(8);
    let other = sender.clone();
    sender.send("whole").unwrap();
    sender.finish();
    assert_eq!(other.send("more"), Err(SendError::Closed));
    assert_eq!(drain(&mut receiver), ("whole".to_string(), Some(Ok(()))));

    let (sender, mut receiver) = body_channel(8);
    sender.send("half").unwrap();
    sender.fail(HttpError::internal("no more rows"));
    assert_eq!(drain(&mut receiver), ("half".to_string(), Some(Err("no more rows".to_string()))));

    // As when its thread returns early.
    let (sender, mut receiver) = body_channel(8);
    let other = sender.clone();
    sender.send("half").unwrap();
    drop(sender);
    assert_eq!(drain(&mut receiver), ("half".to_string(), None));
    drop(other);
    assert_eq!(drain(&mut receiver), (String::new(), Some(Err("its BodySender was dropped before finish".to_string()))));

    let (sender, receiver) = body_channel(8);
    let mut receiver = receiver.endless();
    sender.send("event").unwrap();
    drop(sender);
    assert_eq!(drain(&mut receiver), ("event".to_string(), Some(Ok(()))));
}

#[test]
fn a_waker_is_called_once_for_what_comes_after_not_yet() {
    let (sender, mut receiver) = body_channel(64);
    let woken = Arc::new(AtomicUsize::new(0));
    let count = woken.clone();
    let waker = BodyWaker::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    sender.send("a").unwrap();
    assert_eq!(woken.load(Ordering::SeqCst), 0);
    assert_eq!(receiver.next(&waker).unwrap(), Piece::Bytes(b"a".to_vec()));
    assert_eq!(receiver.next(&waker).unwrap(), Piece::NotYet);
    sender.send("b").unwrap();
    sender.send("c").unwrap();
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert_eq!(receiver.next(&waker).unwrap(), Piece::Bytes(b"bc".to_vec()));
    assert_eq!(receiver.next(&waker).unwrap(), Piece::NotYet);
    sender.finish();
    assert_eq!(woken.load(Ordering::SeqCst), 2);
}

#[test]
fn a_filter_can_put_a_source_around_a_body() {
    struct Upper(Box<dyn BodySource>);
    impl BodySource for Upper {
        fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError> {
            Ok(match self.0.next(waker)? {
                Piece::Bytes(bytes) => Piece::Bytes(bytes.to_ascii_uppercase()),
                other => other,
            })
        }

        fn is_endless(&self) -> bool {
            self.0.is_endless()
        }
    }
    let (_, _, response) = two_pieces();
    let mut app = serving(config(), response);
    app.after(|_: &Request, response: Response| {
        let mut response = response;
        match response.take_source() {
            Some(source) => response.with_body(Body::from_source(Upper(source))),
            None => response,
        }
    });
    let response = app.handle(Request::new(Method::Get, "/"));
    assert!(response.body().is_none());
    assert_eq!(response.body_text(), "");
    let mut response = response;
    let mut source = response.take_source().unwrap();
    let waker = BodyWaker::new(|| {});
    assert_eq!(source.next(&waker).unwrap(), Piece::Bytes(b"ONE,".to_vec()));
    assert_eq!(response.body(), Some(&b""[..]));
}

#[test]
fn a_clone_sent_second_fails() {
    let (_, _, response) = two_pieces();
    let server = start(serving(config(), response));
    let close = "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert!(read_rest(&mut send(server.port(), close)).ends_with(b"\r\n\r\n4\r\none,\r\n3\r\ntwo\r\n0\r\n\r\n"));
    let second = read_rest(&mut send(server.port(), close));
    assert!(second.starts_with(b"HTTP/1.1 200 OK\r\n") && second.ends_with(b"\r\n\r\n"), "{}", String::from_utf8_lossy(&second));
    server.stop();
}

#[test]
fn an_observer_sees_the_head_of_a_body_before_it_is_made() {
    struct Sees(Arc<AtomicUsize>, Arc<Mutex<Vec<(u16, bool, usize)>>>);
    impl RequestObserver for Sees {
        fn finished(&self, _: &Request, outcome: &Outcome<'_>) {
            let seen = (outcome.response.status().code(), outcome.response.body().is_none(), self.0.load(Ordering::SeqCst));
            self.1.lock().unwrap().push(seen);
        }
    }
    let (asked, _, response) = two_pieces();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut app = serving(config(), response);
    app.observe(Sees(asked.clone(), seen.clone()));
    let server = start(app);
    let body = read_rest(&mut send(server.port(), "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
    assert!(body.ends_with(b"0\r\n\r\n"));
    assert_eq!((seen.lock().unwrap().clone(), asked.load(Ordering::SeqCst)), (vec![(200, true, 0)], 3));
    server.stop();
}

/// Wakes the server while it is still being asked, and only then has something.
struct Hasty(usize);

impl BodySource for Hasty {
    fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError> {
        self.0 += 1;
        Ok(match self.0 {
            1 | 3 => {
                waker.wake();
                Piece::NotYet
            }
            2 => Piece::Bytes(b"late".to_vec()),
            _ => Piece::End,
        })
    }
}

#[test]
fn a_wake_before_the_source_has_answered_counts() {
    let server = start(serving(config(), Response::from_source("text/plain", Hasty(0))));
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "\r\n\r\n");
    assert_eq!((read_chunk(&mut stream), read_chunk(&mut stream)), (b"late".to_vec(), Vec::new()));
    server.stop();
    let server = start(serving(config(), Response::from_source("text/plain", Hasty(0))));
    let mut client = h2_get(server.port());
    assert_eq!((h2_piece(&mut client), h2_piece(&mut client)), ((b"late".to_vec(), false), (Vec::new(), true)));
    server.stop();
}

#[test]
fn bodies_of_one_connection_go_on_once_another_s_bytes_have_gone() {
    const EACH: usize = 300_000;
    let mut app = App::new();
    app.get("/", |_: &Request| {
        let mut left = 100;
        Ok(Response::stream("application/octet-stream", move || {
            left -= 1;
            Ok(if left >= 0 { Some(vec![b'x'; EACH]) } else { None })
        }))
    });
    app.config(ServerConfig { workers: 8, ..config() });
    let server = start(app);
    // The sweep would find what a worker left behind, a tenth of a second later.
    server.shared().window.is_sweep_off.store(true, Ordering::SeqCst);
    let mut client = H2Client::connect(server.port(), &[]);
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 1 << 30);
    client.send(&out);
    // Every window is as large as it needs to be from the start, so nothing that the client sends has the server look.
    for id in [1, 3, 5, 7] {
        client.get(id, "/");
        out.clear();
        write::window_update(&mut out, id, 1 << 30);
        client.send(&out);
    }
    let (mut came, mut ended) = (0, 0);
    while ended < 4 {
        let (header, _) = client.frame().expect("the bodies go on");
        if header.kind == frame::DATA {
            came += header.length as usize;
            ended += usize::from(header.flags & frame::END_STREAM != 0);
        }
    }
    assert_eq!(came, 4 * 100 * EACH);
    server.stop();
}

#[test]
fn a_body_that_waits_for_a_writer_is_not_forgotten() {
    let (_sender, _, response) = quiet(false);
    let server = start(serving(config(), response));
    let mut client = h2_get(server.port());
    assert_eq!(h2_piece(&mut client).0, b"first");
    assert!(server.shared().h2_conns()[0].has_its_writer_come_back());
    server.stop();
}

#[test]
fn bodies_past_the_byte_limit_are_cut_and_free_their_sources() {
    for http2 in [false, true] {
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let flags = dropped.clone();
        let mut app = App::new();
        app.get("/", move |_: &Request| {
            let is_dropped = Arc::new(AtomicBool::new(false));
            flags.lock().unwrap().push(is_dropped.clone());
            let held = Dropped(is_dropped);
            Ok(Response::stream("text/plain", move || {
                let _ = &held;
                Ok(Some(vec![b'x'; PIECE]))
            }))
        });
        app.config(ServerConfig { max_unsent_bytes: 1000, ..config() });
        let server = start(app);
        let streams: Vec<TcpStream> = (0..3)
            .map(|_| if http2 { h2_get(server.port()).stream } else { send(server.port(), GET) })
            .collect();
        // The largest of those that wait may be any size, so one of the three goes on.
        let count = || dropped.lock().unwrap().iter().filter(|is_dropped| is_dropped.load(Ordering::SeqCst)).count();
        wait_for("two are cut", || dropped.lock().unwrap().len() == 3 && count() == 2);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(count(), 2);
        drop(streams);
        server.stop();
    }
}
