//! HTTP/2 with prior knowledge against a server on the loopback, with frames written by hand from RFC 9113's text.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::frame::{self, FrameHeader};
use kera_h2::{write, ErrorCode, Field};
use kera_hpack::{Decoder, Encoder};

use crate::*;

/// A client that speaks HTTP/2 frame by frame over one connection.
struct H2Client {
    stream: TcpStream,
    buffer: Vec<u8>,
    encoder: Encoder,
    decoder: Decoder,
}

/// What came back on one stream.
#[derive(Default, Debug)]
struct Answer {
    status: String,
    fields: Vec<Field>,
    body: Vec<u8>,
    ended: bool,
    reset: Option<u32>,
}

impl Answer {
    fn field(&self, name: &str) -> Option<String> {
        self.fields.iter().find(|field| field.name == name.as_bytes()).map(|field| String::from_utf8_lossy(&field.value).to_string())
    }
}

impl H2Client {
    /// Connects, and sends the preface and SETTINGS with `entries`.
    fn connect(port: u16, entries: &[(u16, u32)]) -> H2Client {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut client = H2Client { stream, buffer: Vec::new(), encoder: Encoder::new(), decoder: Decoder::new() };
        let mut out = kera_h2::PREFACE.to_vec();
        write::settings(&mut out, false, entries);
        client.send(&out);
        client
    }

    fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    fn headers(&mut self, id: u32, fields: &[(&str, &str)], end_stream: bool) {
        let fields: Vec<Field> = fields.iter().map(|(name, value)| Field::new(name, value)).collect();
        let mut block = Vec::new();
        self.encoder.encode(&fields, &mut block);
        let mut out = Vec::new();
        write::headers(&mut out, id, &block, end_stream, 16384);
        self.send(&out);
    }

    fn get(&mut self, id: u32, path: &str) {
        self.headers(id, &[(":method", "GET"), (":scheme", "http"), (":authority", "localhost"), (":path", path)], true);
    }

    fn data(&mut self, id: u32, bytes: &[u8], end_stream: bool) {
        let mut out = Vec::new();
        write::data(&mut out, id, bytes, end_stream);
        self.send(&out);
    }

    /// The next frame, or `None` once the server has closed.
    fn frame(&mut self) -> Option<(FrameHeader, Vec<u8>)> {
        loop {
            if let Ok(Some(found)) = frame::split_frame(&self.buffer, 1 << 24) {
                let found = (found.header, found.payload.to_vec());
                self.buffer.drain(..9 + found.0.length as usize);
                return Some(found);
            }
            let mut chunk = [0u8; 16384];
            match self.stream.read(&mut chunk) {
                Ok(0) | Err(_) => return None,
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
            }
        }
    }

    /// Reads frames until each of `ids` has ended or been reset, acknowledging SETTINGS and giving the windows back,
    /// and gives what came on each, with the GOAWAY's code if one came; it stops early only if the server closes.
    fn answers(&mut self, ids: &[u32]) -> (Vec<Answer>, Option<u32>) {
        let mut answers: Vec<Answer> = ids.iter().map(|_| Answer::default()).collect();
        let mut goaway = None;
        while answers.iter().any(|answer| !answer.ended && answer.reset.is_none()) {
            let Some((header, payload)) = self.frame() else { break };
            let at = ids.iter().position(|&id| id == header.stream);
            match header.kind {
                frame::SETTINGS if header.flags & frame::ACK == 0 => {
                    let mut out = Vec::new();
                    write::settings(&mut out, true, &[]);
                    self.send(&out);
                }
                frame::HEADERS => {
                    let fields = self.decoder.decode(&payload).unwrap();
                    if let Some(at) = at {
                        let answer = &mut answers[at];
                        for field in fields {
                            if field.name == b":status" {
                                answer.status = String::from_utf8_lossy(&field.value).to_string();
                            } else {
                                answer.fields.push(field);
                            }
                        }
                        answer.ended |= header.flags & frame::END_STREAM != 0;
                    }
                }
                frame::DATA => {
                    if let Some(at) = at {
                        answers[at].body.extend_from_slice(&payload);
                        answers[at].ended |= header.flags & frame::END_STREAM != 0;
                    }
                    if !payload.is_empty() {
                        let mut out = Vec::new();
                        write::window_update(&mut out, 0, payload.len() as u32);
                        write::window_update(&mut out, header.stream, payload.len() as u32);
                        self.send(&out);
                    }
                }
                frame::RST_STREAM => {
                    if let Some(at) = at {
                        answers[at].reset = Some(frame::rst_stream(&payload).unwrap());
                    }
                }
                frame::GOAWAY => goaway = Some(frame::goaway(&payload).unwrap().code),
                _ => {}
            }
        }
        (answers, goaway)
    }

    /// Reads until the server closes, and gives the code of its GOAWAY, if one came.
    fn goaway(&mut self) -> Option<u32> {
        let mut code = None;
        while let Some((header, payload)) = self.frame() {
            if header.kind == frame::GOAWAY {
                code = Some(frame::goaway(&payload).unwrap().code);
            }
        }
        code
    }
}

fn h2_app(config: ServerConfig) -> Server {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| {
        let host = req.header("Host").unwrap_or("-").to_string();
        let cookie = req.cookie("b").unwrap_or_default();
        Ok(Response::text(format!("Hello, {} at {}{}", req.path_param("name")?, host, cookie)).with_header("X-Mixed-Case", "yes"))
    });
    app.post("/echo", |req: &Request| Ok(Response::bytes("application/octet-stream", req.body().to_vec())));
    app.get("/slow", |_: &Request| {
        thread::sleep(Duration::from_millis(300));
        Ok(Response::text("slow"))
    });
    app.get("/large", |_: &Request| Ok(Response::bytes("application/octet-stream", vec![b'x'; 200_000])));
    app.config(ServerConfig { http2: true, ..config });
    app.start_at("127.0.0.1:0").unwrap()
}

fn quick() -> ServerConfig {
    ServerConfig { workers: 4, ..ServerConfig::default() }
}

#[test]
fn answers_a_request_as_http1_does() {
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    client.headers(1, &[(":method", "GET"), (":scheme", "http"), (":authority", "localhost"), (":path", "/hello/h2"), ("cookie", "a=1"), ("cookie", "b=2")], true);
    let (answers, goaway) = client.answers(&[1]);
    assert_eq!(goaway, None);
    let answer = &answers[0];
    assert_eq!(answer.status, "200");
    // `:authority` reaches the handler as `Host`, and the cookie fields are one again.
    assert_eq!(answer.body, b"Hello, h2 at localhost2");
    assert!(answer.ended);
    assert_eq!(answer.field("x-mixed-case").as_deref(), Some("yes"));
    assert_eq!(answer.field("content-length").as_deref(), Some("23"));
    assert!(answer.field("date").is_some());
    assert!(answer.fields.iter().all(|field| !field.name.iter().any(|byte| byte.is_ascii_uppercase())));

    // A HEAD has the length and no body; a POST's body reaches the handler.
    client.headers(3, &[(":method", "HEAD"), (":scheme", "http"), (":authority", "x"), (":path", "/hello/h")], true);
    client.headers(5, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/echo"), ("content-length", "6")], false);
    client.data(5, b"abc", false);
    client.data(5, b"def", true);
    let (answers, _) = client.answers(&[3, 5]);
    assert_eq!((answers[0].status.as_str(), answers[0].body.len()), ("200", 0));
    assert_eq!(answers[0].field("content-length").as_deref(), Some("13"));
    assert_eq!(answers[1].body, b"abcdef");
    server.stop();
}

#[test]
fn answers_several_streams_of_one_connection_at_once() {
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    let started = Instant::now();
    for id in [1, 3, 5, 7] {
        client.get(id, "/slow");
    }
    client.get(9, "/large");
    let (answers, goaway) = client.answers(&[1, 3, 5, 7, 9]);
    let elapsed = started.elapsed();
    assert_eq!(goaway, None);
    for answer in &answers[..4] {
        assert_eq!((answer.status.as_str(), answer.body.as_slice()), ("200", &b"slow"[..]));
    }
    // 200,000 bytes, past the stream's first window of 65,535, as the client gave the window back.
    assert_eq!(answers[4].body.len(), 200_000);
    // Four handlers of 300 ms each, on four workers at once.
    assert!(elapsed < Duration::from_millis(900), "took {:?}", elapsed);
    server.stop();
}

#[test]
fn http1_is_served_as_before_beside_http2() {
    let server = h2_app(quick());
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    // Sent a byte at a time, so that the server sees a start that could be the preface's, and then isn't.
    for byte in b"GET /hello/one HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n" {
        stream.write_all(&[*byte]).unwrap();
    }
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with("Hello, one at x"), "{}", reply);

    // `PRI` is a method that HTTP/1.1 doesn't have.
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream.write_all(b"PRI /x HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 501 "), "{}", reply);
    server.stop();

    // With HTTP/2 off, the preface is a request line of a version that the server doesn't speak.
    let mut app = App::new();
    app.get("/", |_: &Request| Ok(Response::text("ok")));
    let server = app.start_at("127.0.0.1:0").unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream.write_all(kera_h2::PREFACE).unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    assert!(reply.starts_with("HTTP/1.1 505 "), "{}", reply);
    server.stop();
}

#[test]
fn refuses_what_http1_refuses() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut app = App::new();
    app.post("/echo", |req: &Request| Ok(Response::bytes("application/octet-stream", req.body().to_vec())));
    app.observe(Seen { seen: seen.clone() });
    app.config(ServerConfig { http2: true, max_body_bytes: 10, ..quick() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let mut client = H2Client::connect(server.port(), &[]);
    // A field of HTTP/1.1's connections, and a name in upper case: malformed, so the stream is reset (8.1.1).
    client.headers(1, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/"), ("transfer-encoding", "chunked")], true);
    client.headers(3, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/"), ("Host", "x")], true);
    // A method that no route can name, and no host at all.
    client.headers(5, &[(":method", "BREW"), (":scheme", "http"), (":authority", "x"), (":path", "/")], true);
    client.headers(7, &[(":method", "GET"), (":scheme", "http"), (":path", "/")], true);
    // A body longer than the limit.
    client.headers(9, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/echo"), ("content-length", "11")], false);
    let (answers, goaway) = client.answers(&[1, 3, 5, 7, 9]);
    assert_eq!(goaway, None);
    assert_eq!(answers[0].reset, Some(ErrorCode::PROTOCOL_ERROR.0));
    assert_eq!(answers[1].reset, Some(ErrorCode::PROTOCOL_ERROR.0));
    assert_eq!(answers[2].status, "501");
    assert_eq!(answers[3].status, "400");
    assert_eq!(answers[4].status, "413");
    server.stop();
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, vec!["refused 400 GET /", "refused 413 POST /echo", "refused 501 - -"]);
}

struct Seen {
    seen: Arc<Mutex<Vec<String>>>,
}

impl RequestObserver for Seen {
    fn finished(&self, _request: &Request, _outcome: &Outcome<'_>) {}

    fn refused(&self, refused: &Refused<'_>) {
        let method = refused.method.map(|method| method.as_str().to_string()).unwrap_or_else(|| "-".to_string());
        self.seen.lock().unwrap().push(format!("refused {} {} {}", refused.status.code(), method, refused.target.unwrap_or("-")));
    }
}

#[test]
fn rapid_reset_ends_the_connection_and_bounds_the_handlers() {
    // CVE-2023-44487: streams opened and reset at once, against handlers that take a while.
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let ran = Arc::new(AtomicUsize::new(0));
    let mut app = App::new();
    let (now_running, most_running, all) = (running.clone(), most.clone(), ran.clone());
    app.get("/work", move |_: &Request| {
        let now = now_running.fetch_add(1, Ordering::SeqCst) + 1;
        most_running.fetch_max(now, Ordering::SeqCst);
        all.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(50));
        now_running.fetch_sub(1, Ordering::SeqCst);
        Ok(Response::text("done"))
    });
    app.config(ServerConfig { http2: true, workers: 8, max_concurrent_streams: 4, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let mut client = H2Client::connect(server.port(), &[]);
    let mut out = Vec::new();
    for i in 0..2000u32 {
        let id = 2 * i + 1;
        let fields = vec![Field::new(":method", "GET"), Field::new(":scheme", "http"), Field::new(":authority", "x"), Field::new(":path", "/work")];
        let mut block = Vec::new();
        client.encoder.encode(&fields, &mut block);
        write::headers(&mut out, id, &block, true, 16384);
        write::rst_stream(&mut out, id, ErrorCode::CANCEL.0);
    }
    // The server may close before it has read all of it.
    let _ = client.stream.write_all(&out);
    assert_eq!(client.goaway(), Some(ErrorCode::ENHANCE_YOUR_CALM.0));
    thread::sleep(Duration::from_millis(200));
    assert!(most.load(Ordering::SeqCst) <= 4, "{} handlers at once", most.load(Ordering::SeqCst));
    assert!(ran.load(Ordering::SeqCst) <= 110, "{} handlers ran", ran.load(Ordering::SeqCst));
    server.stop();
}

#[test]
fn a_client_that_never_reads_is_let_go() {
    // Its streams' windows are 0, so no response can go; each is reset once write_timeout has passed.
    let config = ServerConfig { write_timeout: Duration::from_millis(300), ..quick() };
    let server = h2_app(config);
    let mut client = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0)]);
    client.get(1, "/large");
    client.get(3, "/large");
    let started = Instant::now();
    let (answers, _) = client.answers(&[1, 3]);
    assert_eq!(answers[0].reset, Some(ErrorCode::CANCEL.0));
    assert_eq!(answers[1].reset, Some(ErrorCode::CANCEL.0));
    assert!(answers[0].body.is_empty());
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    // And the connection still serves.
    client.get(5, "/hello/again");
    let mut out = Vec::new();
    write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 65535)]);
    client.send(&out);
    let (answers, _) = client.answers(&[5]);
    assert_eq!(answers[0].status, "200");
    server.stop();
}

#[test]
fn an_idle_connection_and_a_stopping_server_say_goaway() {
    let config = ServerConfig { idle_timeout: Duration::from_millis(100), head_timeout: Duration::from_millis(100), ..quick() };
    let server = h2_app(config);
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/hello/a");
    let (answers, _) = client.answers(&[1]);
    assert_eq!(answers[0].status, "200");
    let started = Instant::now();
    assert_eq!(client.goaway(), Some(ErrorCode::NO_ERROR.0));
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    server.stop();

    // A request in hand when the server stops is answered, and GOAWAY comes.
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/slow");
    thread::sleep(Duration::from_millis(100));
    let stopping = thread::spawn(move || server.stop());
    let (answers, goaway) = client.answers(&[1]);
    stopping.join().unwrap();
    assert_eq!(goaway, Some(ErrorCode::NO_ERROR.0));
    assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), ("200", &b"slow"[..]));
}

#[test]
fn a_flood_of_pings_is_bounded() {
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    let mut out = Vec::new();
    for _ in 0..2000 {
        write::ping(&mut out, false, b"12345678");
    }
    let _ = client.stream.write_all(&out);
    assert_eq!(client.goaway(), Some(ErrorCode::ENHANCE_YOUR_CALM.0));
    server.stop();
}

#[test]
fn a_response_that_waits_for_windows_goes_on_while_the_server_stops() {
    // 200,000 bytes against the client's first window of 65,535: the rest waits for WINDOW_UPDATE.
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/large");
    thread::sleep(Duration::from_millis(200));
    let stopping = thread::spawn(move || server.stop());
    thread::sleep(Duration::from_millis(100));
    // The client gives the windows back only now, and the whole body comes, then GOAWAY.
    let (answers, goaway) = client.answers(&[1]);
    let stopped = stopping.join().unwrap();
    assert_eq!((answers[0].status.as_str(), answers[0].body.len(), answers[0].ended), ("200", 200_000, true));
    assert_eq!(goaway, Some(ErrorCode::NO_ERROR.0));
    assert_eq!(stopped.cut, 0);
}

#[test]
fn a_response_that_waits_for_windows_is_cut_at_the_deadline() {
    let server = h2_app(ServerConfig { stop_timeout: Duration::from_millis(300), ..quick() });
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/large");
    thread::sleep(Duration::from_millis(200));
    let stopped = server.stop();
    assert_eq!(stopped.cut, 1);
    assert!(stopped.took >= Duration::from_millis(300) && stopped.took < Duration::from_secs(1), "took {:?}", stopped.took);
    // What came is the first window's worth and no end, then GOAWAY and the close.
    let mut body = 0;
    let mut ended = false;
    let mut goaway = None;
    while let Some((header, payload)) = client.frame() {
        match header.kind {
            frame::DATA => {
                body += payload.len();
                ended |= header.flags & frame::END_STREAM != 0;
            }
            frame::GOAWAY => goaway = Some(frame::goaway(&payload).unwrap().code),
            _ => {}
        }
    }
    assert_eq!((body, ended, goaway), (65_535, false, Some(ErrorCode::NO_ERROR.0)));
}
