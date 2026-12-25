//! Bodies that a handler takes as they come, over HTTP/1.1 and HTTP/2 on the loopback; `keratine-tls` has the same over TLS.

use std::any::Any;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::ErrorCode;

use crate::h2_tests::H2Client;
use crate::stream_tests::{config, read_to, send, start, wait_for};
use crate::*;

/// What a test learns of the sinks that its app made.
#[derive(Default)]
struct Seen {
    begun: AtomicUsize,
    bytes: AtomicUsize,
    /// The longest piece.
    longest: AtomicUsize,
    finished: AtomicUsize,
    dropped: AtomicUsize,
    /// The names of the threads that dropped them.
    droppers: Mutex<Vec<String>>,
    /// What wakes the last sink that wasn't ready.
    waker: Mutex<Option<BodyWaker>>,
    /// Whether the sinks say that they aren't ready.
    is_slow: AtomicBool,
}

impl Seen {
    fn bytes(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }

    fn dropped(&self) -> usize {
        self.dropped.load(Ordering::SeqCst)
    }

    fn wake(&self) {
        let waker = self.waker.lock().unwrap().take();
        waker.expect("a sink that waits").wake();
    }

    /// Waits until no more bytes are taken for a while, and gives how many were.
    fn settled(&self) -> usize {
        let mut seen = 0;
        loop {
            thread::sleep(Duration::from_millis(200));
            let now = self.bytes();
            if now == seen && now > 0 {
                return now;
            }
            seen = now;
        }
    }
}

/// A sink that counts and sums its bytes, and does what `X-Do` asks once it has a byte.
struct Summing {
    seen: Arc<Seen>,
    count: usize,
    sum: u64,
    does: String,
}

/// The sum that `Summing` makes: each byte by its place, so that one out of order shows.
fn sum(before: u64, count: usize, bytes: &[u8]) -> u64 {
    let mut sum = before;
    for (at, byte) in bytes.iter().enumerate() {
        sum = sum.wrapping_mul(31).wrapping_add(*byte as u64 + (count + at) as u64 % 7);
    }
    sum
}

fn answer_to(body: &[u8]) -> String {
    format!("{} {}", body.len(), sum(0, 0, body))
}

impl BodySink for Summing {
    fn take(&mut self, piece: &[u8], waker: &BodyWaker) -> Result<Taken, HttpError> {
        assert!(!piece.is_empty());
        self.sum = sum(self.sum, self.count, piece);
        self.count += piece.len();
        self.seen.bytes.fetch_add(piece.len(), Ordering::SeqCst);
        self.seen.longest.fetch_max(piece.len(), Ordering::SeqCst);
        match self.does.as_str() {
            "answer" => return Ok(Taken::Answer(Response::text("early"))),
            "fail" => return Err(HttpError::bad_request("no such bytes")),
            "sleep" => thread::sleep(Duration::from_millis(700)),
            _ => {}
        }
        if self.seen.is_slow.load(Ordering::SeqCst) {
            *self.seen.waker.lock().unwrap() = Some(waker.clone());
            return Ok(Taken::NotYet);
        }
        Ok(Taken::More)
    }

    fn finish(self: Box<Self>) -> HandlerResult {
        self.seen.finished.fetch_add(1, Ordering::SeqCst);
        if self.does == "fail at the end" {
            return Err(HttpError::new(Status::UNPROCESSABLE_ENTITY, "not that body"));
        }
        Ok(Response::text(format!("{} {}", self.count, self.sum)))
    }
}

impl Drop for Summing {
    fn drop(&mut self) {
        self.seen.droppers.lock().unwrap().push(String::from(thread::current().name().unwrap_or_default()));
        self.seen.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

const LIMIT: u64 = 8 << 20;

/// An app whose `/up` takes 8 MiB in pieces, where 100 bytes are the most of any other body.
fn app(config: ServerConfig) -> (App, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let mine = seen.clone();
    let mut app = App::new();
    app.upload(Method::Put, "/up/{name}", LIMIT, move |req: &Request| {
        assert!(req.body().is_empty());
        mine.begun.fetch_add(1, Ordering::SeqCst);
        match req.path_param("name")? {
            "refused" => return Err(HttpError::forbidden("not here")),
            "answered" => return Ok(Upload::answer(Response::text("no need"))),
            _ => {}
        }
        let does = String::from(req.header("X-Do").unwrap_or(""));
        Ok(Upload::to(Summing { seen: mine.clone(), count: 0, sum: 0, does }))
    });
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.put("/whole", |req: &Request| Ok(Response::text(format!("{}", req.body().len()))));
    app.config(ServerConfig { max_body_bytes: 100, ..config });
    (app, seen)
}

fn bytes(count: usize) -> Vec<u8> {
    (0..count).map(|at| (at * 7 + at / 251) as u8).collect()
}

fn put(path: &str, fields: &str) -> String {
    format!("PUT {} HTTP/1.1\r\nHost: x\r\n{}\r\n", path, fields)
}

/// A response with a `Content-Length`: its head and its body.
fn read_answer(stream: &mut TcpStream) -> (String, String) {
    let head = read_to(stream, "\r\n\r\n");
    let length = head.lines().find_map(|line| line.strip_prefix("Content-Length: ")).map(|text| text.parse::<usize>().unwrap()).unwrap_or(0);
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    (head, String::from_utf8(body).unwrap())
}

const NEXT: &str = "GET /health HTTP/1.1\r\nHost: x\r\n\r\n";

fn h2_put(client: &mut H2Client, id: u32, path: &str, more: &[(&str, &str)]) {
    let mut fields = vec![(":method", "PUT"), (":scheme", "http"), (":authority", "x"), (":path", path)];
    fields.extend_from_slice(more);
    client.headers(id, &fields, false);
}

/// Sends `body` on stream `id`, the first of its connection with a body, as the server's windows allow, and ends it; `false` if it was answered or reset
/// first, which stays to be read, or the server closed.
fn h2_send(client: &mut H2Client, id: u32, body: &[u8]) -> bool {
    let (mut window, mut shared) = (65_535usize, 65_535usize);
    let mut sent = 0;
    while sent < body.len() {
        let count = window.min(shared).min(16_384).min(body.len() - sent);
        if count == 0 {
            let Some((header, payload)) = client.frame() else { return false };
            if header.kind == kera_h2::frame::WINDOW_UPDATE {
                let more = kera_h2::frame::window_update(&payload).unwrap() as usize;
                if header.stream == 0 { shared += more } else if header.stream == id { window += more }
            } else if (header.kind == kera_h2::frame::RST_STREAM || header.kind == kera_h2::frame::HEADERS) && header.stream == id {
                client.unread(header, &payload);
                return false;
            }
            continue;
        }
        client.data(id, &body[sent..sent + count], sent + count == body.len());
        sent += count;
        window -= count;
        shared -= count;
    }
    true
}

#[test]
fn a_body_longer_than_any_is_held_goes_to_its_sink_over_http1() {
    let (app, seen) = app(config());
    let server = start(app);
    let shared = server.shared();
    let body = bytes(5 << 20);
    let mut stream = send(server.port(), &put("/up/a", &format!("Content-Length: {}\r\n", body.len())));
    // Half of it, and then the rest with the next request behind it.
    stream.write_all(&body[..body.len() / 2]).unwrap();
    wait_for("half has come", || seen.bytes() == body.len() / 2);
    assert_eq!(shared.budget.held(), 64 * 1024);
    stream.write_all(&body[body.len() / 2..]).unwrap();
    stream.write_all(NEXT.as_bytes()).unwrap();
    let (head, text) = read_answer(&mut stream);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n") && !head.contains("Connection"), "{}", head);
    assert_eq!(text, answer_to(&body));
    assert_eq!(read_answer(&mut stream).1, "ok");
    assert!(seen.longest.load(Ordering::SeqCst) <= 72 * 1024, "{:?}", seen.longest);
    assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped(), shared.budget.held()), (1, 1, 0));
    // One of no bytes goes to it too, with and without a length, and another route's limit stands.
    for fields in ["Content-Length: 0\r\n", "", "Transfer-Encoding: chunked\r\n"] {
        stream.write_all(put("/up/a", fields).as_bytes()).unwrap();
        if fields.starts_with('T') {
            stream.write_all(b"0\r\n\r\n").unwrap();
        }
        assert_eq!(read_answer(&mut stream).1, "0 0");
    }
    stream.write_all(put("/whole", "Content-Length: 101\r\n").as_bytes()).unwrap();
    assert!(read_answer(&mut stream).0.starts_with("HTTP/1.1 413 "));
    server.stop();
}

#[test]
fn a_chunked_body_goes_to_its_sink_as_it_comes_with_its_trailers_dropped() {
    let (app, seen) = app(config());
    let server = start(app);
    let body = bytes(300_000);
    let mut stream = send(server.port(), &put("/up/a", "Transfer-Encoding: chunked\r\n"));
    // One chunk, longer than any turn reads: what has come of it goes on before the rest does.
    stream.write_all(format!("{:x};name=value\r\n", 200_000).as_bytes()).unwrap();
    stream.write_all(&body[..150_000]).unwrap();
    wait_for("most of the chunk has come", || seen.bytes() == 150_000);
    stream.write_all(&body[150_000..200_000]).unwrap();
    // Small ones, whose framing is cut everywhere.
    let mut rest = b"\r\n".to_vec();
    for piece in body[200_000..200_050].chunks(3) {
        rest.extend_from_slice(format!("{:X}\r\n", piece.len()).as_bytes());
        rest.extend_from_slice(piece);
        rest.extend_from_slice(b"\r\n");
    }
    for byte in rest {
        stream.write_all(&[byte]).unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    // Many in one write are one piece or two.
    let mut rest = Vec::new();
    for piece in body[200_050..].chunks(100) {
        rest.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
        rest.extend_from_slice(piece);
        rest.extend_from_slice(b"\r\n");
    }
    rest.extend_from_slice(b"0\r\nX-Sum: 7\r\nX-More: 8\r\n\r\n");
    rest.extend_from_slice(NEXT.as_bytes());
    stream.write_all(&rest).unwrap();
    assert_eq!(read_answer(&mut stream).1, answer_to(&body));
    assert_eq!(read_answer(&mut stream).1, "ok");
    // What isn't a chunk is refused by the application's own error page, and the sink is dropped.
    for bad in ["zz\r\n", "3\r\nabcde\r\n", "0\r\nno colon\nhere\r\n\r\n"] {
        let mut stream = send(server.port(), &put("/up/a", "Transfer-Encoding: chunked\r\n"));
        stream.write_all(b"1\r\na\r\n").unwrap();
        stream.write_all(bad.as_bytes()).unwrap();
        let (head, text) = read_answer(&mut stream);
        assert!(head.starts_with("HTTP/1.1 400 ") && head.contains("Connection: close"), "{}", head);
        assert_eq!(text, "Bad Request");
    }
    assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped()), (1, 4));
    server.stop();
}

#[test]
fn a_body_goes_to_its_sink_over_http2() {
    let (app, seen) = app(config());
    let server = start(app);
    let shared = server.shared();
    let body = bytes(3 << 20);
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    assert!(h2_send(&mut client, 1, &body));
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), String::from_utf8_lossy(&answers[0].body).to_string()), ("200", answer_to(&body)));
    assert!(seen.longest.load(Ordering::SeqCst) <= 65_535);
    // One that ends with an empty frame, one of no bytes, and a route that takes its body whole.
    h2_put(&mut client, 3, "/up/a", &[("content-length", "3")]);
    client.data(3, b"abc", false);
    client.data(3, b"", true);
    h2_put(&mut client, 5, "/up/a", &[]);
    client.data(5, b"", true);
    h2_put(&mut client, 7, "/whole", &[("content-length", "101")]);
    let (answers, _) = client.answers(&[3, 5, 7]);
    assert_eq!(answers[0].body, answer_to(b"abc").as_bytes());
    assert_eq!(answers[1].body, b"0 0");
    assert_eq!(answers[2].status, "413");
    assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped()), (3, 3));
    wait_for("no room is held", || shared.budget.held() == 0);
    server.stop();
}

#[test]
fn a_body_past_its_limit_is_answered_413() {
    let (mut app, seen) = app(config());
    let filtered = Arc::new(AtomicUsize::new(0));
    let count = filtered.clone();
    app.before(move |_: &Request| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    });
    app.on_error(|_: &Request, error: &HttpError| Response::text(format!("page of {}", error.status().code())).with_status(error.status()));
    let server = start(app);
    let over = LIMIT as usize + 1;
    // One whose length says so, before any filter or handler, over both.
    let mut stream = send(server.port(), &put("/up/a", &format!("Content-Length: {}\r\nExpect: 100-continue\r\n", over)));
    assert!(read_answer(&mut stream).0.starts_with("HTTP/1.1 413 "));
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[("content-length", &over.to_string())]);
    assert_eq!(client.answers(&[1]).0[0].status, "413");
    assert_eq!((filtered.load(Ordering::SeqCst), seen.begun.load(Ordering::SeqCst)), (0, 0));
    // One without a length once it passes it, by the application's own page, with the sink dropped.
    let body = bytes(over);
    let mut stream = send(server.port(), &put("/up/a", "Transfer-Encoding: chunked\r\n"));
    for piece in body.chunks(1 << 20) {
        let _ = stream.write_all(format!("{:x}\r\n", piece.len()).as_bytes());
        let _ = stream.write_all(piece);
        let _ = stream.write_all(b"\r\n");
    }
    let (head, text) = read_answer(&mut stream);
    assert!(head.starts_with("HTTP/1.1 413 ") && head.contains("Connection: close"), "{}", head);
    assert_eq!(text, "page of 413");
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    h2_send(&mut client, 1, &body);
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), ("413", b"page of 413".as_slice()));
    assert_eq!((seen.begun.load(Ordering::SeqCst), seen.finished.load(Ordering::SeqCst), seen.dropped()), (2, 0, 2));
    assert!(seen.bytes() <= 2 * LIMIT as usize);
    // One of exactly the limit goes through.
    let mut stream = send(server.port(), &put("/up/a", "Transfer-Encoding: chunked\r\n"));
    stream.write_all(format!("{:x}\r\n", LIMIT).as_bytes()).unwrap();
    stream.write_all(&body[..LIMIT as usize]).unwrap();
    stream.write_all(b"\r\n0\r\n\r\n").unwrap();
    assert_eq!(read_answer(&mut stream).1, answer_to(&body[..LIMIT as usize]));
    server.stop();
}

#[test]
fn a_request_is_refused_by_its_head_before_its_body() {
    let (mut app, seen) = app(config());
    app.path("/admin", |admin: &mut Routes| {
        admin.before(|req: &Request| if req.header("Authorization").is_some() { Ok(None) } else { Err(HttpError::new(Status::UNAUTHORIZED, "who?")) });
        let guard = |req: &Request| req.header("X-User").map(String::from).ok_or_else(|| HttpError::forbidden("no user"));
        admin.upload(
            Method::Post,
            "/files",
            1000,
            guarded(guard, |_: &Request, user: String| {
                let count = |count: &mut usize, piece: &[u8]| {
                    *count += piece.len();
                    Ok(())
                };
                Ok(Upload::fold(0usize, count, move |count| Ok(Response::text(format!("{} from {}", count, user)))))
            }),
        );
    });
    let server = start(app);
    let post = |fields: &str| format!("POST /admin/files HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nExpect: 100-continue\r\n{}\r\n", fields);
    for (fields, status) in [("", "401"), ("Authorization: x\r\n", "403")] {
        let mut stream = send(server.port(), &post(fields));
        // No 100, which would ask for the body, and no other request behind a body that may come yet.
        let (head, _) = read_answer(&mut stream);
        assert!(head.starts_with(&format!("HTTP/1.1 {} ", status)) && head.contains("Connection: close"), "{}", head);
    }
    let mut stream = send(server.port(), &post("Authorization: x\r\nX-User: ann\r\n"));
    assert_eq!(read_to(&mut stream, "\r\n\r\n"), "HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(b"hello").unwrap();
    stream.write_all(NEXT.as_bytes()).unwrap();
    assert_eq!(read_answer(&mut stream).1, "5 from ann");
    assert_eq!(read_answer(&mut stream).1, "ok");
    // A handler that refuses, or needs no body, whose body has come with its head: the connection goes on.
    for (path, status, text) in [("/up/refused", "403", "not here"), ("/up/answered", "200", "no need")] {
        stream.write_all(format!("{}hello{}", put(path, "Content-Length: 5\r\n"), NEXT).as_bytes()).unwrap();
        let (head, body) = read_answer(&mut stream);
        assert!(head.starts_with(&format!("HTTP/1.1 {} ", status)) && !head.contains("Connection"), "{}", head);
        assert_eq!(body, text);
        assert_eq!(read_answer(&mut stream).1, "ok");
    }

    let mut client = H2Client::connect(server.port(), &[]);
    let fields = [("content-length", "5"), ("expect", "100-continue")];
    h2_put(&mut client, 1, "/up/refused", &fields);
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].interim.len()), ("403", 0));
    h2_put(&mut client, 3, "/up/a", &fields);
    wait_for("its handler has run", || seen.begun.load(Ordering::SeqCst) == 4);
    client.data(3, b"hello", true);
    let (answers, _) = client.answers(&[3]);
    assert_eq!((answers[0].status.as_str(), answers[0].interim.len()), ("200", 1));
    assert_eq!(answers[0].body, answer_to(b"hello").as_bytes());
    server.stop();
}

#[test]
fn a_sink_answers_before_the_body_has_come() {
    let (app, seen) = app(config());
    let server = start(app);
    let body = bytes(4 << 20);
    for (does, status, text) in [("answer", "200", "early"), ("fail", "400", "no such bytes")] {
        // A client that sends all of its body before it reads still sees the answer, and then the end.
        let fields = format!("Content-Length: {}\r\nX-Do: {}\r\n", body.len(), does);
        let mut stream = send(server.port(), &put("/up/a", &fields));
        stream.write_all(&body).unwrap();
        let (head, answer) = read_answer(&mut stream);
        assert!(head.starts_with(&format!("HTTP/1.1 {} ", status)) && head.contains("Connection: close"), "{}", head);
        assert_eq!(answer, text);
        assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);
        // One whose body had come goes on.
        let mut stream = send(server.port(), &format!("{}abc{}", put("/up/a", &format!("Content-Length: 3\r\nX-Do: {}\r\n", does)), NEXT));
        assert_eq!(read_answer(&mut stream).1, text);
        assert_eq!(read_answer(&mut stream).1, "ok");
        let mut client = H2Client::connect(server.port(), &[]);
        h2_put(&mut client, 1, "/up/a", &[("x-do", does)]);
        client.data(1, b"abc", false);
        let (answers, _) = client.answers(&[1]);
        assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), (status, text.as_bytes()));
        // The client is told to stop, and the connection goes on.
        let mut reset = answers[0].reset;
        while reset.is_none() {
            let (header, payload) = client.frame().expect("RST_STREAM");
            if header.kind == kera_h2::frame::RST_STREAM {
                reset = Some(kera_h2::frame::rst_stream(&payload).unwrap());
            }
        }
        assert_eq!(reset, Some(ErrorCode::NO_ERROR.0));
        client.get(3, "/health");
        assert_eq!(client.answers(&[3]).0[0].body, b"ok");
    }
    assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped()), (0, 6));
    // An error at the end is answered as a handler's is.
    let mut stream = send(server.port(), &format!("{}abc{}", put("/up/a", "Content-Length: 3\r\nX-Do: fail at the end\r\n"), NEXT));
    let (head, text) = read_answer(&mut stream);
    assert!(head.starts_with("HTTP/1.1 422 "), "{}", head);
    assert_eq!((text.as_str(), read_answer(&mut stream).1.as_str()), ("not that body", "ok"));
    server.stop();
}

/// Whether every sink was dropped by a worker, and none was finished.
fn were_let_go(seen: &Seen, count: usize) {
    wait_for("the sink is dropped", || seen.dropped() == count);
    assert_eq!(seen.finished.load(Ordering::SeqCst), 0);
    let droppers = seen.droppers.lock().unwrap();
    assert!(droppers.iter().all(|name| name.starts_with("keratine-worker-")), "{:?}", droppers);
}

#[test]
fn a_client_that_leaves_halfway_has_its_sink_dropped() {
    let (app, seen) = app(config());
    let server = start(app);
    let shared = server.shared();
    // It closes, or ends its side alone.
    let stream = send(server.port(), &format!("{}abc", put("/up/a", "Content-Length: 5\r\n")));
    wait_for("it has begun", || seen.bytes() == 3);
    drop(stream);
    were_let_go(&seen, 1);
    let mut stream = send(server.port(), &format!("{}5\r\nabc", put("/up/a", "Transfer-Encoding: chunked\r\n")));
    wait_for("it has begun", || seen.bytes() == 6);
    stream.shutdown(Shutdown::Write).unwrap();
    assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);
    were_let_go(&seen, 2);
    // Over HTTP/2 it resets the stream, or closes the connection.
    let mut client = H2Client::connect(server.port(), &[]);
    for id in [1, 3] {
        h2_put(&mut client, id, "/up/a", &[]);
        client.data(id, b"abc", false);
    }
    wait_for("both have begun", || seen.bytes() == 12);
    let mut out = Vec::new();
    kera_h2::write::rst_stream(&mut out, 1, ErrorCode::CANCEL.0);
    client.send(&out);
    were_let_go(&seen, 3);
    drop(client);
    were_let_go(&seen, 4);
    // And while the sink isn't ready, when nothing is read: a reset is seen at once.
    seen.is_slow.store(true, Ordering::SeqCst);
    let mut stream = send(server.port(), &put("/up/a", "Content-Length: 5\r\nExpect: 100-continue\r\n"));
    // It has had the 100, which it leaves unread, so that its close is a reset.
    stream.peek(&mut [0u8; 1]).unwrap();
    stream.write_all(b"abc").unwrap();
    wait_for("it is held", || seen.waker.lock().unwrap().is_some());
    drop(stream);
    were_let_go(&seen, 5);
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    client.data(1, b"abc", false);
    wait_for("it has begun", || seen.bytes() == 18);
    client.send(&out);
    were_let_go(&seen, 6);
    // A wake that comes after is for no one.
    seen.wake();
    wait_for("no room is held", || shared.budget.held() == 0);
    server.stop();
}

#[test]
fn more_slow_uploads_than_workers_leave_the_other_routes_theirs() {
    let (app, seen) = app(ServerConfig { workers: 2, ..config() });
    let server = start(app);
    let mut streams: Vec<TcpStream> = (0..20).map(|_| send(server.port(), &format!("{}abc", put("/up/a", "Content-Length: 6\r\n")))).collect();
    let mut client = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..20).map(|at| 2 * at + 1).collect();
    for &id in &ids {
        h2_put(&mut client, id, "/up/a", &[]);
        client.data(id, b"abc", false);
    }
    wait_for("all have begun", || seen.bytes() == 40 * 3);
    let began = Instant::now();
    for _ in 0..20 {
        let mut other = send(server.port(), NEXT);
        assert_eq!(read_answer(&mut other).1, "ok");
    }
    client.get(101, "/health");
    assert_eq!(client.answers(&[101]).0[0].body, b"ok");
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    assert_eq!((seen.dropped(), seen.finished.load(Ordering::SeqCst)), (0, 0));
    for stream in &mut streams {
        stream.write_all(b"def").unwrap();
        assert_eq!(read_answer(stream).1, answer_to(b"abcdef"));
    }
    for &id in &ids {
        client.data(id, b"def", true);
    }
    let (answers, _) = client.answers(&ids);
    assert!(answers.iter().all(|answer| answer.body == answer_to(b"abcdef").as_bytes()));
    server.stop();
}

#[test]
fn a_sink_that_is_not_ready_holds_its_client_back_and_no_worker() {
    let (app, seen) = app(ServerConfig { workers: 1, body_timeout: Duration::from_secs(1), ..config() });
    let server = start(app);
    let body = bytes(8 << 20);
    seen.is_slow.store(true, Ordering::SeqCst);
    let mut stream = send(server.port(), &put("/up/a", &format!("Content-Length: {}\r\n", body.len())));
    let mut other = stream.try_clone().unwrap();
    let sent = Arc::new(AtomicBool::new(false));
    let (whole, copy) = (sent.clone(), body.clone());
    let sender = thread::spawn(move || {
        other.write_all(&copy).unwrap();
        whole.store(true, Ordering::SeqCst);
    });
    // It takes a piece, and no more until it is woken, for longer than `body_timeout`, which is the client's.
    let first = seen.settled();
    assert!(first <= 72 * 1024, "{}", first);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!((seen.bytes(), sent.load(Ordering::SeqCst)), (first, false));
    // The one worker is free meanwhile.
    assert_eq!(read_answer(&mut send(server.port(), NEXT)).1, "ok");
    seen.wake();
    wait_for("it takes the next", || seen.bytes() > first);
    assert!(seen.settled() <= 2 * 72 * 1024);
    seen.is_slow.store(false, Ordering::SeqCst);
    seen.wake();
    assert_eq!(read_answer(&mut stream).1, answer_to(&body));
    sender.join().unwrap();
    // The last piece holds back the end too.
    seen.is_slow.store(true, Ordering::SeqCst);
    let before = seen.bytes();
    stream.write_all(format!("{}abc", put("/up/a", "Content-Length: 3\r\n")).as_bytes()).unwrap();
    wait_for("the last piece came", || seen.bytes() == before + 3);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(seen.finished.load(Ordering::SeqCst), 1);
    seen.wake();
    assert_eq!(read_answer(&mut stream).1, answer_to(b"abc"));
    server.stop();
}

#[test]
fn a_sink_that_is_not_ready_holds_back_its_stream_and_no_other() {
    let (app, seen) = app(ServerConfig { workers: 1, body_timeout: Duration::from_secs(1), ..config() });
    let server = start(app);
    seen.is_slow.store(true, Ordering::SeqCst);
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    // The whole of the stream's window.
    let body = bytes(65_535);
    for piece in body.chunks(16_384) {
        client.data(1, piece, false);
    }
    // Each wake takes what has come, and in the end nothing has, and the window isn't open before that.
    seen.settled();
    // The other streams of the connection go on, with bodies of more than the connection's first window.
    seen.is_slow.store(false, Ordering::SeqCst);
    let began = seen.bytes();
    h2_put(&mut client, 3, "/up/b", &[]);
    let other = bytes(300_000);
    let mut whole = Vec::new();
    let mut window = 65_535usize;
    let mut left = other.as_slice();
    let mut is_opened = false;
    while !left.is_empty() {
        let count = window.min(16_384).min(left.len());
        if count == 0 {
            let (header, payload) = client.frame().expect("a frame");
            if header.kind == kera_h2::frame::WINDOW_UPDATE {
                window += if header.stream == 3 { kera_h2::frame::window_update(&payload).unwrap() as usize } else { 0 };
                is_opened |= header.stream == 1;
            }
            continue;
        }
        client.data(3, &left[..count], count == left.len());
        whole.extend_from_slice(&left[..count]);
        left = &left[count..];
        window -= count;
    }
    assert_eq!(client.answers(&[3]).0[0].body, answer_to(&other).as_bytes());
    assert!(!is_opened && seen.bytes() - began == other.len());
    // Past `body_timeout`, which is the client's, the first goes on once its sink is ready.
    thread::sleep(Duration::from_millis(1500));
    seen.wake();
    let mut more = 0;
    while more == 0 {
        let (header, payload) = client.frame().expect("a frame");
        if header.kind == kera_h2::frame::WINDOW_UPDATE && header.stream == 1 {
            more = kera_h2::frame::window_update(&payload).unwrap();
        }
    }
    client.data(1, b"end", true);
    let expected = [body.as_slice(), b"end"].concat();
    assert_eq!(client.answers(&[1]).0[0].body, answer_to(&expected).as_bytes());
    // The last piece holds back the end too.
    seen.is_slow.store(true, Ordering::SeqCst);
    let finished = seen.finished.load(Ordering::SeqCst);
    let before = seen.bytes();
    h2_put(&mut client, 5, "/up/a", &[]);
    client.data(5, b"abc", true);
    wait_for("the last piece came", || seen.bytes() == before + 3);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(seen.finished.load(Ordering::SeqCst), finished);
    seen.wake();
    assert_eq!(client.answers(&[5]).0[0].body, answer_to(b"abc").as_bytes());
    server.stop();
}

#[test]
fn a_sink_woken_as_it_says_not_yet_goes_on() {
    // The waker is woken before `take` has returned, so nothing else tells the server.
    struct Eager(usize);
    impl BodySink for Eager {
        fn take(&mut self, piece: &[u8], waker: &BodyWaker) -> Result<Taken, HttpError> {
            self.0 += piece.len();
            waker.wake();
            Ok(Taken::NotYet)
        }

        fn finish(self: Box<Self>) -> HandlerResult {
            Ok(Response::text(format!("{}", self.0)))
        }
    }
    let mut app = App::new();
    app.upload(Method::Put, "/up/{name}", LIMIT, |_: &Request| Ok(Upload::to(Eager(0))));
    // Without a server too.
    let response = app.handle(Request::new(Method::Put, "/up/a").with_body(bytes(200_000)));
    assert_eq!(response.body_text(), "200000");
    app.config(config());
    let server = start(app);
    let body = bytes(1 << 20);
    let mut stream = send(server.port(), &put("/up/a", &format!("Content-Length: {}\r\n", body.len())));
    stream.write_all(&body).unwrap();
    assert_eq!(read_answer(&mut stream).1, "1048576");
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    assert!(h2_send(&mut client, 1, &body));
    assert_eq!(client.answers(&[1]).0[0].body, b"1048576");
    server.stop();
}

#[test]
fn a_client_that_stops_sending_is_answered_408_after_a_wait_and_not_after_the_whole() {
    let (app, seen) = app(ServerConfig { body_timeout: Duration::from_millis(500), ..config() });
    let server = start(app);
    // Six waits of 200 ms, and a sink that takes 700 ms with each piece, are longer than 500 ms together.
    let mut stream = send(server.port(), &put("/up/a", "Content-Length: 6\r\n"));
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    for (at, byte) in b"abcdef".iter().enumerate() {
        thread::sleep(Duration::from_millis(200));
        stream.write_all(&[*byte]).unwrap();
        client.data(1, &[*byte], at == 5);
    }
    assert_eq!(read_answer(&mut stream).1, answer_to(b"abcdef"));
    assert_eq!(client.answers(&[1]).0[0].body, answer_to(b"abcdef").as_bytes());
    let mut stream = send(server.port(), &format!("{}abc", put("/up/a", "Content-Length: 6\r\nX-Do: sleep\r\n")));
    h2_put(&mut client, 3, "/up/a", &[("x-do", "sleep")]);
    client.data(3, b"abc", false);
    thread::sleep(Duration::from_millis(900));
    stream.write_all(b"def").unwrap();
    client.data(3, b"def", true);
    assert_eq!(read_answer(&mut stream).1, answer_to(b"abcdef"));
    assert_eq!(client.answers(&[3]).0[0].body, answer_to(b"abcdef").as_bytes());
    // One wait of longer ends it, and the sink goes on a worker.
    let (finished, dropped) = (seen.finished.load(Ordering::SeqCst), seen.dropped());
    let mut stream = send(server.port(), &format!("{}abc", put("/up/a", "Content-Length: 6\r\n")));
    h2_put(&mut client, 5, "/up/a", &[]);
    client.data(5, b"abc", false);
    let (head, text) = read_answer(&mut stream);
    assert!(head.starts_with("HTTP/1.1 408 ") && head.contains("Connection: close"), "{}", head);
    assert_eq!(text, "Request Timeout");
    assert_eq!(client.answers(&[5]).0[0].status, "408");
    assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped()), (finished, dropped + 2));
    assert!(seen.droppers.lock().unwrap().iter().all(|name| name.starts_with("keratine-worker-")));
    server.stop();
}

#[test]
fn a_server_that_stops_lets_an_upload_end_and_cuts_it_after_stop_timeout() {
    for ends in [true, false] {
        let timeout = if ends { 5000 } else { 300 };
        let (app, seen) = app(ServerConfig { stop_timeout: Duration::from_millis(timeout), ..config() });
        let server = start(app);
        let port = server.port();
        let mut stream = send(port, &format!("{}abc", put("/up/a", "Content-Length: 6\r\n")));
        let mut client = H2Client::connect(port, &[]);
        h2_put(&mut client, 1, "/up/a", &[]);
        client.data(1, b"abc", false);
        wait_for("both have begun", || seen.bytes() == 6);
        // One more whose sink isn't ready, where nothing is read.
        let mut held = None;
        if !ends {
            seen.is_slow.store(true, Ordering::SeqCst);
            held = Some(send(port, &format!("{}abc", put("/up/a", "Content-Length: 6\r\n"))));
            wait_for("it is held", || seen.waker.lock().unwrap().is_some());
        }
        let stopping = thread::spawn(move || server.stop());
        if ends {
            thread::sleep(Duration::from_millis(100));
            stream.write_all(b"def").unwrap();
            client.data(1, b"def", true);
            let (head, text) = read_answer(&mut stream);
            assert!(head.contains("Connection: close"), "{}", head);
            assert_eq!(text, answer_to(b"abcdef"));
            assert_eq!(client.answers(&[1]).0[0].body, answer_to(b"abcdef").as_bytes());
            assert_eq!(stopping.join().unwrap().cut, 0);
        } else {
            assert_eq!(stopping.join().unwrap().cut, 3);
            // By the time that `stop` returns, none is left.
            assert_eq!((seen.finished.load(Ordering::SeqCst), seen.dropped()), (0, 3));
        }
        drop(held);
    }
}

#[test]
fn an_upload_takes_a_windows_room_and_is_refused_at_its_head_without() {
    // Room for one of any length and a little more.
    let (app, seen) = app(ServerConfig { max_buffered_bytes: 70_000, ..config() });
    let server = start(app);
    let shared = server.shared();
    let mut first = send(server.port(), &format!("{}5\r\nabc", put("/up/a", "Transfer-Encoding: chunked\r\n")));
    wait_for("it has begun", || seen.bytes() == 3);
    assert_eq!(shared.budget.held(), 65_536);
    let mut second = send(server.port(), &put("/up/a", "Content-Length: 5000\r\n"));
    let (head, _) = read_answer(&mut second);
    assert!(head.starts_with("HTTP/1.1 503 ") && head.contains("Retry-After: 1"), "{}", head);
    let mut client = H2Client::connect(server.port(), &[]);
    h2_put(&mut client, 1, "/up/a", &[]);
    assert_eq!(client.answers(&[1]).0[0].status, "503");
    // A shorter one has room beside it.
    let mut third = send(server.port(), &format!("{}{}", put("/up/a", "Content-Length: 3000\r\n"), "x".repeat(3000)));
    assert!(read_answer(&mut third).1.starts_with("3000 "));
    first.write_all(b"de\r\n0\r\n\r\n").unwrap();
    assert_eq!(read_answer(&mut first).1, answer_to(b"abcde"));
    wait_for("no room is held", || shared.budget.held() == 0);
    server.stop();
}

/// A client whose SETTINGS acknowledgement comes late, which is what a long way looks like to the server.
fn far_client(port: u16) -> H2Client {
    let mut client = H2Client::connect(port, &[]);
    let (first, _) = client.frame().expect("the server's SETTINGS");
    assert_eq!(first.kind, kera_h2::frame::SETTINGS);
    // Long, so that a busy machine still takes half a window within two of it.
    thread::sleep(Duration::from_secs(1));
    let mut out = Vec::new();
    kera_h2::write::settings(&mut out, true, &[]);
    client.send(&out);
    client
}

#[test]
fn a_far_uploads_window_grows_and_a_sink_that_stops_leaves_no_more_than_the_budget_counts() {
    const BUDGET: usize = 4 << 20;
    let (app, seen) = app(ServerConfig { max_buffered_bytes: BUDGET, ..config() });
    let server = start(app);
    let shared = server.shared();
    let mut client = far_client(server.port());
    h2_put(&mut client, 1, "/up/a", &[]);
    let body = bytes(LIMIT as usize);
    let (mut window, mut whole, mut sent) = (65_535usize, 65_535usize, 0);
    let mut largest = 0;
    // The sink keeps up for the first half, and then stops; the client goes on for as long as it may.
    client.stream.set_read_timeout(Some(Duration::from_millis(1000))).unwrap();
    loop {
        if sent >= body.len() / 2 {
            seen.is_slow.store(true, Ordering::SeqCst);
        }
        let count = window.min(whole).min(16_384).min(body.len() - 1 - sent);
        if count == 0 {
            // Nothing comes once the sink has stopped and has all that it takes.
            let Some((header, payload)) = client.frame() else { break };
            if header.kind == kera_h2::frame::WINDOW_UPDATE {
                let more = kera_h2::frame::window_update(&payload).unwrap() as usize;
                if header.stream == 0 { whole += more } else { window += more }
            }
            largest = largest.max(window);
            continue;
        }
        client.data(1, &body[sent..sent + count], false);
        sent += count;
        window -= count;
        whole -= count;
        assert!(shared.budget.held() <= BUDGET / 2);
    }
    // What the sink hasn't taken is in the server, more than the first window, and the budget counts all of it.
    let left = sent - seen.bytes();
    assert!(sent < body.len() - 1 && largest > 4 * 65_535, "sent {}, at most {} at once", sent, largest);
    assert!(left > 4 * 65_535 && left <= shared.budget.held(), "{} left, {} counted", left, shared.budget.held());
    // The other half of the budget is there for other bodies.
    let mut other = send(server.port(), &format!("{}5\r\nabcde\r\n0\r\n\r\n", put("/up/refused", "Transfer-Encoding: chunked\r\n")));
    assert!(read_answer(&mut other).0.starts_with("HTTP/1.1 403 "));
    // Once the sink is ready the upload goes on, and nothing was lost.
    client.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    seen.is_slow.store(false, Ordering::SeqCst);
    seen.wake();
    while sent < body.len() {
        let count = window.min(whole).min(16_384).min(body.len() - sent);
        if count == 0 {
            let (header, payload) = client.frame().expect("a frame");
            if header.kind == kera_h2::frame::WINDOW_UPDATE {
                let more = kera_h2::frame::window_update(&payload).unwrap() as usize;
                if header.stream == 0 { whole += more } else { window += more }
            }
            continue;
        }
        client.data(1, &body[sent..sent + count], sent + count == body.len());
        sent += count;
        window -= count;
        whole -= count;
    }
    assert_eq!(client.answers(&[1]).0[0].body, answer_to(&body).as_bytes());
    assert!(seen.longest.load(Ordering::SeqCst) <= 65_535);
    wait_for("no room is held", || shared.budget.held() == 0);
    server.stop();
}

/// Four bodies at once that are taken whole, whose client sends the youngest first and as much as the windows allow.
#[test]
fn whole_bodies_at_once_over_http2_hold_no_more_than_the_budget_counts() {
    const LONG: usize = 1 << 20;
    let (mut app, _) = app(config());
    app.config(ServerConfig { max_body_bytes: LONG, max_buffered_bytes: 5 * LONG, ..config() });
    let server = start(app);
    let shared = server.shared();
    let mut client = H2Client::connect(server.port(), &[]);
    let ids = [1u32, 3, 5, 7];
    let mut left = [LONG; 4];
    let mut windows = [65_535usize; 4];
    let mut whole = 65_535usize;
    for id in ids {
        h2_put(&mut client, id, "/whole", &[("content-length", &LONG.to_string())]);
    }
    let mut most = 0;
    let mut has_first_come = false;
    // What answers a body that has come while others still do, to be read behind the last.
    let mut answered = Vec::new();
    client.stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    loop {
        // The first sends nothing until the others can't go on.
        let from = if has_first_come { 0 } else { 1 };
        let next = (from..4).rev().find(|&at| left[at] > 0 && windows[at] > 0);
        let Some(at) = next.filter(|_| whole > 0) else {
            if left.iter().all(|&left| left == 0) {
                break;
            }
            let Some((header, payload)) = client.frame() else {
                assert!(!has_first_come, "{:?} left, {:?} open", left, windows);
                // The budget counts all four from their heads, and the silent one has its first window alone.
                assert_eq!((windows[0], shared.budget.held()), (65_535, 4 * LONG));
                most = 4 * LONG - left.iter().sum::<usize>();
                has_first_come = true;
                client.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                continue;
            };
            if header.kind == kera_h2::frame::WINDOW_UPDATE {
                let more = kera_h2::frame::window_update(&payload).unwrap() as usize;
                match ids.iter().position(|&id| id == header.stream) {
                    Some(at) => windows[at] += more,
                    None => whole += more,
                }
            } else if header.stream != 0 {
                answered.push((header, payload));
            }
            continue;
        };
        let count = windows[at].min(whole).min(16_384).min(left[at]);
        left[at] -= count;
        client.data(ids[at], &vec![7u8; count], left[at] == 0);
        windows[at] -= count;
        whole -= count;
    }
    // Beside the silent one the others sent what the connection holds, `max_body_bytes` and a window each.
    assert!(most > LONG / 2 && most <= LONG + 3 * 65_535, "{} came", most);
    for (header, payload) in answered.into_iter().rev() {
        client.unread(header, &payload);
    }
    for answer in client.answers(&ids).0 {
        assert_eq!((answer.status.as_str(), answer.body), ("200", LONG.to_string().into_bytes()));
    }
    wait_for("no room is held", || shared.budget.held() == 0);
    server.stop();
}

/// An observer that keeps the request's path by its thread, as one that traces does, and notes what it hears there.
#[derive(Clone, Default)]
struct Following {
    heard: Arc<Mutex<Vec<String>>>,
    /// The path that each thread is at, by the thread's name.
    at: Arc<Mutex<Vec<(String, String)>>>,
}

impl Following {
    fn note(&self, what: &str) {
        let here = Following::here();
        let path = self.at.lock().unwrap().iter().find(|(thread, _)| *thread == here).map(|(_, path)| path.clone());
        self.heard.lock().unwrap().push(format!("{} {}", what, path.unwrap_or_else(|| String::from("nothing"))));
    }

    fn here() -> String {
        String::from(thread::current().name().unwrap_or_default())
    }

    fn arrive(&self, path: &str) {
        self.at.lock().unwrap().push((Following::here(), String::from(path)));
    }

    fn leave(&self) -> Option<String> {
        let here = Following::here();
        let mut at = self.at.lock().unwrap();
        let place = at.iter().position(|(thread, _)| *thread == here)?;
        Some(at.remove(place).1)
    }

    fn heard(&self) -> Vec<String> {
        self.heard.lock().unwrap().clone()
    }
}

impl RequestObserver for Following {
    fn started(&self, request: &Request) {
        self.arrive(request.path());
    }

    fn finished(&self, _: &Request, outcome: &Outcome<'_>) {
        self.note(&format!("finished {} {}", outcome.response.status().code(), outcome.route.unwrap_or("no route")));
        self.leave();
    }

    fn set_aside(&self) -> Option<Box<dyn Any + Send>> {
        Some(Box::new(self.leave()?))
    }

    fn take_up(&self, kept: Box<dyn Any + Send>) {
        self.arrive(kept.downcast_ref::<String>().expect("its own"));
    }

    fn refused(&self, refused: &Refused<'_>) {
        self.note(&format!("refused {}", refused.status.code()));
    }
}

#[test]
fn an_observer_follows_an_upload_from_thread_to_thread() {
    let observer = Following::default();
    let (mine, theirs) = (observer.clone(), observer.clone());
    let mut app = App::new();
    app.observe(observer.clone());
    app.after(move |_: &Request, response: Response| {
        theirs.note("after");
        response
    });
    app.upload(Method::Put, "/up/{name}", 10, move |_: &Request| {
        let (pieces, end) = (mine.clone(), mine.clone());
        let piece = move |_: &mut (), _: &[u8]| {
            pieces.note("piece");
            Ok(())
        };
        Ok(Upload::fold((), piece, move |_| {
            end.note("end");
            Ok(Response::no_content())
        }))
    });
    app.config(ServerConfig { workers: 4, body_timeout: Duration::from_millis(300), ..config() });
    let server = start(app);
    // Two at once, so that each goes from worker to worker, and none sees the other's.
    let mut streams: Vec<TcpStream> = ["a", "b"].iter().map(|name| send(server.port(), &put(&format!("/up/{}", name), "Content-Length: 3\r\n"))).collect();
    for _ in 0..3 {
        for stream in &mut streams {
            stream.write_all(b"x").unwrap();
        }
        thread::sleep(Duration::from_millis(50));
    }
    for stream in &mut streams {
        read_answer(stream);
    }
    let heard = observer.heard();
    for name in ["/up/a", "/up/b"] {
        let mine: Vec<&str> = heard.iter().filter_map(|line| line.strip_suffix(name)).collect();
        assert_eq!(mine, ["piece ", "piece ", "piece ", "end ", "after ", "finished 204 /up/{name} "]);
    }
    assert_eq!(heard.len(), 12);
    // One that times out or passes its limit once its handler has begun is finished, and not refused; one that leaves is
    // neither.
    observer.heard.lock().unwrap().clear();
    let mut late = send(server.port(), &format!("{}x", put("/up/late", "Content-Length: 3\r\n")));
    assert!(read_answer(&mut late).0.starts_with("HTTP/1.1 408 "));
    let mut long = send(server.port(), &format!("{}b\r\n", put("/up/long", "Transfer-Encoding: chunked\r\n")));
    assert!(read_answer(&mut long).0.starts_with("HTTP/1.1 413 "));
    let gone = send(server.port(), &format!("{}x", put("/up/gone", "Content-Length: 3\r\n")));
    wait_for("it has begun", || observer.heard().iter().any(|line| line == "piece /up/gone"));
    drop(gone);
    let mut refused = send(server.port(), &put("/up/a", "Content-Length: 11\r\n"));
    assert!(read_answer(&mut refused).0.starts_with("HTTP/1.1 413 "));
    let expected = [
        "piece /up/late",
        "after /up/late",
        "finished 408 /up/{name} /up/late",
        "after /up/long",
        "finished 413 /up/{name} /up/long",
        "piece /up/gone",
        "refused 413 nothing",
    ];
    assert_eq!(observer.heard(), expected);
    server.stop();
}

#[test]
fn a_test_gives_an_upload_its_body_without_a_server() {
    let (app, seen) = app(config());
    let body = bytes(200_000);
    let response = app.handle(Request::new(Method::Put, "/up/a").with_body(body.clone()));
    assert_eq!(response.body_text(), answer_to(&body));
    assert!(seen.longest.load(Ordering::SeqCst) <= 64 * 1024);
    let request = Request::new(Method::Put, "/up/a").with_header("X-Do", "fail").with_body("abc");
    assert_eq!(app.handle(request).status(), Status::BAD_REQUEST);
    assert_eq!(app.handle(Request::new(Method::Put, "/up/refused").with_body("abc")).status(), Status::FORBIDDEN);
    assert_eq!(app.handle(Request::new(Method::Put, "/whole").with_body("abc")).body_text(), "3");
    assert_eq!(app.handle(Request::new(Method::Get, "/up/a")).status(), Status::METHOD_NOT_ALLOWED);
    assert_eq!((seen.begun.load(Ordering::SeqCst), seen.dropped()), (3, 2));
}

/// Says what `/form` found: each text, and each file with the sum of its bytes.
#[derive(Default)]
struct Told {
    lines: String,
    count: usize,
    sum: u64,
}

fn tell(told: &mut Told, found: FormPiece) -> Result<(), HttpError> {
    match found {
        FormPiece::Text(text) => told.lines.push_str(&format!("{}={}\n", text.name(), text.text().unwrap_or("?"))),
        FormPiece::File(file) if file.filename() == "bad" => return Err(HttpError::forbidden("not that file")),
        FormPiece::File(file) => told.lines.push_str(&format!("{}: {} {:?} ", file.name(), file.filename(), file.content_type())),
        FormPiece::Content(bytes) => {
            told.sum = sum(told.sum, told.count, bytes);
            told.count += bytes.len();
        }
        FormPiece::End => {
            told.lines.push_str(&format!("{} {}\n", told.count, told.sum));
            (told.count, told.sum) = (0, 0);
        }
    }
    Ok(())
}

fn form_app() -> App {
    let mut app = App::new();
    app.upload(Method::Post, "/form", LIMIT, |req: &Request| Upload::form(req, Told::default(), tell, |told| Ok(Response::text(told.lines))));
    app.config(ServerConfig { max_body_bytes: 100, ..config() });
    app
}

#[test]
fn a_form_with_a_file_longer_than_any_body_is_read_as_it_comes() {
    let (one, two) = (bytes(3 << 20), bytes(70_000));
    let form = Form::new()
        .with_text("title", "고양이")
        .with_file("photo", "a \"cat\".png", "image/png", one.clone())
        .with_file("photo", "", "", Vec::new())
        .with_file("more", "b", "", two.clone())
        .with_text("last", "");
    let expected = format!(
        "title=고양이\nphoto: a \"cat\".png Some(\"image/png\") {}\nphoto:  None 0 0\nmore: b None {}\nlast=\n",
        answer_to(&one), answer_to(&two)
    );
    assert_eq!(form_app().handle(Request::new(Method::Post, "/form").with_multipart(&form)).body_text(), expected);

    let server = start(form_app());
    let (content_type, body) = form.encode();
    let head = format!("POST /form HTTP/1.1\r\nHost: x\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n", content_type, body.len());
    let mut stream = send(server.port(), &head);
    stream.write_all(&body).unwrap();
    let (head, text) = read_answer(&mut stream);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{}", head);
    assert_eq!(text, expected);
    server.stop();
}

#[test]
fn what_is_no_form_is_a_400_that_says_why_as_it_comes() {
    let app = form_app();
    let answer = |req: Request| {
        let response = app.handle(req);
        (response.status(), String::from(response.body_text()))
    };
    // Before the body has come.
    let (status, text) = answer(Request::new(Method::Post, "/form").with_form(&[("a", "b")]));
    assert_eq!((status, text.as_str()), (Status::BAD_REQUEST, "the body is not a multipart form: the content type is not multipart/form-data"));
    let of = |body: &str| Request::new(Method::Post, "/form").with_header("Content-Type", "multipart/form-data; boundary=b").with_body(body);
    for (body, expected) in [
        ("", "the body is not a multipart form: the body does not have its boundary"),
        ("--b\r\nX: y\r\n\r\ntext", "the body is not a multipart form: part 1: there is no Content-Disposition of form-data"),
        (
            "--b\r\nContent-Disposition: form-data; name=a; filename=c\r\n\r\ntext",
            "the body is not a multipart form: part 1: the body ends before its closing boundary",
        ),
    ] {
        assert_eq!(answer(of(body)), (Status::BAD_REQUEST, String::from(expected)));
    }
    // The handler's own error.
    let bad = Form::new().with_file("a", "bad", "", bytes(200_000));
    assert_eq!(answer(Request::new(Method::Post, "/form").with_multipart(&bad)), (Status::FORBIDDEN, String::from("not that file")));
}

#[test]
fn the_buffers_of_an_uploads_pieces_serve_the_next_ones() {
    // An eighth of this is 128 buffers, and a window grows to 64 pieces at most.
    let (app, _) = app(ServerConfig { max_buffered_bytes: 64 << 20, ..config() });
    let server = start(app);
    let shared = server.shared();
    let body = bytes(3 << 20);
    for _ in 0..3 {
        let mut client = H2Client::connect(server.port(), &[]);
        h2_put(&mut client, 1, "/up/a", &[]);
        assert!(h2_send(&mut client, 1, &body));
        assert_eq!(client.answers(&[1]).0[0].body, answer_to(&body).as_bytes());
        // The three have 144 pieces and more, and each no more buffers than its window and the pieces in hand need.
        let kept = shared.budget.kept_buffers();
        assert!((1..=100).contains(&kept), "{} are kept", kept);
    }
    server.stop();
}

#[test]
fn the_budget_keeps_no_more_buffers_than_it_says() {
    use kera_h2::Room;
    let (app, _) = app(ServerConfig { max_buffered_bytes: 32 << 20, ..config() });
    let server = start(app);
    let budget = &server.shared().budget;
    let buffers: Vec<Vec<u8>> = (0..70).map(|_| budget.buffer(65_535)).collect();
    assert!(buffers.iter().all(|buffer| buffer.is_empty() && buffer.capacity() == 65_536));
    for mut buffer in buffers {
        buffer.push(1);
        budget.take_back(buffer);
    }
    assert_eq!(budget.kept_buffers(), 64);
    // One that comes again is empty, and one of another size isn't kept.
    assert!(budget.buffer(65_535).is_empty());
    budget.take_back(Vec::with_capacity(100));
    assert_eq!((budget.kept_buffers(), budget.buffer(70_000).capacity()), (63, 70_000));
    assert_eq!(budget.kept_buffers(), 63);
    server.stop();
}
