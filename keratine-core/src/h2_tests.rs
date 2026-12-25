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
pub(crate) struct H2Client {
    pub(crate) stream: TcpStream,
    buffer: Vec<u8>,
    encoder: Encoder,
    pub(crate) decoder: Decoder,
}

/// What came back on one stream.
#[derive(Default, Debug)]
pub(crate) struct Answer {
    pub(crate) status: String,
    /// The interim statuses that came before it.
    pub(crate) interim: Vec<String>,
    fields: Vec<Field>,
    pub(crate) body: Vec<u8>,
    pub(crate) ended: bool,
    pub(crate) reset: Option<u32>,
}

impl Answer {
    pub(crate) fn field(&self, name: &str) -> Option<String> {
        self.fields.iter().find(|field| field.name == name.as_bytes()).map(|field| String::from_utf8_lossy(&field.value).to_string())
    }
}

impl H2Client {
    /// Connects, and sends the preface and SETTINGS with `entries`.
    pub(crate) fn connect(port: u16, entries: &[(u16, u32)]) -> H2Client {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut client = H2Client { stream, buffer: Vec::new(), encoder: Encoder::new(), decoder: Decoder::new() };
        let mut out = kera_h2::PREFACE.to_vec();
        write::settings(&mut out, false, entries);
        client.send(&out);
        client
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    pub(crate) fn headers(&mut self, id: u32, fields: &[(&str, &str)], end_stream: bool) {
        let fields: Vec<Field> = fields.iter().map(|(name, value)| Field::new(name, value)).collect();
        self.head(id, &fields, end_stream);
    }

    pub(crate) fn head(&mut self, id: u32, fields: &[Field], end_stream: bool) {
        let mut block = Vec::new();
        self.encoder.encode(fields, &mut block);
        let mut out = Vec::new();
        write::headers(&mut out, id, &block, end_stream, 16384);
        self.send(&out);
    }

    pub(crate) fn get(&mut self, id: u32, path: &str) {
        self.headers(id, &[(":method", "GET"), (":scheme", "http"), (":authority", "localhost"), (":path", path)], true);
    }

    pub(crate) fn data(&mut self, id: u32, bytes: &[u8], end_stream: bool) {
        let mut out = Vec::new();
        write::data(&mut out, id, bytes, end_stream);
        self.send(&out);
    }

    /// The next frame, or `None` once the server has closed.
    pub(crate) fn frame(&mut self) -> Option<(FrameHeader, Vec<u8>)> {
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

    /// Puts a frame back, to be read again next.
    pub(crate) fn unread(&mut self, header: FrameHeader, payload: &[u8]) {
        let mut out = Vec::new();
        write::header(&mut out, payload.len(), header.kind, header.flags, header.stream);
        out.extend_from_slice(payload);
        out.extend_from_slice(&self.buffer);
        self.buffer = out;
    }

    /// Reads frames until at least `bytes` of the response on `id` have come, or it has ended, or the server closes:
    /// how many came, and whether it ended.
    pub(crate) fn body(&mut self, id: u32, bytes: usize) -> (usize, bool) {
        let (mut came, mut ended) = (0, false);
        while came < bytes && !ended {
            let Some((header, payload)) = self.frame() else { break };
            if header.kind == frame::DATA && header.stream == id {
                came += payload.len();
                ended = header.flags & frame::END_STREAM != 0;
            }
        }
        (came, ended)
    }

    /// Reads frames until each of `ids` has ended or been reset, acknowledging SETTINGS and giving the windows back,
    /// and gives what came on each, with the GOAWAY's code if one came; it stops early only if the server closes.
    pub(crate) fn answers(&mut self, ids: &[u32]) -> (Vec<Answer>, Option<u32>) {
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
                                let status = String::from_utf8_lossy(&field.value).to_string();
                                if status.starts_with('1') {
                                    answer.interim.push(status);
                                } else {
                                    answer.status = status;
                                }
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
                        // A server that stops may have closed behind the last of it.
                        let _ = self.stream.write_all(&out);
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
    pub(crate) fn goaway(&mut self) -> Option<u32> {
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

/// Posts `body` to `path` over HTTP/2 with prior knowledge, and gives the answer's status and body.
pub(crate) fn post(port: u16, path: &str, body: &[u8]) -> (String, Vec<u8>) {
    let mut client = H2Client::connect(port, &[]);
    client.headers(1, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", path)], false);
    client.data(1, body, true);
    let (mut answers, _) = client.answers(&[1]);
    let answer = answers.remove(0);
    (answer.status, answer.body)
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
fn a_header_that_cannot_be_sent_is_logged_by_its_name_as_over_http1() {
    use crate::tests::{left_out_app, Captured, LEFT_OUT_LINES};
    let memory = Captured::new("%level %logger %msg");
    let server = left_out_app(&memory);
    let mut client = H2Client::connect(server.port(), &[]);
    let mut ask = |id: u32, path: &str| {
        client.get(id, path);
        client.answers(&[id]).0.remove(0)
    };

    assert_eq!(ask(1, "/go/home").field("location").as_deref(), Some("https://secret.example/home"));
    let own = ask(3, "/own");
    assert_eq!(own.field("content-length").as_deref(), Some("3"));
    assert!(own.field("connection").is_none() && own.field("transfer-encoding").is_none());
    assert_eq!(memory.lines(), Vec::<String>::new());

    let redirect = ask(5, "/go/a%0D%0AX-Injected:%201");
    assert_eq!(redirect.status, "302");
    assert!(redirect.field("location").is_none() && redirect.field("x-injected").is_none());
    let two = ask(7, "/two");
    assert_eq!((two.field("x-fine").as_deref(), two.body.as_slice()), (Some("yes"), &b"two"[..]));
    assert!(two.fields.iter().all(|field| !field.value.starts_with(b"secret")));
    server.stop();
    assert_eq!(memory.lines(), LEFT_OUT_LINES);
}

#[test]
fn answers_several_streams_of_one_connection_at_once() {
    // Eight workers, of which one connection may have six.
    let server = h2_app(ServerConfig { workers: 8, ..ServerConfig::default() });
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

/// Each head that the server refuses for its method, its path, its host or its text, with `more` after its fields; the
/// status that refuses it, and what the observers hear.
fn refused_heads(more: &[(&str, &str)]) -> Vec<(Vec<Field>, &'static str, &'static str)> {
    let start = |rest: &[(&str, &str)]| -> Vec<Field> {
        [&[(":scheme", "http")], rest, more].concat().iter().map(|(name, value)| Field::new(name, value)).collect()
    };
    // The value of the field called `name`, which these heads have once, as bytes that are no UTF-8.
    let garbled = |name: &str, value: &[u8]| {
        let mut fields = start(&[(":method", "POST"), (":authority", "x"), (":path", "/echo"), ("x-note", "")]);
        for field in &mut fields {
            if field.name == name.as_bytes() {
                field.value = value.to_vec();
            }
        }
        fields
    };
    let post = |rest: &[(&str, &str)]| start(&[&[(":method", "POST")], rest].concat());
    vec![
        (start(&[(":method", "BREW"), (":authority", "x"), (":path", "/echo")]), "501", "refused 501 - -"),
        (post(&[(":authority", "x"), (":path", "*")]), "400", "refused 400 POST *"),
        (post(&[(":path", "/echo")]), "400", "refused 400 POST /echo"),
        (post(&[(":path", "/echo"), ("host", "x"), ("host", "x")]), "400", "refused 400 POST /echo"),
        (post(&[(":authority", "x"), (":path", "/echo"), ("host", "y")]), "400", "refused 400 POST /echo"),
        (garbled(":path", b"/\xff"), "400", "refused 400 POST -"),
        (garbled(":authority", b"\xff"), "400", "refused 400 POST /echo"),
        (garbled("x-note", b"\xff"), "400", "refused 400 POST /echo"),
    ]
}

/// A server that echoes and says what its observers heard of refusals.
fn echo_app(config: ServerConfig) -> (Server, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut app = App::new();
    app.post("/echo", |req: &Request| Ok(Response::bytes("application/octet-stream", req.body().to_vec())));
    app.observe(Seen { seen: seen.clone() });
    app.config(ServerConfig { http2: true, ..config });
    (app.start_at("127.0.0.1:0").unwrap(), seen)
}

/// Sends each of `heads` on a stream of its own, and holds what comes back, and what the observers heard, to what it says.
fn assert_refused(client: &mut H2Client, seen: &Mutex<Vec<String>>, heads: Vec<(Vec<Field>, &'static str, &'static str)>, end_stream: bool) {
    let ids: Vec<u32> = (0..heads.len() as u32).map(|i| 2 * i + 1).collect();
    for (id, (fields, _, _)) in ids.iter().zip(&heads) {
        client.head(*id, fields, end_stream);
    }
    let (answers, goaway) = client.answers(&ids);
    assert_eq!(goaway, None);
    for (answer, (_, status, heard)) in answers.iter().zip(&heads) {
        assert_eq!((answer.status.as_str(), answer.interim.len(), answer.ended), (*status, 0, true), "{}: {:?}", heard, answer);
    }
    let mut seen = std::mem::take(&mut *seen.lock().unwrap());
    let mut heard: Vec<String> = heads.iter().map(|(_, _, heard)| heard.to_string()).collect();
    seen.sort();
    heard.sort();
    assert_eq!(seen, heard);
}

#[test]
fn a_refused_head_with_no_body_is_answered_and_reported() {
    let (server, seen) = echo_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    assert_refused(&mut client, &seen, refused_heads(&[]), true);
    server.stop();
}

#[test]
fn a_refused_head_gets_its_refusal_and_no_100() {
    let (server, seen) = echo_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    // No body follows, as none would from a client that waits for the 100.
    assert_refused(&mut client, &seen, refused_heads(&[("content-length", "5"), ("expect", "100-continue")]), false);
    // A head that is accepted still gets its 100, on the same connection.
    let asking = [(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/echo"), ("content-length", "5"), ("expect", "100-continue")];
    client.headers(101, &asking, false);
    client.data(101, b"hello", true);
    let (answers, _) = client.answers(&[101]);
    assert_eq!((answers[0].interim.as_slice(), answers[0].status.as_str(), answers[0].body.as_slice()), (&["100".to_string()][..], "200", &b"hello"[..]));
    server.stop();
}

#[test]
fn a_refused_head_is_answered_before_its_body_and_takes_no_room() {
    let (server, seen) = echo_app(ServerConfig { max_buffered_bytes: 100, max_body_bytes: 100, ..quick() });
    let shared = server.shared();
    // Another connection's body takes all the room there is.
    let mut first = H2Client::connect(server.port(), &[]);
    first.headers(1, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/echo"), ("content-length", "100")], false);
    crate::tests::wait_until(|| shared.budget.held() == 100);
    // So a head that took any would be a 503, and one that is too long would be a 413 if its length were read first.
    for length in ["5", "101"] {
        let mut client = H2Client::connect(server.port(), &[]);
        assert_refused(&mut client, &seen, refused_heads(&[("content-length", length)]), false);
        assert_eq!(shared.budget.held(), 100);
        // What was on its way is dropped, and the connection goes on.
        client.data(1, b"hello", true);
        client.headers(101, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/echo")], true);
        assert_eq!(client.answers(&[101]).0[0].status, "200");
    }
    server.stop();
}

#[test]
fn a_host_field_comes_once() {
    let server = h2_app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    let start = [(":method", "GET"), (":scheme", "http"), (":path", "/hello/a")];
    let with = |rest: &[(&'static str, &'static str)]| [&start[..], rest].concat();
    // Two are refused even when they are the same, as over HTTP/1.1 (#124), and so are two that differ.
    client.headers(1, &with(&[("host", "x"), ("host", "x")]), true);
    client.headers(3, &with(&[(":authority", "x"), ("host", "x"), ("host", "x")]), true);
    client.headers(5, &with(&[(":authority", "x"), ("host", "x"), ("host", "y")]), true);
    // One that says what `:authority` does is served (RFC 9113, 8.3.1), and so is one alone.
    client.headers(7, &with(&[(":authority", "x"), ("host", "x")]), true);
    client.headers(9, &with(&[("host", "x")]), true);
    let (answers, goaway) = client.answers(&[1, 3, 5, 7, 9]);
    assert_eq!(goaway, None);
    let statuses: Vec<&str> = answers.iter().map(|answer| answer.status.as_str()).collect();
    assert_eq!(statuses, vec!["400", "400", "400", "200", "200"]);
    assert!(answers[3..].iter().all(|answer| answer.body == b"Hello, a at x"));
    server.stop();
}

#[test]
fn a_refused_head_gets_no_data() {
    let server = h2_app(ServerConfig { max_body_bytes: 10, body_timeout: Duration::from_millis(300), ..quick() });
    let mut client = H2Client::connect(server.port(), &[]);
    let start = [(":method", "HEAD"), (":scheme", "http"), (":authority", "x")];
    let with = |rest: &[(&'static str, &'static str)]| [&start[..], rest].concat();
    client.headers(1, &with(&[(":path", "*")]), true);
    client.headers(3, &with(&[(":path", "/hello/a"), ("host", "x"), ("host", "x")]), true);
    client.headers(5, &with(&[(":path", "/hello/a"), ("content-length", "11")]), false);
    // A body that never comes.
    client.headers(7, &with(&[(":path", "/hello/a"), ("content-length", "5")]), false);
    // The same refusal of a GET says why.
    client.get(9, "*");
    let (answers, goaway) = client.answers(&[1, 3, 5, 7, 9]);
    assert_eq!(goaway, None);
    let seen: Vec<(&str, Option<String>, &[u8], bool)> =
        answers.iter().map(|answer| (answer.status.as_str(), answer.field("content-length"), answer.body.as_slice(), answer.ended)).collect();
    let length = |text: &str| Some(text.len().to_string());
    assert_eq!(
        seen,
        vec![
            ("400", length("Bad Request"), &b""[..], true),
            ("400", length("Bad Request"), &b""[..], true),
            ("413", length(Status::PAYLOAD_TOO_LARGE.reason()), &b""[..], true),
            ("408", length(Status::REQUEST_TIMEOUT.reason()), &b""[..], true),
            ("400", length("Bad Request"), &b"Bad Request"[..], true),
        ]
    );
    server.stop();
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
    // An idle connection goes away after `idle_timeout` and `head_timeout`. The first request has as long to come, so
    // `head_timeout` leaves a client that isn't scheduled for a while the time to send it (#165).
    let config = ServerConfig { idle_timeout: Duration::from_millis(100), head_timeout: Duration::from_secs(1), ..quick() };
    let server = h2_app(config);
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/hello/a");
    let (answers, _) = client.answers(&[1]);
    assert_eq!(answers[0].status, "200");
    let started = Instant::now();
    assert_eq!(client.goaway(), Some(ErrorCode::NO_ERROR.0));
    assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
    server.stop();

    // GOAWAY comes while a request is in hand when the server stops, and the request is answered after it.
    let gate = Gate::new();
    let server = gate.app(quick());
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/held/a");
    gate.wait_for(1);
    let stopping = thread::spawn(move || server.stop());
    let goaway = loop {
        match client.frame() {
            Some((header, payload)) if header.kind == frame::GOAWAY => break Some(frame::goaway(&payload).unwrap().code),
            Some(_) => {}
            None => break None,
        }
    };
    assert_eq!(goaway, Some(ErrorCode::NO_ERROR.0));
    gate.open();
    let (answers, _) = client.answers(&[1]);
    stopping.join().unwrap();
    assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), ("200", &b"held"[..]));
}

/// Reads frames until stream `id` has ended or been reset, and gives its answer with the last stream of each GOAWAY
/// in the order they came, and whether each came before the answer's end.
fn answer_and_goaways(client: &mut H2Client, id: u32) -> (Answer, Vec<(u32, bool)>) {
    let mut answer = Answer::default();
    let mut goaways = Vec::new();
    while !answer.ended && answer.reset.is_none() {
        let Some((header, payload)) = client.frame() else { break };
        match header.kind {
            frame::SETTINGS if header.flags & frame::ACK == 0 => {
                let mut out = Vec::new();
                write::settings(&mut out, true, &[]);
                client.send(&out);
            }
            frame::HEADERS if header.stream == id => {
                for field in client.decoder.decode(&payload).unwrap() {
                    if field.name == b":status" {
                        answer.status = String::from_utf8_lossy(&field.value).to_string();
                    }
                }
                answer.ended |= header.flags & frame::END_STREAM != 0;
            }
            frame::DATA if header.stream == id => {
                answer.body.extend_from_slice(&payload);
                answer.ended |= header.flags & frame::END_STREAM != 0;
            }
            frame::RST_STREAM if header.stream == id => answer.reset = Some(frame::rst_stream(&payload).unwrap()),
            frame::GOAWAY => {
                let goaway = frame::goaway(&payload).unwrap();
                assert_eq!(goaway.code, ErrorCode::NO_ERROR.0);
                goaways.push((goaway.last_stream, !answer.ended));
            }
            _ => {}
        }
    }
    (answer, goaways)
}

/// The last streams of the GOAWAYs that come until the server closes.
fn goaways_until_closed(client: &mut H2Client) -> Vec<u32> {
    let mut found = Vec::new();
    while let Some((header, payload)) = client.frame() {
        if header.kind == frame::GOAWAY {
            found.push(frame::goaway(&payload).unwrap().last_stream);
        }
    }
    found
}

#[test]
fn a_drain_says_goaway_for_no_last_stream_then_the_last_one() {
    let server = h2_app(quick());
    let port = server.port();
    // A stream in hand as the drain begins: GOAWAY for 2^31 - 1 comes before its answer, which is whole.
    let mut client = H2Client::connect(port, &[]);
    client.get(1, "/slow");
    thread::sleep(Duration::from_millis(100));
    let stopping = thread::spawn(move || server.stop_after(Duration::from_millis(700)));
    let (answer, goaways) = answer_and_goaways(&mut client, 1);
    assert_eq!((answer.status.as_str(), answer.body.as_slice()), ("200", &b"slow"[..]));
    assert_eq!(goaways, vec![(0x7fff_ffff, true)]);
    // During the drain, a new connection is accepted and answered, and the same GOAWAY follows its first answer.
    let mut fresh = H2Client::connect(port, &[]);
    fresh.get(1, "/hello/b");
    let (answer, goaways) = answer_and_goaways(&mut fresh, 1);
    assert_eq!(answer.status, "200");
    assert!(goaways.is_empty(), "{:?}", goaways);
    // When the drain ends, each gets the GOAWAY that names its last stream, and is closed.
    assert_eq!(goaways_until_closed(&mut client), vec![1]);
    assert_eq!(goaways_until_closed(&mut fresh), vec![0x7fff_ffff, 1]);
    let stopped = stopping.join().unwrap();
    assert_eq!(stopped.cut, 0);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "a new connection was taken after the drain");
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

/// A client that broke the protocol, with DATA on stream 0, and has read its GOAWAY and the server's end: until it
/// closes, or a second has passed, the server lingers and drops what it sends.
fn sent_away(port: u16) -> H2Client {
    let mut client = H2Client::connect(port, &[]);
    client.data(0, b"x", false);
    assert_eq!(client.goaway(), Some(ErrorCode::PROTOCOL_ERROR.0));
    client
}

#[test]
fn connections_that_linger_after_goaway_count_against_the_limit() {
    let server = h2_app(ServerConfig { max_connections: 2, ..quick() });
    let port = server.port();
    let shared = server.shared();
    let ask = || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(b"GET /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        stream
    };
    let is_answered = |stream: &mut TcpStream, within: u64| {
        stream.set_read_timeout(Some(Duration::from_millis(within))).unwrap();
        let mut start = [0u8; 15];
        stream.read_exact(&mut start).is_ok_and(|()| &start == b"HTTP/1.1 200 OK")
    };
    // Each client keeps its socket, so the server is at its limit, and one more waits in the backlog until one closes.
    let first = sent_away(port);
    let _second = sent_away(port);
    let mut third = ask();
    assert!(!is_answered(&mut third, 300), "a connection past the limit was served");
    assert_eq!(shared.connections(), 2);
    let closed = Instant::now();
    drop(first);
    assert!(is_answered(&mut third, 2000));
    assert!(closed.elapsed() < Duration::from_millis(300), "took {:?}", closed.elapsed());
    drop(third);
    crate::tests::wait_until(|| shared.connections() == 0);

    // Clients that keep their sockets longer, one silent and one that goes on sending, hold their places for a second.
    let started = Instant::now();
    let _silent = sent_away(port);
    let mut busy = sent_away(port);
    let sending = thread::spawn(move || {
        while busy.stream.write_all(&[0; 1000]).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(5), "still taken after {:?}", started.elapsed());
        }
        started.elapsed()
    });
    let mut fourth = ask();
    assert!(is_answered(&mut fourth, 3000));
    assert!(started.elapsed() >= Duration::from_secs(1), "took {:?}", started.elapsed());
    assert!(sending.join().unwrap() >= Duration::from_secs(1));
    server.stop();
}

#[test]
fn stop_does_not_wait_for_a_connection_that_lingers_after_goaway() {
    let server = h2_app(quick());
    let _client = sent_away(server.port());
    assert_eq!(server.shared().connections(), 1);
    let stopped = server.stop();
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took < Duration::from_millis(700), "took {:?}", stopped.took);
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

/// A handler that waits until the test opens its gate, and counts the handlers that run at once.
#[derive(Clone)]
struct Gate {
    is_open: Arc<AtomicUsize>,
    running: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    order: Arc<Mutex<Vec<String>>>,
}

impl Gate {
    fn new() -> Gate {
        Gate {
            is_open: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicUsize::new(0)),
            most: Arc::new(AtomicUsize::new(0)),
            order: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn app(&self, config: ServerConfig) -> Server {
        let mut app = App::new();
        let gate = self.clone();
        app.get("/held/{name}", move |req: &Request| {
            gate.order.lock().unwrap().push(req.path_param("name")?.to_string());
            let now = gate.running.fetch_add(1, Ordering::SeqCst) + 1;
            gate.most.fetch_max(now, Ordering::SeqCst);
            let started = Instant::now();
            while gate.is_open.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(2));
            }
            gate.running.fetch_sub(1, Ordering::SeqCst);
            Ok(Response::text("held"))
        });
        app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
        app.config(ServerConfig { http2: true, ..config });
        app.start_at("127.0.0.1:0").unwrap()
    }

    /// Waits up to 2 seconds until at least `count` handlers are held.
    fn wait_for(&self, count: usize) {
        let started = Instant::now();
        while self.running.load(Ordering::SeqCst) < count && started.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(self.running.load(Ordering::SeqCst) >= count);
    }

    fn open(&self) {
        self.is_open.store(1, Ordering::SeqCst);
    }
}

#[test]
fn one_connection_of_many_streams_leaves_workers_for_another() {
    // 100 streams on one connection, whose handlers all wait, against four workers: it gets three of them (#60).
    let gate = Gate::new();
    let server = gate.app(quick());
    let mut busy = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..100).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        busy.get(id, &format!("/held/{}", id));
    }
    gate.wait_for(3);
    // Another connection's one request is answered by the fourth, while the first's handlers still wait.
    let started = Instant::now();
    let mut other = H2Client::connect(server.port(), &[]);
    other.get(1, "/hello/other");
    let (answers, _) = other.answers(&[1]);
    let took = started.elapsed();
    assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), ("200", &b"Hello, other"[..]));
    assert!(took < Duration::from_secs(1), "took {:?}", took);
    assert_eq!(gate.running.load(Ordering::SeqCst), 3);
    gate.open();
    let (answers, goaway) = busy.answers(&ids);
    assert_eq!(goaway, None);
    assert!(answers.iter().all(|answer| answer.status == "200" && answer.body == b"held"));
    assert_eq!(gate.most.load(Ordering::SeqCst), 3);
    server.stop();
}

#[test]
fn connections_take_turns_for_the_workers() {
    // One worker: a connection sends 20 requests, and a second sends 20 while the first's first is held.
    let gate = Gate::new();
    let server = gate.app(ServerConfig { workers: 1, ..ServerConfig::default() });
    let mut first = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..20).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        first.get(id, "/held/a");
    }
    gate.wait_for(1);
    let mut second = H2Client::connect(server.port(), &[]);
    for &id in &ids {
        second.get(id, "/held/b");
    }
    thread::sleep(Duration::from_millis(200));
    gate.open();
    let (answers, _) = first.answers(&ids);
    assert!(answers.iter().all(|answer| answer.status == "200"));
    let (answers, _) = second.answers(&ids);
    assert!(answers.iter().all(|answer| answer.status == "200"));
    // Once the second's first has run, the two take turns: in one queue, the first's other 18 ran before the second's.
    let order = gate.order.lock().unwrap().clone();
    let from = order.iter().position(|name| name.as_str() == "b").unwrap();
    let mut run = 0;
    let mut longest = 0;
    for name in &order[from..] {
        run = if name.as_str() == "a" { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    assert!(longest <= 2, "{:?}", order);
    server.stop();
}

#[test]
fn a_connection_s_streams_run_on_the_workers_of_every_shard() {
    // Eight workers wait in two shards of four, and one connection may have six at once (#59): two of its streams run on
    // the workers of the shard that it isn't in.
    let server = h2_app(ServerConfig { workers: 8, ..ServerConfig::default() });
    let mut client = H2Client::connect(server.port(), &[]);
    let ids = [1, 3, 5, 7, 9, 11];
    let started = Instant::now();
    for id in ids {
        client.get(id, "/slow");
    }
    let (answers, goaway) = client.answers(&ids);
    let elapsed = started.elapsed();
    assert_eq!(goaway, None);
    for answer in &answers {
        assert_eq!((answer.status.as_str(), answer.body.as_slice()), ("200", &b"slow"[..]));
    }
    // Six handlers of 300 ms each at once; on four workers, they would take 600 ms.
    assert!(elapsed < Duration::from_millis(450), "took {:?}", elapsed);
    server.stop();
}

#[test]
fn a_connection_takes_all_but_a_quarter_of_the_workers() {
    use crate::server::per_connection;
    let limits: Vec<usize> = [1, 2, 3, 4, 8, 32].iter().map(|&workers| per_connection(workers)).collect();
    assert_eq!(limits, vec![1, 1, 2, 3, 6, 24]);
}

#[test]
fn workers_per_connection_is_held_to_the_workers() {
    use crate::server::connection_limit;
    // Unset, it is #60's quarter; set, it is what the program says, from 1 to every worker (#87).
    assert_eq!(connection_limit(None, 32), 24);
    assert_eq!(connection_limit(Some(32), 32), 32);
    assert_eq!(connection_limit(Some(usize::MAX), 32), 32);
    assert_eq!(connection_limit(Some(8), 32), 8);
    assert_eq!(connection_limit(Some(0), 32), 1);
    assert_eq!(connection_limit(Some(5), 0), 1);
}

#[test]
fn a_connection_takes_every_worker_when_the_setting_says_so() {
    // As `one_connection_of_many_streams_leaves_workers_for_another`, with the limit raised to every worker: the
    // connection of 100 streams whose handlers wait holds all four (#87).
    let gate = Gate::new();
    let server = gate.app(ServerConfig { workers_per_connection: Some(usize::MAX), ..quick() });
    let mut busy = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..100).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        busy.get(id, &format!("/held/{}", id));
    }
    gate.wait_for(4);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(gate.running.load(Ordering::SeqCst), 4);
    gate.open();
    let (answers, goaway) = busy.answers(&ids);
    assert_eq!(goaway, None);
    assert!(answers.iter().all(|answer| answer.status == "200" && answer.body == b"held"));
    assert_eq!(gate.most.load(Ordering::SeqCst), 4);
    server.stop();
}

#[test]
fn a_connection_takes_no_more_workers_than_the_setting_says() {
    // A tighter share than #60's: one connection of 100 streams holds two of four workers at most (#87).
    let gate = Gate::new();
    let server = gate.app(ServerConfig { workers_per_connection: Some(2), ..quick() });
    let mut busy = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..100).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        busy.get(id, &format!("/held/{}", id));
    }
    gate.wait_for(2);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(gate.running.load(Ordering::SeqCst), 2);
    gate.open();
    let (answers, goaway) = busy.answers(&ids);
    assert_eq!(goaway, None);
    assert!(answers.iter().all(|answer| answer.status == "200" && answer.body == b"held"));
    assert_eq!(gate.most.load(Ordering::SeqCst), 2);
    server.stop();
}

/// Opens a stream for each of `ids` on `client`, with GETs of `path`, in one write, so that the server reads them in
/// one turn.
fn get_all(client: &mut H2Client, ids: &[u32], path: &str) {
    let mut out = Vec::new();
    for &id in ids {
        let fields = [Field::new(":method", "GET"), Field::new(":scheme", "http"), Field::new(":authority", "localhost"), Field::new(":path", path)];
        let mut block = Vec::new();
        client.encoder.encode(&fields, &mut block);
        write::headers(&mut out, id, &block, true, 16384);
    }
    client.send(&out);
}

#[test]
fn a_flood_of_streams_over_many_connections_stays_within_the_queue_limit() {
    // Two workers, so each connection has one in hand at most, and four requests may wait for them (#63).
    let gate = Gate::new();
    let server = gate.app(ServerConfig { workers: 2, max_queued_requests: 4, ..ServerConfig::default() });
    let shared = server.shared();
    let most_queued = Arc::new(AtomicUsize::new(0));
    let watching = Arc::new(AtomicUsize::new(1));
    let watcher = {
        let (shared, most_queued, watching) = (shared.clone(), most_queued.clone(), watching.clone());
        thread::spawn(move || {
            while watching.load(Ordering::SeqCst) == 1 {
                most_queued.fetch_max(shared.queued(), Ordering::SeqCst);
                thread::sleep(Duration::from_micros(200));
            }
        })
    };
    let ids: Vec<u32> = (0..10).map(|i| 2 * i + 1).collect();
    // The first connection's ten come in one read: one runs, three wait in its queue, one wait's place is left, and
    // the other six are refused at once with 503, while the handler is still held.
    let mut first = H2Client::connect(server.port(), &[]);
    get_all(&mut first, &ids, "/held/a");
    gate.wait_for(1);
    let (refused, _) = first.answers(&ids[4..]);
    for answer in &refused {
        assert_eq!((answer.status.as_str(), answer.field("retry-after").as_deref()), ("503", Some("1")));
    }
    // The second's take the last place, and its first runs on the other worker; its other nine are refused.
    let mut second = H2Client::connect(server.port(), &[]);
    get_all(&mut second, &ids, "/held/b");
    gate.wait_for(2);
    let (refused, _) = second.answers(&ids[1..]);
    assert!(refused.iter().all(|answer| answer.status == "503"), "{:?}", refused);
    // A third's are read once a worker is free, and each is answered, or refused while the queue is full.
    let mut third = H2Client::connect(server.port(), &[]);
    get_all(&mut third, &ids, "/held/c");
    thread::sleep(Duration::from_millis(100));
    gate.open();
    let (answers, _) = first.answers(&ids[..4]);
    assert!(answers.iter().all(|answer| answer.status == "200" && answer.body == b"held"), "{:?}", answers);
    let (answers, _) = second.answers(&ids[..1]);
    assert_eq!(answers[0].status, "200");
    let (answers, goaway) = third.answers(&ids);
    assert_eq!(goaway, None);
    assert!(answers.iter().all(|answer| answer.status == "200" || answer.status == "503"), "{:?}", answers);
    watching.store(0, Ordering::SeqCst);
    watcher.join().unwrap();
    assert!(most_queued.load(Ordering::SeqCst) <= 4, "{} waited", most_queued.load(Ordering::SeqCst));
    assert_eq!(gate.most.load(Ordering::SeqCst), 2);
    assert_eq!(shared.queued(), 0);
    server.stop();
}

#[test]
fn a_stream_s_body_past_the_byte_limit_gets_503() {
    let server = h2_app(ServerConfig { max_buffered_bytes: 100, max_body_bytes: 100, ..quick() });
    let shared = server.shared();
    let post = |client: &mut H2Client, id: u32, length: usize| {
        let length = length.to_string();
        client.headers(id, &[(":method", "POST"), (":scheme", "http"), (":authority", "localhost"), (":path", "/echo"), ("content-length", &length)], false);
    };
    // A body of 80 whose head has come holds 80 of the 100, on one connection.
    let mut first = H2Client::connect(server.port(), &[]);
    post(&mut first, 1, 80);
    let started = Instant::now();
    while shared.budget.held() < 80 && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shared.budget.held(), 80);
    // A body of 30 on another connection finds no room, and is refused at its head, asked to come back.
    let mut second = H2Client::connect(server.port(), &[]);
    post(&mut second, 1, 30);
    let (answers, _) = second.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].field("retry-after").as_deref()), ("503", Some("1")));
    // So is one over HTTP/1.1, from the same budget.
    let mut plain = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    plain.write_all(b"POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 30\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = Vec::new();
    let _ = plain.read_to_end(&mut out);
    assert!(out.starts_with(b"HTTP/1.1 503 "), "{}", String::from_utf8_lossy(&out));
    // The first body comes and is answered, and gives its room back; then the second fits.
    first.data(1, &[b'a'; 80], true);
    let (answers, _) = first.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].body.len()), ("200", 80));
    post(&mut second, 3, 30);
    second.data(3, &[b'b'; 30], true);
    let (answers, _) = second.answers(&[3]);
    assert_eq!((answers[0].status.as_str(), answers[0].body.len()), ("200", 30));
    let started = Instant::now();
    while shared.budget.held() > 0 && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shared.budget.held(), 0);
    server.stop();
}

/// Opens stream `id` with a body of `length` bytes to come.
fn post_head(client: &mut H2Client, id: u32, path: &str, length: usize) {
    let length = length.to_string();
    client.headers(id, &[(":method", "POST"), (":scheme", "http"), (":authority", "localhost"), (":path", path), ("content-length", &length)], false);
}

#[test]
fn a_connection_that_failed_gives_the_room_of_an_unfinished_body_back_before_it_lingers() {
    let server = h2_app(ServerConfig { max_buffered_bytes: 100, max_body_bytes: 100, ..quick() });
    let shared = server.shared();
    let mut failed = H2Client::connect(server.port(), &[]);
    post_head(&mut failed, 1, "/echo", 80);
    failed.data(1, &[b'a'; 40], false);
    crate::tests::wait_until(|| shared.budget.held() == 80);
    // DATA on stream 0: the GOAWAY and the server's end come, and the client keeps its socket, so the server lingers.
    failed.data(0, b"x", false);
    assert_eq!(failed.goaway(), Some(ErrorCode::PROTOCOL_ERROR.0));
    assert_eq!((shared.budget.held(), shared.connections()), (0, 1));
    // So another connection's body of 90 finds the room.
    let (status, body) = post(server.port(), "/echo", &[b'b'; 90]);
    assert_eq!((status.as_str(), body.len()), ("200", 90));
    server.stop();
}

/// A server whose `/held` waits, with the request's body in its hands, until the count that it gives with it is raised.
fn holding_app() -> (Server, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (is_open, running) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (gate, count) = (is_open.clone(), running.clone());
    let mut app = App::new();
    app.post("/held", move |req: &Request| {
        count.fetch_add(1, Ordering::SeqCst);
        let started = Instant::now();
        while gate.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(2));
        }
        Ok(Response::text(req.body().len().to_string()))
    });
    app.config(ServerConfig { http2: true, max_buffered_bytes: 100, max_body_bytes: 100, ..quick() });
    (app.start_at("127.0.0.1:0").unwrap(), is_open, running)
}

#[test]
fn a_body_in_a_handler_s_hands_keeps_its_room_until_it_is_done_when_its_connection_fails_or_closes() {
    for is_closed in [false, true] {
        let (server, is_open, running) = holding_app();
        let shared = server.shared();
        let mut client = H2Client::connect(server.port(), &[]);
        post_head(&mut client, 1, "/held", 30);
        client.data(1, &[b'a'; 30], true);
        post_head(&mut client, 3, "/held", 60);
        crate::tests::wait_until(|| running.load(Ordering::SeqCst) == 1 && shared.budget.held() == 90);
        if is_closed {
            client.stream.shutdown(std::net::Shutdown::Both).unwrap();
            crate::tests::wait_until(|| shared.connections() == 0);
        } else {
            client.data(0, b"x", false);
            assert_eq!(client.goaway(), Some(ErrorCode::PROTOCOL_ERROR.0));
        }
        // The half that never came whole has gone, and the handler's body hasn't.
        assert_eq!(shared.budget.held(), 30, "closed: {}", is_closed);
        is_open.store(1, Ordering::SeqCst);
        crate::tests::wait_until(|| shared.budget.held() == 0);
        // By the answer, and not since the connection went.
        assert_eq!(shared.connections(), if is_closed { 0 } else { 1 });
        server.stop();
    }
}

#[test]
fn an_answer_left_unsent_while_its_connection_is_parked_goes_without_the_sweep() {
    // #94: a worker that leaves bytes for the socket while another worker parks the connection, after its look at what
    // the connection waits for and before `armed`, has no token to arm it for writing under, so `armed` looks again.
    // The poller's sweep, which would send them within 100 ms, is left out, so without that look they never go.
    const SIZE: usize = 16 << 20;
    let is_open = Arc::new(AtomicUsize::new(0));
    let running = Arc::new(AtomicUsize::new(0));
    let (gate, held) = (is_open.clone(), running.clone());
    let mut app = App::new();
    app.get("/large", move |_: &Request| {
        held.store(1, Ordering::SeqCst);
        let started = Instant::now();
        while gate.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Response::bytes("application/octet-stream", vec![b'x'; SIZE]))
    });
    app.config(ServerConfig { http2: true, ..quick() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let shared = server.shared();
    shared.window.is_sweep_off.store(true, Ordering::SeqCst);
    // Windows wide enough for the whole body, so that only the socket holds it back.
    let mut client = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 0x7fff_ffff - 65_535);
    client.send(&out);
    client.get(1, "/large");
    let started = Instant::now();
    while running.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(running.load(Ordering::SeqCst), 1);
    // The connection's next read, a PING's, parks it again, and that parking is held in the window.
    shared.window.parking.hold_next();
    let mut out = Vec::new();
    write::ping(&mut out, false, &[0; 8]);
    client.send(&out);
    assert!(shared.window.parking.wait_held(), "no parking came to the window");
    // Meanwhile the handler answers, and its worker writes until the socket, which the client doesn't read yet, takes
    // no more, and leaves the rest in the connection.
    is_open.store(1, Ordering::SeqCst);
    let conns = shared.h2_conns();
    assert_eq!(conns.len(), 1);
    let started = Instant::now();
    while !conns[0].has_unsent() && started.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(conns[0].has_unsent(), "the socket took the whole answer, so the window lost nothing");
    shared.window.parking.release();
    // The client reads, and sends nothing that would wake the connection: the rest comes only if it was armed for
    // writing.
    client.stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let released = Instant::now();
    let (mut body, mut ended) = (0, false);
    while !ended {
        let Some((header, payload)) = client.frame() else { break };
        if header.kind == frame::DATA && header.stream == 1 {
            body += payload.len();
            ended = header.flags & frame::END_STREAM != 0;
        }
    }
    let took = released.elapsed();
    assert_eq!((body, ended), (SIZE, true), "after {:?}", took);
    assert!(took < Duration::from_secs(2), "took {:?}", took);
    shared.window.is_sweep_off.store(false, Ordering::SeqCst);
    drop(client);
    server.stop();
}

/// `/big` answers 1 MiB and `/huge` 32 MiB, on two workers.
fn big_app(max_unsent_bytes: usize) -> Server {
    let mut app = App::new();
    app.get("/big", |_: &Request| Ok(Response::bytes("application/octet-stream", vec![b'x'; 1 << 20])));
    app.get("/huge", |_: &Request| Ok(Response::bytes("application/octet-stream", vec![b'x'; 32 << 20])));
    app.config(ServerConfig { workers: 2, http2: true, max_unsent_bytes, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn streams_that_wait_for_windows_are_held_to_the_limit_and_the_rest_go_on() {
    let server = big_app(4 << 20);
    let shared = server.shared();
    // Twenty streams of one connection, each with a window of 1,000 bytes, against room for four and the largest (#122).
    let mut client = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 1000)]);
    let ids: Vec<u32> = (0..20).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        client.get(id, "/big");
    }
    let mut cut = Vec::new();
    while cut.len() < 15 {
        let Some((header, payload)) = client.frame() else { break };
        if header.kind == frame::RST_STREAM {
            assert_eq!(frame::rst_stream(&payload).unwrap(), ErrorCode::CANCEL.0);
            cut.push(header.stream);
        }
    }
    assert_eq!(cut.len(), 15);
    // The last cut is noted just after its RST_STREAM has gone.
    crate::tests::wait_until(|| shared.unsent.held() == 5 << 20);
    // Another connection's download, which gives its windows back as it reads, ends whole and cuts one of the others.
    let mut steady = H2Client::connect(server.port(), &[]);
    steady.get(1, "/big");
    let (answers, _) = steady.answers(&[1]);
    assert_eq!((answers[0].body.len(), answers[0].ended, answers[0].reset), (1 << 20, true, None));
    // The connection itself goes on, and so do the streams that weren't cut, once their client reads them.
    let left: Vec<u32> = ids.iter().copied().filter(|id| !cut.contains(id)).collect();
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 64 << 20);
    for &id in &left {
        write::window_update(&mut out, id, 2 << 20);
    }
    client.send(&out);
    let (answers, _) = client.answers(&left);
    let ended = answers.iter().filter(|answer| answer.ended).count();
    let reset = answers.iter().filter(|answer| answer.reset == Some(ErrorCode::CANCEL.0)).count();
    assert!(ended >= 4 && ended + reset == 5, "{} ended, {} reset", ended, reset);
    crate::tests::wait_until(|| shared.unsent.held() == 0);
    server.stop();
}

/// `/big` answers 1 MiB and `/huge` 32 MiB of bytes that are the program's own, on two workers.
fn static_app(max_unsent_bytes: usize) -> Server {
    let huge: &'static [u8] = (0..32u32 << 20).map(|i| (i % 251) as u8).collect::<Vec<u8>>().leak();
    let mut app = App::new();
    app.get("/big", move |_: &Request| Ok(Response::bytes("application/octet-stream", &huge[..1 << 20])));
    app.get("/huge", move |_: &Request| Ok(Response::bytes("application/octet-stream", huge)));
    app.config(ServerConfig { workers: 2, http2: true, max_unsent_bytes, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn streams_of_the_program_s_own_bytes_wait_for_windows_and_hold_nothing() {
    let server = static_app(1 << 20);
    let shared = server.shared();
    // Twenty that wait, of 1 MiB each, against room for one and the largest: they take no memory, so none is cut (#159).
    let mut client = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 1000)]);
    let ids: Vec<u32> = (0..20).map(|i| 2 * i + 1).collect();
    for &id in &ids {
        client.get(id, "/big");
    }
    let mut answered = 0;
    while answered < ids.len() {
        let (header, _) = client.frame().unwrap();
        assert!(header.kind != frame::RST_STREAM, "stream {} was reset", header.stream);
        answered += usize::from(header.kind == frame::DATA);
    }
    assert!(ping(&mut client).is_empty());
    assert_eq!(shared.unsent.held(), 0);
    // Each goes on to its end once its client gives it a window; the connection's opens as the client reads.
    let mut out = Vec::new();
    for &id in &ids {
        write::window_update(&mut out, id, 2 << 20);
    }
    client.send(&out);
    let (answers, _) = client.answers(&ids);
    let expected: Vec<u8> = (1000..1u32 << 20).map(|i| (i % 251) as u8).collect();
    assert!(answers.iter().all(|answer| answer.ended && answer.body == expected));
    server.stop();
    assert_eq!(shared.unsent.take_cut(), 0);
}

#[test]
fn a_response_of_the_program_s_own_bytes_larger_than_the_limit_goes_alone_once_its_windows_open() {
    let server = static_app(1 << 20);
    let shared = server.shared();
    let mut lone = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 1000)]);
    lone.get(1, "/huge");
    let (begun, _) = lone.body(1, 1000);
    // The connection is parked again while the stream waits and holds nothing.
    assert!(ping(&mut lone).is_empty());
    assert_eq!((begun, shared.unsent.held()), (1000, 0));
    // Then all of it is framed for a socket that is full, which is memory: 32 MiB under a limit of one, alone.
    let mut out = Vec::new();
    write::window_update(&mut out, 1, 64 << 20);
    write::window_update(&mut out, 0, 64 << 20);
    lone.send(&out);
    crate::tests::wait_until(|| shared.unsent.held() >= 16 << 20);
    // The worker that answers another connection looks for room.
    let mut other = H2Client::connect(server.port(), &[]);
    other.get(1, "/none");
    assert_eq!(other.answers(&[1]).0[0].status, "404");
    let (rest, ended) = lone.body(1, usize::MAX);
    assert_eq!((begun + rest, ended), (32 << 20, true));
    server.stop();
    assert_eq!(shared.unsent.take_cut(), 0);
}

/// A connection with windows as wide as they go, so that nothing but the socket holds its responses back.
fn wide_client(port: u16) -> H2Client {
    let mut client = H2Client::connect(port, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 0x7fff_ffff - 65_535);
    client.send(&out);
    client
}

#[test]
fn a_response_larger_than_the_limit_goes_alone_from_the_socket() {
    let server = big_app(1 << 20);
    let shared = server.shared();
    let mut lone = wide_client(server.port());
    lone.get(1, "/huge");
    // It waits for its client, 32 MiB under a limit of one, and isn't cut, as the largest doesn't count (#143).
    crate::tests::wait_until(|| shared.unsent.held() >= 32 << 20);
    let (answers, _) = lone.answers(&[1]);
    assert_eq!((answers[0].body.len(), answers[0].ended), (32 << 20, true));
    crate::tests::wait_until(|| shared.unsent.held() == 0);
    server.stop();
}

#[test]
fn a_connection_whose_client_leaves_its_bytes_in_the_socket_is_cut_past_the_limit() {
    let server = big_app(64 << 20);
    let shared = server.shared();
    shared.window.is_say_cut_off.store(true, Ordering::SeqCst);
    // One response, half the limit, whose client has read half of it since it began to wait, and so has shown that it
    // reads. Until it waits, what goes says nothing of the client (#143).
    let mut lone = wide_client(server.port());
    lone.get(1, "/huge");
    crate::tests::wait_until(|| shared.unsent.held() >= 32 << 20);
    let (begun, _) = lone.body(1, 16 << 20);
    // Two connections that the server has already, so that their ends can be waited for, ask for four each and read
    // nothing. The requests go in one write, since the connection may be closed after the second is answered.
    let mut greedy: Vec<H2Client> = (0..2).map(|_| wide_client(server.port())).collect();
    crate::tests::wait_until(|| shared.h2_conns().len() == 3);
    let conns = shared.h2_conns();
    for client in &mut greedy {
        let mut out = Vec::new();
        for id in [1, 3, 5, 7] {
            let mut block = Vec::new();
            let fields = [(":method", "GET"), (":scheme", "http"), (":authority", "localhost"), (":path", "/huge")];
            client.encoder.encode(&fields.map(|(name, value)| Field::new(name, value)), &mut block);
            write::headers(&mut out, id, &block, true, 16384);
        }
        client.send(&out);
    }
    // Either's four are more than fits beside the largest, so both are closed, in the middle of a response, and what
    // is left waiting is the lone one's.
    crate::tests::wait_until(|| conns[1..].iter().all(|conn| conn.is_closed()));
    crate::tests::wait_until(|| shared.unsent.held() < 33 << 20);
    for client in &mut greedy {
        let mut received = 0;
        let mut chunk = [0u8; 65536];
        while let Ok(count) = client.stream.read(&mut chunk) {
            if count == 0 {
                break;
            }
            received += count;
        }
        assert!(received < 4 * (32 << 20), "{} bytes", received);
    }
    assert!(!conns[0].is_closed(), "the one whose client reads was cut");
    let (rest, ended) = lone.body(1, usize::MAX);
    assert_eq!((begun + rest, ended), (32 << 20, true));
    server.stop();
    // Each connection that was closed counts once, however many responses it had (#147).
    assert_eq!(shared.unsent.take_cut(), 2);
}

/// Sends a PING and reads frames until its acknowledgement, so that what was sent before it has been read, and gives
/// the streams that were reset meanwhile.
fn ping(client: &mut H2Client) -> Vec<u32> {
    let mut out = Vec::new();
    write::ping(&mut out, false, &[0; 8]);
    client.send(&out);
    let mut reset = Vec::new();
    loop {
        let (header, _) = client.frame().expect("the server closed before it answered the PING");
        match header.kind {
            frame::PING if header.flags & frame::ACK != 0 => return reset,
            frame::RST_STREAM => reset.push(header.stream),
            _ => {}
        }
    }
}

/// A connection with windows of 1,000 bytes and six responses of 1 MiB that wait for them, one more than fits under a
/// limit of 4 MiB beside the largest, and the worker that is to cut one held between its choice and the cut.
fn one_too_many(server: &Server) -> H2Client {
    let shared = server.shared();
    // The poller would note the connection again, and take the count.
    shared.window.is_sweep_off.store(true, Ordering::SeqCst);
    shared.window.is_say_cut_off.store(true, Ordering::SeqCst);
    let mut client = H2Client::connect(server.port(), &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 1000)]);
    for id in [1, 3, 5, 7, 9] {
        client.get(id, "/big");
    }
    crate::tests::wait_until(|| shared.unsent.held() == 5 << 20);
    shared.window.cut.hold_next();
    client.get(11, "/big");
    assert!(shared.window.cut.wait_held(), "no cut came to the window");
    client
}

#[test]
fn a_connection_that_is_being_cut_is_not_cut_again_for_the_same_bytes() {
    let server = big_app(4 << 20);
    let shared = server.shared();
    let mut client = one_too_many(&server);
    // Meanwhile the other of the two workers reads from the connection and parks it, which notes what it holds, and
    // then answers another connection twice, and looks for room after each: after the first before it takes the second.
    assert!(ping(&mut client).is_empty());
    let mut other = H2Client::connect(server.port(), &[]);
    for id in [1, 3] {
        other.get(id, "/none");
        assert_eq!(other.answers(&[id]).0[0].status, "404");
    }
    assert_eq!(shared.unsent.held(), 0, "it is counted while it is being cut");
    shared.window.cut.release();
    // One was enough, and what is left is counted again.
    crate::tests::wait_until(|| shared.unsent.held() == 5 << 20);
    let ids = [1, 3, 5, 7, 9, 11];
    let mut out = Vec::new();
    write::window_update(&mut out, 0, 64 << 20);
    for id in ids {
        write::window_update(&mut out, id, 2 << 20);
    }
    client.send(&out);
    let (answers, _) = client.answers(&ids);
    let ended = answers.iter().filter(|answer| answer.ended).count();
    let reset = answers.iter().filter(|answer| answer.reset == Some(ErrorCode::CANCEL.0)).count();
    assert_eq!((ended, reset), (5, 1));
    crate::tests::wait_until(|| shared.unsent.held() == 0);
    server.stop();
    // A stream that was reset counts once (#147).
    assert_eq!(shared.unsent.take_cut(), 1);
}

#[test]
fn a_cut_that_finds_nothing_to_cut_is_not_counted() {
    let server = big_app(4 << 20);
    let shared = server.shared();
    let mut client = one_too_many(&server);
    // Its client gives up every response before the cut is made.
    let mut out = Vec::new();
    for id in [1, 3, 5, 7, 9, 11] {
        write::rst_stream(&mut out, id, ErrorCode::CANCEL.0);
    }
    client.send(&out);
    assert!(ping(&mut client).is_empty());
    shared.window.cut.release();
    // The connection goes on, and is counted as before once something waits again.
    client.get(13, "/big");
    crate::tests::wait_until(|| shared.unsent.held() == 1 << 20);
    // `stop` waits for the worker that was to cut.
    drop(client);
    server.stop();
    assert_eq!((shared.unsent.held(), shared.unsent.take_cut()), (0, 0));
}

#[test]
fn the_rate_of_a_slow_connection_lasts_over_its_further_answers_until_all_has_gone() {
    let is_open = Arc::new(AtomicUsize::new(0));
    let gate = is_open.clone();
    let mut app = App::new();
    app.get("/huge", |_: &Request| Ok(Response::bytes("application/octet-stream", vec![b'x'; 32 << 20])));
    app.get("/later", move |_: &Request| {
        let started = Instant::now();
        while gate.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Response::bytes("application/octet-stream", vec![b'x'; 1 << 20]))
    });
    app.config(ServerConfig { http2: true, max_unsent_bytes: usize::MAX, ..quick() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let shared = server.shared();
    let mut client = wide_client(server.port());
    crate::tests::hold_receive_buffer(&client.stream);
    // Asked for first, since the server reads no more of a connection that this much waits for, and answered later.
    client.get(1, "/later");
    client.get(3, "/huge");
    crate::tests::wait_until(|| shared.unsent.held() >= 16 << 20);
    let id = shared.h2_conns()[0].waiter();
    let noted = || shared.unsent.pace(id);
    let first = noted().unwrap();
    // Its client takes a part, and another answer joins the rest while it waits (#146).
    let (begun, _) = client.body(3, 16 << 20);
    crate::tests::wait_until(|| noted().is_some_and(|pace| pace.moved >= 8 << 20));
    let before = noted().unwrap();
    assert!(before.since == first.since);
    is_open.store(1, Ordering::SeqCst);
    // What has gone and what is left are together what the first answer was, and then the second with it.
    let both = before.moved + before.left + (1 << 20);
    crate::tests::wait_until(|| noted().is_some_and(|pace| pace.since != before.since || pace.moved + pace.left >= both));
    let after = noted().unwrap();
    assert!(after.since == before.since, "its wait began anew with the answer");
    assert!(after.moved >= before.moved, "{} bytes moved, and {} before the answer", after.moved, before.moved);
    // Once all has gone, the next response that waits starts anew.
    let (rest, ended) = client.body(3, usize::MAX);
    assert_eq!((begun + rest, ended), (32 << 20, true));
    assert_eq!(client.body(1, usize::MAX), (1 << 20, true));
    crate::tests::wait_until(|| shared.unsent.held() == 0);
    let gone = Instant::now();
    client.get(5, "/huge");
    crate::tests::wait_until(|| shared.unsent.held() >= 16 << 20);
    let anew = noted().unwrap();
    assert!(anew.since >= gone && anew.moved < 8 << 20, "{} bytes moved", anew.moved);
    drop(client);
    server.stop();
}
