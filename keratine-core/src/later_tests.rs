//! Async handlers (#205), over HTTP/1.1 and HTTP/2 on the loopback; `keratine-tls` has them over TLS, and `keratine-otel` a trace
//! across a wait.

use std::any::Any;
use std::future::{poll_fn, ready};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use kera_async::{Limit, Reactor};
use kera_h2::ErrorCode;

use crate::h2_tests::H2Client;
use crate::stream_tests::{config, read_to, send, start, wait_for};
use crate::*;

/// Counts the handlers' futures that are alive, and sees to it that none is dropped where it would hold up every other.
struct Alive(Arc<AtomicUsize>);

impl Alive {
    fn new(count: &Arc<AtomicUsize>) -> Alive {
        count.fetch_add(1, Ordering::SeqCst);
        Alive(count.clone())
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        let on = String::from(thread::current().name().unwrap_or_default());
        assert!(on != "keratine-poller" && on != "kera-async", "dropped on {}", on);
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct State {
    reactor: Reactor,
    alive: Arc<AtomicUsize>,
    gate: Gate,
}

/// Holds futures until the test opens it.
#[derive(Clone, Default)]
struct Gate {
    kept: Arc<Mutex<(bool, Vec<Waker>)>>,
}

impl Gate {
    fn poll(&self, context: &mut Context<'_>) -> Poll<()> {
        let mut kept = self.kept.lock().unwrap();
        if kept.0 {
            return Poll::Ready(());
        }
        kept.1.push(context.waker().clone());
        Poll::Pending
    }

    fn open(&self) {
        let wakers = {
            let mut kept = self.kept.lock().unwrap();
            kept.0 = true;
            std::mem::take(&mut kept.1)
        };
        for waker in wakers {
            waker.wake();
        }
    }
}

/// Waits for the gate, and lends the state and the request to its future meanwhile.
async fn at_gate(state: &State, req: &Request) -> HandlerResult {
    let _alive = Alive::new(&state.alive);
    poll_fn(|context: &mut Context<'_>| state.gate.poll(context)).await;
    Ok(Response::text(format!("in at {}", req.path())))
}

fn millis(req: &Request) -> Result<Duration, HttpError> {
    Ok(Duration::from_millis(req.param_as::<u64>("ms")?.unwrap_or(0)))
}

/// Borrows the request and the state across its wait.
async fn wait(state: &State, req: &Request) -> HandlerResult {
    let _alive = Alive::new(&state.alive);
    let word = req.param("word").unwrap_or_default();
    state.reactor.sleep(millis(req)?).await;
    if word == "fail" {
        return Err(HttpError::bad_request("asked to fail"));
    }
    Ok(Response::text(format!("{} {}", word, req.body().len())))
}

async fn limited(state: &State, req: &Request) -> HandlerResult {
    match state.reactor.timeout(Limit::new("quote_timeout", Duration::from_millis(50)), wait(state, req)).await {
        Ok(answer) => answer,
        Err(_) => Err(HttpError::new(Status(504), "the other service took too long")),
    }
}

fn app(config: ServerConfig) -> (App, State) {
    let state = State { reactor: Reactor::start().unwrap(), alive: Arc::new(AtomicUsize::new(0)), gate: Gate::default() };
    let mut app = App::new();
    app.get_async("/wait", with_async(&state, |state, req| Box::pin(wait(state, req))));
    app.post_async("/wait", with_async(&state, |state, req| Box::pin(wait(state, req))));
    app.get_async("/limited", with_async(&state, |state, req| Box::pin(limited(state, req))));
    app.get_async("/gate", with_async(&state, |state, req| Box::pin(at_gate(state, req))));
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.after(|_: &Request, response: Response| response.with_header("X-After", "ran"));
    app.config(config);
    (app, state)
}

fn get(path: &str) -> String {
    format!("GET {} HTTP/1.1\r\nHost: x\r\n\r\n", path)
}

#[test]
fn a_future_lends_its_request_and_state() {
    let (app, state) = app(config());
    let response = app.handle(Request::new(Method::Post, "/wait?ms=20&word=hi").with_body("abc"));
    assert_eq!(response.body_text(), "hi 3");
    assert_eq!(response.header("X-After"), Some("ran"));
    assert_eq!(app.handle(Request::new(Method::Get, "/wait?ms=x")).status(), Status::BAD_REQUEST);
    assert_eq!(state.alive.load(Ordering::SeqCst), 0);
}

#[test]
fn one_worker_has_many_waiting() {
    let (app, state) = app(ServerConfig { workers: 1, ..config() });
    let server = start(app);
    let mut clients: Vec<_> = (0..100).map(|_| send(server.port(), &get("/gate"))).collect();
    wait_for("all wait", || state.alive.load(Ordering::SeqCst) == 100);
    // The one worker is free.
    assert!(read_to(&mut send(server.port(), &get("/health")), "ok").starts_with("HTTP/1.1 200"));
    state.gate.open();
    for client in &mut clients {
        assert!(read_to(client, "in at /gate").contains("X-After: ran"));
    }
    // Kept alive, and with a request that came ahead.
    let two = format!("{}{}", get("/wait?ms=20&word=one"), get("/wait?ms=20&word=two"));
    clients[0].write_all(two.as_bytes()).unwrap();
    read_to(&mut clients[0], "one 0");
    read_to(&mut clients[0], "two 0");
    assert!(read_to(&mut send(server.port(), &get("/wait?word=fail")), "asked to fail").starts_with("HTTP/1.1 400"));
    server.stop();
}

#[test]
fn one_worker_has_many_streams_waiting() {
    let (app, state) = app(ServerConfig { workers: 1, ..config() });
    let server = start(app);
    let mut client = H2Client::connect(server.port(), &[]);
    let ids: Vec<u32> = (0..100).map(|at| at * 2 + 1).collect();
    // One fewer than `max_concurrent_streams`, for `/health` on the same connection.
    for id in &ids[..99] {
        client.get(*id, "/gate");
    }
    let mut other = send(server.port(), &get("/gate"));
    wait_for("all wait", || state.alive.load(Ordering::SeqCst) == 100);
    client.get(199, "/health");
    assert_eq!(client.answers(&[199]).0[0].body, b"ok");
    assert!(read_to(&mut send(server.port(), &get("/health")), "ok").starts_with("HTTP/1.1 200"));
    state.gate.open();
    let (answers, _) = client.answers(&ids[..99]);
    assert!(answers.iter().all(|answer| answer.body == b"in at /gate"));
    read_to(&mut other, "in at /gate");
    server.stop();
}

/// Isn't ready the first three times, and is woken before it says so, so its server parks what has been woken already.
async fn yields(_: &Request) -> HandlerResult {
    let mut left = 3;
    poll_fn(move |context: &mut Context<'_>| {
        if left == 0 {
            return Poll::Ready(());
        }
        left -= 1;
        context.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
    Ok(Response::text("done"))
}

#[test]
fn a_wake_before_the_parking_is_seen() {
    let (mut app, _state) = app(config());
    app.path("/group", |group| {
        group.get_async("/yields", |req: &Request| Box::pin(yields(req)));
    });
    let server = start(app);
    assert!(read_to(&mut send(server.port(), &get("/group/yields")), "done").starts_with("HTTP/1.1 200"));
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/group/yields");
    assert_eq!(client.body(1, 4), (4, true));
    server.stop();
}

#[test]
fn a_time_runs_out() {
    let (app, state) = app(config());
    let server = start(app);
    assert!(read_to(&mut send(server.port(), &get("/limited?ms=5&word=hi")), "hi 0").starts_with("HTTP/1.1 200"));
    assert!(read_to(&mut send(server.port(), &get("/limited?ms=60000")), "\r\n\r\n").starts_with("HTTP/1.1 504"));
    // The handler's future went with its time, and so did its place in the timer.
    wait_for("nothing waits", || state.alive.load(Ordering::SeqCst) == 0 && state.reactor.waits().timers == 0);
    server.stop();
}

#[test]
fn a_client_that_leaves_drops_the_future() {
    let (app, state) = app(config());
    let server = start(app);
    let client = send(server.port(), &get("/wait?ms=60000"));
    wait_for("it waits", || state.reactor.waits().timers == 1);
    drop(client);
    wait_for("its future is gone", || state.alive.load(Ordering::SeqCst) == 0 && state.reactor.waits().timers == 0);
    server.stop();
}

#[test]
fn an_h2_client_that_resets_drops_the_future() {
    let (app, state) = app(config());
    let server = start(app);
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/wait?ms=60000");
    client.get(3, "/wait?ms=60000");
    wait_for("both wait", || state.reactor.waits().timers == 2);
    let mut out = Vec::new();
    kera_h2::write::rst_stream(&mut out, 1, ErrorCode::CANCEL.0);
    client.send(&out);
    wait_for("one is gone", || state.alive.load(Ordering::SeqCst) == 1);
    client.get(5, "/wait?ms=100&word=hi");
    assert_eq!(client.body(5, 4), (4, true));
    assert_eq!(state.reactor.waits().timers, 1);
    drop(client);
    wait_for("it is gone with its connection", || state.alive.load(Ordering::SeqCst) == 0);
    server.stop();
}

#[test]
fn a_stop_waits_for_the_futures_until_its_deadline() {
    for http2 in [false, true] {
        let (app, state) = app(ServerConfig { stop_timeout: Duration::from_millis(600), ..config() });
        let server = start(app);
        let port = server.port();
        let mut clients = Vec::new();
        let mut h2 = if http2 { Some(H2Client::connect(port, &[])) } else { None };
        match h2.as_mut() {
            Some(client) => {
                client.get(1, "/wait?ms=200&word=hi");
                client.get(3, "/wait?ms=60000");
            }
            None => clients.extend(["/wait?ms=200&word=hi", "/wait?ms=60000"].map(|path| send(port, &get(path)))),
        }
        wait_for("both wait", || state.reactor.waits().timers == 2);
        let stopped = server.stop();
        assert_eq!(stopped.cut, 1);
        assert!(stopped.took >= Duration::from_millis(600) && stopped.took < Duration::from_secs(3), "{:?}", stopped.took);
        wait_for("none is left", || state.alive.load(Ordering::SeqCst) == 0);
        match h2.as_mut() {
            Some(client) => assert_eq!(client.body(1, 4), (4, true)),
            None => {
                assert!(read_to(&mut clients[0], "hi 0").contains("Connection: close"));
                assert_eq!(clients[1].read(&mut [0u8; 10]).unwrap_or(0), 0);
            }
        }
    }
}

/// Keeps the request's query by its thread, as an observer that traces does.
#[derive(Clone, Default)]
struct Following {
    heard: Arc<Mutex<Vec<String>>>,
    at: Arc<Mutex<Vec<(String, String)>>>,
}

impl Following {
    fn arrive(&self, query: &str) {
        let here = String::from(thread::current().name().unwrap_or_default());
        let mut at = self.at.lock().unwrap();
        assert!(!at.iter().any(|(thread, _)| *thread == here));
        at.push((here, String::from(query)));
    }

    fn leave(&self) -> Option<String> {
        let here = String::from(thread::current().name().unwrap_or_default());
        let mut at = self.at.lock().unwrap();
        let place = at.iter().position(|(thread, _)| *thread == here)?;
        Some(at.remove(place).1)
    }
}

impl RequestObserver for Following {
    fn started(&self, request: &Request) {
        self.arrive(request.query_string());
    }

    fn finished(&self, request: &Request, _: &Outcome<'_>) {
        let was = self.leave().unwrap_or_default();
        self.heard.lock().unwrap().push(format!("{} as {}", request.query_string(), was));
    }

    fn set_aside(&self) -> Option<Box<dyn Any + Send>> {
        Some(Box::new(self.leave()?))
    }

    fn take_up(&self, kept: Box<dyn Any + Send>) {
        self.arrive(kept.downcast_ref::<String>().expect("its own"));
    }
}

#[test]
fn an_observer_follows_a_request_over_its_waits() {
    let (mut app, _state) = uploading(ServerConfig { workers: 2, ..config() });
    let observer = Following::default();
    app.observe(observer.clone());
    let server = start(app);
    let mut clients: Vec<_> = (0..20)
        .map(|at| match at % 2 {
            0 => send(server.port(), &get(&format!("/wait?ms={}&word=w{}", 20 + at % 7, at))),
            _ => send(server.port(), &post(&format!("/up?word=w{}", at), "abc")),
        })
        .collect();
    for (at, client) in clients.iter_mut().enumerate() {
        read_to(client, if at % 2 == 0 { " 0" } else { "3 bytes" });
    }
    wait_for("all ended", || observer.heard.lock().unwrap().len() == 20);
    for line in observer.heard.lock().unwrap().iter() {
        let (is, was) = line.split_once(" as ").unwrap();
        assert_eq!(is, was);
    }
    server.stop();
}

/// Limits that are far shorter than the wait.
fn short() -> ServerConfig {
    let limit = Duration::from_millis(200);
    ServerConfig { workers: 1, head_timeout: limit, body_timeout: limit, idle_timeout: limit, write_timeout: limit, ..config() }
}

#[test]
fn a_wait_is_no_client_that_is_late() {
    let (app, _state) = app(short());
    let server = start(app);
    let mut h2 = H2Client::connect(server.port(), &[]);
    h2.get(1, "/wait?ms=2500&word=hi");
    // The second has come while the first waits, and no worker is to read it before the first is answered.
    let mut ahead = send(server.port(), &format!("{}{}", get("/wait?ms=2500&word=one"), get("/health")));
    let mut later = send(server.port(), &get("/wait?ms=2500&word=one"));
    thread::sleep(Duration::from_millis(1000));
    later.write_all(get("/health").as_bytes()).unwrap();
    for client in [&mut ahead, &mut later] {
        assert!(read_to(client, "one 0").starts_with("HTTP/1.1 200"));
        assert!(read_to(client, "ok").contains("HTTP/1.1 200"));
    }
    assert_eq!(h2.body(1, 4), (4, true));
    let shared = server.shared();
    assert_eq!((shared.unread.load(Ordering::SeqCst), shared.turned_away.load(Ordering::SeqCst)), (0, 0));
    drop(shared);
    server.stop();
}

#[test]
fn a_ready_future_waits_for_a_held_worker_however_long() {
    let (mut app, state) = app(short());
    let is_over = Arc::new(AtomicBool::new(false));
    let is_held = Arc::new(AtomicBool::new(false));
    let (over, held) = (is_over.clone(), is_held.clone());
    app.get("/hold", move |_: &Request| {
        held.store(true, Ordering::SeqCst);
        while !over.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(2));
        }
        Ok(Response::text("held"))
    });
    let server = start(app);
    let mut h2 = H2Client::connect(server.port(), &[]);
    h2.get(1, "/wait?ms=600&word=hi");
    let mut client = send(server.port(), &get("/wait?ms=600&word=hi"));
    wait_for("both wait", || state.reactor.waits().timers == 2);
    let mut holder = send(server.port(), &get("/hold"));
    wait_for("the worker is held", || is_held.load(Ordering::SeqCst));
    wait_for("both are woken", || state.reactor.waits().timers == 0);
    // Past every limit, and past `body_timeout` more, after which #201 answers 503 to those who wait to be read.
    thread::sleep(Duration::from_millis(1500));
    is_over.store(true, Ordering::SeqCst);
    assert!(read_to(&mut client, "hi 0").starts_with("HTTP/1.1 200"));
    assert_eq!(h2.body(1, 4), (4, true));
    read_to(&mut holder, "held");
    server.stop();
}

struct User(String);

async fn current_user(state: &State, req: &Request) -> Result<User, HttpError> {
    state.reactor.sleep(Duration::from_millis(5)).await;
    match req.param("user") {
        Some(user) => Ok(User(user)),
        None => Err(HttpError::unauthorized("log in first")),
    }
}

fn signed_in<'a>(state: &'a State, req: &'a Request) -> Answering<'a, User> {
    Box::pin(current_user(state, req))
}

fn named(req: &Request) -> Result<User, HttpError> {
    req.require_param("user").map(User)
}

async fn me(state: &State, req: &Request, user: User) -> HandlerResult {
    state.reactor.sleep(Duration::from_millis(5)).await;
    Ok(Response::text(format!("{} at {}", user.0, req.path())))
}

#[test]
fn a_guard_may_wait_and_so_may_what_it_guards() {
    let (mut app, state) = app(config());
    app.get_async("/me", guarded_async(&state, |state, req| Box::pin(current_user(state, req)), |state, req, user: User| Box::pin(me(state, req, user))));
    // One for many routes, and one that doesn't wait.
    app.get_async("/name", guarded_async(&state, signed_in, |_, _, user: User| Box::pin(async move { Ok(Response::text(user.0)) })));
    app.get_async("/plain", guarded_async(&(), |_, req| Box::pin(ready(named(req))), |_, _, user: User| Box::pin(async move { Ok(Response::text(user.0)) })));
    let ask = |target: &str| app.handle(Request::new(Method::Get, target));
    assert_eq!(ask("/me?user=kera").body_text(), "kera at /me");
    assert_eq!(ask("/name?user=kera").body_text(), "kera");
    assert_eq!(ask("/plain?user=kera").body_text(), "kera");
    assert_eq!((ask("/me").status(), ask("/name").status(), ask("/plain").status()), (Status::UNAUTHORIZED, Status::UNAUTHORIZED, Status::BAD_REQUEST));
}

#[test]
fn every_method_has_its_own_name() {
    fn says(req: &Request) -> Answering<'_> {
        Box::pin(async move { Ok(Response::text(format!("{} {}", req.method(), req.path_param("id")?))) })
    }
    let mut app = App::new();
    app.get_async("/{id}", says).post_async("/{id}", says).put_async("/{id}", says).patch_async("/{id}", says).delete_async("/{id}", says);
    app.route_async(Method::Options, "/{id}", says);
    app.path("/api", |api| {
        api.get_async("/{id}", says).post_async("/{id}", says).put_async("/{id}", says).patch_async("/{id}", says).delete_async("/{id}", says);
        api.route_async(Method::Options, "/{id}", says);
    });
    for method in [Method::Get, Method::Post, Method::Put, Method::Patch, Method::Delete, Method::Options] {
        for path in ["/7", "/api/7"] {
            assert_eq!(app.handle(Request::new(method, path)).body_text(), format!("{} 7", method));
        }
    }
    // A HEAD is answered by the GET.
    assert_eq!(app.handle(Request::new(Method::Head, "/7")).status(), Status::OK);
}

/// Counts an upload's bytes, and waits before it says how many.
async fn counted(state: State, count: usize) -> HandlerResult {
    let _alive = Alive::new(&state.alive);
    state.reactor.sleep(Duration::from_millis(if count == 1 { 60_000 } else { 30 })).await;
    if count == 4 {
        return Err(HttpError::bad_request("four"));
    }
    Ok(Response::text(format!("{} bytes", count)))
}

fn uploading(config: ServerConfig) -> (App, State) {
    let (mut app, state) = app(config);
    let mine = state.clone();
    app.upload(Method::Post, "/up", 1000, move |_: &Request| {
        let state = mine.clone();
        let add = |so_far: &mut usize, piece: &[u8]| {
            *so_far += piece.len();
            Ok(())
        };
        Ok(Upload::fold_async(0usize, add, move |count| Box::pin(counted(state, count))))
    });
    let mine = state.clone();
    app.upload(Method::Post, "/form", 1000, move |req: &Request| {
        let state = mine.clone();
        let add = |so_far: &mut usize, piece: FormPiece<'_>| {
            if let FormPiece::Content(bytes) = piece {
                *so_far += bytes.len();
            }
            Ok(())
        };
        Upload::form_async(req, 0usize, add, move |count| Box::pin(counted(state, count)))
    });
    (app, state)
}

fn post(path: &str, body: &str) -> String {
    format!("POST {} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{}", path, body.len(), body)
}

#[test]
fn an_upload_s_end_may_wait() {
    let (app, state) = uploading(ServerConfig { workers: 1, ..config() });
    assert_eq!(app.handle(Request::new(Method::Post, "/up").with_body("abc")).body_text(), "3 bytes");
    assert_eq!(app.handle(Request::new(Method::Post, "/up").with_body("abcd")).status(), Status::BAD_REQUEST);
    let form = Form::new().with_file("a", "a.bin", "text/plain", b"hello".to_vec());
    assert_eq!(app.handle(Request::new(Method::Post, "/form").with_multipart(&form)).body_text(), "5 bytes");
    let server = start(app);
    let mut client = send(server.port(), &format!("{}{}", post("/up", "abc"), post("/up", "abcdef")));
    assert!(read_to(&mut client, "3 bytes").contains("X-After: ran"));
    // The connection goes on, with what came ahead.
    read_to(&mut client, "6 bytes");
    let mut h2 = H2Client::connect(server.port(), &[]);
    let fields = [(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/up")];
    for (id, body) in [(1, "abc"), (3, "a"), (5, "a")] {
        h2.headers(id, &fields, false);
        h2.data(id, body.as_bytes(), true);
    }
    assert_eq!(h2.body(1, 7), (7, true));
    let left = send(server.port(), &post("/up", "a"));
    wait_for("three wait", || state.alive.load(Ordering::SeqCst) == 3);
    let mut out = Vec::new();
    kera_h2::write::rst_stream(&mut out, 3, ErrorCode::CANCEL.0);
    h2.send(&out);
    wait_for("the reset one is gone", || state.alive.load(Ordering::SeqCst) == 2);
    drop(left);
    wait_for("the one whose client left is gone", || state.alive.load(Ordering::SeqCst) == 1);
    drop(h2);
    wait_for("the last is gone", || state.alive.load(Ordering::SeqCst) == 0 && state.reactor.waits().timers == 0);
    let shared = server.shared();
    wait_for("nothing is counted", || shared.app.unfinished() == 0);
    drop(shared);
    server.stop();
}

/// Takes a while to undo what its handler had begun.
struct Undoes {
    has_begun: Arc<AtomicBool>,
    is_done: Arc<AtomicBool>,
}

impl Drop for Undoes {
    fn drop(&mut self) {
        self.has_begun.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(100));
        self.is_done.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_stop_waits_for_a_future_that_is_being_dropped() {
    let (mut app, state) = app(ServerConfig { stop_timeout: Duration::from_millis(50), ..config() });
    let (has_begun, is_done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (began, done) = (has_begun.clone(), is_done.clone());
    let reactor = state.reactor.clone();
    app.get_async("/undoes", move |_: &Request| {
        let undoes = Undoes { has_begun: began.clone(), is_done: done.clone() };
        let sleep = reactor.sleep(Duration::from_secs(60));
        Box::pin(async move {
            let _undoes = undoes;
            sleep.await;
            Ok(Response::no_content())
        })
    });
    let server = start(app);
    let client = send(server.port(), &get("/undoes"));
    wait_for("it waits", || state.reactor.waits().timers == 1);
    drop(client);
    wait_for("it is being dropped", || has_begun.load(Ordering::SeqCst));
    server.stop();
    assert!(is_done.load(Ordering::SeqCst));
}

/// Needs no reactor: another thread wakes it.
#[test]
fn a_thread_of_the_program_s_own_may_wake_a_future() {
    let mut app = App::new();
    app.config(ServerConfig { workers: 1, ..config() });
    app.get_async("/thread", |_: &Request| {
        let told: Arc<Mutex<(bool, Option<Waker>)>> = Arc::new(Mutex::new((false, None)));
        let teller = told.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            let waker = {
                let mut told = teller.lock().unwrap();
                told.0 = true;
                told.1.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });
        Box::pin(async move {
            poll_fn(move |context: &mut Context<'_>| {
                let mut told = told.lock().unwrap();
                if told.0 {
                    return Poll::Ready(());
                }
                told.1 = Some(context.waker().clone());
                Poll::Pending
            })
            .await;
            Ok(Response::text("told"))
        })
    });
    assert_eq!(app.handle(Request::new(Method::Get, "/thread")).body_text(), "told");
    let server = start(app);
    read_to(&mut send(server.port(), &get("/thread")), "told");
    server.stop();
}
