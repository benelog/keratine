//! Async handlers, an experiment (#193), over HTTP/1.1 and HTTP/2 on the loopback.

use std::any::Any;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::ErrorCode;

use crate::h2_tests::H2Client;
use crate::stream_tests::{config, read_to, send, start, wait_for};
use crate::*;

/// Counts the handlers' futures that are alive.
struct Alive(Arc<AtomicUsize>);

impl Alive {
    fn new(count: &Arc<AtomicUsize>) -> Alive {
        count.fetch_add(1, Ordering::SeqCst);
        Alive(count.clone())
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct State {
    timer: Timer,
    alive: Arc<AtomicUsize>,
}

fn millis(req: &Request) -> Result<Duration, HttpError> {
    Ok(Duration::from_millis(req.param_as::<u64>("ms")?.unwrap_or(0)))
}

/// Borrows the request and the state across its wait.
async fn wait(state: &State, req: &Request) -> HandlerResult {
    let _alive = Alive::new(&state.alive);
    let word = req.param("word").unwrap_or_default();
    state.timer.sleep(millis(req)?).await;
    if word == "fail" {
        return Err(HttpError::bad_request("asked to fail"));
    }
    Ok(Response::text(format!("{} {}", word, req.body().len())))
}

async fn limited(state: &State, req: &Request) -> HandlerResult {
    match state.timer.timeout(Duration::from_millis(50), wait(state, req)).await {
        Ok(answer) => answer,
        Err(Elapsed) => Err(HttpError::new(Status(504), "the other service took too long")),
    }
}

fn app(config: ServerConfig) -> (App, State) {
    let state = State { timer: Timer::start().unwrap(), alive: Arc::new(AtomicUsize::new(0)) };
    let mut app = App::new();
    app.get_async("/wait", with_async(&state, |state: &State, req: &Request| Box::pin(wait(state, req))));
    app.route_async(Method::Post, "/wait", with_async(&state, |state: &State, req: &Request| Box::pin(wait(state, req))));
    app.get_async("/limited", with_async(&state, |state: &State, req: &Request| Box::pin(limited(state, req))));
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
    let began = Instant::now();
    let mut clients: Vec<_> = (0..100).map(|_| send(server.port(), &get("/wait?ms=300&word=hi"))).collect();
    wait_for("all wait", || state.alive.load(Ordering::SeqCst) == 100);
    // The one worker is free.
    assert!(read_to(&mut send(server.port(), &get("/health")), "ok").starts_with("HTTP/1.1 200"));
    for client in &mut clients {
        assert!(read_to(client, "hi 0").contains("X-After: ran"));
    }
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    // Kept alive, and with a request that came ahead.
    let two = format!("{}{}", get("/wait?ms=20&word=one"), get("/wait?ms=20&word=two"));
    clients[0].write_all(two.as_bytes()).unwrap();
    read_to(&mut clients[0], "one 0");
    read_to(&mut clients[0], "two 0");
    assert!(read_to(&mut send(server.port(), &get("/wait?word=fail")), "asked to fail").starts_with("HTTP/1.1 400"));
    server.stop();
}

/// Isn't ready the first three times, and is woken before it says so, so its server parks what has been woken already.
async fn yields(_: &Request) -> HandlerResult {
    let mut left = 3;
    std::future::poll_fn(move |context: &mut Context<'_>| {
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
    app.get_async("/yields", |req: &Request| Box::pin(yields(req)));
    let server = start(app);
    assert!(read_to(&mut send(server.port(), &get("/yields")), "done").starts_with("HTTP/1.1 200"));
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/yields");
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
    wait_for("nothing waits", || state.alive.load(Ordering::SeqCst) == 0 && state.timer.waiting() == 0);
    server.stop();
}

#[test]
fn a_client_that_leaves_drops_the_future() {
    let (app, state) = app(config());
    let server = start(app);
    let client = send(server.port(), &get("/wait?ms=60000"));
    wait_for("it waits", || state.timer.waiting() == 1);
    drop(client);
    wait_for("its future is gone", || state.alive.load(Ordering::SeqCst) == 0 && state.timer.waiting() == 0);
    server.stop();
}

#[test]
fn an_h2_client_that_resets_drops_the_future() {
    let (app, state) = app(config());
    let server = start(app);
    let mut client = H2Client::connect(server.port(), &[]);
    client.get(1, "/wait?ms=60000");
    client.get(3, "/wait?ms=60000");
    wait_for("both wait", || state.timer.waiting() == 2);
    let mut out = Vec::new();
    kera_h2::write::rst_stream(&mut out, 1, ErrorCode::CANCEL.0);
    client.send(&out);
    wait_for("one is gone", || state.alive.load(Ordering::SeqCst) == 1);
    client.get(5, "/wait?ms=100&word=hi");
    assert_eq!(client.body(5, 4), (4, true));
    assert_eq!(state.timer.waiting(), 1);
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
        wait_for("both wait", || state.timer.waiting() == 2);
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
    let (mut app, _state) = app(ServerConfig { workers: 2, ..config() });
    let observer = Following::default();
    app.observe(observer.clone());
    let server = start(app);
    let mut clients: Vec<_> = (0..20).map(|at| send(server.port(), &get(&format!("/wait?ms={}&word=w{}", 20 + at % 7, at)))).collect();
    for client in &mut clients {
        read_to(client, " 0");
    }
    wait_for("all ended", || observer.heard.lock().unwrap().len() == 20);
    for line in observer.heard.lock().unwrap().iter() {
        let (is, was) = line.split_once(" as ").unwrap();
        assert_eq!(is, was);
    }
    server.stop();
}
