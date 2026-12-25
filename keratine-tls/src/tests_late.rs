//! Clients over TLS that have sent what no worker reads in time, since every worker is held (#201).

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use keratine::{App, Listen, Request, Response, Server, ServerConfig};

use crate::tests::{client, connect, tls, tls_port};

/// A server whose one worker a request to `/hold` keeps, until the flag that comes with it is set.
fn server(head_timeout: Duration, body_timeout: Duration) -> (Server, Arc<AtomicBool>, Arc<AtomicBool>) {
    let (is_held, is_over) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    let (held, over) = (is_held.clone(), is_over.clone());
    app.get("/hold", move |_: &Request| {
        held.store(true, Ordering::SeqCst);
        while !over.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(2));
        }
        Ok(Response::text("held"))
    });
    app.config(ServerConfig { workers: 1, head_timeout, body_timeout, idle_timeout: Duration::from_millis(500), ..ServerConfig::default() });
    let server = app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls())]).unwrap();
    (server, is_held, is_over)
}

fn hold(server: &Server, is_held: &AtomicBool) -> thread::JoinHandle<()> {
    let url = format!("http://127.0.0.1:{}/hold", server.port());
    let holding = thread::spawn(move || {
        let _ = client(false).get(&url);
    });
    while !is_held.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(1));
    }
    holding
}

#[test]
fn a_handshake_that_no_worker_reads_in_time_goes_on_once_one_is_free() {
    let (server, is_held, is_over) = server(Duration::from_millis(500), Duration::from_secs(60));
    let port = tls_port(&server);
    let holding = hold(&server, &is_held);
    let asking = thread::spawn(move || {
        let answer = client(true).get(&format!("https://localhost:{}/health", port)).unwrap();
        (answer.status(), answer.is_http2())
    });
    thread::sleep(Duration::from_millis(1300));
    is_over.store(true, Ordering::SeqCst);
    assert_eq!(asking.join().unwrap(), (200, true));
    holding.join().unwrap();
    server.stop();
}

#[test]
fn a_request_over_tls_that_no_worker_reads_in_body_timeout_more_gets_503() {
    let (server, is_held, is_over) = server(Duration::from_millis(1000), Duration::from_millis(500));
    let mut stream = connect(tls_port(&server));
    let ask = b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n";
    stream.write_all(ask).unwrap();
    let mut first = Vec::new();
    while !first.ends_with(b"ok") {
        let mut chunk = [0u8; 1000];
        let count = stream.read(&mut chunk).unwrap();
        assert!(count > 0, "{:?}", first);
        first.extend_from_slice(&chunk[..count]);
    }
    let holding = hold(&server, &is_held);
    stream.write_all(ask).unwrap();
    let mut said = String::new();
    stream.read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 503 ") && said.contains("Retry-After: 1\r\n"), "{:?}", said);
    assert!(!is_over.load(Ordering::SeqCst));

    // Nothing can be said to a client whose handshake no worker read, so it is closed.
    let port = tls_port(&server);
    assert!(client(true).get(&format!("https://localhost:{}/health", port)).is_err());
    is_over.store(true, Ordering::SeqCst);
    holding.join().unwrap();
    server.stop();
}
