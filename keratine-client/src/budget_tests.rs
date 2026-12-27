//! That a server which sends faster than the client reads holds no thread of a future's (#215).
//!
//! The readers here take a millisecond for each 16 KiB, as a program does that makes something of the bytes, so that the
//! next are always there: without a budget, their futures would never wait.

use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::task::Context;
use std::thread;
use std::time::Duration;

use kera_async::{block_on, Reactor};
use keratine::{with_async, App, HandlerResult, ServerConfig};

use crate::tests::{read_request, url};
use crate::tests_async::{patient_config, secure_client, tls_config, until, Held};
use crate::*;

/// Sends a head and then a body, in chunks or not, that doesn't end until the client goes.
fn flood<S: Write>(mut stream: S, is_chunked: bool) {
    let framing: &[u8] = if is_chunked { b"Transfer-Encoding: chunked" } else { b"Connection: close" };
    let _ = stream.write_all(&[b"HTTP/1.1 200 OK\r\n", framing, b"\r\n\r\n"].concat());
    let piece = vec![7u8; 16384];
    let piece = if is_chunked { [b"4000\r\n", &piece[..], b"\r\n"].concat() } else { piece };
    while stream.write_all(&piece).is_ok() {}
}

/// Serves `flood` to each client, over TLS or not, and gives its URL.
fn flooding(is_secure: bool, is_chunked: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                if is_secure {
                    let mut stream = kera_tls::accept(stream, &tls_config()).unwrap();
                    let _ = stream.read(&mut [0u8; 4096]);
                    flood(stream, is_chunked);
                } else {
                    read_request(&mut stream);
                    flood(stream, is_chunked);
                }
            });
        }
    });
    format!("{}://localhost:{}/", if is_secure { "https" } else { "http" }, port)
}

/// Keratine's own server with a body that doesn't end, over HTTP/2 too.
fn flooding_over_http2() -> keratine::Server {
    let mut app = App::new();
    app.get("/", |_: &keratine::Request| Ok(keratine::Response::stream("application/octet-stream", || Ok(Some(vec![7u8; 16384])))));
    app.config(ServerConfig { http2: true, workers: 4, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

/// What the handler that reads tells the test.
#[derive(Default)]
struct Told {
    reads: AtomicUsize,
    is_dropped: AtomicBool,
}

struct Guard(Arc<Told>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.is_dropped.store(true, Ordering::SeqCst);
    }
}

struct Reader {
    client: Client,
    reactor: Reactor,
    url: String,
    told: Arc<Told>,
}

async fn read_on(state: &Reader, _req: &keratine::Request) -> HandlerResult {
    let _guard = Guard(state.told.clone());
    let mut response = state.client.send_streaming_async(&state.reactor, &Request::get(&state.url)?).await?;
    let mut buffer = vec![0u8; 16384];
    while response.read_body_async(&state.reactor, &mut buffer).await? > 0 {
        state.told.reads.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(1));
    }
    Ok(keratine::Response::text("it ended"))
}

/// Has the one worker of a server read `url`, whose body doesn't end, in a handler, and asks for `/health` meanwhile.
fn health_beside(client: Client, url_to_read: String) {
    let told = Arc::new(Told::default());
    let reader = Arc::new(Reader { client, reactor: Reactor::start().unwrap(), url: url_to_read, told: told.clone() });
    let mut app = App::new();
    app.get_async("/read", with_async(&reader, |reader, req| Box::pin(read_on(&**reader, req))));
    app.get("/health", |_: &keratine::Request| Ok(keratine::Response::text("up")));
    app.config(ServerConfig { workers: 1, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();

    let mut asking = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    asking.write_all(b"GET /read HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    until("the handler reads", || told.reads.load(Ordering::SeqCst) >= 100);
    let asks = Client::new().with_config(ClientConfig { head_timeout: Duration::from_secs(5), ..ClientConfig::default() });
    for _ in 0..5 {
        let before = told.reads.load(Ordering::SeqCst);
        assert_eq!(asks.get(&url(server.port(), "/health")).unwrap().text().unwrap(), "up");
        until("the handler reads on", || told.reads.load(Ordering::SeqCst) > before);
    }
    // The server hears that the client has gone, too, and drops the future.
    assert!(!told.is_dropped.load(Ordering::SeqCst));
    drop(asking);
    until("the future is dropped", || told.is_dropped.load(Ordering::SeqCst));
    server.stop();
}

#[test]
fn a_body_that_never_stops_coming_holds_no_worker() {
    health_beside(secure_client(patient_config()), flooding(false, false));
}

#[test]
fn a_chunked_body_that_never_stops_coming_holds_no_worker() {
    health_beside(secure_client(patient_config()), flooding(false, true));
}

#[test]
fn a_body_that_never_stops_coming_holds_no_worker_over_tls() {
    health_beside(secure_client(patient_config()), flooding(true, false));
}

#[test]
fn a_body_that_never_stops_coming_holds_no_worker_over_http2() {
    let upstream = flooding_over_http2();
    health_beside(Client::new().with_config(ClientConfig { http2: true, ..patient_config() }).with_prior_knowledge(), url(upstream.port(), "/"));
    upstream.stop();
}

/// Runs `future` to its end and gives how often it gave its thread back.
pub(crate) fn pauses<F: Future>(future: F) -> (F::Output, usize) {
    let mut future = Box::pin(future);
    let mut count = 0;
    let output = block_on(std::future::poll_fn(|context: &mut Context<'_>| {
        let polled = future.as_mut().poll(context);
        if polled.is_pending() {
            count += 1;
        }
        polled
    }));
    (output, count)
}

#[test]
fn a_future_whose_http2_stream_a_thread_reads_for_gives_its_thread_back() {
    let upstream = flooding_over_http2();
    let reactor = Reactor::start().unwrap();
    let client = Arc::new(Client::new().with_config(patient_config()).with_prior_knowledge());
    let address = url(upstream.port(), "/");
    let is_over = Arc::new(AtomicBool::new(false));
    // It has the reader's turn nearly always, and hands the future's stream its frames.
    let feeding = {
        let (client, address, is_over) = (client.clone(), address.clone(), is_over.clone());
        thread::spawn(move || {
            let mut response = client.send_streaming(&Request::get(&address).unwrap()).unwrap();
            let mut buffer = vec![0u8; 65536];
            while !is_over.load(Ordering::SeqCst) {
                assert!(response.read_body(&mut buffer).unwrap() > 0);
            }
        })
    };
    let mut response = block_on(client.send_streaming_async(&reactor, &Request::get(&address).unwrap())).unwrap();
    assert!(response.is_http2());
    let ((), paused) = pauses(async {
        let mut buffer = vec![0u8; 16384];
        let mut left = 8usize << 20;
        while left > 0 {
            left = left.saturating_sub(response.read_body_async(&reactor, &mut buffer).await.unwrap());
            thread::sleep(Duration::from_millis(1));
        }
    });
    // Less than two windows of 256 KiB go between two pauses.
    assert!(paused >= 14, "{} pauses", paused);
    assert_eq!(client.http2_connections(), 1);
    is_over.store(true, Ordering::SeqCst);
    feeding.join().unwrap();
    drop(response);
    drop(client);
    upstream.stop();
}

#[test]
fn tls_records_without_data_hold_no_thread() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
    let (tell, told) = channel();
    let server = thread::spawn(move || {
        let mut stream = kera_tls::accept(Held::accept(&listener), &tls_config()).unwrap();
        let _ = stream.read(&mut [0u8; 4096]).unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap();
        // 27 bytes each, so 810 KB that give the client nothing to return.
        stream.get_mut().holds = true;
        for _ in 0..30_000 {
            stream.key_update(false).unwrap();
        }
        stream.write_all(b"hello").unwrap();
        stream.get_mut().release();
        tell.send(()).unwrap();
        let _ = stream.read(&mut [0u8; 1]);
    });
    let reactor = Reactor::start().unwrap();
    let client = secure_client(patient_config());
    let mut response = block_on(client.send_streaming_async(&reactor, &Request::get(&address).unwrap())).unwrap();
    // All of it is on its way, so that the reads find it there.
    let _ = told.recv_timeout(Duration::from_secs(5));
    let mut buffer = [0u8; 16];
    let (read, paused) = pauses(response.read_body_async(&reactor, &mut buffer));
    assert_eq!(read.unwrap(), 5);
    assert_eq!(&buffer[..5], b"hello");
    assert!(paused >= 2, "{} pauses", paused);
    drop(response);
    drop(client);
    server.join().unwrap();
}
