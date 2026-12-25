//! Async handlers over TLS, by HTTP/1.1 and by HTTP/2 (#205): many wait on one worker, and those whose client leaves are let go.

use std::future::poll_fn;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{Limit, Reactor};
use keratine::{with_async, App, HandlerResult, HttpError, Listen, Request, Response, Server, ServerConfig, Status};
use keratine_client::ClientConfig;

use crate::tests::{client, connect, tls, tls_port};

#[derive(Clone)]
struct State {
    reactor: Reactor,
    waiting: Arc<AtomicUsize>,
    /// Whether the futures may go on, and whom to wake then.
    gate: Arc<Mutex<(bool, Vec<Waker>)>>,
}

struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl State {
    fn open(&self) {
        let wakers = {
            let mut gate = self.gate.lock().unwrap();
            gate.0 = true;
            std::mem::take(&mut gate.1)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn wait_for(&self, count: usize) {
        let started = Instant::now();
        while self.waiting.load(Ordering::SeqCst) != count {
            assert!(started.elapsed() < Duration::from_secs(30), "{} wait, not {}", self.waiting.load(Ordering::SeqCst), count);
            thread::sleep(Duration::from_millis(2));
        }
    }
}

async fn at_gate(state: &State, req: &Request) -> HandlerResult {
    state.waiting.fetch_add(1, Ordering::SeqCst);
    let _waiting = Waiting(&state.waiting);
    poll_fn(|context: &mut Context<'_>| {
        let mut gate = state.gate.lock().unwrap();
        if gate.0 {
            return Poll::Ready(());
        }
        gate.1.push(context.waker().clone());
        Poll::Pending
    })
    .await;
    Ok(Response::text(format!("{} {}", req.scheme(), req.require_param("n")?)))
}

async fn limited(state: &State, req: &Request) -> HandlerResult {
    let limit = Limit::new("gate_timeout", Duration::from_millis(50));
    match state.reactor.timeout(limit, at_gate(state, req)).await {
        Ok(answer) => answer,
        Err(elapsed) => Err(HttpError::new(Status(504), &elapsed.to_string())),
    }
}

fn serve() -> (Server, State) {
    let state = State { reactor: Reactor::start().unwrap(), waiting: Arc::new(AtomicUsize::new(0)), gate: Arc::new(Mutex::new((false, Vec::new()))) };
    let mut app = App::new();
    app.get_async("/gate", with_async(&state, |state, req| Box::pin(at_gate(state, req))));
    app.get_async("/limited", with_async(&state, |state, req| Box::pin(limited(state, req))));
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.config(ServerConfig { workers: 1, stop_timeout: Duration::from_millis(500), ..ServerConfig::default() });
    let server = app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls())]).unwrap();
    (server, state)
}

#[test]
fn a_hundred_wait_over_tls_on_one_worker() {
    for http2 in [false, true] {
        let (server, state) = serve();
        let origin = format!("https://localhost:{}", tls_port(&server));
        // The answers wait until all the requests have come.
        let long = Duration::from_secs(60);
        let client = Arc::new(client(http2).with_config(ClientConfig { head_timeout: long, body_timeout: long, http2, ..ClientConfig::default() }));
        let asking: Vec<_> = (0..100)
            .map(|n| {
                let (client, url) = (client.clone(), format!("{}/gate?n={}", origin, n));
                thread::spawn(move || {
                    let answer = client.get(&url).unwrap();
                    (answer.is_http2(), String::from(answer.text().unwrap()))
                })
            })
            .collect();
        state.wait_for(100);
        // The one worker is free, for a handshake too: over HTTP/2 the hundred have taken all the streams of their connection.
        assert_eq!(crate::tests::client(http2).get(&format!("{}/health", origin)).unwrap().text().unwrap(), "ok");
        assert_eq!(state.waiting.load(Ordering::SeqCst), 100);
        state.open();
        for (n, asking) in asking.into_iter().enumerate() {
            assert_eq!(asking.join().unwrap(), (http2, format!("https {}", n)));
        }
        server.stop();
    }
}

#[test]
fn a_time_runs_out_and_clients_leave_over_tls() {
    let (server, state) = serve();
    let port = tls_port(&server);
    for http2 in [false, true] {
        assert_eq!(client(http2).get(&format!("https://localhost:{}/limited?n=1", port)).unwrap().status(), 504);
        state.wait_for(0);
    }
    let mut stream = connect(port);
    stream.write_all(b"GET /gate?n=1 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    state.wait_for(1);
    drop(stream);
    state.wait_for(0);
    // Over HTTP/2, one that gives up resets its stream, or closes the connection.
    let brief = client(true).with_config(ClientConfig { head_timeout: Duration::from_millis(500), http2: true, ..ClientConfig::default() });
    assert!(brief.get(&format!("https://localhost:{}/gate?n=1", port)).is_err());
    state.wait_for(0);
    server.stop();
}

#[test]
fn a_stop_cuts_a_wait_over_tls_at_its_deadline() {
    let (server, state) = serve();
    let mut stream = connect(tls_port(&server));
    stream.write_all(b"GET /gate?n=1 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let port = tls_port(&server);
    let asking = thread::spawn(move || client(true).get(&format!("https://localhost:{}/gate?n=2", port)).is_err());
    state.wait_for(2);
    assert_eq!(server.stop().cut, 2);
    state.wait_for(0);
    assert!(asking.join().unwrap());
    // Nothing came, and no close_notify, which would say that the answer was whole.
    assert!(!matches!(stream.read(&mut [0u8; 10]), Ok(count) if count > 0));
}
