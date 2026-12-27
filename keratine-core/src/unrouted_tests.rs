//! Requests with a body that no route takes (#232), over HTTP/1.1 and HTTP/2 on the loopback: one whose client waits for a 100
//! is answered by its head, and any other once its body has come. `keratine-client` and `keratine-cors` have the same
//! with a client that waits.
//!
//! A client here sends the head alone and then reads, so a server that asked for the body, or waited for it, shows as a 100 or
//! as no answer at all.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kera_h2::ErrorCode;

use crate::h2_tests::{Answer, H2Client};
use crate::stream_tests::{config, read_to, send, start, wait_for};
use crate::*;

/// What the filters, the error page and the observers were asked, in turn.
pub(crate) type Notes = Arc<Mutex<Vec<String>>>;

struct Noting(Notes);

impl RequestObserver for Noting {
    fn started(&self, request: &Request) {
        self.0.lock().unwrap().push(format!("started {} {}", request.method(), request.raw_path()));
    }

    fn finished(&self, _: &Request, outcome: &Outcome<'_>) {
        let error = outcome.error.map(|error| format!("{} {}", error.status().code(), error.message()));
        self.0.lock().unwrap().push(format!("finished {} {:?} {:?}", outcome.response.status().code(), outcome.route, error));
    }

    fn refused(&self, refused: &Refused<'_>) {
        self.0.lock().unwrap().push(format!("refused {}", refused.status.code()));
    }
}

/// An app where all that a request passes is noted before its answer goes, and what its first filter found of its body with it.
/// It takes a GET, a PUT of a body in memory, and no other; its limits are what no body here fits but the shortest.
fn app() -> (App, Notes) {
    let notes = Notes::default();
    let mut app = App::new();
    app.observe(Noting(notes.clone()));
    let noted = notes.clone();
    app.before(move |req: &Request| {
        noted.lock().unwrap().push(format!("before, with {} bytes", req.body().len()));
        Ok(None)
    });
    app.path("/admin", |admin: &mut Routes| {
        admin.before(|req: &Request| if req.header("X-User").is_some() { Ok(None) } else { Err(HttpError::unauthorized("who?")) });
        admin.get("/list", |_: &Request| Ok(Response::text("all")));
    });
    app.path("/answered", |own: &mut Routes| {
        own.before(|req: &Request| Ok(Some(Response::text(format!("a filter's own, of {} bytes", req.body().len())))));
    });
    app.get("/kept", |_: &Request| Ok(Response::text("kept")));
    app.put("/kept", |req: &Request| Ok(Response::text(format!("{} bytes", req.body().len()))));
    let noted = notes.clone();
    app.after(move |_: &Request, response: Response| {
        noted.lock().unwrap().push(format!("after {}", response.status().code()));
        response.with_header("X-After", "ran")
    });
    let noted = notes.clone();
    app.on_error(move |_: &Request, error: &HttpError| {
        noted.lock().unwrap().push(format!("page of {}", error.status().code()));
        Response::text(format!("page: {}", error.message())).with_status(error.status())
    });
    app.config(ServerConfig { max_body_bytes: 100, max_buffered_bytes: 100, ..config() });
    (app, notes)
}

pub(crate) fn taken(notes: &Notes) -> Vec<String> {
    std::mem::take(&mut *notes.lock().unwrap())
}

/// An answer over either protocol.
pub(crate) struct Told {
    pub(crate) status: String,
    allow: Option<String>,
    pub(crate) has_passed_after: bool,
    pub(crate) text: String,
}

pub(crate) fn told(answer: &Answer) -> Told {
    let text = String::from_utf8(answer.body.clone()).unwrap();
    Told { status: answer.status.clone(), allow: answer.field("allow"), has_passed_after: answer.field("x-after").is_some(), text }
}

/// Reads the next answer over HTTP/1.1, an interim one if that is what comes: its head too.
pub(crate) fn read_answer(stream: &mut TcpStream) -> (Told, String) {
    let head = read_to(stream, "\r\n\r\n");
    let field = |name: &str| head.lines().find_map(|line| line.strip_prefix(name)).map(String::from);
    let mut body = vec![0u8; field("Content-Length: ").map(|length| length.parse::<usize>().unwrap()).unwrap_or(0)];
    stream.read_exact(&mut body).unwrap();
    let status = String::from(head.split(' ').nth(1).unwrap());
    let told = Told { status, allow: field("Allow: "), has_passed_after: field("X-After: ").is_some(), text: String::from_utf8(body).unwrap() };
    (told, head)
}

pub(crate) fn connect(port: u16, request: &str) -> TcpStream {
    let stream = send(port, request);
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    stream
}

pub(crate) fn connect_h2(port: u16) -> H2Client {
    let client = H2Client::connect(port, &[]);
    client.stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    client
}

/// A head with these fields, `length` among them if there is one, or else chunked.
pub(crate) fn head(method: &str, path: &str, length: Option<usize>, more: &str) -> String {
    let framing = match length {
        Some(length) => format!("Content-Length: {}", length),
        None => String::from("Transfer-Encoding: chunked"),
    };
    format!("{} {} HTTP/1.1\r\nHost: x\r\n{}\r\n{}\r\n", method, path, framing, more)
}

pub(crate) fn h2_head(client: &mut H2Client, id: u32, method: &str, path: &str, length: Option<usize>, more: &[(&str, &str)]) {
    let length = length.map(|length| length.to_string());
    let mut fields = vec![(":method", method), (":scheme", "http"), (":authority", "x"), (":path", path)];
    if let Some(length) = &length {
        fields.push(("content-length", length));
    }
    fields.extend_from_slice(more);
    client.headers(id, &fields, false);
}

pub(crate) const WAITS: &str = "Expect: 100-continue\r\n";
pub(crate) const WAITS_H2: (&str, &str) = ("expect", "100-continue");
const NEXT: &str = "GET /kept HTTP/1.1\r\nHost: x\r\n\r\n";

/// Asks with a head whose client waits for a 100, over both protocols, and gives the final answer that came in the 100's
/// place on each.
fn wait_by_both(port: u16, method: &str, path: &str, length: Option<usize>) -> [Told; 2] {
    let mut stream = connect(port, &head(method, path, length, WAITS));
    let (first, text) = read_answer(&mut stream);
    assert!(text.contains("\r\nConnection: close\r\n"), "{}", text);
    // The server says that it reads no more requests here, and a body that is sent all the same does no harm.
    let _ = stream.write_all(b"hello");
    assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);

    let mut client = connect_h2(port);
    h2_head(&mut client, 1, method, path, length, &[WAITS_H2]);
    let (answers, _) = client.answers(&[1]);
    assert_eq!(answers[0].interim, Vec::<String>::new());
    let second = told(&answers[0]);
    // The stream alone is over, its body that comes all the same is dropped, and the connection goes on.
    client.data(1, b"hello", true);
    client.get(3, "/kept");
    assert_eq!(client.answers(&[3]).0[0].body, b"kept");
    [first, second]
}

#[test]
fn a_client_that_waits_is_answered_by_its_head_where_no_route_takes_the_body() {
    let (app, notes) = app();
    let server = start(app);
    let shared = server.shared();
    // Another connection's body holds all the room that there is, so an answer that took any would be a 503; and one whose
    // length was held to a limit would be a 413, since a path with no route has none.
    let mut other = connect(server.port(), &head("PUT", "/kept", Some(100), ""));
    wait_for("the other body has its room", || shared.budget.held() == 100);
    for length in [Some(5), Some(100_000_000), None] {
        for told in wait_by_both(server.port(), "PUT", "/nothing", length) {
            assert_eq!((told.status.as_str(), told.text.as_str(), told.allow), ("404", "page: no route for /nothing", None), "{:?}", length);
            assert!(told.has_passed_after);
        }
        for told in wait_by_both(server.port(), "POST", "/kept?a=b", length) {
            assert_eq!((told.status.as_str(), told.text.as_str()), ("405", "page: POST is not allowed here"), "{:?}", length);
            assert_eq!(told.allow.as_deref(), Some("GET, PUT, HEAD"));
        }
        for told in wait_by_both(server.port(), "OPTIONS", "/kept", length) {
            assert_eq!((told.status.as_str(), told.allow.as_deref()), ("204", Some("GET, PUT, HEAD")), "{:?}", length);
        }
        assert_eq!(shared.budget.held(), 100);
    }
    assert!(!taken(&notes).iter().any(|note| note.starts_with("refused")));
    other.write_all(&[b'x'; 100]).unwrap();
    assert_eq!(read_answer(&mut other).0.text, "100 bytes");
    server.stop();
}

#[test]
fn it_passes_what_it_passed_once_its_body_had_come() {
    let (app, notes) = app();
    let server = start(app);
    // What answers it, and all that is asked before and after, in the same order, but for the body that the filter found.
    for (method, path, status, text) in [
        ("PUT", "/nothing", "404", "page: no route for /nothing"),
        ("POST", "/kept", "405", "page: POST is not allowed here"),
        ("OPTIONS", "/kept", "204", ""),
        ("PUT", "/admin/nothing", "401", "page: who?"),
        ("PUT", "/admin/list", "401", "page: who?"),
    ] {
        let mut stream = connect(server.port(), &format!("{}hello", head(method, path, Some(5), "")));
        let (whole, _) = read_answer(&mut stream);
        assert_eq!((whole.status.as_str(), whole.text.as_str(), whole.has_passed_after), (status, text, true));
        let before = taken(&notes);
        assert_eq!(before[..2], [format!("started {} {}", method, path), String::from("before, with 5 bytes")]);
        for told in wait_by_both(server.port(), method, path, Some(5)) {
            assert_eq!((told.status, told.text, told.allow, told.has_passed_after), (whole.status.clone(), whole.text.clone(), whole.allow.clone(), true));
        }
        // Each of the two, and the GET that followed the second.
        let after = taken(&notes);
        let expected: Vec<String> = before.iter().map(|note| note.replace("5 bytes", "0 bytes")).collect();
        assert_eq!(after[..expected.len()], expected);
        assert_eq!(after[expected.len()..2 * expected.len()], expected);
        assert_eq!(after[2 * expected.len()], "started GET /kept");
    }
    // A filter that answers a path by itself does so too, of a body that hasn't come.
    for told in wait_by_both(server.port(), "PUT", "/answered/here", Some(5)) {
        assert_eq!((told.status.as_str(), told.text.as_str(), told.has_passed_after), ("200", "a filter's own, of 0 bytes", true));
    }
    server.stop();
}

#[test]
fn one_that_waits_for_nothing_is_answered_once_its_body_has_come() {
    let (app, notes) = app();
    let server = start(app);
    let mut stream = connect(server.port(), "");
    // Without the field, and with one whose body came with its head, which HTTP/1.1 gives no 100: the filter finds the body, and
    // the connection goes on.
    for more in ["", WAITS] {
        for (length, body) in [(Some(5), "hello"), (None, "5\r\nhello\r\n0\r\n\r\n")] {
            stream.write_all(format!("{}{}{}", head("PUT", "/nothing", length, more), body, NEXT).as_bytes()).unwrap();
            let (told, text) = read_answer(&mut stream);
            assert_eq!(told.status, "404", "{}", text);
            assert!(!text.contains("Connection"), "{}", text);
            assert_eq!(taken(&notes)[1], "before, with 5 bytes");
            assert_eq!(read_answer(&mut stream).0.text, "kept");
            taken(&notes);
        }
        // One of which a part came waits for the rest.
        stream.write_all(format!("{}he", head("PUT", "/nothing", Some(5), more)).as_bytes()).unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(stream.read(&mut [0u8; 1]).is_err());
        stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        stream.write_all(b"llo").unwrap();
        assert_eq!(read_answer(&mut stream).0.status, "404");
        assert_eq!(taken(&notes)[1], "before, with 5 bytes");
    }
    // HTTP/1.0 has no 100, and its field is ignored (#135).
    let mut old = connect(server.port(), "PUT /nothing HTTP/1.0\r\nHost: x\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n");
    old.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    assert!(old.read(&mut [0u8; 1]).is_err());
    old.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    old.write_all(b"hello").unwrap();
    assert_eq!(read_answer(&mut old).0.status, "404");
    assert_eq!(taken(&notes)[1], "before, with 5 bytes");
    // Nor is another expectation one to wait for, over HTTP/2 as over HTTP/1.1; and a length past the limit is refused.
    let mut client = connect_h2(server.port());
    for (id, more) in [(1, &[][..]), (3, &[("expect", "a-pony")][..])] {
        h2_head(&mut client, id, "PUT", "/nothing", Some(5), more);
        client.data(id, b"hello", true);
        let (answers, _) = client.answers(&[id]);
        assert_eq!((answers[0].status.as_str(), answers[0].reset), ("404", None));
        assert_eq!(taken(&notes)[1], "before, with 5 bytes");
    }
    h2_head(&mut client, 5, "PUT", "/nothing", Some(101), &[]);
    assert_eq!(client.answers(&[5]).0[0].status, "413");
    stream.write_all(head("PUT", "/nothing", Some(101), "").as_bytes()).unwrap();
    assert_eq!(read_answer(&mut stream).0.status, "413");
    assert_eq!(taken(&notes), ["refused 413", "refused 413"]);
    server.stop();
}

#[test]
fn a_route_that_takes_the_body_whole_still_asks_for_it_first() {
    let (app, notes) = app();
    let server = start(app);
    let mut stream = connect(server.port(), &head("PUT", "/kept", Some(5), WAITS));
    assert_eq!(read_answer(&mut stream).0.status, "100");
    assert_eq!(taken(&notes), Vec::<String>::new());
    stream.write_all(b"hello").unwrap();
    let (told, text) = read_answer(&mut stream);
    assert_eq!((told.status.as_str(), told.text.as_str()), ("200", "5 bytes"));
    assert!(!text.contains("Connection"), "{}", text);
    assert_eq!(taken(&notes)[1], "before, with 5 bytes");
    let mut client = connect_h2(server.port());
    h2_head(&mut client, 1, "PUT", "/kept", Some(5), &[WAITS_H2]);
    client.data(1, b"hello", true);
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].interim.as_slice(), answers[0].body.as_slice()), (&[String::from("100")][..], &b"5 bytes"[..]));
    assert_eq!(taken(&notes)[1], "before, with 5 bytes");
    // Past the limit it is refused as ever, before any filter.
    let mut stream = connect(server.port(), &head("PUT", "/kept", Some(101), WAITS));
    assert_eq!(read_answer(&mut stream).0.status, "413");
    assert_eq!(taken(&notes), ["refused 413"]);
    server.stop();
}

#[test]
fn a_stream_answered_by_its_head_is_stopped_with_no_error() {
    let (app, _) = app();
    let server = start(app);
    let mut client = connect_h2(server.port());
    h2_head(&mut client, 1, "PUT", "/nothing", None, &[WAITS_H2]);
    let mut code = None;
    while code.is_none() {
        let (header, payload) = client.frame().unwrap();
        if header.kind == kera_h2::frame::RST_STREAM {
            code = kera_h2::frame::rst_stream(&payload).ok();
        }
    }
    assert_eq!(code, Some(ErrorCode::NO_ERROR.0));
    server.stop();
}
