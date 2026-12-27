//! That a result whose rows come faster than they are read holds no worker of a server's (#215).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kera_async::Reactor;
use keratine::{with_async, App, HandlerResult, Request, Response, ServerConfig};
use keratine_db::{params, AsyncDatabase, PoolConfig, Row};

use crate::fake::{agree_to_tls, message, read, ready, secured};
use crate::tests::with_the_fakes_ca;
use crate::PostgresOptions;

/// Lets one client in and answers its first statement with rows of 16 KiB that don't end until it goes.
fn flood<S: Read + Write>(mut stream: S) {
    read(&mut stream, false).unwrap();
    stream.write_all(&[message(b'R', &[0, 0, 0, 0]), ready(b'I')].concat()).unwrap();
    while !matches!(read(&mut stream, true), Some((b'S', _))) {}
    let text = vec![b'x'; 16384];
    let row = message(b'D', &[&[0u8, 1][..], &(text.len() as i32).to_be_bytes(), &text].concat());
    // One column `t` of the type text.
    let described = [&[0u8, 1][..], b"t\0", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 25, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0]].concat();
    stream.write_all(&[message(b'1', &[]), message(b'2', &[]), message(b'T', &described)].concat()).unwrap();
    while stream.write_all(&row).is_ok() {}
}

/// What the handler that reads tells the test.
#[derive(Default)]
struct Told {
    rows: AtomicUsize,
    is_dropped: AtomicBool,
}

struct Guard(Arc<Told>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.is_dropped.store(true, Ordering::SeqCst);
    }
}

async fn read_on(db: &AsyncDatabase, told: &Arc<Told>) -> HandlerResult {
    let _guard = Guard(told.clone());
    let each = |_: &Row| {
        told.rows.fetch_add(1, Ordering::SeqCst);
        // As a program does that makes something of a row, so that the next are always there.
        std::thread::sleep(Duration::from_millis(1));
        Ok(())
    };
    let count = db.query_each("SELECT t FROM endless", params![], each).await?;
    Ok(Response::text(format!("{} rows", count)))
}

fn until(what: &str, is_so: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_secs(20), "it never came to be so: {}", what);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ask(port: u16, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(format!("GET {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n", path).as_bytes()).unwrap();
    stream
}

#[test]
fn a_result_that_never_stops_coming_holds_no_worker() {
    for over_tls in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let options = PostgresOptions::new("127.0.0.1", listener.local_addr().unwrap().port(), "app", "");
        let options = if over_tls { with_the_fakes_ca(options) } else { options };
        let database = std::thread::spawn(move || if over_tls { flood(secured(agree_to_tls(&listener))) } else { flood(listener.accept().unwrap().0) });
        let reactor = Reactor::start().unwrap();
        let db = AsyncDatabase::new(options, &reactor, PoolConfig { max_connections: 1, ..PoolConfig::default() });
        let told = Arc::new(Told::default());

        let mut app = App::new();
        app.get_async("/read", with_async(&(db.clone(), told.clone()), |state, _: &Request| Box::pin(read_on(&state.0, &state.1))));
        app.get("/health", |_: &Request| Ok(Response::text("up")));
        app.config(ServerConfig { workers: 1, ..ServerConfig::default() });
        let server = app.start_at("127.0.0.1:0").unwrap();

        let asking = ask(server.port(), "/read");
        until("the handler reads", || told.rows.load(Ordering::SeqCst) >= 100);
        for _ in 0..5 {
            let before = told.rows.load(Ordering::SeqCst);
            let mut answer = String::new();
            ask(server.port(), "/health").read_to_string(&mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with("up"), "{:?}", answer);
            until("the handler reads on", || told.rows.load(Ordering::SeqCst) > before);
        }
        // The server hears that the client has gone, too, and drops the future, which closes its connection.
        assert!(!told.is_dropped.load(Ordering::SeqCst));
        drop(asking);
        until("the future is dropped", || told.is_dropped.load(Ordering::SeqCst));
        database.join().unwrap();
        assert_eq!((db.state().used, db.state().idle), (0, 0));
        server.stop();
    }
}
