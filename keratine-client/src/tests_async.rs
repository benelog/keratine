//! The client's futures (#210): that they do what the plain calls do, that one which is dropped at any of its waits leaves
//! nothing of its own behind and nobody else waiting, and that threads and futures share a connection.
//!
//! The proof doesn't say that a future which waits is woken. One whose wake is lost runs into its time limit here, or into
//! `Alarm::wait`'s, and fails its test.

use std::future::{poll_fn, Future};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor, Waits};
use kera_h2::{frame, write, ErrorCode};

use crate::tests::{
    an_early_refusal_is_returned, at_a_limit_that_holds, closing, echo, h2_client, is_brief, patience, patient_limits, pattern, serve, serve_echo,
    serve_h2_at_once, serve_plans, serve_without_windows, url, H2Peer, Refusal, CA_PEM, LEAF_KEY_PEM, LEAF_PEM,
};
use crate::*;

const NOTHING: Waits = Waits { sockets: 0, timers: 0, names: 0 };

fn millis(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// Waits until `is_so`, which another thread makes so.
pub(crate) fn until<F: FnMut() -> bool>(what: &str, mut is_so: F) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_secs(20), "it never came to be so: {}", what);
        thread::sleep(millis(1));
    }
}

/// Wakes the thread that runs a test's futures.
struct Alarm {
    rung: Mutex<bool>,
    changed: Condvar,
}

impl Wake for Alarm {
    fn wake(self: Arc<Self>) {
        *self.rung.lock().unwrap() = true;
        self.changed.notify_one();
    }
}

impl Alarm {
    fn new() -> (Arc<Alarm>, Waker) {
        let alarm = Arc::new(Alarm { rung: Mutex::new(false), changed: Condvar::new() });
        (alarm.clone(), Waker::from(alarm))
    }

    fn wait(&self) {
        let mut rung = self.rung.lock().unwrap();
        while !*rung {
            let (guard, timeout) = self.changed.wait_timeout(rung, Duration::from_secs(20)).unwrap();
            rung = guard;
            assert!(*rung || !timeout.timed_out(), "nobody wakes the future");
        }
        *rung = false;
    }
}

/// Runs `other` to its end, and `dropped` beside it until it has waited `waits` times, and drops it there, or to its end
/// if that comes first.
fn beside<A: Future, B: Future>(other: A, dropped: B, waits: usize) -> (A::Output, Option<B::Output>) {
    let (alarm, waker) = Alarm::new();
    let mut other = Box::pin(other);
    let mut dropped = Some(Box::pin(dropped));
    let (mut first, mut second) = (None, None);
    let mut waited = 0;
    loop {
        let mut context = Context::from_waker(&waker);
        if first.is_none() {
            if let Poll::Ready(output) = other.as_mut().poll(&mut context) {
                first = Some(output);
            }
        }
        let polled = dropped.as_mut().map(|future| future.as_mut().poll(&mut context));
        match polled {
            Some(Poll::Ready(output)) => {
                second = Some(output);
                dropped = None;
            }
            Some(Poll::Pending) => {
                waited += 1;
                if waited >= waits {
                    dropped = None;
                }
            }
            None => {}
        }
        if dropped.is_none() {
            if let Some(first) = first.take() {
                return (first, second);
            }
        }
        alarm.wait();
    }
}

/// What `future` gives, unless it waits `waits` times, and is then dropped.
pub(crate) fn up_to<F: Future>(waits: usize, future: F) -> Option<F::Output> {
    beside(async {}, future, waits).1
}

/// Runs futures at once, on this thread.
pub(crate) fn at_once<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut running: Vec<(Pin<Box<F>>, Option<F::Output>)> = futures.into_iter().map(|future| (Box::pin(future), None)).collect();
    block_on(poll_fn(|context: &mut Context<'_>| {
        let mut are_done = true;
        for (future, output) in &mut running {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(given) => *output = Some(given),
                    Poll::Pending => are_done = false,
                }
            }
        }
        if are_done { Poll::Ready(()) } else { Poll::Pending }
    }));
    running.into_iter().filter_map(|(_, output)| output).collect()
}

pub(crate) fn secure_client(config: ClientConfig) -> Client {
    Client::with_anchors(Arc::new(kera_tls::TrustAnchors::from_pem(CA_PEM).unwrap())).with_config(config)
}

pub(crate) fn tls_config() -> Arc<kera_tls::ServerConfig> {
    Arc::new(kera_tls::ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap())
}

// ---- HTTP/1.1

/// A server that takes its time, so that a client waits at every step, and that counts its connections.
struct Paced {
    port: u16,
    open: Arc<AtomicUsize>,
    /// Those that ended as they should: over TLS, by close_notify.
    clean: Arc<AtomicUsize>,
    is_over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Reads a request, slowly, and answers it in pieces, until the client goes. Gives whether it went as it should.
fn converse<S: Read + Write>(mut stream: S) -> bool {
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let mut request: Vec<u8> = Vec::new();
        let mut expected = usize::MAX;
        while request.len() < expected {
            match stream.read(&mut buffer) {
                Ok(0) => return request.is_empty(),
                Ok(count) => request.extend_from_slice(&buffer[..count]),
                Err(_) => return false,
            }
            if expected == usize::MAX {
                if let Some(at) = request.windows(4).position(|four| four == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..at]).to_ascii_lowercase();
                    let length = head.split("\r\n").find_map(|line| line.strip_prefix("content-length: ").and_then(|value| value.parse::<usize>().ok()));
                    expected = at + 4 + length.unwrap_or(0);
                    // The client fills the socket meanwhile.
                    thread::sleep(millis(20));
                }
            }
        }
        for part in [&b"HTTP/1.1 200 OK\r\nContent-"[..], b"Length: 10\r\n\r\n", b"hello", b"world"] {
            thread::sleep(millis(10));
            if stream.write_all(part).is_err() {
                return false;
            }
        }
    }
}

impl Paced {
    fn start(is_secure: bool) -> Paced {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (open, clean, is_over) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let counts = (open.clone(), clean.clone(), is_over.clone());
        let config = tls_config();
        let thread = thread::spawn(move || {
            loop {
                let Ok((stream, _)) = listener.accept() else { return };
                if counts.2.load(Ordering::SeqCst) {
                    return;
                }
                counts.0.fetch_add(1, Ordering::SeqCst);
                let (open, clean, config) = (counts.0.clone(), counts.1.clone(), config.clone());
                thread::spawn(move || {
                    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                    let is_clean = if is_secure {
                        // The client's handshake waits, too.
                        thread::sleep(millis(10));
                        kera_tls::accept(stream, &config).map(converse).unwrap_or(false)
                    } else {
                        converse(stream)
                    };
                    if is_clean {
                        clean.fetch_add(1, Ordering::SeqCst);
                    }
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Paced { port, open, clean, is_over, thread: Some(thread) }
    }

    fn url(&self, is_secure: bool) -> String {
        format!("{}://localhost:{}/", if is_secure { "https" } else { "http" }, self.port)
    }

    fn wait_for_open(&self, count: usize) {
        until("the server's connections have ended", || self.open.load(Ordering::SeqCst) == count);
    }
}

impl Drop for Paced {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) fn patient_config() -> ClientConfig {
    ClientConfig { http2: false, ..patient_limits() }
}

/// Drops a request at its first wait, the next at its second and so on, until one is answered, and gives the number of its
/// waits. Each that was dropped has closed its connection, and none is in the pool.
fn dropped_at_each_wait(is_secure: bool, body: usize) -> usize {
    let server = Paced::start(is_secure);
    let reactor = Reactor::start().unwrap();
    let client = secure_client(patient_config());
    let request = Request::put(&server.url(is_secure)).unwrap().body(vec![b'x'; body]);
    let mut waits = 1;
    loop {
        let answered = up_to(waits, client.send_async(&reactor, &request));
        assert_eq!(reactor.waits(), NOTHING);
        if let Some(response) = answered {
            assert_eq!(response.unwrap().text().unwrap(), "helloworld");
            break;
        }
        assert_eq!(client.idle_connections(), 0);
        server.wait_for_open(0);
        waits += 1;
        assert!(waits < 10_000, "it never gets through");
    }
    // The one that was answered is kept, and its connection is right to use, by a thread too, whose writes wait.
    server.wait_for_open(1);
    assert_eq!(client.idle_connections(), 1);
    let again = client.send(&request).unwrap();
    assert!(again.reused_connection());
    assert_eq!(again.text().unwrap(), "helloworld");
    let again = block_on(client.get_async(&reactor, &server.url(is_secure))).unwrap();
    assert!(again.reused_connection());
    drop(client);
    server.wait_for_open(0);
    waits
}

#[test]
fn a_future_dropped_at_any_wait_closes_its_http1_connection() {
    // For the head's two parts and the body's two at least, and for the lookup of `localhost` and the connection.
    assert!(dropped_at_each_wait(false, 0) >= 5);
}

#[test]
fn a_future_dropped_at_any_wait_closes_its_http1_connection_over_tls() {
    assert!(dropped_at_each_wait(true, 0) >= 6);
}

#[test]
fn a_future_dropped_while_it_sends_closes_its_http1_connection() {
    // More than the socket's buffers take while the server sleeps.
    assert!(dropped_at_each_wait(false, 24 << 20) >= 6);
}

#[test]
fn a_dropped_future_says_goodbye_over_tls() {
    let server = Paced::start(true);
    let reactor = Reactor::start().unwrap();
    let client = secure_client(patient_config());
    // One is answered, whose connection the next takes, and is dropped as it waits for the head.
    block_on(client.get_async(&reactor, &server.url(true))).unwrap();
    assert!(up_to(1, client.get_async(&reactor, &server.url(true))).is_none());
    server.wait_for_open(0);
    // The server read the request, and then close_notify, unless it wrote first to a socket that had gone.
    assert_eq!(client.idle_connections(), 0);
    let clean = server.clean.load(Ordering::SeqCst);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
    let silent = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut tls = kera_tls::accept(stream, &tls_config()).unwrap();
        let mut buffer = [0u8; 4096];
        let mut reads = Vec::new();
        loop {
            match tls.read(&mut buffer) {
                Ok(count) => reads.push(Some(count > 0)),
                Err(_) => reads.push(None),
            }
            if reads.last() != Some(&Some(true)) {
                return reads.pop().flatten();
            }
        }
    });
    let mut waiting = Box::pin(client.get_async(&reactor, &address));
    let (alarm, waker) = Alarm::new();
    let started = Instant::now();
    while started.elapsed() < millis(300) {
        assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        thread::sleep(millis(5));
    }
    drop(alarm);
    drop(waiting);
    assert_eq!(silent.join().unwrap(), Some(false), "the server read an end without close_notify");
    assert!(clean <= 1);
}

#[test]
fn a_body_is_read_by_futures_that_are_dropped_and_loses_nothing() {
    // Chunks and a length, cut anywhere, with trailers, and over HTTP/2 below.
    let chunked: &[&'static [u8]] = &[
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhel",
        b"lo\r\n6\r\n world\r",
        b"\n0\r\nX-Sum: 11\r\n",
        b"\r\n",
    ];
    let measured: &[&'static [u8]] = &[b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhel", b"lo wo", b"rld"];
    let reactor = Reactor::start().unwrap();
    for (parts, trailer) in [(chunked, Some("11")), (measured, None)] {
        let (port, server) = serve(parts, millis(0));
        let client = Client::new().with_config(patient_config());
        let mut response = block_on(client.send_streaming_async(&reactor, &Request::get(&url(port, "/")).unwrap())).unwrap();
        assert_eq!((response.status(), response.trailer("x-sum")), (200, None));
        assert_eq!(read_dropping(&reactor, &client, &mut response, 4), b"hello world");
        assert_eq!(response.trailer("x-sum"), trailer);
        assert_eq!(client.idle_connections(), 1);
        assert_eq!(reactor.waits(), NOTHING);
        drop(client);
        server.join().unwrap();
    }
}

/// Reads a body to its end in pieces, by futures of which every other is dropped at its first wait.
fn read_dropping(reactor: &Reactor, client: &Client, response: &mut StreamingResponse, piece: usize) -> Vec<u8> {
    let mut body = Vec::new();
    let mut buffer = vec![0u8; piece];
    let mut dropped = false;
    while !response.is_ended() {
        dropped = !dropped;
        let read = if dropped { up_to(1, response.read_body_async(reactor, &mut buffer)) } else { up_to(usize::MAX, response.read_body_async(reactor, &mut buffer)) };
        assert_eq!((reactor.waits(), client.sleepers()), (NOTHING, 0));
        if let Some(count) = read {
            body.extend_from_slice(&buffer[..count.unwrap()]);
        }
    }
    assert_eq!(up_to(1, response.read_body_async(reactor, &mut buffer)), Some(Ok(0)));
    body
}

#[test]
fn a_streamed_body_dropped_halfway_closes_its_http1_connection() {
    let server = Paced::start(false);
    let reactor = Reactor::start().unwrap();
    let client = Client::new().with_config(patient_config());
    let request = Request::get(&server.url(false)).unwrap();
    let mut response = block_on(client.send_streaming_async(&reactor, &request)).unwrap();
    let mut buffer = [0u8; 3];
    assert_eq!(block_on(response.read_body_async(&reactor, &mut buffer)), Ok(3));
    drop(response);
    server.wait_for_open(0);
    assert_eq!(client.idle_connections(), 0);
    // A thread may read what a future asked for, and the other way round.
    let mut response = block_on(client.send_streaming_async(&reactor, &request)).unwrap();
    let mut body = String::new();
    response.read_to_string(&mut body).unwrap();
    assert_eq!(body, "helloworld");
    let mut response = client.send_streaming(&request).unwrap();
    assert!(response.reused_connection());
    assert_eq!(read_dropping(&reactor, &client, &mut response, 4), b"helloworld");
    assert_eq!(client.idle_connections(), 1);
}

#[test]
fn futures_have_the_plain_calls_time_limits_and_errors() {
    let reactor = Reactor::start().unwrap();
    // Each has the one limit short that it is about.
    let fetch_with = |config: ClientConfig, port: u16| block_on(Client::new().with_config(config).get_async(&reactor, &url(port, "/")));
    let fetch = |port: u16| fetch_with(patient_config(), port);
    let started = Instant::now();
    let (port, _server) = serve(&[], patience());
    assert_eq!(fetch_with(ClientConfig { head_timeout: millis(200), ..patient_config() }, port).unwrap_err(), ClientError::TimedOut(Phase::Head));
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello"], patience());
    assert_eq!(fetch_with(ClientConfig { body_timeout: millis(200), ..patient_config() }, port).unwrap_err(), ClientError::TimedOut(Phase::Body));
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello"], millis(0));
    assert_eq!(fetch(port).unwrap_err(), ClientError::BodyCut { received: 5, expected: Some(11) });
    // A TLS handshake that the server never answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let secure = format!("https://127.0.0.1:{}/", port);
    let client = secure_client(ClientConfig { connect_timeout: millis(200), ..patient_config() });
    assert_eq!(block_on(client.get_async(&reactor, &secure)).unwrap_err(), ClientError::TimedOut(Phase::Connect));
    assert!(is_brief(started), "{:?}", started.elapsed());
    drop(listener);
    assert!(matches!(fetch(port).unwrap_err(), ClientError::Connect(_)));
    assert_eq!(block_on(Client::new().get_async(&reactor, &secure)).unwrap_err(), ClientError::NoTrustAnchors);
    // A server that reads nothing, over HTTP/1.1 and HTTP/2.
    let config = ClientConfig { write_timeout: millis(300), ..patient_config() };
    for is_h2 in [false, true] {
        let (port, keeps, stalled) = serve_and_read_nothing(is_h2);
        let client = if is_h2 { h2_client() } else { Client::new() }.with_config(config.clone());
        let request = Request::put(&url(port, "/")).unwrap().body(vec![b'x'; 32 << 20]);
        assert_eq!(block_on(client.send_async(&reactor, &request)).unwrap_err(), ClientError::TimedOut(Phase::Write));
        drop((client, keeps));
        stalled.join().unwrap();
    }
    assert_eq!(reactor.waits(), NOTHING);
}

/// A server that opens HTTP/2's windows, if it speaks that, and then neither reads nor says anything until the sender is
/// dropped.
fn serve_and_read_nothing(is_h2: bool) -> (u16, Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (keeps, is_kept) = channel::<()>();
    let handle = thread::spawn(move || {
        let _stream = if is_h2 {
            let mut peer = H2Peer::accept(&listener);
            let mut out = Vec::new();
            write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
            write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
            peer.write(&out);
            peer.stream
        } else {
            listener.accept().unwrap().0
        };
        let _ = is_kept.recv_timeout(Duration::from_secs(40));
    });
    (port, keeps, handle)
}

#[test]
fn a_kept_connection_that_fails_unanswered_goes_again_as_it_does_for_a_thread() {
    let reactor = Reactor::start().unwrap();
    let (port, server) = serve_plans(vec![
        closing(&[Some(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na"), None]),
        closing(&[Some(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nb"), None]),
        closing(&[Some(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nc")]),
    ]);
    let client = Client::new().with_config(patient_config());
    assert_eq!(block_on(client.get_async(&reactor, &url(port, "/"))).unwrap().body(), b"a");
    let again = block_on(client.get_async(&reactor, &url(port, "/"))).unwrap();
    assert_eq!((again.body(), again.reused_connection()), (&b"b"[..], false));
    // A POST doesn't go again, since the server may have acted on it.
    let failed = block_on(client.send_async(&reactor, &Request::post(&url(port, "/")).unwrap().text("once")));
    assert!(matches!(failed, Err(ClientError::Io(_))), "{:?}", failed);
    drop(client);
    // The third connection, for which the server waits, is this one.
    drop(TcpStream::connect(("127.0.0.1", port)).unwrap());
    server.join().unwrap();
}

// ---- Opening a connection

#[test]
fn a_future_that_is_dropped_as_it_opens_a_connection_passes_the_turn_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
    let server = thread::spawn(move || {
        // The first gets no answer to its handshake.
        let (_first, _) = listener.accept().unwrap();
        let (stream, _) = listener.accept().unwrap();
        converse(kera_tls::accept(stream, &tls_config()).unwrap())
    });
    let reactor = Reactor::start().unwrap();
    let client = secure_client(ClientConfig { connect_timeout: Duration::from_secs(10), http2: true, ..patient_config() });
    // Polled first, so it has the turn; the other waits for it, and would for all of `connect_timeout`.
    let mut opening = Box::pin(client.get_async(&reactor, &address));
    let mut waiting = Box::pin(client.get_async(&reactor, &address));
    let (_, waker) = Alarm::new();
    let started = Instant::now();
    while started.elapsed() < millis(200) {
        assert!(opening.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        thread::sleep(millis(5));
    }
    // One that waits for the turn and is dropped leaves the others to it.
    assert_eq!(client.sleepers(), 1);
    assert!(up_to(1, client.get_async(&reactor, &address)).is_none());
    assert_eq!(client.sleepers(), 1);
    let (alarm, waker) = Alarm::new();
    assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    drop(opening);
    loop {
        alarm.wait();
        if let Poll::Ready(response) = waiting.as_mut().poll(&mut Context::from_waker(&waker)) {
            assert_eq!(response.unwrap().text().unwrap(), "helloworld");
            break;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(8), "it waited for the turn's end");
    drop(waiting);
    assert_eq!(reactor.waits(), NOTHING);
    drop(client);
    server.join().unwrap();
}

// ---- HTTP/2

#[test]
fn futures_share_one_http2_connection() {
    let (port, server) = serve_h2_at_once(4);
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    let requests: Vec<Request> = (0..4)
        .map(|i| {
            let target = url(port, &format!("/{}", i));
            if i == 3 { Request::post(&target).unwrap().text("four") } else { Request::get(&target).unwrap() }
        })
        .collect();
    let responses = at_once(requests.iter().map(|request| client.send_async(&reactor, request)).collect());
    for (i, response) in responses.into_iter().enumerate() {
        let response = response.unwrap();
        assert!(response.is_http2());
        assert_eq!(response.text().unwrap(), if i == 3 { String::from("POST /3 4") } else { format!("GET /{} 0", i) });
        assert_eq!(response.reused_connection(), i > 0);
    }
    assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
    assert_eq!(reactor.waits(), NOTHING);
    client.close_idle();
    let (requests, more) = server.join().unwrap();
    assert_eq!((requests.len(), more), (4, 0));
}

/// What a server of HTTP/2 has seen of the requests for `/dropped`.
#[derive(Default)]
struct Seen {
    connections: AtomicUsize,
    live: AtomicUsize,
    cancelled: AtomicUsize,
    answered: AtomicUsize,
}

enum Heard {
    Frame(frame::FrameHeader, Vec<u8>),
    Nothing,
    End,
}

/// The next frame, or `Nothing` if none comes for as long as the stream's read timeout.
fn hear(peer: &mut H2Peer) -> Heard {
    loop {
        if let Ok(Some(found)) = frame::split_frame(&peer.buffer, 1 << 24) {
            let heard = (found.header, found.payload.to_vec());
            peer.buffer.drain(..9 + heard.0.length as usize);
            return Heard::Frame(heard.0, heard.1);
        }
        let mut chunk = [0u8; 16384];
        match peer.stream.read(&mut chunk) {
            Ok(0) => return Heard::End,
            Ok(count) => peer.buffer.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut => return Heard::Nothing,
            Err(_) => return Heard::End,
        }
    }
}

/// A server that takes its time over a request for `/dropped`: it opens its windows a little at a time, and then answers in
/// three steps. It answers any other only when no `/dropped` is open, so one that isn't reset holds the others up.
fn serve_beside() -> (u16, Arc<Seen>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Seen::default());
    let sees = seen.clone();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        sees.connections.fetch_add(1, Ordering::SeqCst);
        peer.stream.set_read_timeout(Some(millis(5))).unwrap();
        // Their streams, what they have sent and whether that is all, and the steps of their answers.
        let mut slow: Vec<(u32, usize, bool, usize)> = Vec::new();
        let mut others: Vec<(u32, String)> = Vec::new();
        let mut quiet = 0;
        loop {
            let (header, payload) = match hear(&mut peer) {
                Heard::Frame(header, payload) => (header, payload),
                Heard::End => break,
                Heard::Nothing => {
                    quiet += 1;
                    let mut ended = Vec::new();
                    for (id, received, is_whole, step) in &mut slow {
                        if !*is_whole {
                            let mut out = Vec::new();
                            if *received > 0 {
                                write::window_update(&mut out, 0, *received as u32);
                                write::window_update(&mut out, *id, *received as u32);
                            }
                            *received = 0;
                            peer.write(&out);
                            continue;
                        }
                        *step += 1;
                        match *step {
                            1 => peer.head(*id, &[(":status", "200")], false),
                            2 => peer.data(*id, b"hello", false),
                            _ => {
                                peer.data(*id, b"world", true);
                                ended.push(*id);
                                sees.answered.fetch_add(1, Ordering::SeqCst);
                                sees.live.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                    }
                    slow.retain(|(id, ..)| !ended.contains(id));
                    // Late enough for what the client sends beside it to have come.
                    if slow.is_empty() && quiet > 2 {
                        for (id, path) in others.drain(..) {
                            peer.head(id, &[(":status", "200")], false);
                            peer.data(id, path.as_bytes(), true);
                        }
                    }
                    continue;
                }
            };
            quiet = 0;
            let ends = header.flags & frame::END_STREAM != 0;
            match header.kind {
                frame::HEADERS => {
                    let fields = peer.decoder.decode(&payload).unwrap();
                    let path = fields.iter().find(|field| field.name == b":path").map(|field| String::from_utf8_lossy(&field.value).to_string()).unwrap();
                    if path == "/dropped" {
                        sees.live.fetch_add(1, Ordering::SeqCst);
                        slow.push((header.stream, 0, ends, 0));
                    } else {
                        others.push((header.stream, path));
                    }
                }
                frame::DATA => {
                    if let Some((_, received, is_whole, _)) = slow.iter_mut().find(|(id, ..)| *id == header.stream) {
                        *received += payload.len();
                        *is_whole = ends;
                    }
                }
                frame::RST_STREAM => {
                    assert_eq!(frame::rst_stream(&payload).unwrap(), ErrorCode::CANCEL.0);
                    if let Some(at) = slow.iter().position(|(id, ..)| *id == header.stream) {
                        let (_, received, ..) = slow.remove(at);
                        if received > 0 {
                            // The connection's window is the other streams' too.
                            let mut out = Vec::new();
                            write::window_update(&mut out, 0, received as u32);
                            peer.write(&out);
                        }
                        sees.cancelled.fetch_add(1, Ordering::SeqCst);
                        sees.live.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                _ => {}
            }
        }
        listener.set_nonblocking(true).unwrap();
        while listener.accept().is_ok() {
            sees.connections.fetch_add(1, Ordering::SeqCst);
        }
    });
    (port, seen, handle)
}

/// Drops a request at its first wait, the next at its second and so on, until one is answered, with another on the same
/// connection, made by a thread or a future, that goes on to its answer.
fn dropped_at_each_wait_beside(others_are_threads: bool, streaming: bool) {
    let (port, seen, server) = serve_beside();
    let reactor = Reactor::start().unwrap();
    let client = Arc::new(h2_client());
    // More than the windows of 64 KiB that it starts with, so that it waits for them too.
    let request = Request::put(&url(port, "/dropped")).unwrap().body(vec![b'x'; 150_000]);
    // Opened first, so that no request is dropped as it opens the connection, for which there is another test.
    assert_eq!(client.get(&url(port, "/first")).unwrap().text().unwrap(), "/first");
    let mut waits = 1;
    loop {
        let dropped = async {
            if !streaming {
                return client.send_async(&reactor, &request).await.map(Response::into_body);
            }
            let mut response = client.send_streaming_async(&reactor, &request).await?;
            let mut body = Vec::new();
            let mut buffer = [0u8; 4];
            loop {
                let count = response.read_body_async(&reactor, &mut buffer).await?;
                if count == 0 {
                    return Ok(body);
                }
                body.extend_from_slice(&buffer[..count]);
            }
        };
        let answered = if others_are_threads {
            let other = {
                let (client, target) = (client.clone(), url(port, "/other"));
                thread::spawn(move || client.get(&target))
            };
            let answered = up_to(waits, dropped);
            assert_eq!(other.join().unwrap().unwrap().text().unwrap(), "/other");
            answered
        } else {
            let (other, answered) = beside(client.get_async(&reactor, &url(port, "/other")), dropped, waits);
            assert_eq!(other.unwrap().text().unwrap(), "/other");
            answered
        };
        assert_eq!((reactor.waits(), client.sleepers()), (NOTHING, 0));
        assert_eq!(client.http2_connections(), 1);
        until("every stream is over", || seen.live.load(Ordering::SeqCst) == 0);
        if let Some(body) = answered {
            assert_eq!(body.unwrap(), b"helloworld");
            break;
        }
        waits += 1;
        assert!(waits < 1000, "it never gets through");
    }
    assert_eq!(client.idle_connections(), 1);
    assert_eq!(seen.answered.load(Ordering::SeqCst), 1);
    // For the windows, the head and the two parts of the body.
    assert!(seen.cancelled.load(Ordering::SeqCst) >= 4, "{} were cancelled", seen.cancelled.load(Ordering::SeqCst));
    client.close_idle();
    server.join().unwrap();
    assert_eq!(seen.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_future_dropped_at_any_wait_resets_its_stream_and_the_others_go_on() {
    dropped_at_each_wait_beside(false, false);
}

#[test]
fn a_future_dropped_at_any_wait_resets_its_stream_and_a_thread_goes_on() {
    dropped_at_each_wait_beside(true, false);
}

#[test]
fn a_streamed_response_dropped_at_any_wait_resets_its_stream_and_the_others_go_on() {
    dropped_at_each_wait_beside(false, true);
}

/// A server of one HTTP/2 connection that answers each request when it is told its path.
fn serve_when_told(count: usize) -> (u16, Sender<&'static str>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, told) = channel::<&'static str>();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let requests = peer.requests(count);
        while let Ok(path) = told.recv() {
            let request = requests.iter().find(|request| request.field(":path") == path).unwrap();
            peer.head(request.id, &[(":status", "200")], false);
            peer.data(request.id, echo(request).as_bytes(), true);
        }
        peer.drain();
    });
    (port, tell, handle)
}

#[test]
fn a_future_that_nobody_polls_holds_nobody_up() {
    let (port, tell, server) = serve_when_told(2);
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    let (_, unheard) = Alarm::new();
    let (first, second) = (url(port, "/first"), url(port, "/second"));
    let mut left = Box::pin(client.get_async(&reactor, &first));
    // It has sent its request, and waits for the answer first of the two, but is polled no more.
    let started = Instant::now();
    while started.elapsed() < millis(100) {
        assert!(left.as_mut().poll(&mut Context::from_waker(&unheard)).is_pending());
        thread::sleep(millis(5));
    }
    let mut other = Box::pin(client.get_async(&reactor, &second));
    let (alarm, waker) = Alarm::new();
    assert!(other.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    tell.send("/second").unwrap();
    let response = loop {
        alarm.wait();
        if let Poll::Ready(response) = other.as_mut().poll(&mut Context::from_waker(&waker)) {
            break response.unwrap();
        }
    };
    assert_eq!(response.text().unwrap(), "GET /second 0");
    assert!(started.elapsed() < Duration::from_secs(2), "it ran to a time limit");
    drop(other);
    tell.send("/first").unwrap();
    drop(tell);
    assert_eq!(block_on(left).unwrap().text().unwrap(), "GET /first 0");
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_thread_and_a_future_wait_on_one_connection_and_either_may_be_done_first() {
    for first in ["/thread", "/future"] {
        let (port, tell, server) = serve_when_told(2);
        let reactor = Reactor::start().unwrap();
        // Longer than the test waits, so that a wake that is lost isn't made up for by a time limit.
        let config = ClientConfig { head_timeout: Duration::from_secs(60), body_timeout: Duration::from_secs(60), ..ClientConfig::default() };
        let client = Arc::new(h2_client().with_config(config));
        let started = Instant::now();
        let done = Arc::new(AtomicUsize::new(0));
        let asking: Vec<_> = [true, false]
            .into_iter()
            .map(|is_thread| {
                let (client, reactor, done) = (client.clone(), reactor.clone(), done.clone());
                // The thread is first, so that it has the reader's turn when the future comes, which then waits for the
                // socket only once the thread has told it of the turn's end.
                thread::sleep(millis(if is_thread { 0 } else { 100 }));
                thread::spawn(move || {
                    let response = if is_thread { client.get(&url(port, "/thread")) } else { block_on(client.get_async(&reactor, &url(port, "/future"))) };
                    done.fetch_add(1, Ordering::SeqCst);
                    response.unwrap().text().unwrap().to_string()
                })
            })
            .collect();
        thread::sleep(millis(100));
        tell.send(first).unwrap();
        until("the first is answered", || done.load(Ordering::SeqCst) == 1);
        // The other goes on waiting by itself, and hears of what comes later.
        thread::sleep(millis(50));
        tell.send(if first == "/thread" { "/future" } else { "/thread" }).unwrap();
        until("the second is answered", || done.load(Ordering::SeqCst) == 2);
        assert!(started.elapsed() < Duration::from_secs(10));
        drop(tell);
        for (asked, path) in asking.into_iter().zip(["/thread", "/future"]) {
            assert_eq!(asked.join().unwrap(), format!("GET {} 0", path));
        }
        assert_eq!(client.http2_connections(), 1);
        client.close_idle();
        server.join().unwrap();
    }
}

#[test]
fn a_thread_that_writes_to_a_full_socket_holds_no_future_in_its_poll() {
    let (port, keeps, stalled) = serve_and_read_nothing(true);
    let reactor = Reactor::start().unwrap();
    let config = ClientConfig { write_timeout: Duration::from_secs(2), head_timeout: Duration::from_secs(30), ..ClientConfig::default() };
    let client = Arc::new(h2_client().with_config(config));
    let writer = {
        let client = client.clone();
        thread::spawn(move || client.send(&Request::put(&url(port, "/large")).unwrap().body(vec![b'x'; 32 << 20])))
    };
    thread::sleep(millis(500));
    let target = url(port, "/other");
    let mut other = Box::pin(client.get_async(&reactor, &target));
    let (alarm, waker) = Alarm::new();
    let mut longest = Duration::ZERO;
    let answered = loop {
        let started = Instant::now();
        let polled = other.as_mut().poll(&mut Context::from_waker(&waker));
        longest = longest.max(started.elapsed());
        if let Poll::Ready(answered) = polled {
            break answered;
        }
        alarm.wait();
    };
    // The connection has failed for both.
    assert_eq!(answered.unwrap_err(), ClientError::TimedOut(Phase::Write));
    assert_eq!(writer.join().unwrap().unwrap_err(), ClientError::TimedOut(Phase::Write));
    assert!(longest < Duration::from_secs(1), "a poll took {:?}", longest);
    drop(other);
    drop((client, keeps));
    stalled.join().unwrap();
}

#[test]
fn what_a_dropped_future_left_in_the_outbox_is_sent_by_those_who_wait() {
    // The server opens its windows and reads nothing for a while, so the first request's body stays in the outbox, in front
    // of the other's request.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
        write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
        peer.write(&out);
        thread::sleep(millis(400));
        let mut reset = None;
        let mut asked = None;
        while reset.is_none() || asked.is_none() {
            let (header, payload) = peer.frame().unwrap();
            match header.kind {
                frame::RST_STREAM => reset = Some((header.stream, frame::rst_stream(&payload).unwrap())),
                frame::HEADERS if header.flags & frame::END_STREAM != 0 => asked = Some(header.stream),
                _ => {}
            }
        }
        peer.head(asked.unwrap(), &[(":status", "204")], true);
        peer.drain();
        reset.unwrap()
    });
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    let large = Request::put(&url(port, "/large")).unwrap().body(vec![b'x'; 32 << 20]);
    let (_, unheard) = Alarm::new();
    let mut dropped = Box::pin(client.send_async(&reactor, &large));
    let started = Instant::now();
    while started.elapsed() < millis(200) {
        assert!(dropped.as_mut().poll(&mut Context::from_waker(&unheard)).is_pending());
        thread::sleep(millis(5));
    }
    let small = url(port, "/small");
    let mut other = Box::pin(client.get_async(&reactor, &small));
    let (alarm, waker) = Alarm::new();
    assert!(other.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    drop(dropped);
    let response = loop {
        alarm.wait();
        if let Poll::Ready(response) = other.as_mut().poll(&mut Context::from_waker(&waker)) {
            break response.unwrap();
        }
    };
    assert_eq!(response.status(), 204);
    drop(other);
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    assert_eq!(server.join().unwrap().1, ErrorCode::CANCEL.0);
}

#[test]
fn a_body_goes_both_ways_at_once_for_futures_too() {
    let (port, server) = serve_echo(millis(0));
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    let body = pattern(2 << 20);
    let request = Request::post(&url(port, "/echo")).unwrap().body(body.clone());
    let response = block_on(client.send_async(&reactor, &request)).unwrap();
    assert!(response.body() == body.as_slice(), "{} bytes came back", response.body().len());
    // Read as it comes, which sends the rest of the request, by futures of which every other is dropped.
    let mut response = block_on(client.send_streaming_async(&reactor, &request)).unwrap();
    assert!(!response.is_ended());
    assert!(read_dropping(&reactor, &client, &mut response, 10_000) == body);
    drop(response);
    assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
    assert_eq!(reactor.waits(), NOTHING);
    drop(client);
    server.join().unwrap();
}

#[test]
fn an_http2_exchange_has_the_plain_ones_limits() {
    let reactor = Reactor::start().unwrap();
    let (port, server) = serve_without_windows();
    let config = ClientConfig { write_timeout: millis(400), ..h2_client().config().clone() };
    let client = h2_client().with_config(config);
    let started = Instant::now();
    let failed = block_on(client.send_async(&reactor, &Request::post(&url(port, "/")).unwrap().body(pattern(200_000))));
    assert_eq!(failed.err(), Some(ClientError::TimedOut(Phase::Write)));
    // The response's bytes, each 50 ms, don't put the end off.
    assert!(is_brief(started), "{:?}", started.elapsed());
    drop(client);
    server.join().unwrap();
    // The head, and a room for a stream, which `max_concurrent_streams` of the server's leaves none of.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_MAX_CONCURRENT_STREAMS, 1)]);
        peer.write(&out);
        let first = peer.requests(1).remove(0);
        thread::sleep(millis(100));
        peer.head(first.id, &[(":status", "200")], true);
        let second = peer.requests(1).remove(0);
        peer.head(second.id, &[(":status", "201")], true);
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_MAX_CONCURRENT_STREAMS, 0)]);
        peer.write(&out);
        peer.drain();
    });
    let client = h2_client();
    let target = url(port, "/");
    // Both are open at once at first, or the second waits for the first's end, as the server's SETTINGS come or not.
    assert_eq!(block_on(client.get_async(&reactor, &target)).unwrap().status(), 200);
    assert_eq!(block_on(client.get_async(&reactor, &target)).unwrap().status(), 201);
    thread::sleep(millis(100));
    let client = client.with_config(ClientConfig { head_timeout: millis(500), ..patient_limits() });
    assert_eq!(block_on(client.get_async(&reactor, &target)).unwrap_err(), ClientError::TimedOut(Phase::Head));
    assert_eq!(reactor.waits(), NOTHING);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_future_waits_for_room_on_a_full_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let warm = peer.requests(1).remove(0);
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_MAX_CONCURRENT_STREAMS, 1)]);
        peer.write(&out);
        peer.head(warm.id, &[(":status", "200")], true);
        // One at a time: whichever ends or is reset lets the next go. It says nothing of the one that is dropped, so only the
        // client can tell the next.
        let mut seen = 0;
        while let Some(request) = peer.requests(1).pop() {
            seen += 1;
            if request.field(":path") != "/held" {
                thread::sleep(millis(20));
                peer.head(request.id, &[(":status", "200")], true);
            }
        }
        seen
    });
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    let target = url(port, "/");
    block_on(client.get_async(&reactor, &target)).unwrap();
    for response in at_once((0..5).map(|_| client.get_async(&reactor, &target)).collect()) {
        assert_eq!(response.unwrap().status(), 200);
    }
    // One that holds the only stream and is dropped makes room for the other.
    let held = url(port, "/held");
    let mut holding = Box::pin(client.get_async(&reactor, &held));
    let mut waiting = Box::pin(client.get_async(&reactor, &target));
    let (alarm, waker) = Alarm::new();
    assert!(holding.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    // Until the server is quiet, and with a waker of its own, which nothing has woken yet.
    thread::sleep(millis(100));
    let (alarm, waker) = Alarm::new();
    assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    let started = Instant::now();
    drop(holding);
    loop {
        alarm.wait();
        if let Poll::Ready(response) = waiting.as_mut().poll(&mut Context::from_waker(&waker)) {
            assert_eq!(response.unwrap().status(), 200);
            break;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(2), "it ran to a time limit");
    drop(waiting);
    assert_eq!((client.http2_connections(), reactor.waits()), (1, NOTHING));
    drop(client);
    assert_eq!(server.join().unwrap(), 7);
}

#[test]
fn a_refused_stream_goes_again_for_a_future_too() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut first = H2Peer::accept(&listener);
        let request = first.requests(1).remove(0);
        first.head(request.id, &[(":status", "200")], true);
        let refused = first.requests(1).remove(0);
        first.reset(refused.id, ErrorCode::REFUSED_STREAM);
        let mut second = H2Peer::accept(&listener);
        let again = second.requests(1).remove(0);
        second.head(again.id, &[(":status", "200")], false);
        second.data(again.id, echo(&again).as_bytes(), true);
        second.drain();
    });
    let reactor = Reactor::start().unwrap();
    let client = h2_client();
    block_on(client.get_async(&reactor, &url(port, "/"))).unwrap();
    let response = block_on(client.send_async(&reactor, &Request::post(&url(port, "/p")).unwrap().text("once"))).unwrap();
    assert_eq!((response.text().unwrap(), response.reused_connection()), ("POST /p 4", false));
    drop(client);
    server.join().unwrap();
}

fn send_by_future(client: &Client, request: &Request) -> Result<Response, ClientError> {
    block_on(client.send_async(&Reactor::start().unwrap(), request))
}

#[test]
fn an_early_refusal_is_returned_to_a_future_too() {
    for refusal in [Refusal::Closes, Refusal::OpensAndCloses, Refusal::ClosesUnread] {
        an_early_refusal_is_returned(refusal, send_by_future);
    }
}

#[test]
fn the_heads_time_begins_once_the_request_has_gone() {
    // The server opens its windows, so the whole body is on its way at once, and reads it for longer than `head_timeout`.
    let exchange = |send: fn(&Client, &Request) -> Result<Response, ClientError>, limit: Duration| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            let mut out = Vec::new();
            write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
            write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
            peer.write(&out);
            // A client that timed out has gone, and the exchange runs again.
            let Some(warm) = peer.requests(1).pop() else { return };
            peer.head(warm.id, &[(":status", "200")], true);
            for _ in 0..15 {
                thread::sleep(limit / 7);
                let mut read = 0;
                while read < 1 << 20 {
                    let Some((header, _)) = peer.frame() else { return };
                    read += header.length as usize;
                }
            }
            let mut id = 0;
            while id == 0 {
                let Some((header, _)) = peer.frame() else { return };
                if header.kind == frame::DATA && header.flags & frame::END_STREAM != 0 {
                    id = header.stream;
                }
            }
            peer.head(id, &[(":status", "201")], true);
            peer.drain();
        });
        let client = h2_client().with_config(ClientConfig { head_timeout: limit, ..patient_limits() });
        client.get(&url(port, "/"))?;
        let request = Request::put(&url(port, "/large")).unwrap().body(vec![b'x'; 24 << 20]);
        let response = send(&client, &request)?;
        drop(client);
        server.join().unwrap();
        Ok(response.status())
    };
    for send in [Client::send, send_by_future] {
        assert_eq!(at_a_limit_that_holds(millis(700), |limit| exchange(send, limit)), 201);
    }
}

// ---- TLS, whose records may hold more than the client asked the socket for

/// A stream that keeps what is written while `holds`, to be sent in one piece.
pub(crate) struct Held {
    stream: TcpStream,
    kept: Vec<u8>,
    pub(crate) holds: bool,
}

impl Read for Held {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buffer)
    }
}

impl Write for Held {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.holds {
            self.kept.extend_from_slice(bytes);
            Ok(bytes.len())
        } else {
            self.stream.write(bytes)
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Held {
    pub(crate) fn accept(listener: &TcpListener) -> Held {
        let stream = listener.accept().unwrap().0;
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Held { stream, kept: Vec::new(), holds: false }
    }

    pub(crate) fn release(&mut self) {
        self.holds = false;
        let kept = std::mem::take(&mut self.kept);
        self.stream.write_all(&kept).unwrap();
    }
}

#[test]
fn a_connection_whose_close_notify_came_with_the_response_is_not_kept() {
    for send in [Client::send, send_by_future] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
        let server = thread::spawn(move || {
            let mut kept_open = Vec::new();
            for _ in 0..2 {
                let mut tls = kera_tls::accept(Held::accept(&listener), &tls_config()).unwrap();
                let mut buffer = [0u8; 4096];
                assert!(tls.read(&mut buffer).unwrap() > 0);
                tls.get_mut().holds = true;
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
                tls.close().unwrap();
                tls.get_mut().release();
                // The TCP connection stays open, so only the records say that it is over.
                kept_open.push(tls);
            }
        });
        let client = secure_client(patient_config());
        for _ in 0..2 {
            let response = send(&client, &Request::post(&address).unwrap()).unwrap();
            assert_eq!((response.text().unwrap(), response.reused_connection()), ("ok", false));
            assert_eq!(client.idle_connections(), 0);
        }
        server.join().unwrap();
    }
}

#[test]
fn what_tls_has_decrypted_is_read_though_the_socket_is_empty() {
    // Three records of 8,200 bytes: the first 16 KiB of the socket's make one of them whole and the rest the other two, of
    // which a read of 16 KiB leaves 16 bytes behind. That is the second and last read of a turn here, and the socket is empty.
    // They hold a frame of an unknown type and one with the whole body, so nothing before those 16 bytes is news for the
    // stream, which would have the future look again.
    const RECORD: usize = 8200;
    const WHOLE: usize = 3 * RECORD;
    let reactor = Reactor::start().unwrap();
    for _ in 0..3 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
        let server = thread::spawn(move || {
            let config = kera_tls::ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap().alpn_protocols(&[kera_h2::ALPN]).unwrap();
            let mut tls = kera_tls::accept(Held::accept(&listener), &Arc::new(config)).unwrap();
            let mut out = Vec::new();
            write::settings(&mut out, false, &[]);
            let mut block = Vec::new();
            kera_hpack::Encoder::new().encode(&[kera_h2::Field::new(":status", "200")], &mut block);
            write::headers(&mut out, 1, &block, false, 16384);
            let ignored = 16384;
            let mut whole = vec![0, (ignored >> 8) as u8, ignored as u8, 0xfa, 0, 0, 0, 0, 0];
            whole.resize(9 + ignored, 0);
            let length = WHOLE - whole.len() - 9;
            write::data(&mut whole, 1, &vec![b'x'; length], true);
            assert_eq!(whole.len(), WHOLE);
            let mut buffer = [0u8; 4096];
            // Until the request's head has come, which is the last of what the client says at first.
            thread::sleep(millis(50));
            assert!(tls.read(&mut buffer).unwrap() > 0);
            tls.write_all(&out).unwrap();
            thread::sleep(millis(100));
            tls.get_mut().holds = true;
            for record in whole.chunks(RECORD) {
                tls.write_all(record).unwrap();
            }
            tls.get_mut().release();
            while matches!(tls.read(&mut buffer), Ok(count) if count > 0) {}
            length
        });
        let client = secure_client(ClientConfig { http2: true, ..patient_config() });
        let mut asking = Box::pin(client.get_async(&reactor, &address));
        let (alarm, waker) = Alarm::new();
        let started = Instant::now();
        let response = loop {
            if let Poll::Ready(response) = asking.as_mut().poll(&mut Context::from_waker(&waker)) {
                break response.unwrap();
            }
            alarm.wait();
            // For all of it to have come before it is read.
            thread::sleep(millis(20));
        };
        assert!(started.elapsed() < Duration::from_secs(8), "it ran to a time limit");
        drop(asking);
        assert!(response.is_http2());
        client.close_idle();
        assert_eq!(server.join().unwrap(), response.body().len());
    }
}

#[test]
fn an_answer_before_the_whole_request_is_read_over_tls_too() {
    // The server reads the head alone, answers and closes, while the client sends, whose write then fails.
    for send in [Client::send, send_by_future] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
        let server = thread::spawn(move || {
            let mut tls = kera_tls::accept(Held::accept(&listener), &tls_config()).unwrap();
            let mut buffer = [0u8; 4096];
            assert!(tls.read(&mut buffer).unwrap() > 0);
            tls.write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno").unwrap();
            thread::sleep(millis(100));
        });
        let client = secure_client(patient_config());
        let response = send(&client, &Request::put(&address).unwrap().body(vec![b'x'; 24 << 20])).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (413, "no"));
        assert_eq!(client.idle_connections(), 0);
        server.join().unwrap();
    }
}
