//! Bodies that are made as they are sent (#221): each test asks by a thread and by a future, over HTTP/1.1 and HTTP/2.
//!
//! Most of them look at what the server got, since a body that failed or was given up must not look whole to it, and at which
//! connection the next request takes.

use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor, Waits};
use kera_h2::{frame, write, ErrorCode, H2Error};
use keratine::{App, ServerConfig, Upload};

use crate::budget_tests::pauses;
use crate::tests::{at_a_limit_that_holds, h2_client, patient_limits, pattern, serve_echo, url, H2Peer};
use crate::tests_async::{at_once, secure_client, tls_config, until, up_to};
use crate::*;

pub(crate) const NOTHING: Waits = Waits { sockets: 0, timers: 0, names: 0 };

/// How a test asks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Way {
    pub(crate) is_h2: bool,
    pub(crate) by_future: bool,
}

pub(crate) const WAYS: [Way; 4] = [
    Way { is_h2: false, by_future: false },
    Way { is_h2: false, by_future: true },
    Way { is_h2: true, by_future: false },
    Way { is_h2: true, by_future: true },
];

impl Way {
    /// A client whose limits no test reaches unless it means to.
    pub(crate) fn client(&self) -> Client {
        let config = ClientConfig { write_timeout: Duration::from_secs(20), head_timeout: Duration::from_secs(20), body_timeout: Duration::from_secs(20), ..ClientConfig::default() };
        if self.is_h2 { h2_client() } else { Client::new() }.with_config(config)
    }

    pub(crate) fn upload(&self, client: &Client, request: &Request, body: RequestBody) -> Result<Response, ClientError> {
        if self.by_future {
            let reactor = Reactor::start().unwrap();
            let response = block_on(client.upload_async(&reactor, request, body));
            assert_eq!(reactor.waits(), NOTHING);
            assert_eq!(client.sleepers(), 0);
            response
        } else {
            client.upload(request, body)
        }
    }

    pub(crate) fn upload_streaming(&self, client: &Client, request: &Request, body: RequestBody) -> Result<StreamingResponse, ClientError> {
        if self.by_future {
            block_on(client.upload_streaming_async(&Reactor::start().unwrap(), request, body))
        } else {
            client.upload_streaming(request, body)
        }
    }

    fn read(&self, response: &mut StreamingResponse, buffer: &mut [u8]) -> Result<usize, ClientError> {
        if self.by_future { block_on(response.read_body_async(&Reactor::start().unwrap(), buffer)) } else { response.read_body(buffer) }
    }

    pub(crate) fn read_all(&self, response: &mut StreamingResponse) -> Result<Vec<u8>, ClientError> {
        let mut body = Vec::new();
        let mut buffer = vec![0u8; 10_000];
        loop {
            match self.read(response, &mut buffer)? {
                0 => return Ok(body),
                count => body.extend_from_slice(&buffer[..count]),
            }
        }
    }
}

// ---- Sources

/// A body of these pieces, which then ends.
pub(crate) fn pieces(length: Option<u64>, pieces: Vec<Vec<u8>>) -> RequestBody {
    let mut pieces = pieces.into_iter();
    RequestBody::stream(length, move || Ok(pieces.next()))
}

/// A body of these pieces, which then fails.
fn failing(length: Option<u64>, pieces: Vec<Vec<u8>>) -> RequestBody {
    let mut pieces = pieces.into_iter();
    RequestBody::stream(length, move || match pieces.next() {
        Some(piece) => Ok(Some(piece)),
        None => Err("the disk is gone".into()),
    })
}

/// What a test does to a `Told` source.
#[derive(Default)]
pub(crate) struct Telling {
    pieces: Mutex<(Vec<Option<Vec<u8>>>, Option<Waker>)>,
    /// How often it was asked.
    pub(crate) asked: AtomicUsize,
    pub(crate) is_dropped: AtomicBool,
}

impl Telling {
    /// Gives the source a piece, or its end, from another thread.
    pub(crate) fn tell(&self, piece: Option<Vec<u8>>) {
        let waker = {
            let mut pieces = self.pieces.lock().unwrap();
            pieces.0.push(piece);
            pieces.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// A source that has nothing until it is told.
pub(crate) struct Told(Arc<Telling>);

impl Told {
    pub(crate) fn body(length: Option<u64>) -> (Arc<Telling>, RequestBody) {
        let telling = Arc::new(Telling::default());
        (telling.clone(), RequestBody::from_source(length, Told(telling)))
    }
}

impl BodySource for Told {
    fn poll_piece(&mut self, context: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, SourceError>> {
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        let mut pieces = self.0.pieces.lock().unwrap();
        if pieces.0.is_empty() {
            pieces.1 = Some(context.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(Ok(pieces.0.remove(0)))
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        self.0.is_dropped.store(true, Ordering::SeqCst);
    }
}

// ---- A server that tells what it got

/// A request as it came: its head, what came of its body, and whether that was all of it.
#[derive(Clone, Debug)]
pub(crate) struct Heard {
    pub(crate) head: String,
    pub(crate) body: Vec<u8>,
    pub(crate) is_whole: bool,
    pub(crate) connection: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Manner {
    /// Answers `ok` once the request is whole.
    Patient,
    /// Answers `ok` as soon as the head has come, and then reads the body.
    Hasty,
    /// Answers 413 once this much of the body has come, and reads no more, with its connection open.
    Refuses(usize),
    /// Answers the first request; ends the connection of the second once this much of its body has come, or over HTTP/2
    /// refuses its stream; and answers all that come later.
    Leaves(usize),
    /// Sends a 103 at once, a 100 once nothing has come for this many milliseconds, another 100 once some of the body has, and
    /// `ok` once the request is whole.
    Continues(u64),
    /// Answers 417 to a request that expects something, or with `always` to any, once this much of its body has come, and reads
    /// no more of it; and `ok` to any other once it is whole.
    Unmet { after: usize, always: bool },
}

pub(crate) struct Hearing {
    port: u16,
    manner: Manner,
    /// A `Continues` has said that it wants a body.
    pub(crate) is_wanted: AtomicBool,
    /// How many bytes of bodies came over HTTP/2 after their requests were answered for good.
    pub(crate) late: AtomicUsize,
    heard: Mutex<Vec<Heard>>,
    pub(crate) connections: AtomicUsize,
    requests: AtomicUsize,
}

const OK_ANSWER: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
const UNMET_ANSWER: &[u8] = b"HTTP/1.1 417 Expectation Failed\r\nContent-Length: 2\r\n\r\nno";
const REFUSAL: &[u8] = b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno";

/// The body in what followed a head, and whether it is whole.
fn unframed(head: &str, raw: &[u8]) -> (Vec<u8>, bool) {
    let head = head.to_ascii_lowercase();
    if let Some(length) = head.split("\r\n").find_map(|line| line.strip_prefix("content-length: ")) {
        let length = length.parse::<usize>().unwrap();
        assert!(raw.len() <= length, "more than its length came");
        return (raw.to_vec(), raw.len() == length);
    }
    if !head.contains("\r\ntransfer-encoding: chunked") {
        return (Vec::new(), true);
    }
    let mut inbox = keratine::wire::Inbox::new();
    inbox.extend(raw);
    let mut body = Vec::new();
    loop {
        match inbox.take_chunk_keeping(&mut body, 1 << 30, &mut Vec::new(), 100) {
            keratine::wire::Chunk::Data => {}
            keratine::wire::Chunk::Last => return (body, true),
            keratine::wire::Chunk::More => return (body, false),
            _ => panic!("a bad chunk"),
        }
    }
}

impl Hearing {
    pub(crate) fn start(is_h2: bool, manner: Manner) -> Arc<Hearing> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hearing = Arc::new(Hearing { port, manner, is_wanted: AtomicBool::new(false), late: AtomicUsize::new(0), heard: Mutex::new(Vec::new()), connections: AtomicUsize::new(0), requests: AtomicUsize::new(0) });
        let given = hearing.clone();
        // It goes with the test's process.
        thread::spawn(move || loop {
            let hearing = hearing.clone();
            if is_h2 {
                let peer = H2Peer::accept(&listener);
                thread::spawn(move || hearing.hear_h2(peer));
            } else {
                let (stream, _) = listener.accept().unwrap();
                thread::spawn(move || hearing.hear_http1(stream));
            }
        });
        given
    }

    fn keep(&self, connection: usize, head: &str, body: Vec<u8>, is_whole: bool) {
        self.heard.lock().unwrap().push(Heard { head: String::from(head), body, is_whole, connection });
    }

    /// Whether the request has come far enough for the server to do what its manner says, `came` of its body being here.
    fn leaves(&self, nth: usize, came: usize) -> bool {
        matches!(self.manner, Manner::Leaves(after) if nth == 1 && came >= after)
    }

    /// Whether the request gets a 417 now, `came` of its body being here.
    fn is_unmet(&self, head: &str, came: usize) -> bool {
        matches!(self.manner, Manner::Unmet { after, always } if came >= after && (always || head.to_ascii_lowercase().contains("expect: ")))
    }

    fn hear_http1(&self, stream: TcpStream) {
        let mut stream = stream;
        stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        // Its own writes would wait for the client's acknowledgements.
        stream.set_nodelay(true).unwrap();
        let connection = self.connections.fetch_add(1, Ordering::SeqCst);
        let mut raw = Vec::new();
        let mut buffer = vec![0u8; 65536];
        loop {
            let end = loop {
                if let Some(at) = raw.windows(4).position(|four| four == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => raw.extend_from_slice(&buffer[..count]),
                }
            };
            let head = String::from_utf8(raw.drain(..end).collect()).unwrap();
            let nth = self.requests.fetch_add(1, Ordering::SeqCst);
            if self.manner == Manner::Hasty {
                stream.write_all(OK_ANSWER).unwrap();
            }
            if let Manner::Continues(quiet) = self.manner {
                stream.write_all(b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\n").unwrap();
                stream.set_read_timeout(Some(Duration::from_millis(quiet))).unwrap();
                assert!(raw.is_empty() && stream.read(&mut buffer).is_err(), "the body came before it was wanted");
                stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                self.is_wanted.store(true, Ordering::SeqCst);
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
                let count = stream.read(&mut buffer).unwrap();
                raw.extend_from_slice(&buffer[..count]);
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            }
            loop {
                let (body, is_whole) = unframed(&head, &raw);
                if self.leaves(nth, body.len()) {
                    return self.keep(connection, &head, body, is_whole);
                }
                if matches!(self.manner, Manner::Refuses(after) if body.len() >= after) {
                    self.keep(connection, &head, body, is_whole);
                    stream.write_all(REFUSAL).unwrap();
                    // It stays, and takes nothing.
                    thread::sleep(Duration::from_secs(60));
                    return;
                }
                if self.is_unmet(&head, body.len()) {
                    // First, since the client may ask again before this thread goes on.
                    self.keep(connection, &head, body, is_whole);
                    stream.write_all(UNMET_ANSWER).unwrap();
                    thread::sleep(Duration::from_secs(60));
                    return;
                }
                if is_whole {
                    self.keep(connection, &head, body, true);
                    raw.clear();
                    break;
                }
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => return self.keep(connection, &head, body, false),
                    Ok(count) => raw.extend_from_slice(&buffer[..count]),
                }
            }
            if self.manner != Manner::Hasty && stream.write_all(OK_ANSWER).is_err() {
                return;
            }
        }
    }

    fn hear_h2(&self, peer: H2Peer) {
        let mut peer = peer;
        peer.stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        peer.stream.set_nodelay(true).unwrap();
        let connection = self.connections.fetch_add(1, Ordering::SeqCst);
        if matches!(self.manner, Manner::Refuses(_)) {
            // So that nothing but its answer holds the client.
            let mut out = Vec::new();
            write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
            write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
            peer.write(&out);
        }
        // The one that is coming: its stream, head and body, and which it is.
        let mut coming: Option<(u32, String, Vec<u8>, usize)> = None;
        while let Some((header, payload)) = peer.frame() {
            match header.kind {
                frame::HEADERS => {
                    let mut head = String::new();
                    for field in peer.decoder.decode(&payload).unwrap() {
                        head.push_str(&format!("{}: {}\r\n", String::from_utf8_lossy(&field.name), String::from_utf8_lossy(&field.value)));
                    }
                    assert_eq!(header.flags & frame::END_STREAM, 0, "a body that is made ends its stream itself");
                    if self.manner == Manner::Hasty {
                        peer.head(header.stream, &[(":status", "200")], false);
                    }
                    if let Manner::Continues(quiet) = self.manner {
                        peer.head(header.stream, &[(":status", "103"), ("link", "</a.css>")], false);
                        peer.stream.set_read_timeout(Some(Duration::from_millis(quiet))).unwrap();
                        while let Some((header, _)) = peer.frame() {
                            assert_ne!(header.kind, frame::DATA, "the body came before it was wanted");
                        }
                        peer.stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                        self.is_wanted.store(true, Ordering::SeqCst);
                        peer.head(header.stream, &[(":status", "100")], false);
                    }
                    coming = Some((header.stream, head, Vec::new(), self.requests.fetch_add(1, Ordering::SeqCst)));
                }
                frame::DATA => {
                    if let Some((id, _, body, _)) = &mut coming {
                        assert_eq!(*id, header.stream);
                        if body.is_empty() && matches!(self.manner, Manner::Continues(_)) {
                            peer.head(header.stream, &[(":status", "100")], false);
                        }
                        body.extend_from_slice(&payload);
                        if !payload.is_empty() && !matches!(self.manner, Manner::Refuses(_)) {
                            let mut out = Vec::new();
                            write::window_update(&mut out, 0, payload.len() as u32);
                            write::window_update(&mut out, header.stream, payload.len() as u32);
                            peer.write(&out);
                        }
                    } else {
                        self.late.fetch_add(payload.len(), Ordering::SeqCst);
                    }
                }
                frame::RST_STREAM => {
                    assert_eq!(payload, ErrorCode::CANCEL.0.to_be_bytes());
                    if let Some((_, head, body, _)) = coming.take_if(|coming| coming.0 == header.stream) {
                        self.keep(connection, &head, body, false);
                    }
                }
                _ => {}
            }
            let is_whole = header.kind == frame::DATA && header.flags & frame::END_STREAM != 0;
            let Some((id, head, body, nth)) = coming.take() else { continue };
            if self.leaves(nth, body.len()) {
                self.keep(connection, &head, body, is_whole);
                peer.reset(id, ErrorCode::REFUSED_STREAM);
            } else if matches!(self.manner, Manner::Refuses(after) if body.len() >= after) {
                self.keep(connection, &head, body, is_whole);
                peer.head(id, &[(":status", "413")], false);
                // The rest of the answer comes later, and the client has nothing to say meanwhile.
                thread::sleep(Duration::from_millis(50));
                peer.data(id, b"no", true);
            } else if self.is_unmet(&head, body.len()) {
                self.keep(connection, &head, body, is_whole);
                peer.head(id, &[(":status", "417")], false);
                peer.data(id, b"no", true);
            } else if is_whole {
                self.keep(connection, &head, body, true);
                if self.manner != Manner::Hasty {
                    peer.head(id, &[(":status", "200")], false);
                }
                peer.data(id, b"ok", true);
            } else {
                coming = Some((id, head, body, nth));
            }
        }
        if let Some((_, head, body, _)) = coming {
            self.keep(connection, &head, body, false);
        }
    }

    pub(crate) fn url(&self) -> String {
        url(self.port, "/upload")
    }

    /// The requests that came, once there are so many.
    pub(crate) fn heard(&self, count: usize) -> Vec<Heard> {
        until("the server has heard the requests", || self.heard.lock().unwrap().len() >= count);
        let heard = self.heard.lock().unwrap().clone();
        assert_eq!(heard.len(), count);
        heard
    }

    pub(crate) fn is_heard(&self, count: usize) -> bool {
        self.requests.load(Ordering::SeqCst) >= count
    }
}

// ---- What is sent

#[test]
fn a_body_goes_with_the_length_that_was_said_or_without() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let client = way.client();
        let request = Request::post(&server.url()).unwrap().header("Content-Type", "text/plain");
        // Pieces of nothing end no body, and one that is larger than a stream's window and the socket's buffers goes whole.
        let made = vec![b"one".to_vec(), Vec::new(), pattern(300_000), Vec::new(), b"three".to_vec(), Vec::new()];
        let whole = made.concat();
        for length in [Some(whole.len() as u64), None] {
            let response = way.upload(&client, &request, pieces(length, made.clone())).unwrap();
            assert_eq!((response.status(), response.text().unwrap(), response.is_http2()), (200, "ok", way.is_h2));
        }
        // One of no bytes, said and not said.
        for length in [Some(0), None] {
            assert_eq!(way.upload(&client, &request, pieces(length, vec![Vec::new()])).unwrap().status(), 200);
        }
        let heard = server.heard(4);
        for (request, body) in heard.iter().zip([&whole[..], &whole[..], b"", b""]) {
            assert!(request.is_whole && request.body == body, "{:?}: {} bytes", way, request.body.len());
        }
        let lengths: Vec<bool> = heard.iter().map(|request| request.head.to_ascii_lowercase().contains("content-length: ")).collect();
        assert_eq!(lengths, [true, false, true, false]);
        let chunked: Vec<bool> = heard.iter().map(|request| request.head.contains("\r\nTransfer-Encoding: chunked\r\n")).collect();
        assert_eq!(chunked, if way.is_h2 { [false; 4] } else { [false, true, false, true] });
        // All of them over one connection, since each was whole.
        assert_eq!((server.connections.load(Ordering::SeqCst), client.idle_connections()), (1, 1));
    }
}

#[test]
fn a_reader_is_a_body() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let body = pattern(200_000);
        let reader = std::io::Cursor::new(body.clone());
        way.upload(&way.client(), &Request::put(&server.url()).unwrap(), RequestBody::reader(Some(200_000), reader)).unwrap();
        assert!(server.heard(1)[0].body == body);
    }
}

#[test]
fn chunks_are_framed_as_rfc_9112_says() {
    let (port, server) = crate::tests::serve(&[OK_ANSWER], Duration::from_millis(100));
    let request = Request::post(&url(port, "/")).unwrap().header("User-Agent", "u");
    // The server reads the head and answers, so what follows is looked at above; here the head's own lines are.
    Client::new().upload(&request, pieces(None, vec![b"0123456789abcdef!".to_vec()])).unwrap();
    let head = String::from_utf8(server.join().unwrap()).unwrap();
    assert!(head.starts_with(&format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: u\r\nTransfer-Encoding: chunked\r\n\r\n", port)), "{}", head);
}

#[test]
fn small_parts_dont_wait_until_the_server_has_acknowledged_the_last() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let (client, request) = (way.client(), Request::post(&server.url()).unwrap());
        // Linux puts an acknowledgement off for 40 ms at least, and the server answers only once it has the last part. A
        // machine that is busy makes some of them slow, and not all.
        let quickest = (0..20)
            .map(|_| {
                let started = Instant::now();
                way.upload(&client, &request, pieces(None, vec![b"a".to_vec(), b"b".to_vec()])).unwrap();
                started.elapsed()
            })
            .min();
        assert!(quickest.is_some_and(|quickest| quickest < Duration::from_millis(35)), "{:?}: {:?}", way, quickest);
    }
}

#[test]
fn a_request_with_a_body_of_its_own_is_refused() {
    let request = Request::post("http://127.0.0.1:1/").unwrap().text("mine");
    let refused = Client::new().upload(&request, pieces(None, Vec::new())).unwrap_err();
    assert!(matches!(refused, ClientError::Request(_)), "{:?}", refused);
}

#[test]
fn a_streamed_response_can_be_shared_between_threads() {
    fn is_shared<T: Send + Sync>() {}
    fn is_sent<T: Send>(_: &T) {}
    is_shared::<StreamingResponse>();
    let (client, reactor, request) = (Client::new(), Reactor::start().unwrap(), Request::post("http://127.0.0.1:1/").unwrap());
    // A server's worker takes such a future from another.
    is_sent(&client.upload_streaming_async(&reactor, &request, pieces(None, Vec::new())));
}

// ---- Bodies that go wrong

/// Sends `body`, which goes wrong with the error's text `reason` once the server has had `came` bytes of it, or not even the
/// head if `came` is `None`, and sees that the server takes it for cut and that the next request is none of its rest.
fn goes_wrong(way: Way, body: RequestBody, reason: &str, came: Option<usize>) {
    let server = Hearing::start(way.is_h2, Manner::Patient);
    let client = way.client();
    let request = Request::put(&server.url()).unwrap();
    // On a kept connection, which an idempotent request would leave for a new one.
    way.upload(&client, &request, pieces(None, vec![b"first".to_vec()])).unwrap();
    let error = way.upload(&client, &request, body).unwrap_err();
    assert_eq!(error, ClientError::RequestBody(String::from(reason)), "{:?}", way);
    assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
    let next = way.upload(&client, &request, pieces(Some(4), vec![b"next".to_vec()])).unwrap();
    assert_eq!((next.text().unwrap(), next.reused_connection()), ("ok", way.is_h2));
    let mut heard = server.heard(if came.is_some() { 3 } else { 2 });
    // The server may see the end of the second after it has answered the third, which is on another connection.
    let next = heard.iter().position(|request| request.body == b"next").unwrap();
    assert!(heard.remove(next).is_whole);
    assert!(heard.remove(0).is_whole);
    if let Some(came) = came {
        assert_eq!((heard[0].body.len(), heard[0].is_whole), (came, false), "{:?}: {}", way, reason);
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), if way.is_h2 { 1 } else { 2 });
}

#[test]
fn a_body_whose_source_fails_never_looks_whole() {
    for way in WAYS {
        let reason = "the disk is gone";
        goes_wrong(way, failing(None, vec![b"hello".to_vec(), pattern(100_000)]), reason, Some(100_005));
        goes_wrong(way, failing(Some(100_010), vec![b"hello".to_vec(), pattern(100_000)]), reason, Some(100_005));
        // At the first question.
        goes_wrong(way, failing(None, Vec::new()), reason, Some(0));
        // After all that was said, whose last piece the server hasn't had for that reason.
        goes_wrong(way, failing(Some(100_005), vec![b"hello".to_vec(), pattern(100_000)]), reason, Some(5));
        // A head that says there is no body is a whole request over HTTP/1.1.
        goes_wrong(way, failing(Some(0), Vec::new()), reason, if way.is_h2 { Some(0) } else { None });
    }
}

#[test]
fn a_body_of_another_length_than_was_said_never_looks_whole() {
    for way in WAYS {
        goes_wrong(way, pieces(Some(10), vec![b"hello".to_vec()]), "it ended after 5 of the 10 bytes that were said", Some(5));
        goes_wrong(way, pieces(Some(10), vec![b"hello".to_vec(), b"worlds".to_vec()]), "it is longer than the 10 bytes that were said", Some(5));
        // One piece too many, after all that was said.
        goes_wrong(way, pieces(Some(10), vec![b"hello".to_vec(), b"world".to_vec(), b"s".to_vec()]), "it is longer than the 10 bytes that were said", Some(5));
        let none = if way.is_h2 { Some(0) } else { None };
        goes_wrong(way, pieces(Some(0), vec![b"h".to_vec()]), "it is longer than the 0 bytes that were said", none);
    }
}

#[test]
fn a_body_that_fails_over_tls_never_looks_whole() {
    for by_future in [false, true] {
        let way = Way { is_h2: false, by_future };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
        let server = thread::spawn(move || {
            let mut tls = kera_tls::accept(listener.accept().unwrap().0, &tls_config()).unwrap();
            let mut all = Vec::new();
            // close_notify, which says that nothing was cut on the way, and so that the client meant it to end here.
            tls.read_to_end(&mut all).unwrap();
            let end = all.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
            unframed(&String::from_utf8_lossy(&all[..end]).to_string(), &all[end..])
        });
        let client = secure_client(way.client().config().clone());
        let error = way.upload(&client, &Request::post(&address).unwrap(), failing(None, vec![b"hello".to_vec()])).unwrap_err();
        assert_eq!(error, ClientError::RequestBody(String::from("the disk is gone")));
        assert_eq!(server.join().unwrap(), (b"hello".to_vec(), false));
        assert_eq!(client.idle_connections(), 0);
    }
}

// ---- When the source is asked

#[test]
fn a_source_is_asked_only_when_the_windows_have_room() {
    for by_future in [false, true] {
        let way = Way { is_h2: true, by_future };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let made = Arc::new(AtomicUsize::new(0));
        let count = made.clone();
        let server = thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            let (mut came, mut id) = (0, 0);
            while came < 65535 {
                let (header, payload) = peer.frame().unwrap();
                if header.kind == frame::DATA {
                    came += payload.len();
                    id = header.stream;
                }
            }
            // The first window is spent, with the last byte of a piece.
            thread::sleep(Duration::from_millis(200));
            let at_a_shut_window = count.load(Ordering::SeqCst);
            let mut out = Vec::new();
            write::window_update(&mut out, 0, 1 << 20);
            write::window_update(&mut out, id, 1 << 20);
            peer.write(&out);
            loop {
                let (header, payload) = peer.frame().unwrap();
                came += if header.kind == frame::DATA { payload.len() } else { 0 };
                if header.kind == frame::DATA && header.flags & frame::END_STREAM != 0 {
                    break;
                }
            }
            peer.head(id, &[(":status", "200")], true);
            peer.drain();
            (at_a_shut_window, came)
        });
        let count = made.clone();
        let body = RequestBody::stream(None, move || {
            Ok(if count.fetch_add(1, Ordering::SeqCst) < 20 { Some(vec![b'x'; 65535 / 5]) } else { None })
        });
        let client = way.client();
        way.upload(&client, &Request::post(&url(port, "/")).unwrap(), body).unwrap();
        drop(client);
        assert_eq!(server.join().unwrap(), (5, 20 * 65535 / 5));
    }
}

#[test]
fn a_source_that_has_nothing_yet_is_waited_for() {
    for way in WAYS {
        for length in [Some(8), None] {
            at_a_limit_that_holds(Duration::from_millis(80), |limit| {
                let server = Hearing::start(way.is_h2, Manner::Patient);
                let (telling, body) = Told::body(length);
                let teller = {
                    let (telling, server) = (telling.clone(), server.clone());
                    thread::spawn(move || {
                        // The head goes ahead of the source, however slow that is.
                        until("the head has come", || server.is_heard(1));
                        for piece in [Some(b"late".to_vec()), Some(b"ness".to_vec()), None] {
                            thread::sleep(limit * 3 / 2);
                            telling.tell(piece);
                        }
                    })
                };
                let started = Instant::now();
                // The source's time is no limit's, though it is longer than each together.
                let config = ClientConfig { write_timeout: limit, head_timeout: limit * 4, body_timeout: limit, ..patient_limits() };
                let client = way.client().with_config(config);
                let answered = way.upload(&client, &Request::post(&server.url()).unwrap(), body);
                teller.join().unwrap();
                assert_eq!(answered?.text().unwrap(), "ok");
                let took = started.elapsed();
                assert!(took >= limit * 9 / 2);
                assert_eq!((server.heard(1)[0].body.as_slice(), server.heard(1)[0].is_whole), (&b"lateness"[..], true));
                assert!(telling.is_dropped.load(Ordering::SeqCst));
                // Once for each wake, by the source or the connection, or each 50 ms for a thread, and not over and over.
                let asked = telling.asked.load(Ordering::SeqCst);
                assert!(asked as u128 <= 32 + took.as_millis() / 50, "{} times in {:?}", asked, took);
                Ok(())
            });
        }
    }
}

#[test]
fn a_source_that_never_waits_gives_a_futures_thread_back() {
    for is_h2 in [false, true] {
        let server = Hearing::start(is_h2, Manner::Patient);
        let way = Way { is_h2, by_future: true };
        let (client, reactor) = (way.client(), Reactor::start().unwrap());
        let request = Request::post(&server.url()).unwrap();
        // Pieces of nothing never fill the socket, so without a budget the future would wait for nothing until their end.
        let mut left = 16_000;
        let body = RequestBody::stream(None, move || {
            left -= 1;
            Ok(if left > 0 { Some(Vec::new()) } else { None })
        });
        let (response, paused) = pauses(client.upload_async(&reactor, &request, body));
        assert_eq!(response.unwrap().status(), 200);
        assert!(paused >= 900, "{} pauses", paused);
        // The same for a body that goes on as the response is read.
        if is_h2 {
            let server = Hearing::start(true, Manner::Hasty);
            let mut left = 16_000;
            let body = RequestBody::stream(None, move || {
                left -= 1;
                // Once the answer's head has had time to come.
                if left == 15_999 {
                    thread::sleep(Duration::from_millis(200));
                }
                Ok(if left > 0 { Some(Vec::new()) } else { None })
            });
            let (read, paused) = pauses(async {
                let mut response = client.upload_streaming_async(&reactor, &Request::post(&server.url()).unwrap(), body).await.unwrap();
                response.read_body_async(&reactor, &mut [0u8; 10]).await
            });
            assert_eq!(read, Ok(2));
            assert!(paused >= 900, "{} pauses", paused);
        }
    }
}

#[test]
fn a_server_that_takes_nothing_ends_the_request_at_write_timeout() {
    for way in WAYS {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let _stream = if way.is_h2 { H2Peer::accept(&listener).stream } else { listener.accept().unwrap().0 };
            thread::sleep(Duration::from_secs(60));
        });
        let config = ClientConfig { write_timeout: Duration::from_millis(400), ..way.client().config().clone() };
        let client = way.client().with_config(config);
        let started = Instant::now();
        let endless = RequestBody::stream(None, || Ok(Some(vec![b'x'; 65536])));
        assert_eq!(way.upload(&client, &Request::put(&url(port, "/")).unwrap(), endless).unwrap_err(), ClientError::TimedOut(Phase::Write));
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
    }
}

// ---- When it goes again

#[test]
fn a_request_goes_again_only_while_its_source_is_untouched() {
    for way in WAYS {
        // A stream that was refused goes again whatever its method, and a connection that ended has a PUT go again.
        let method = if way.is_h2 { "POST" } else { "PUT" };
        for is_touched in [false, true] {
            let server = Hearing::start(way.is_h2, Manner::Leaves(if is_touched { 5 } else { 0 }));
            let client = way.client();
            let request = Request::new(method, &server.url()).unwrap();
            way.upload(&client, &request, pieces(None, vec![b"first".to_vec()])).unwrap();
            let (telling, body) = Told::body(None);
            let teller = {
                let (telling, server) = (telling.clone(), server.clone());
                thread::spawn(move || {
                    if !is_touched {
                        // The server leaves at the head, and the client finds out while its source has nothing.
                        until("it goes again", || server.is_heard(3));
                    }
                    telling.tell(Some(b"hello".to_vec()));
                    thread::sleep(Duration::from_millis(100));
                    telling.tell(None);
                })
            };
            let sent = way.upload(&client, &request, body);
            teller.join().unwrap();
            if is_touched {
                let error = sent.unwrap_err();
                if way.is_h2 {
                    assert_eq!(error, ClientError::Http2(H2Error::Refused));
                } else {
                    assert!(matches!(error, ClientError::Io(_)), "{:?}", error);
                }
                assert_eq!(server.heard(2)[1].body, b"hello");
                assert_eq!(server.connections.load(Ordering::SeqCst), 1);
            } else {
                assert!(!sent.unwrap().reused_connection());
                let last = server.heard(3).remove(2);
                assert_eq!((last.body.as_slice(), last.is_whole, last.connection), (&b"hello"[..], true, 1));
            }
        }
    }
}

#[test]
fn a_post_whose_connection_ended_does_not_go_again() {
    for by_future in [false, true] {
        let way = Way { is_h2: false, by_future };
        let server = Hearing::start(false, Manner::Leaves(0));
        let client = way.client();
        let request = Request::post(&server.url()).unwrap();
        way.upload(&client, &request, pieces(None, vec![b"first".to_vec()])).unwrap();
        // Untouched, but the server may have acted on the head.
        let (_telling, body) = Told::body(None);
        assert!(matches!(way.upload(&client, &request, body).unwrap_err(), ClientError::Io(_)));
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    }
}

// ---- Early answers

#[test]
fn a_refusal_that_comes_early_is_returned_and_ends_the_body() {
    for way in WAYS {
        for streams in [false, true] {
            let server = Hearing::start(way.is_h2, Manner::Refuses(1_000_000));
            let client = way.client();
            // It has no end, so only the answer gives it one.
            let endless = RequestBody::stream(None, || Ok(Some(vec![b'x'; 5_000])));
            let started = Instant::now();
            let request = Request::put(&server.url()).unwrap();
            if streams {
                let mut response = way.upload_streaming(&client, &request, endless).unwrap();
                assert_eq!((response.status(), way.read_all(&mut response).unwrap().as_slice()), (413, &b"no"[..]));
            } else {
                let response = way.upload(&client, &request, endless).unwrap();
                assert_eq!((response.status(), response.text().unwrap()), (413, "no"));
            }
            // Well before `write_timeout`, though over HTTP/1.1 the socket is full and stays so.
            assert!(started.elapsed() < Duration::from_secs(10), "{:?}: {:?}", way, started.elapsed());
            assert!(!server.heard(1)[0].is_whole);
            // The rest of the body would be taken for the next request over HTTP/1.1. Over HTTP/2 the stream has gone alone.
            assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
        }
    }
}

#[test]
fn a_refusal_is_heard_while_the_source_has_nothing() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Refuses(0));
        let client = way.client();
        let (telling, body) = Told::body(None);
        let started = Instant::now();
        let response = way.upload(&client, &Request::post(&server.url()).unwrap(), body).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (413, "no"));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(telling.is_dropped.load(Ordering::SeqCst));
        assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
    }
}

#[test]
fn an_answer_that_is_no_refusal_lets_the_body_go_on() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Hasty);
        let client = way.client();
        let (telling, body) = Told::body(None);
        let teller = {
            let server = server.clone();
            thread::spawn(move || {
                until("the head has come", || server.is_heard(1));
                // The answer has, too, by the time that the body does.
                for piece in [Some(pattern(100_000)), Some(pattern(100_000)), None] {
                    thread::sleep(Duration::from_millis(60));
                    telling.tell(piece);
                }
            })
        };
        let request = Request::post(&server.url()).unwrap();
        let response = way.upload(&client, &request, body).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        teller.join().unwrap();
        let heard = server.heard(1).remove(0);
        assert_eq!((heard.body.len(), heard.is_whole), (200_000, true));
        // The request went whole, so its connection is as good as any.
        let next = way.upload(&client, &request, pieces(None, vec![b"next".to_vec()])).unwrap();
        assert!(next.reused_connection());
        assert_eq!(server.heard(2)[1].body, b"next");
    }
}

#[test]
fn a_body_and_an_answer_made_of_it_go_at_once_over_http2() {
    for by_future in [false, true] {
        let way = Way { is_h2: true, by_future };
        let (port, server) = serve_echo(Duration::ZERO);
        let client = way.client();
        let request = Request::post(&url(port, "/echo")).unwrap();
        let whole = pattern(2 << 20);
        let chunks: Vec<Vec<u8>> = whole.chunks(50_000).map(|chunk| chunk.to_vec()).collect();
        for length in [Some(whole.len() as u64), None] {
            assert!(way.upload(&client, &request, pieces(length, chunks.clone())).unwrap().body() == whole.as_slice());
            let mut response = way.upload_streaming(&client, &request, pieces(length, chunks.clone())).unwrap();
            assert!(way.read_all(&mut response).unwrap() == whole);
        }
        // One piece at a time, each made once the last has come back.
        let (telling, body) = Told::body(None);
        telling.tell(Some(vec![b'p'; 10]));
        let mut response = way.upload_streaming(&client, &request, body).unwrap();
        let mut buffer = [0u8; 100];
        for _ in 0..3 {
            assert_eq!((way.read(&mut response, &mut buffer), &buffer[..10]), (Ok(10), &[b'p'; 10][..]));
            telling.tell(Some(vec![b'p'; 10]));
        }
        assert_eq!(way.read(&mut response, &mut buffer), Ok(10));
        telling.tell(None);
        assert_eq!(way.read(&mut response, &mut buffer), Ok(0));
        assert!(telling.is_dropped.load(Ordering::SeqCst));
        assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
        drop((response, client));
        server.join().unwrap();
    }
}

#[test]
fn a_source_that_fails_as_the_answer_is_read_fails_the_read() {
    for by_future in [false, true] {
        let way = Way { is_h2: true, by_future };
        let server = Hearing::start(true, Manner::Hasty);
        let client = way.client();
        let request = Request::post(&server.url()).unwrap();
        let mut asked = 0;
        let body = RequestBody::stream(None, move || {
            asked += 1;
            // Once the answer's head has had time to come.
            thread::sleep(Duration::from_millis(100));
            if asked < 3 { Ok(Some(b"hello".to_vec())) } else { Err("the disk is gone".into()) }
        });
        let mut response = way.upload_streaming(&client, &request, body).unwrap();
        let failure = ClientError::RequestBody(String::from("the disk is gone"));
        assert_eq!(way.read(&mut response, &mut [0u8; 10]), Err(failure.clone()));
        assert_eq!(way.read(&mut response, &mut [0u8; 10]), Err(failure));
        assert_eq!((server.heard(1)[0].body.as_slice(), server.heard(1)[0].is_whole), (&b"hellohello"[..], false));
        // Dropped before its end, a response gives its body's source up.
        let (telling, body) = Told::body(None);
        let response = way.upload_streaming(&client, &request, body).unwrap();
        assert!(!telling.is_dropped.load(Ordering::SeqCst));
        drop(response);
        assert!(telling.is_dropped.load(Ordering::SeqCst));
        assert!(!server.heard(2)[1].is_whole);
        assert_eq!(client.http2_connections(), 1);
    }
}

#[test]
fn a_connection_that_ends_ends_an_upload_whose_source_has_nothing() {
    for way in WAYS {
        for streams in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                if way.is_h2 {
                    let mut peer = H2Peer::accept(&listener);
                    while peer.frame().unwrap().0.kind != frame::HEADERS {}
                    if streams {
                        peer.head(1, &[(":status", "200")], false);
                    }
                    thread::sleep(Duration::from_millis(100));
                } else {
                    let _ = listener.accept().unwrap().0.read(&mut [0u8; 4096]);
                }
            });
            let client = way.client();
            let (_telling, body) = Told::body(None);
            let request = Request::post(&url(port, "/")).unwrap();
            let started = Instant::now();
            let failed = if streams {
                way.upload_streaming(&client, &request, body).and_then(|mut response| way.read(&mut response, &mut [0u8; 10])).unwrap_err()
            } else {
                way.upload(&client, &request, body).unwrap_err()
            };
            assert!(matches!(failed, ClientError::Io(_)), "{:?}", failed);
            assert!(started.elapsed() < Duration::from_secs(10));
            server.join().unwrap();
        }
    }
}

#[test]
fn a_full_socket_that_another_request_filled_is_waited_for_with_the_thread_free() {
    // The first request's body waits in the connection's outbox, with the windows wide open, until the server reads.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
        write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
        peer.write(&out);
        let first = peer.requests(1).remove(0);
        peer.head(first.id, &[(":status", "200")], true);
        thread::sleep(Duration::from_millis(300));
        for request in peer.requests(2) {
            peer.head(request.id, &[(":status", "200")], true);
        }
        peer.drain();
    });
    let way = Way { is_h2: true, by_future: true };
    let (client, reactor) = (way.client(), Reactor::start().unwrap());
    let request = Request::post(&url(port, "/")).unwrap();
    block_on(client.send_async(&reactor, &request.clone().text("first"))).unwrap();
    let large = request.clone().body(vec![b'x'; 24 << 20]);
    let made = std::cell::RefCell::new(Some(pieces(None, vec![vec![b'y'; 50_000]; 20])));
    let answered = AtomicUsize::new(0);
    let ticks = AtomicUsize::new(0);
    let all = [0, 1, 2].iter().map(|which| {
        let (client, reactor, request, large, made, answered, ticks) = (&client, &reactor, &request, &large, &made, &answered, &ticks);
        async move {
            let answer = match which {
                0 => client.send_async(reactor, large).await,
                1 => {
                    let body = made.borrow_mut().take().unwrap();
                    client.upload_async(reactor, request, body).await
                }
                _ => {
                    while answered.load(Ordering::SeqCst) < 2 {
                        ticks.fetch_add(1, Ordering::SeqCst);
                        reactor.sleep_until(Instant::now() + Duration::from_millis(5)).await;
                    }
                    return;
                }
            };
            assert_eq!(answer.unwrap().status(), 200);
            answered.fetch_add(1, Ordering::SeqCst);
        }
    });
    at_once(all.collect());
    assert!(ticks.load(Ordering::SeqCst) >= 15, "{} ticks", ticks.load(Ordering::SeqCst));
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_source_that_holds_another_stream_of_the_connection_is_dropped_with_no_lock_held() {
    for by_future in [false, true] {
        let way = Way { is_h2: true, by_future };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            let first = peer.requests(1).remove(0);
            // A response that goes on, and one that ends before the body that is made of the first.
            peer.head(first.id, &[(":status", "200")], false);
            peer.data(first.id, b"part", false);
            while peer.frame().unwrap().0.kind != frame::HEADERS {}
            peer.head(3, &[(":status", "200")], false);
            thread::sleep(Duration::from_millis(100));
            peer.data(3, b"enough", true);
            peer.drain();
        });
        let (client, reactor) = (way.client(), Reactor::start().unwrap());
        let made = client.send_streaming(&Request::get(&url(port, "/")).unwrap()).unwrap();
        let body = RequestBody::from_source(None, Passed { reactor, response: Arc::new(Mutex::new(Some(made))), reading: None });
        let mut response = way.upload_streaming(&client, &Request::post(&url(port, "/")).unwrap(), body).unwrap();
        assert_eq!(way.read_all(&mut response).unwrap(), b"enough");
        assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
        drop((response, client));
        server.join().unwrap();
    }
}

// ---- Futures that are dropped

/// Drops an upload at its first wait, the next at its second and so on, until one gets through, and sees that the server took
/// none of the others for whole.
fn dropped_at_each_wait(is_h2: bool, length: Option<u64>) {
    let server = Hearing::start(is_h2, Manner::Patient);
    let way = Way { is_h2, by_future: true };
    let (client, reactor) = (way.client(), Reactor::start().unwrap());
    let request = Request::put(&server.url()).unwrap();
    // The first opens the connection, which the others over HTTP/2 share.
    way.upload(&client, &request, pieces(None, vec![b"first".to_vec()])).unwrap();
    let mut waits = 1;
    loop {
        let (telling, body) = Told::body(length);
        let teller = {
            let telling = telling.clone();
            thread::spawn(move || {
                for piece in [Some(b"hello".to_vec()), Some(b"world".to_vec()), None] {
                    thread::sleep(Duration::from_millis(5));
                    telling.tell(piece);
                }
            })
        };
        let answered = up_to(waits, client.upload_async(&reactor, &request, body));
        teller.join().unwrap();
        assert!(telling.is_dropped.load(Ordering::SeqCst));
        assert_eq!((reactor.waits(), client.sleepers()), (NOTHING, 0));
        if let Some(response) = answered {
            assert_eq!(response.unwrap().text().unwrap(), "ok");
            break;
        }
        assert_eq!(client.idle_connections(), if is_h2 { 1 } else { 0 });
        waits += 1;
        assert!(waits < 1000, "it never gets through");
    }
    // The pieces and the end, and the answer.
    assert!(waits >= 4, "{} waits", waits);
    // Of those that were dropped, one whose source had ended may have gone whole, as one that waits for its answer has. No
    // other is whole, and none is whole with a part of the body.
    until("the server has heard the last", || server.heard.lock().unwrap().iter().filter(|request| request.is_whole).count() >= 2);
    let heard = server.heard.lock().unwrap().clone();
    assert!(heard.iter().any(|request| !request.is_whole));
    for request in &heard[1..] {
        assert!(!request.is_whole || request.body == b"helloworld", "{:?}", request);
        // With a length that was said, the last piece is the end.
        assert!(length.is_none() || request.is_whole == (request.body == b"helloworld"), "{:?}", request);
    }
    if is_h2 {
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn an_upload_dropped_at_any_wait_never_looks_whole() {
    dropped_at_each_wait(false, None);
    dropped_at_each_wait(false, Some(10));
}

#[test]
fn an_upload_dropped_at_any_wait_never_looks_whole_over_http2() {
    dropped_at_each_wait(true, None);
    dropped_at_each_wait(true, Some(10));
}

// ---- Keratine's own server

/// Gives back what it is sent, as it had it, and makes a body of any length.
pub(crate) fn mirror() -> keratine::Server {
    let mut app = App::new();
    app.upload(keratine::Method::Post, "/mirror", 1 << 30, |_: &keratine::Request| {
        let keep = |kept: &mut Vec<u8>, piece: &[u8]| {
            kept.extend_from_slice(piece);
            Ok(())
        };
        Ok(Upload::fold(Vec::new(), keep, |kept| Ok(keratine::Response::bytes("application/octet-stream", kept))))
    });
    app.upload(keratine::Method::Post, "/refuse", 1 << 30, |_: &keratine::Request| {
        Err::<Upload, _>(keratine::HttpError::new(keratine::Status::FORBIDDEN, "not here"))
    });
    app.upload(keratine::Method::Post, "/short", 100_000, |_: &keratine::Request| {
        Ok(Upload::fold((), |_: &mut (), _: &[u8]| Ok(()), |()| Ok(keratine::Response::text("it fit"))))
    });
    app.get("/made", |_: &keratine::Request| {
        let mut chunks: Vec<Vec<u8>> = pattern(1 << 20).chunks(30_000).map(|chunk| chunk.to_vec()).collect();
        chunks.reverse();
        Ok(keratine::Response::stream("application/octet-stream", move || Ok(chunks.pop())))
    });
    app.config(ServerConfig { http2: true, workers: 4, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn keratines_server_takes_what_is_made() {
    let server = mirror();
    let at = |path: &str| Request::post(&url(server.port(), path)).unwrap();
    let whole = pattern(3 << 20);
    let chunks: Vec<Vec<u8>> = whole.chunks(65_536).map(|chunk| chunk.to_vec()).collect();
    for way in WAYS {
        let client = way.client();
        for length in [Some(whole.len() as u64), None] {
            let response = way.upload(&client, &at("/mirror"), pieces(length, chunks.clone())).unwrap();
            assert!(response.body() == whole.as_slice(), "{:?}: {} bytes came back", way, response.body().len());
            assert_eq!(client.idle_connections(), 1);
        }
        // Refused at the head, and past the route's limit.
        for (path, status) in [("/refuse", 403), ("/short", 413)] {
            let endless = RequestBody::stream(None, || Ok(Some(vec![b'x'; 5_000])));
            assert_eq!(way.upload(&client, &at(path), endless).unwrap().status(), status, "{:?}", way);
        }
        assert_eq!(way.upload(&client, &at("/short"), pieces(None, vec![b"x".to_vec()])).unwrap().text().unwrap(), "it fit");
    }
    server.stop();
}

/// A body that is another response's, which it reads by futures of its own.
struct Passed {
    reactor: Reactor,
    response: Arc<Mutex<Option<StreamingResponse>>>,
    reading: Option<std::pin::Pin<Box<dyn Future<Output = Result<Vec<u8>, ClientError>> + Send>>>,
}

impl BodySource for Passed {
    fn poll_piece(&mut self, context: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, SourceError>> {
        let (reactor, kept) = (self.reactor.clone(), self.response.clone());
        let reading = self.reading.get_or_insert_with(|| {
            Box::pin(async move {
                let Some(mut response) = kept.lock().unwrap().take() else { return Ok(Vec::new()) };
                let mut piece = vec![0u8; 20_000];
                let count = response.read_body_async(&reactor, &mut piece).await?;
                piece.truncate(count);
                *kept.lock().unwrap() = Some(response);
                Ok(piece)
            })
        });
        let piece = match reading.as_mut().poll(context) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(piece) => piece?,
        };
        self.reading = None;
        Poll::Ready(Ok(if piece.is_empty() { None } else { Some(piece) }))
    }
}

#[test]
fn a_response_is_passed_on_as_it_comes_over_the_same_connection() {
    let server = mirror();
    for way in WAYS {
        let (client, reactor) = (way.client(), Reactor::start().unwrap());
        let ask = || {
            let response = client.send_streaming(&Request::get(&url(server.port(), "/made")).unwrap()).unwrap();
            RequestBody::from_source(None, Passed { reactor: reactor.clone(), response: Arc::new(Mutex::new(Some(response))), reading: None })
        };
        let request = Request::post(&url(server.port(), "/mirror")).unwrap();
        assert!(way.upload(&client, &request, ask()).unwrap().body() == pattern(1 << 20).as_slice());
        // Given up halfway, with a response of the same connection inside.
        if way.by_future {
            for waits in [1, 3, 5] {
                let _ = up_to(waits, client.upload_async(&reactor, &request, ask()));
            }
        }
        assert_eq!(way.upload(&client, &request, pieces(None, vec![b"x".to_vec()])).unwrap().text().unwrap(), "x");
        if way.is_h2 {
            assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
        }
    }
    server.stop();
}
