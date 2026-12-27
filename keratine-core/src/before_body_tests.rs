//! The filters of the head alone, `before_body` (#234), over HTTP/1.1 and HTTP/2 on the loopback and by `App::handle`: that no
//! request comes to a handler around them, that they run once for each, before a client that waits is told to send its body,
//! and that what follows them finds the request whole. `keratine-client` has the same with a client that waits, and
//! `keratine-cors` with a preflight.

use std::any::Any;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::h2_tests::H2Client;
use crate::stream_tests::{config, start, wait_for};
use crate::unrouted_tests::{connect, connect_h2, head, read_answer, taken, told, Notes, Told, WAITS, WAITS_H2};
use crate::*;

/// Follows each request over its threads by what is on them, as a tracer does, and notes what it saw. A request is named by
/// its query.
#[derive(Clone, Default)]
struct Watch {
    notes: Notes,
    here: Arc<Mutex<Vec<(thread::ThreadId, String)>>>,
}

/// What it keeps for a request that is on no thread, which says so if it is let go of there.
struct Aside {
    name: Option<String>,
    notes: Notes,
}

impl Drop for Aside {
    fn drop(&mut self) {
        if let Some(name) = self.name.take() {
            self.notes.lock().unwrap().push(format!("{}: gone", name));
        }
    }
}

impl Watch {
    fn arrive(&self, name: String) {
        let mut here = self.here.lock().unwrap();
        let thread = thread::current().id();
        assert!(!here.iter().any(|(other, _)| *other == thread), "two requests on one thread");
        here.push((thread, name));
    }

    fn leave(&self) -> String {
        let mut here = self.here.lock().unwrap();
        let thread = thread::current().id();
        let at = here.iter().position(|(other, _)| *other == thread).expect("a request on this thread");
        here.remove(at).1
    }

    /// Notes `what` of the request that is on this thread.
    fn note(&self, what: String) {
        let thread = thread::current().id();
        let name = self.here.lock().unwrap().iter().find(|(other, _)| *other == thread).map(|(_, name)| name.clone());
        self.notes.lock().unwrap().push(format!("{}: {}", name.unwrap_or(String::from("no one")), what));
    }
}

impl RequestObserver for Watch {
    fn started(&self, request: &Request) {
        self.arrive(String::from(request.query_string()));
        self.note(String::from("started"));
    }

    fn finished(&self, _: &Request, outcome: &Outcome<'_>) {
        let error = outcome.error.map(|error| error.status().code());
        self.note(format!("finished {} {:?} {:?}", outcome.response.status().code(), outcome.route, error));
        self.leave();
    }

    fn set_aside(&self) -> Option<Box<dyn Any + Send>> {
        Some(Box::new(Aside { name: Some(self.leave()), notes: self.notes.clone() }))
    }

    fn take_up(&self, mut kept: Box<dyn Any + Send>) {
        self.arrive(kept.downcast_mut::<Aside>().and_then(|aside| aside.name.take()).expect("its own"));
    }

    fn refused(&self, refused: &Refused<'_>) {
        self.notes.lock().unwrap().push(format!("refused {}", refused.status.code()));
    }
}

/// What a handler was given, but for the body.
fn given(req: &Request) -> String {
    let team = req.path_param("team").unwrap_or("-");
    format!("{} {} {} {} from {}", req.method(), team, req.query_string(), req.header("X-User").unwrap_or("no one"), req.remote_addr().is_some())
}

/// An app that only a request with an `X-User` gets into, by a filter of its head, with a route of each kind that takes a body.
fn app(config: ServerConfig) -> (App, Watch) {
    let watch = Watch::default();
    let mut app = App::new();
    app.observe(watch.clone());
    let noted = watch.clone();
    app.before(move |req: &Request| {
        noted.note(format!("before, with {} bytes", req.body().len()));
        Ok(None)
    });
    let noted = watch.clone();
    let whole = move |req: &Request| {
        noted.note(format!("handler, with {} bytes", req.body().len()));
        Ok(Response::text(format!("{}: {}", given(req), req.body_text()?)))
    };
    app.route(Method::Put, "/kept", whole.clone());
    app.get("/kept", |_: &Request| Ok(Response::text("kept")));
    app.path("/teams/{team}", |team: &mut Routes| {
        team.path("/files", |files: &mut Routes| {
            files.put("/kept", whole);
        });
    });
    let noted = watch.clone();
    app.put_async("/later", move |req: &Request| {
        noted.note(format!("handler, with {} bytes", req.body().len()));
        Box::pin(later(req))
    });
    // Registered last, and it runs first.
    let noted = watch.clone();
    app.before_body(move |req: &Request| {
        noted.note(format!("head, with {} bytes and {:?}", req.body().len(), req.param("word")));
        if req.header("X-User").is_some() { Ok(None) } else { Err(HttpError::unauthorized("who?")) }
    });
    let noted = watch.clone();
    app.after(move |_: &Request, response: Response| {
        noted.note(format!("after {}", response.status().code()));
        response.with_header("X-After", "ran")
    });
    let noted = watch.clone();
    app.on_error(move |_: &Request, error: &HttpError| {
        noted.note(format!("page {}", error.status().code()));
        Response::text(format!("page: {}", error.message())).with_status(error.status())
    });
    app.config(config);
    (app, watch)
}

/// Adds a route that takes its body as it comes, for which a server's `max_buffered_bytes` is never less than a piece's room.
fn add_upload(app: &mut App, watch: &Watch) {
    let noted = watch.clone();
    app.upload(Method::Put, "/up", 100, move |req: &Request| {
        noted.note(format!("handler, with {} bytes", req.body().len()));
        let given = given(req);
        let add = |body: &mut Vec<u8>, piece: &[u8]| {
            body.extend_from_slice(piece);
            Ok(())
        };
        Ok(Upload::fold(Vec::new(), add, move |body| Ok(Response::text(format!("{}: {}", given, String::from_utf8_lossy(&body))))))
    });
}

/// Waits once, so that its answer is a future's.
async fn later(req: &Request) -> HandlerResult {
    let mut has_waited = false;
    std::future::poll_fn(|context| {
        if has_waited {
            return std::task::Poll::Ready(());
        }
        has_waited = true;
        context.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await;
    Ok(Response::text(format!("{}: {}", given(req), req.body_text()?)))
}

/// How a client sends its body.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Manner {
    /// It has none.
    Bare,
    /// At once, with its length or without.
    Whole(bool),
    /// Once it is told to.
    Waits(bool),
    /// It asks to be told, and sends it all the same.
    Hasty(bool),
}

const MANNERS: [Manner; 7] =
    [Manner::Bare, Manner::Whole(true), Manner::Whole(false), Manner::Waits(true), Manner::Waits(false), Manner::Hasty(true), Manner::Hasty(false)];

const BODY: &str = "word=hello";

/// The final answer to a PUT, and whether a 100 came before it.
struct Put {
    told: Told,
    is_asked: bool,
}

/// Sends a PUT over a connection of its own.
fn put(port: u16, is_h2: bool, target: &str, user: Option<&str>, manner: Manner) -> Put {
    let has_length = matches!(manner, Manner::Bare | Manner::Whole(true) | Manner::Waits(true) | Manner::Hasty(true));
    let is_asking = matches!(manner, Manner::Waits(_) | Manner::Hasty(_));
    let length = if manner == Manner::Bare { 0 } else { BODY.len() };
    let form = "application/x-www-form-urlencoded";
    if is_h2 {
        let mut client = connect_h2(port);
        let length = length.to_string();
        let mut fields = vec![(":method", "PUT"), (":scheme", "http"), (":authority", "x"), (":path", target), ("content-type", form)];
        fields.extend(user.map(|user| ("x-user", user)));
        if has_length {
            fields.push(("content-length", &length));
        }
        if is_asking {
            fields.push(WAITS_H2);
        }
        client.headers(1, &fields, manner == Manner::Bare);
        let mut is_asked = false;
        if let Manner::Waits(_) = manner {
            is_asked = is_told_to_send(&mut client);
        }
        if manner != Manner::Bare && (is_asked || !matches!(manner, Manner::Waits(_))) {
            client.data(1, BODY.as_bytes(), true);
        }
        let (answers, _) = client.answers(&[1]);
        assert!(answers[0].interim.len() <= 1);
        let is_asked = is_asked || !answers[0].interim.is_empty();
        return Put { told: told(&answers[0]), is_asked };
    }
    let mut more = format!("Content-Type: {}\r\n", form);
    if is_asking {
        more.push_str(WAITS);
    }
    if let Some(user) = user {
        more.push_str(&format!("X-User: {}\r\n", user));
    }
    let head = head("PUT", target, if has_length { Some(length) } else { None }, &more);
    let body = if has_length { String::from(BODY) } else { format!("{:x}\r\n{}\r\n0\r\n\r\n", BODY.len(), BODY) };
    let mut stream = match manner {
        Manner::Bare | Manner::Waits(_) => connect(port, &head),
        _ => connect(port, &format!("{}{}", head, body)),
    };
    let (mut told, _) = read_answer(&mut stream);
    let is_asked = told.status == "100";
    if is_asked {
        stream.write_all(body.as_bytes()).unwrap();
        told = read_answer(&mut stream).0;
    }
    Put { told, is_asked }
}

/// Reads until stream 1 has a head: whether it is a 100. A final answer is left to be read.
fn is_told_to_send(client: &mut H2Client) -> bool {
    loop {
        let (header, payload) = client.frame().expect("a frame");
        if header.kind != kera_h2::frame::HEADERS {
            continue;
        }
        // The first head of a connection has nothing in HPACK's table to refer to, so another decoder reads it.
        let fields = kera_hpack::Decoder::new().decode(&payload).unwrap();
        if fields[0].value == b"100" {
            client.decoder.decode(&payload).unwrap();
            return true;
        }
        client.unread(header, &payload);
        return false;
    }
}

/// The notes of the request that is named so, without its name.
fn of(notes: &[String], name: &str) -> Vec<String> {
    let prefix = format!("{}: ", name);
    notes.iter().filter_map(|note| note.strip_prefix(prefix.as_str())).map(String::from).collect()
}

fn count(notes: &[String], start: &str) -> usize {
    notes.iter().filter(|note| note.starts_with(start)).count()
}

/// The paths of `app`'s routes, each with its pattern, and one that no route has.
const PATHS: [(&str, Option<&str>); 6] = [
    ("/kept", Some("/kept")),
    ("/%6Bept", Some("/kept")),
    ("/teams/7/files/kept", Some("/teams/{team}/files/kept")),
    ("/later", Some("/later")),
    ("/up", Some("/up")),
    ("/nothing", None),
];

#[test]
fn no_request_comes_to_a_handler_around_it_and_it_runs_once_for_each() {
    let (mut app, watch) = app(config());
    add_upload(&mut app, &watch);
    let server = start(app);
    let mut at = 0;
    for is_h2 in [false, true] {
        for manner in MANNERS {
            for (path, route) in PATHS {
                for user in [None, Some("ann")] {
                    at += 1;
                    let name = format!("n={}", at);
                    let case = format!("{} over HTTP/{}, {:?}, by {:?}", path, if is_h2 { 2 } else { 1 }, manner, user);
                    let Put { told, is_asked } = put(server.port(), is_h2, &format!("{}?{}", path, name), user, manner);
                    let notes = of(&taken(&watch.notes), &name);
                    // It runs once, before all else, and finds nothing of the body, also where that has come.
                    assert_eq!(notes[..2], ["started", "head, with 0 bytes and None"], "{}", case);
                    assert_eq!((count(&notes, "started"), count(&notes, "head"), count(&notes, "finished"), count(&notes, "after")), (1, 1, 1, 1), "{}", case);
                    assert!(told.has_passed_after, "{}", case);
                    let Some(user) = user else {
                        assert_eq!(notes[2..], ["page 401", "after 401", "finished 401 None Some(401)"], "{}", case);
                        assert_eq!((told.status.as_str(), told.text.as_str(), is_asked), ("401", "page: who?", false), "{}", case);
                        continue;
                    };
                    // What follows it is what it is without it, once, and finds the request whole.
                    let is_unread = path == "/up" || (route.is_none() && (matches!(manner, Manner::Waits(_)) || (is_h2 && matches!(manner, Manner::Hasty(_)))));
                    let bytes = if is_unread || manner == Manner::Bare { 0 } else { BODY.len() };
                    let mut expected = vec![format!("before, with {} bytes", bytes)];
                    match route {
                        Some(route) => {
                            let team = if route.contains('{') { "7" } else { "-" };
                            let body = if manner == Manner::Bare { "" } else { BODY };
                            assert_eq!(told.text, format!("PUT {} {} {} from true: {}", team, name, user, body), "{}", case);
                            expected.extend([format!("handler, with {} bytes", bytes), String::from("after 200"), format!("finished 200 {:?} None", Some(route))]);
                        }
                        None => {
                            assert_eq!(told.status, "404", "{}", case);
                            expected.extend(["page 404", "after 404", "finished 404 None Some(404)"].map(String::from));
                        }
                    }
                    assert_eq!(notes[2..], expected, "{}", case);
                    if let Manner::Waits(_) = manner {
                        assert_eq!(is_asked, route.is_some(), "{}", case);
                    }
                }
            }
        }
    }
    assert_eq!(server.shared().budget.held(), 0);
    server.stop();
}

#[test]
fn it_is_the_same_without_a_network() {
    let (mut app, watch) = app(config());
    add_upload(&mut app, &watch);
    for (path, route) in PATHS {
        for waits in [false, true] {
            for user in [None, Some("ann")] {
                let mut request = Request::new(Method::Put, &format!("{}?n=1", path)).with_form(&[("word", "hello")]);
                if waits {
                    request = request.with_header("Expect", "100-continue");
                }
                if let Some(user) = user {
                    request = request.with_header("X-User", user);
                }
                let response = app.handle(request);
                let notes = of(&taken(&watch.notes), "n=1");
                assert_eq!(notes[..2], ["started", "head, with 0 bytes and None"]);
                assert_eq!((count(&notes, "head"), count(&notes, "finished")), (1, 1));
                let is_let_through = user.is_some();
                assert_eq!((count(&notes, "before"), count(&notes, "handler")), (is_let_through as usize, (is_let_through && route.is_some()) as usize));
                let status = if !is_let_through { 401 } else if route.is_some() { 200 } else { 404 };
                assert_eq!(response.status().code(), status);
                assert!(status != 200 || response.body_text().ends_with(": word=hello"));
            }
        }
    }
}

/// Reads for a moment, and gives whether nothing came.
fn is_silent(stream: &mut TcpStream) -> bool {
    stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let came = stream.read(&mut [0u8; 1]);
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    came.is_err()
}

/// Reads for a moment, and gives whether the head of an answer came.
fn has_head(client: &mut H2Client) -> bool {
    client.stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut is_there = false;
    while let Some((header, _)) = client.frame() {
        is_there |= header.kind == kera_h2::frame::HEADERS;
    }
    client.stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    is_there
}

/// An app whose filter of the head says that it runs, and then waits for the test; its body has half a second.
fn gated() -> (App, Watch, Receiver<()>, Sender<()>) {
    let (mut app, watch) = app(ServerConfig { body_timeout: Duration::from_millis(500), ..config() });
    let (runs, is_running) = channel();
    let (go, goes) = channel();
    let (runs, goes) = (Mutex::new(runs), Mutex::new(goes));
    app.before_body(move |_: &Request| {
        runs.lock().unwrap().send(()).unwrap();
        goes.lock().unwrap().recv().unwrap();
        Ok(None)
    });
    (app, watch, is_running, go)
}

#[test]
fn the_client_is_told_to_send_its_body_only_once_it_is_let_through() {
    let (app, watch, is_running, go) = gated();
    let server = start(app);
    let shared = server.shared();
    let mut stream = connect(server.port(), &head("PUT", "/kept?n=1", Some(5), &format!("X-User: ann\r\n{}", WAITS)));
    is_running.recv().unwrap();
    // The body has its room already, as for a client that doesn't wait.
    assert_eq!(shared.budget.held(), 5);
    assert!(is_silent(&mut stream));
    // Past `body_timeout`, which the filter's time isn't.
    thread::sleep(Duration::from_millis(700));
    go.send(()).unwrap();
    assert_eq!(read_answer(&mut stream).0.status, "100");
    assert_eq!(count(&of(&taken(&watch.notes), "n=1"), "before"), 0);
    thread::sleep(Duration::from_millis(200));
    // The next request comes right behind the body, and waits too.
    stream.write_all(format!("hello{}", head("PUT", "/kept?n=2", None, &format!("X-User: bob\r\n{}", WAITS))).as_bytes()).unwrap();
    let (told, text) = read_answer(&mut stream);
    assert!(told.text.ends_with("ann from true: hello") && !text.contains("Connection"), "{}", text);
    is_running.recv().unwrap();
    assert!(is_silent(&mut stream));
    go.send(()).unwrap();
    assert_eq!(read_answer(&mut stream).0.status, "100");
    stream.write_all(b"3\r\nabc\r\n0\r\n\r\n").unwrap();
    assert!(read_answer(&mut stream).0.text.ends_with("bob from true: abc"));

    let mut client = connect_h2(server.port());
    h2_put(&mut client, 1, "/kept?n=3", Some("5"));
    is_running.recv().unwrap();
    assert_eq!(shared.budget.held(), 5);
    // The connection's other streams go on meanwhile.
    client.headers(3, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/kept?n=4"), ("x-user", "eve")], true);
    is_running.recv().unwrap();
    thread::sleep(Duration::from_millis(700));
    assert!(!has_head(&mut client));
    go.send(()).unwrap();
    go.send(()).unwrap();
    let (answers, _) = client.answers(&[3]);
    assert_eq!(answers[0].body, b"kept");
    wait_for("its filter is done", || count(&of(&watch.notes.lock().unwrap(), "n=3"), "head") == 1);
    client.data(1, b"hello", true);
    let (answers, _) = client.answers(&[1]);
    assert!(answers[0].body.ends_with(b"ann from true: hello"), "{:?}", answers[0]);
    assert_eq!(count(&of(&taken(&watch.notes), "n=3"), "head"), 1);
    // One that sends its body while the filter runs isn't told to, and nothing more comes from it to have the body looked at.
    h2_put(&mut client, 5, "/kept?n=5", None);
    is_running.recv().unwrap();
    client.data(5, b"early", true);
    wait_for("the body has come", || shared.budget.held() == 5);
    go.send(()).unwrap();
    let (answers, _) = client.answers(&[5]);
    assert!(answers[0].interim.is_empty() && answers[0].body.ends_with(b"ann from true: early"), "{:?}", answers[0]);
    server.stop();
}

fn h2_put(client: &mut H2Client, id: u32, target: &str, length: Option<&str>) {
    let mut fields = vec![(":method", "PUT"), (":scheme", "http"), (":authority", "x"), (":path", target), ("x-user", "ann"), WAITS_H2];
    fields.extend(length.map(|length| ("content-length", length)));
    client.headers(id, &fields, false);
}

#[test]
fn those_of_the_head_all_run_first_and_each_kind_from_the_outside_in() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let note = |name: &'static str| {
        let ran = ran.clone();
        move |_: &Request| {
            ran.lock().unwrap().push(name);
            Ok(None)
        }
    };
    let mut app = App::new();
    app.path("/a", |a: &mut Routes| {
        a.path("/b", |b: &mut Routes| {
            b.before(note("b"));
            b.before_body(note("b head"));
            b.put("/", |_: &Request| Ok(Response::text("ok")));
        });
        a.before(note("a"));
        a.before_body(note("a head")).before_body(note("a head 2"));
    });
    app.before(note("app"));
    app.before_body(note("app head"));
    app.put("/c", |_: &Request| Ok(Response::text("ok")));
    app.config(config());
    let server = start(app);
    for is_h2 in [false, true] {
        for manner in MANNERS {
            for (path, expected) in [
                ("/a/b", &["app head", "a head", "a head 2", "b head", "app", "a", "b"][..]),
                ("/a/none", &["app head", "a head", "a head 2", "app", "a"][..]),
                ("/a%2Fb/x", &["app head", "a head", "a head 2", "b head", "app", "a", "b"][..]),
                ("/c", &["app head", "app"][..]),
            ] {
                put(server.port(), is_h2, path, None, manner);
                assert_eq!(std::mem::take(&mut *ran.lock().unwrap()), expected, "{} {:?} {}", path, manner, is_h2);
            }
        }
    }
    server.stop();
}

#[test]
fn a_filter_that_checks_a_signature_over_the_body_finds_the_whole_of_it() {
    let sum = |bytes: &[u8]| bytes.iter().map(|&byte| u64::from(byte)).sum::<u64>().to_string();
    let mut app = App::new();
    app.before_body(|req: &Request| if req.header("X-User").is_some() { Ok(None) } else { Err(HttpError::unauthorized("who?")) });
    app.before(move |req: &Request| if req.header("X-Sum") == Some(sum(req.body()).as_str()) { Ok(None) } else { Err(HttpError::forbidden("not signed")) });
    app.post("/hook", |req: &Request| Ok(Response::text(req.body().len().to_string())));
    app.config(config());
    let server = start(app);
    let body: Vec<u8> = (0..40_000u32).map(|at| (at % 251) as u8).collect();
    for (signed, status, text) in [(sum(&body), "200", "40000"), (sum(&body[2..]), "403", "not signed"), (String::from("0"), "403", "not signed")] {
        let mut stream = connect(server.port(), &head("POST", "/hook", Some(body.len()), &format!("X-User: ann\r\nX-Sum: {}\r\n{}", signed, WAITS)));
        assert_eq!(read_answer(&mut stream).0.status, "100");
        stream.write_all(&body).unwrap();
        let told = read_answer(&mut stream).0;
        assert_eq!((told.status.as_str(), told.text.as_str()), (status, text));
        let mut client = connect_h2(server.port());
        let fields = [(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/hook"), ("x-user", "ann"), ("x-sum", &signed), WAITS_H2];
        client.headers(1, &fields, false);
        assert!(is_told_to_send(&mut client));
        for piece in body.chunks(10_000) {
            client.data(1, piece, false);
        }
        client.data(1, b"", true);
        let (answers, _) = client.answers(&[1]);
        assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), (status, text.as_bytes()));
    }
    server.stop();
}

/// Asks for `/kept` by a client that waits, and reads its 100.
fn let_through(port: u16, name: &str, length: Option<usize>) -> TcpStream {
    let mut stream = connect(port, &head("PUT", &format!("/kept?{}", name), length, &format!("X-User: ann\r\n{}", WAITS)));
    assert_eq!(read_answer(&mut stream).0.status, "100");
    stream
}

fn let_through_h2(port: u16, name: &str, length: Option<&str>) -> H2Client {
    let mut client = connect_h2(port);
    h2_put(&mut client, 1, &format!("/kept?{}", name), length);
    assert!(is_told_to_send(&mut client));
    client
}

#[test]
fn a_body_that_fails_once_it_is_let_through_ends_a_request_that_has_begun() {
    let (app, watch) = app(ServerConfig { max_body_bytes: 100, max_buffered_bytes: 100, body_timeout: Duration::from_millis(600), ..config() });
    let server = start(app);
    let shared = server.shared();
    let ended = |name: &str, code: u16| {
        let notes = taken(&watch.notes);
        let expected = [
            String::from("started"),
            String::from("head, with 0 bytes and None"),
            format!("page {}", code),
            format!("after {}", code),
            format!("finished {} None Some({})", code, code),
        ];
        assert_eq!(of(&notes, name), expected, "{}", name);
        assert_eq!(count(&notes, "refused"), 0, "{}", name);
        wait_for("its room is back", || shared.budget.held() == 0);
    };
    // Too long, framed wrong, and too late, with a length and without.
    for (length, sent, code) in [(None, "65\r\n", 413), (None, "zz\r\n", 400), (None, "3\r\nabc\r\n", 408), (Some(5), "he", 408)] {
        let mut stream = let_through(server.port(), "n=1", length);
        stream.write_all(sent.as_bytes()).unwrap();
        let (told, text) = read_answer(&mut stream);
        assert_eq!((told.status, told.has_passed_after), (code.to_string(), true), "{:?}", sent);
        assert!(text.contains("\r\nConnection: close\r\n"), "{}", text);
        ended("n=1", code);
    }
    for (length, sent, code) in [(None, 101, 413), (None, 3, 408), (Some("5"), 2, 408)] {
        let mut client = let_through_h2(server.port(), "n=2", length);
        client.data(1, &vec![b'x'; sent], false);
        let (answers, _) = client.answers(&[1]);
        assert_eq!((answers[0].status.clone(), answers[0].field("x-after").is_some()), (code.to_string(), true), "{}", sent);
        ended("n=2", code);
    }
    // No room for what comes of one whose length isn't known, while another body holds all of it.
    let mut other = connect_h2(server.port());
    let mut first = let_through(server.port(), "n=3", None);
    let mut second = let_through_h2(server.port(), "n=4", None);
    taken(&watch.notes);
    other.headers(1, &[(":method", "PUT"), (":scheme", "http"), (":authority", "x"), (":path", "/kept?n=5"), ("content-length", "100")], false);
    wait_for("the other body has its room", || shared.budget.held() == 100);
    first.write_all(b"5\r\nhello\r\n").unwrap();
    second.data(1, b"hello", true);
    let (told, text) = read_answer(&mut first);
    assert!(told.status == "503" && text.contains("\r\nRetry-After: 1\r\n"), "{}", text);
    let (answers, _) = second.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].field("retry-after").as_deref()), ("503", Some("1")));
    let notes = taken(&watch.notes);
    assert_eq!((of(&notes, "n=3").last().unwrap().as_str(), of(&notes, "n=4").last().unwrap().as_str()), ("finished 503 None Some(503)", "finished 503 None Some(503)"));
    server.stop();
}

#[test]
fn its_length_and_its_room_come_before_it() {
    let (app, watch) = app(ServerConfig { max_body_bytes: 100, max_buffered_bytes: 100, ..config() });
    let server = start(app);
    let shared = server.shared();
    let other = connect(server.port(), &head("PUT", "/kept?n=1", Some(60), ""));
    wait_for("the other body has its room", || shared.budget.held() == 60);
    for (length, status) in [(101, "413"), (41, "503")] {
        let mut stream = connect(server.port(), &head("PUT", "/kept?n=2", Some(length), WAITS));
        assert_eq!(read_answer(&mut stream).0.status, status);
        let mut client = connect_h2(server.port());
        h2_put(&mut client, 1, "/kept?n=2", Some(&length.to_string()));
        let (answers, _) = client.answers(&[1]);
        assert_eq!((answers[0].status.as_str(), answers[0].interim.len()), (status, 0));
        let refused = format!("refused {}", status);
        assert_eq!(taken(&watch.notes), [refused.clone(), refused]);
    }
    drop(other);
    server.stop();
}

#[test]
fn a_client_that_leaves_once_it_is_let_through_leaves_nothing() {
    let (app, watch) = app(config());
    let server = start(app);
    let shared = server.shared();
    let is_gone = |name: &str| {
        wait_for("it is let go of", || of(&watch.notes.lock().unwrap(), name).last().is_some_and(|note| note == "gone"));
        assert_eq!(of(&taken(&watch.notes), name).len(), 3);
        wait_for("its room is back", || shared.budget.held() == 0);
    };
    let mut stream = let_through(server.port(), "n=1", Some(5));
    stream.write_all(b"he").unwrap();
    drop(stream);
    is_gone("n=1");
    drop(let_through_h2(server.port(), "n=2", Some("5")));
    is_gone("n=2");
    let mut client = let_through_h2(server.port(), "n=3", Some("5"));
    let mut reset = Vec::new();
    kera_h2::write::rst_stream(&mut reset, 1, kera_h2::ErrorCode::CANCEL.0);
    client.send(&reset);
    is_gone("n=3");
    // Its place is free, and the connection goes on.
    client.headers(3, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/kept?n=4"), ("x-user", "ann")], true);
    assert_eq!(client.answers(&[3]).0[0].body, b"kept");
    server.stop();
}

#[test]
fn a_client_that_leaves_while_it_runs_leaves_nothing() {
    let (app, watch, is_running, go) = gated();
    let server = start(app);
    let shared = server.shared();
    let mut client = connect_h2(server.port());
    h2_put(&mut client, 1, "/kept?n=1", Some("5"));
    is_running.recv().unwrap();
    let mut reset = Vec::new();
    kera_h2::write::rst_stream(&mut reset, 1, kera_h2::ErrorCode::CANCEL.0);
    client.send(&reset);
    client.headers(3, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/kept?n=2"), ("x-user", "ann")], true);
    is_running.recv().unwrap();
    go.send(()).unwrap();
    go.send(()).unwrap();
    assert_eq!(client.answers(&[3]).0[0].body, b"kept");
    wait_for("it is let go of", || of(&watch.notes.lock().unwrap(), "n=1") == ["started", "head, with 0 bytes and None", "gone"]);
    wait_for("its room is back", || shared.budget.held() == 0);
    server.stop();
}

#[test]
fn a_path_that_has_none_is_as_it_was() {
    let watch = Watch::default();
    let mut app = App::new();
    app.observe(watch.clone());
    app.path("/admin", |admin: &mut Routes| {
        admin.before_body(|_: &Request| Err(HttpError::unauthorized("who?")));
    });
    app.put("/kept", |req: &Request| Ok(Response::text(req.body().len().to_string())));
    app.put("/admin/list", |_: &Request| Ok(Response::text("all")));
    app.config(ServerConfig { max_body_bytes: 100, ..config() });
    let server = start(app);
    // Nothing of it has begun before its body is whole.
    let mut stream = let_through(server.port(), "n=1", None);
    let mut client = let_through_h2(server.port(), "n=1", None);
    assert_eq!(taken(&watch.notes), Vec::<String>::new());
    stream.write_all(b"65\r\n").unwrap();
    client.data(1, &[b'x'; 101], false);
    assert_eq!((read_answer(&mut stream).0.status.as_str(), client.answers(&[1]).0[0].status.as_str()), ("413", "413"));
    assert_eq!(taken(&watch.notes), ["refused 413", "refused 413"]);
    // A route that was registered elsewhere is behind the group's filter, however its path is written.
    for is_h2 in [false, true] {
        for path in ["/admin/list", "/%61dmin/list", "/admin", "/admin/nothing"] {
            let Put { told, is_asked } = put(server.port(), is_h2, path, Some("ann"), Manner::Waits(true));
            assert_eq!((told.status.as_str(), is_asked), ("401", false), "{} {}", path, is_h2);
        }
    }
    server.stop();
}

#[test]
fn a_connection_goes_on_after_its_refusal_where_the_body_has_come() {
    let (app, _) = app(config());
    let server = start(app);
    let mut stream = connect(server.port(), "");
    for more in ["", WAITS] {
        stream.write_all(format!("{}hello", head("PUT", "/kept", Some(5), more)).as_bytes()).unwrap();
        let (told, text) = read_answer(&mut stream);
        assert!(told.status == "401" && !text.contains("Connection"), "{}", text);
    }
    // One that has yet to come, and may never, ends it.
    stream.write_all(head("PUT", "/kept", Some(5), WAITS).as_bytes()).unwrap();
    let (told, text) = read_answer(&mut stream);
    assert!(told.status == "401" && text.contains("\r\nConnection: close\r\n"), "{}", text);
    assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);
    let mut client = connect_h2(server.port());
    client.headers(1, &[(":method", "PUT"), (":scheme", "http"), (":authority", "x"), (":path", "/kept"), WAITS_H2], false);
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].interim.len()), ("401", 0));
    client.data(1, b"hello", true);
    client.headers(3, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/kept"), ("x-user", "ann")], true);
    assert_eq!(client.answers(&[3]).0[0].body, b"kept");
    server.stop();
}

/// Holds as many workers as it is asked to, in a handler of `/hold`.
fn holding(app: &mut App) -> (Receiver<()>, Sender<()>) {
    let (runs, is_running) = channel();
    let (go, goes) = channel();
    let (runs, goes) = (Mutex::new(runs), Arc::new(Mutex::new(goes)));
    app.get("/hold", move |_: &Request| {
        runs.lock().unwrap().send(()).unwrap();
        // One at a time takes the lock, and the others wait for it as well.
        goes.lock().unwrap().recv().unwrap();
        Ok(Response::text("held"))
    });
    (is_running, go)
}

fn h2_hold(client: &mut H2Client, id: u32) {
    client.headers(id, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/hold?n=9"), ("x-user", "ann")], true);
}

#[test]
fn a_body_that_finds_no_place_in_the_queue_is_refused_as_one_that_has_begun() {
    let (mut app, watch) = app(ServerConfig { max_queued_requests: 1, ..config() });
    let (is_running, go) = holding(&mut app);
    let server = start(app);
    let shared = server.shared();
    let mut client = let_through_h2(server.port(), "n=1", None);
    // Three of its requests run, which is all that one connection may have of four workers, and one waits.
    for id in [3, 5, 7] {
        h2_hold(&mut client, id);
        is_running.recv().unwrap();
    }
    h2_hold(&mut client, 9);
    wait_for("one waits", || shared.queued() == 1);
    client.data(1, b"hello", true);
    let (answers, _) = client.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].field("retry-after").as_deref()), ("503", Some("1")));
    assert_eq!(of(&taken(&watch.notes), "n=1").last().unwrap(), "finished 503 None Some(503)");
    for _ in 0..4 {
        go.send(()).unwrap();
    }
    assert!(client.answers(&[3, 5, 7, 9]).0.iter().all(|answer| answer.body == b"held"));
    assert_eq!(shared.queued(), 0);
    server.stop();
}

#[test]
fn a_body_that_no_worker_reads_in_time_is_refused_as_one_that_has_begun() {
    let (mut app, watch) = app(ServerConfig { workers: 2, body_timeout: Duration::from_millis(400), ..config() });
    let (is_running, go) = holding(&mut app);
    let server = start(app);
    let mut first = let_through(server.port(), "n=1", Some(5));
    let mut second = let_through_h2(server.port(), "n=2", Some("5"));
    let mut holding = Vec::new();
    for _ in 0..2 {
        holding.push(connect(server.port(), "GET /hold?n=9 HTTP/1.1\r\nHost: x\r\nX-User: ann\r\n\r\n"));
        is_running.recv().unwrap();
    }
    first.write_all(b"hello").unwrap();
    second.data(1, b"hello", true);
    // Its time, and as long again for a worker to come.
    thread::sleep(Duration::from_millis(1600));
    for _ in 0..2 {
        go.send(()).unwrap();
    }
    assert_eq!(read_answer(&mut first).0.status, "503");
    assert_eq!(second.answers(&[1]).0[0].status, "503");
    let notes = taken(&watch.notes);
    for name in ["n=1", "n=2"] {
        assert_eq!(of(&notes, name)[1..], ["head, with 0 bytes and None", "page 503", "after 503", "finished 503 None Some(503)"], "{}", name);
    }
    server.stop();
}
