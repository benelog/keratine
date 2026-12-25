//! What a client gets that has sent its request while every worker is held (#201): more time, a response once a worker is
//! free, and 503 when none is within `body_timeout` more. Each test holds every worker in a handler until it lets them go.

use std::io::{Read, Write};
use std::net::{Shutdown as Side, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::h2_tests::H2Client;
use crate::tests::{wait_until, Captured};
use crate::*;

/// Every worker of its server waits in a handler, from `hold` until `let_go`.
struct Held {
    server: Server,
    workers: usize,
    inside: Arc<AtomicUsize>,
    is_over: Arc<AtomicBool>,
    log: Captured,
    refused: Captured,
}

struct Refusals(Captured);

impl RequestObserver for Refusals {
    fn finished(&self, _: &Request, _: &Outcome<'_>) {}

    fn refused(&self, refused: &Refused<'_>) {
        let method = refused.method.map_or(String::from("-"), |method| method.to_string());
        self.0.note(format!("{} {} {}", refused.status.code(), method, refused.target.unwrap_or("-")));
    }
}

impl Held {
    fn new(config: ServerConfig) -> Held {
        let (log, refused) = (Captured::new("%level %msg"), Captured::new("%msg"));
        let (inside, is_over) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let mut app = App::new();
        app.logger(kera_log::Logger::builder().appender(log.clone()).build());
        app.observe(Refusals(refused.clone()));
        let (entered, over) = (inside.clone(), is_over.clone());
        app.get("/hold", move |_: &Request| {
            entered.fetch_add(1, Ordering::SeqCst);
            while !over.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(2));
            }
            Ok(Response::text("held"))
        });
        app.get("/ok", |_: &Request| Ok(Response::text("ok")));
        app.post("/length", |req: &Request| Ok(Response::text(req.body().len().to_string())));
        app.upload(Method::Post, "/up", 100, |_: &Request| {
            let add = |so_far: &mut usize, piece: &[u8]| {
                *so_far += piece.len();
                Ok(())
            };
            Ok(Upload::fold(0usize, add, |so_far| Ok(Response::text(so_far.to_string()))))
        });
        let workers = config.workers;
        app.config(ServerConfig { http2: true, ..config });
        let server = app.start_at("127.0.0.1:0").unwrap();
        Held { server, workers, inside, is_over, log, refused }
    }

    /// Has each worker wait in a handler, and gives the clients that did it.
    fn hold(&self) -> Vec<TcpStream> {
        let clients = (0..self.workers).map(|_| self.sent("GET /hold HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")).collect();
        wait_until(|| self.inside.load(Ordering::SeqCst) == self.workers);
        clients
    }

    fn let_go(&self) {
        self.is_over.store(true, Ordering::SeqCst);
    }

    /// A connection that has sent `raw`.
    fn sent(&self, raw: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.server.port())).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream
    }

    fn warnings(&self) -> Vec<String> {
        self.log.lines().into_iter().filter(|line| line.starts_with("WARN") && line.contains("no worker")).collect()
    }
}

/// What comes until the server ends the connection.
fn rest(mut stream: TcpStream) -> String {
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    String::from_utf8_lossy(&out).to_string()
}

const GET: &str = "GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";

#[test]
fn a_client_that_has_sent_its_request_is_answered_however_long_every_worker_is_held() {
    let head_timeout = Duration::from_millis(500);
    let held = Held::new(ServerConfig { workers: 2, head_timeout, idle_timeout: Duration::from_millis(500), ..ServerConfig::default() });
    let mut kept = held.sent("GET /ok HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(crate::tests::read_response(&mut kept).ends_with("ok"));
    let holding = held.hold();
    kept.write_all(GET.as_bytes()).unwrap();
    let new = held.sent(GET);
    // What came before a client ended its side is a whole request too.
    let ended = held.sent(GET);
    ended.shutdown(Side::Write).unwrap();
    let half = held.sent("GET /ok HTTP/1.1\r\nHost: x\r\n");
    let started = Instant::now();
    let silent = held.sent("");
    // One that sends nothing is closed at `head_timeout`, as when workers are free.
    assert_eq!(rest(silent), "");
    assert!(started.elapsed() >= head_timeout && started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    // Past `idle_timeout` and `head_timeout`, which the kept connection has.
    thread::sleep(Duration::from_millis(1000));
    held.let_go();
    for (client, name) in [(new, "new"), (kept, "kept"), (ended, "ended")] {
        let said = rest(client);
        assert!(said.starts_with("HTTP/1.1 200 ") && said.ends_with("ok"), "{}: {:?}", name, said);
    }
    // Its client had more to send, and the time for it that every client has.
    let said = rest(half);
    assert!(said.starts_with("HTTP/1.1 408 "), "{:?}", said);
    drop(holding);
    held.server.stop();
}

#[test]
fn the_same_over_http2_on_a_new_connection_and_on_an_open_one() {
    let half_second = Duration::from_millis(500);
    let held = Held::new(ServerConfig { workers: 2, head_timeout: half_second, idle_timeout: half_second, ..ServerConfig::default() });
    let mut open = H2Client::connect(held.server.port(), &[]);
    open.get(1, "/ok");
    assert_eq!(open.answers(&[1]).0[0].status, "200");
    let holding = held.hold();
    open.get(3, "/ok");
    let mut new = H2Client::connect(held.server.port(), &[]);
    new.get(1, "/ok");
    thread::sleep(Duration::from_millis(1500));
    held.let_go();
    let (answers, goaway) = new.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), goaway), ("200", None));
    let (answers, goaway) = open.answers(&[3]);
    assert_eq!((answers[0].status.as_str(), goaway), ("200", None));
    drop(holding);
    held.server.stop();
}

#[test]
fn a_body_that_waits_unread_in_its_socket_is_taken_once_a_worker_is_free() {
    // Its time runs out at 1.5 s, and what waits then has as long again.
    let held = Held::new(ServerConfig { workers: 2, body_timeout: Duration::from_millis(1500), ..ServerConfig::default() });
    let half = |path: &str| held.sent(&format!("POST {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 10\r\n\r\nabcde", path));
    let (mut whole, mut pieces) = (half("/length"), half("/up"));
    let mut over_h2 = H2Client::connect(held.server.port(), &[]);
    let fields = [(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/length")];
    over_h2.headers(1, &fields, false);
    over_h2.data(1, b"abcde", false);
    let shared = held.server.shared();
    // Each has been read as far as it came: 10 of the first, 10 of the second and 5 of the third.
    wait_until(|| shared.budget.held() == 25);
    let holding = held.hold();
    let late = held.sent("POST /length HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 10\r\n\r\nabcdefghij");
    whole.write_all(b"fghij").unwrap();
    pieces.write_all(b"fghij").unwrap();
    over_h2.data(1, b"fghij", true);
    thread::sleep(Duration::from_millis(2100));
    held.let_go();
    for (client, name) in [(whole, "whole"), (pieces, "pieces"), (late, "late")] {
        let said = rest(client);
        assert!(said.starts_with("HTTP/1.1 200 ") && said.ends_with("10"), "{}: {:?}", name, said);
    }
    let (answers, _) = over_h2.answers(&[1]);
    assert_eq!((answers[0].status.as_str(), answers[0].body.as_slice()), ("200", &b"10"[..]));
    drop(holding);
    held.server.stop();
}

#[test]
fn a_request_that_no_worker_reads_in_body_timeout_more_gets_503() {
    let quick = Duration::from_millis(400);
    let config = ServerConfig { workers: 2, head_timeout: quick, body_timeout: quick, idle_timeout: quick, ..ServerConfig::default() };
    let held = Held::new(config);
    let mut kept = held.sent("GET /ok HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(crate::tests::read_response(&mut kept).ends_with("ok"));
    let mut open = H2Client::connect(held.server.port(), &[]);
    open.get(1, "/ok");
    assert_eq!(open.answers(&[1]).0[0].status, "200");
    let holding = held.hold();
    kept.write_all(b"GET /kept HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    open.get(3, "/open");
    let mut new = H2Client::connect(held.server.port(), &[]);
    new.get(1, "/new");
    let mut sent = vec![
        ("503 GET /kept", kept),
        ("503 GET /a", held.sent("GET /a HTTP/1.1\r\nHost: x\r\n\r\n")),
        ("503 HEAD /b", held.sent("HEAD /b HTTP/1.1\r\nHost: x\r\n\r\n")),
        ("503 POST /c", held.sent("POST /c HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nabcde")),
        ("503 POST /up", held.sent("POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nabcde")),
        // Its client may still be slow, and has had all of its time.
        ("408 - -", held.sent("GET /d HTTP/1.1\r\nHost: x\r\n")),
        ("400 - -", held.sent("nonsense\r\n\r\n")),
    ];
    // Answered while every worker is still held.
    for (refusal, client) in sent.drain(..) {
        let said = rest(client);
        assert!(said.starts_with(&format!("HTTP/1.1 {} ", &refusal[..3])), "{}: {:?}", refusal, said);
        assert_eq!(said.contains("Retry-After: 1\r\n"), refusal.starts_with("503"), "{}: {:?}", refusal, said);
        assert_eq!(said.ends_with("\r\n\r\n"), refusal.contains("HEAD"), "{}: {:?}", refusal, said);
        assert!(held.refused.lines().iter().any(|line| line == refusal), "{} in {:?}", refusal, held.refused.lines());
    }
    for (client, id, refusal) in [(&mut new, 1, "503 GET /new"), (&mut open, 3, "503 GET /open")] {
        let (answers, _) = client.answers(&[id]);
        assert_eq!((answers[0].status.as_str(), answers[0].field("retry-after").as_deref()), ("503", Some("1")), "{}", refusal);
        assert!(held.refused.lines().iter().any(|line| line == refusal), "{} in {:?}", refusal, held.refused.lines());
    }
    held.let_go();
    // The HTTP/2 connections go on.
    new.get(3, "/ok");
    assert_eq!(new.answers(&[3]).0[0].status, "200");
    drop(holding);
    held.server.stop();
}

#[test]
fn a_body_that_no_worker_reads_in_body_timeout_more_is_refused() {
    let held = Held::new(ServerConfig { workers: 2, body_timeout: Duration::from_millis(400), ..ServerConfig::default() });
    let shared = held.server.shared();
    // Held first, so that none of the bodies' time passes meanwhile, and by one worker, so that the other reads the heads.
    let first = held.sent("GET /hold HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    wait_until(|| held.inside.load(Ordering::SeqCst) == 1);
    let half = |path: &str| held.sent(&format!("POST {} HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\nabcde", path));
    let (mut whole, mut pieces) = (half("/length"), half("/up"));
    wait_until(|| shared.budget.held() == 20);
    let second = held.sent("GET /hold HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    wait_until(|| held.inside.load(Ordering::SeqCst) == 2);
    whole.write_all(b"fghij").unwrap();
    pieces.write_all(b"fghij").unwrap();
    // While every worker is held.
    let said = rest(whole);
    assert!(said.starts_with("HTTP/1.1 503 ") && said.contains("Retry-After: 1\r\n"), "{:?}", said);
    assert_eq!(held.refused.lines(), ["503 POST /length"]);
    thread::sleep(Duration::from_millis(500));
    held.let_go();
    // Its handler has begun, so its answer is the program's own page, which takes a worker.
    let said = rest(pieces);
    assert!(said.starts_with("HTTP/1.1 503 "), "{:?}", said);
    drop((first, second));
    held.server.stop();
}

#[test]
fn what_a_refused_client_still_sends_is_dropped_while_every_worker_is_held() {
    let held = Held::new(ServerConfig { workers: 1, max_body_bytes: 10, ..ServerConfig::default() });
    let shared = held.server.shared();
    let mut refused = held.sent("POST /length HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\n\r\n");
    let mut said = String::new();
    refused.read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 413 "), "{:?}", said);
    let started = Instant::now();
    let holding = held.hold();
    refused.write_all(&[b'x'; 500]).unwrap();
    // It lingers a second past the last bytes that came, which are read; closed over them, it would have been reset.
    wait_until(|| shared.connections() == 1);
    assert!(started.elapsed() >= Duration::from_millis(1500), "took {:?}", started.elapsed());
    held.let_go();
    drop(holding);
    held.server.stop();
}

#[test]
fn a_client_that_waits_for_a_worker_past_its_time_is_said_once_in_the_log() {
    let head_timeout = Duration::from_millis(300);
    let held = Held::new(ServerConfig { workers: 2, head_timeout, ..ServerConfig::default() });
    let holding = held.hold();
    let waiting: Vec<TcpStream> = (0..3).map(|_| held.sent(GET)).collect();
    wait_until(|| !held.warnings().is_empty());
    thread::sleep(Duration::from_millis(1200));
    let said = held.warnings();
    assert!(said.len() <= 2 && said[0].contains("`workers`"), "{:?}", said);
    held.let_go();
    for client in waiting {
        assert!(rest(client).ends_with("ok"));
    }
    drop(holding);
    held.server.stop();
}
