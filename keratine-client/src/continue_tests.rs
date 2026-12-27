//! Requests with `Expect: 100-continue` (#226), whose body waits until the server wants it: each test asks by a thread and by
//! a future, over HTTP/1.1 and HTTP/2, and most of them with a body that is made and with one that is in memory.
//!
//! A test of what ends the wait has a client that would wait for longer than the test may take, so that its end is known by
//! what ended it; one of the wait's own end has a short wait, and a server that says nothing.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use kera_h2::frame;

use crate::tests::{at_a_limit_that_holds, pattern, url, H2Peer};
use crate::tests_async::{at_once, secure_client, tls_config, up_to};
use crate::upload_tests::{mirror, pieces, Hearing, Manner, Told, Way, NOTHING, WAYS};
use crate::*;

/// Longer than any test waits, which would fail by `BRIEF` first.
const LONG: u64 = 40;

fn is_brief(started: Instant) -> bool {
    started.elapsed() < Duration::from_secs(20)
}

fn client(way: Way, continue_timeout: Duration) -> Client {
    let limit = Duration::from_secs(60);
    let config = ClientConfig { write_timeout: limit, head_timeout: limit, body_timeout: limit, continue_timeout, ..ClientConfig::default() };
    way.client().with_config(config)
}

fn asking(method: &str, url: &str) -> Request {
    Request::new(method, url).unwrap().header("Expect", "100-Continue")
}

fn send(way: Way, client: &Client, request: &Request) -> Result<Response, ClientError> {
    if way.by_future { block_on(client.send_async(&Reactor::start().unwrap(), request)) } else { client.send(request) }
}

fn expects(head: &str) -> bool {
    head.to_ascii_lowercase().contains("expect: 100-continue\r\n")
}

// ---- What ends the wait

#[test]
fn a_source_is_not_asked_when_the_server_refuses_at_the_head() {
    for way in WAYS {
        for streams in [false, true] {
            let server = Hearing::start(way.is_h2, Manner::Refuses(0));
            let client = client(way, Duration::from_secs(LONG));
            let request = asking("PUT", &server.url());
            // With a length and without, and with a piece that is there at the first question.
            let (telling, body) = Told::body(if streams { Some(5) } else { None });
            telling.tell(Some(b"hello".to_vec()));
            let started = Instant::now();
            let (status, text) = if streams {
                let mut response = way.upload_streaming(&client, &request, body).unwrap();
                (response.status(), way.read_all(&mut response).unwrap())
            } else {
                let response = way.upload(&client, &request, body).unwrap();
                (response.status(), response.into_body())
            };
            assert!(is_brief(started));
            assert_eq!((status, text.as_slice()), (413, &b"no"[..]));
            assert_eq!(telling.asked.load(Ordering::SeqCst), 0, "{:?}", way);
            assert!(telling.is_dropped.load(Ordering::SeqCst));
            let heard = server.heard(1).remove(0);
            assert!(expects(&heard.head) && heard.body.is_empty() && !heard.is_whole);
            // The server may count on the body that the head announces.
            assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
        }
    }
}

#[test]
fn a_body_in_memory_is_not_sent_when_the_server_refuses_at_the_head() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Refuses(0));
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        let response = send(way, &client, &asking("POST", &server.url()).body(pattern(100_000))).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (413, "no"));
        assert!(is_brief(started));
        let heard = server.heard(1).remove(0);
        assert!(expects(&heard.head) && heard.body.is_empty(), "{:?}: {} bytes", way, heard.body.len());
        assert_eq!(client.idle_connections(), if way.is_h2 { 1 } else { 0 });
        // By the time that the next request is there, so is all that followed the first.
        send(way, &client, &asking("POST", &server.url()).text("hello")).unwrap();
        server.heard(2);
        assert_eq!(server.late.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn a_source_is_asked_once_the_server_says_100_and_not_before() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Continues(150));
        let client = client(way, Duration::from_secs(LONG));
        let whole = pattern(200_000);
        let mut chunks: Vec<Vec<u8>> = whole.chunks(50_000).map(|chunk| chunk.to_vec()).collect();
        chunks.reverse();
        // The 103 comes first, and says nothing of the body.
        let seen = server.clone();
        let body = RequestBody::stream(None, move || {
            assert!(seen.is_wanted.load(Ordering::SeqCst), "asked before the 100");
            Ok(chunks.pop())
        });
        let started = Instant::now();
        let response = way.upload(&client, &asking("POST", &server.url()), body).unwrap();
        assert!(is_brief(started), "the 100 ended no wait");
        // The second 100, once the body has begun, changes nothing.
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        let heard = server.heard(1).remove(0);
        assert!(heard.is_whole && heard.body == whole);
        // The server looks for itself that a body in memory waits.
        let started = Instant::now();
        let response = send(way, &client, &asking("POST", &server.url()).body(whole.clone())).unwrap();
        assert_eq!((response.status(), response.reused_connection()), (200, true));
        assert!(is_brief(started));
        let heard = server.heard(2).remove(1);
        assert!(heard.is_whole && heard.body == whole);
        assert_eq!(client.idle_connections(), 1);
    }
}

#[test]
fn a_source_is_asked_after_the_limit_when_the_server_says_nothing() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let limit = Duration::from_millis(300);
        let client = client(way, limit);
        let started = Instant::now();
        let mut made = vec![b"world".to_vec(), b"hello ".to_vec()];
        let body = RequestBody::stream(None, move || {
            assert!(started.elapsed() >= limit, "asked after {:?}", started.elapsed());
            Ok(made.pop())
        });
        assert_eq!(way.upload(&client, &asking("POST", &server.url()), body).unwrap().text().unwrap(), "ok");
        assert!(is_brief(started));
        let started = Instant::now();
        assert_eq!(send(way, &client, &asking("POST", &server.url()).text("hello world")).unwrap().text().unwrap(), "ok");
        assert!(started.elapsed() >= limit && is_brief(started));
        for heard in server.heard(2) {
            assert!(expects(&heard.head) && heard.is_whole && heard.body == b"hello world", "{:?}", heard);
        }
        assert_eq!((server.connections.load(Ordering::SeqCst), client.idle_connections()), (1, 1));
    }
}

#[test]
fn a_wait_of_nothing_asks_and_a_wait_without_end_ends_by_the_100() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let response = way.upload(&client(way, Duration::ZERO), &asking("POST", &server.url()), pieces(None, vec![b"x".to_vec()]));
        assert_eq!(response.unwrap().status(), 200);
        assert!(expects(&server.heard(1)[0].head));
        // A time that no clock reaches is no overflow.
        let server = Hearing::start(way.is_h2, Manner::Continues(20));
        let response = way.upload(&client(way, Duration::MAX), &asking("POST", &server.url()), pieces(None, vec![b"x".to_vec()]));
        assert_eq!(response.unwrap().status(), 200);
    }
}

#[test]
fn an_answer_that_is_no_refusal_lets_the_body_go_without_a_100() {
    // A server that answers 200 and then reads the body sends no 100 after that, as Go's over HTTP/2 doesn't.
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Hasty);
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        let response = way.upload(&client, &asking("POST", &server.url()), pieces(None, vec![b"hello".to_vec()])).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        // The answer may be here before the server has read the body, and it takes no request behind that in one read.
        server.heard(1);
        let response = send(way, &client, &asking("POST", &server.url()).text("hello")).unwrap();
        assert_eq!((response.status(), response.reused_connection()), (200, true));
        assert!(is_brief(started));
        for heard in server.heard(2) {
            assert!(heard.is_whole && heard.body == b"hello", "{:?}", heard);
        }
    }
}

#[test]
fn a_request_with_no_content_or_no_such_field_waits_for_nothing() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Patient);
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        // RFC 9110, 10.1.1: a client mustn't expect a 100 for a request that has no content.
        way.upload(&client, &asking("POST", &server.url()), pieces(Some(0), Vec::new())).unwrap();
        assert!(is_brief(started));
        assert!(!server.heard(1)[0].head.to_ascii_lowercase().contains("expect"));
        // Another expectation is the caller's to send, and nothing waits for it.
        let other = Request::post(&server.url()).unwrap().header("Expect", "something=else");
        way.upload(&client, &other, pieces(None, vec![b"x".to_vec()])).unwrap();
        assert!(is_brief(started));
        assert!(server.heard(2)[1].head.to_ascii_lowercase().contains("expect: something=else\r\n"));
        // Nor does a request without the field wait for anything, as those of the libSQL driver, whatever the client's limit.
        send(way, &client, &Request::post(&server.url()).unwrap().text("x")).unwrap();
        way.upload(&client, &Request::post(&server.url()).unwrap(), pieces(None, vec![b"x".to_vec()])).unwrap();
        assert!(is_brief(started));
    }
    let (port, server) = crate::tests::serve(&[b"HTTP/1.1 204 No Content\r\n\r\n"], Duration::ZERO);
    Client::new().send(&asking("GET", &url(port, "/"))).unwrap();
    assert!(!String::from_utf8(server.join().unwrap()).unwrap().contains("Expect"));
}

// ---- When it goes again

#[test]
fn a_417_has_the_request_go_again_without_the_field() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Unmet { after: 0, always: false });
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        // A POST too, since the 417 says that nothing was done.
        let response = way.upload(&client, &asking("POST", &server.url()), pieces(None, vec![b"hello".to_vec()])).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        let response = send(way, &client, &asking("POST", &server.url()).header("X-Kept", "yes").text("hello")).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        assert!(is_brief(started));
        let heard = server.heard(4);
        for (request, asks) in heard.iter().zip([true, false, true, false]) {
            assert_eq!(expects(&request.head), asks);
            assert_eq!((request.is_whole, request.body.as_slice()), (!asks, if asks { &b""[..] } else { &b"hello"[..] }));
        }
        assert!(heard[3].head.to_ascii_lowercase().contains("x-kept: yes"));
        // A server that says so of anything is asked once more, and no further.
        let server = Hearing::start(way.is_h2, Manner::Unmet { after: 0, always: true });
        let (telling, body) = Told::body(None);
        assert_eq!(way.upload(&client, &asking("POST", &server.url()), body).unwrap().status(), 417);
        assert_eq!(server.heard(2).iter().filter(|request| expects(&request.head)).count(), 1);
        assert!(telling.is_dropped.load(Ordering::SeqCst));
    }
}

#[test]
fn a_417_that_comes_after_the_source_was_asked_is_the_answer() {
    for way in WAYS {
        let server = Hearing::start(way.is_h2, Manner::Unmet { after: 5, always: false });
        let client = client(way, Duration::from_millis(50));
        // What was taken from the source is gone.
        let (telling, body) = Told::body(None);
        telling.tell(Some(b"hello".to_vec()));
        assert_eq!(way.upload(&client, &asking("PUT", &server.url()), body).unwrap().status(), 417);
        assert_eq!(server.heard(1)[0].body, b"hello");
        // A body in memory isn't.
        let response = send(way, &client, &asking("PUT", &server.url()).text("hello again")).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        assert_eq!(server.heard(3)[2].body, b"hello again");
    }
}

#[test]
fn a_request_goes_again_when_its_connection_ends_while_it_waits() {
    for way in WAYS {
        let method = if way.is_h2 { "POST" } else { "PUT" };
        at_a_limit_that_holds(Duration::from_millis(200), |limit| {
            let server = Hearing::start(way.is_h2, Manner::Leaves(0));
            let client = client(way, limit);
            // The first opens the connection, and the server leaves the second at its head.
            way.upload(&client, &Request::new(method, &server.url()).unwrap(), pieces(None, vec![b"first".to_vec()])).unwrap();
            // It fails if the source was asked before the server had left, which a loaded machine may be late for.
            let response = way
                .upload(&client, &asking(method, &server.url()), pieces(None, vec![b"hello".to_vec()]))
                .map_err(|_| ClientError::TimedOut(Phase::Head))?;
            assert!(!response.reused_connection());
            let heard = server.heard(3);
            assert!(heard[1].body.is_empty() && expects(&heard[2].head));
            assert_eq!((heard[2].body.as_slice(), heard[2].connection), (&b"hello"[..], 1));
            Ok(())
        });
    }
}

// ---- Beside others, and given up

#[test]
fn a_future_dropped_while_it_waits_leaves_its_source_alone() {
    for is_h2 in [false, true] {
        let way = Way { is_h2, by_future: true };
        let server = Hearing::start(is_h2, Manner::Patient);
        let (client, reactor) = (client(way, Duration::from_secs(LONG)), Reactor::start().unwrap());
        way.upload(&client, &Request::put(&server.url()).unwrap(), pieces(None, vec![b"first".to_vec()])).unwrap();
        let (telling, body) = Told::body(None);
        telling.tell(Some(b"hello".to_vec()));
        // The connection is there, so the first of its waits is for the 100.
        assert!(up_to(1, client.upload_async(&reactor, &asking("PUT", &server.url()), body)).is_none());
        assert_eq!((telling.asked.load(Ordering::SeqCst), telling.is_dropped.load(Ordering::SeqCst)), (0, true));
        assert_eq!((reactor.waits(), client.sleepers()), (NOTHING, 0));
        assert_eq!(client.idle_connections(), if is_h2 { 1 } else { 0 });
        assert_eq!(way.upload(&client, &Request::put(&server.url()).unwrap(), pieces(None, vec![b"next".to_vec()])).unwrap().status(), 200);
    }
}

#[test]
fn a_future_that_waits_has_its_thread_free() {
    for is_h2 in [false, true] {
        let way = Way { is_h2, by_future: true };
        let server = Hearing::start(is_h2, Manner::Patient);
        let (client, reactor) = (client(way, Duration::from_millis(400)), Reactor::start().unwrap());
        let request = asking("POST", &server.url());
        let (body, is_over, ticks) = (RefCell::new(Some(pieces(None, vec![b"x".to_vec()]))), Cell::new(false), Cell::new(0));
        let both = [true, false].iter().map(|sends| {
            let (client, reactor, request, body, is_over, ticks) = (&client, &reactor, &request, &body, &is_over, &ticks);
            async move {
                if *sends {
                    let body = body.borrow_mut().take().unwrap();
                    assert_eq!(client.upload_async(reactor, request, body).await.unwrap().status(), 200);
                    is_over.set(true);
                }
                while !is_over.get() {
                    ticks.set(ticks.get() + 1);
                    reactor.sleep_until(Instant::now() + Duration::from_millis(5)).await;
                }
            }
        });
        at_once(both.collect());
        assert!(ticks.get() >= 10, "{} ticks", ticks.get());
    }
}

#[test]
fn a_100_over_tls_is_heard() {
    for by_future in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("https://localhost:{}/", listener.local_addr().unwrap().port());
        let server = thread::spawn(move || {
            let mut tls = kera_tls::accept(listener.accept().unwrap().0, &tls_config()).unwrap();
            let mut came = Vec::new();
            let mut buffer = [0u8; 4096];
            while !came.ends_with(b"\r\n\r\n") {
                let count = tls.read(&mut buffer).unwrap();
                came.extend_from_slice(&buffer[..count]);
            }
            tls.write_all(b"HTTP/1.1 103 Early Hints\r\n\r\n").unwrap();
            thread::sleep(Duration::from_millis(50));
            tls.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            let mut body = [0u8; 5];
            tls.read_exact(&mut body).unwrap();
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
            body.to_vec()
        });
        let way = Way { is_h2: false, by_future };
        let client = secure_client(client(way, Duration::from_secs(LONG)).config().clone());
        let started = Instant::now();
        let response = way.upload(&client, &asking("POST", &address), pieces(Some(5), vec![b"hello".to_vec()])).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
        assert!(is_brief(started));
        assert_eq!(server.join().unwrap(), b"hello");
    }
}

// ---- Keratine's own server

#[test]
fn keratines_server_refuses_by_the_head_before_the_source_is_asked() {
    let server = mirror();
    let at = |path: &str| asking("POST", &url(server.port(), path));
    let whole = pattern(300_000);
    for way in WAYS {
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        // By the route's handler, and by its limit.
        for (path, length, status) in [("/refuse", None, 403), ("/short", Some(100_001), 413)] {
            let (telling, body) = Told::body(length);
            telling.tell(Some(b"hello".to_vec()));
            assert_eq!(way.upload(&client, &at(path), body).unwrap().status(), status, "{:?}: {}", way, path);
            assert_eq!(telling.asked.load(Ordering::SeqCst), 0, "{:?}: {}", way, path);
        }
        // By a path that no route has, and by one that has another method, whatever the body's length (#232).
        for (path, status, allow) in [("/nothing", 404, None), ("/made", 405, Some("GET, HEAD"))] {
            for length in [Some(5), Some(1 << 30), None] {
                let (telling, body) = Told::body(length);
                telling.tell(Some(b"hello".to_vec()));
                let response = way.upload(&client, &at(path), body).unwrap();
                assert_eq!((response.status(), response.header("Allow")), (status, allow), "{:?}: {} {:?}", way, path, length);
                assert_eq!(telling.asked.load(Ordering::SeqCst), 0, "{:?}: {} {:?}", way, path, length);
            }
        }
        for length in [Some(300_000), None] {
            let chunks = whole.chunks(65_536).map(|chunk| chunk.to_vec()).collect();
            assert!(way.upload(&client, &at("/mirror"), pieces(length, chunks)).unwrap().body() == whole.as_slice());
        }
        assert!(send(way, &client, &at("/mirror").body(whole.clone())).unwrap().body() == whole.as_slice());
        assert!(is_brief(started), "{:?}: {:?}", way, started.elapsed());
    }
    server.stop();
}

#[test]
fn the_filters_answer_a_request_that_waits_where_no_route_takes_it() {
    let page = "https://app.example.com";
    let mut app = keratine::App::new();
    let bytes = Arc::new(AtomicUsize::new(0));
    let found = bytes.clone();
    app.before(move |req: &keratine::Request| {
        found.fetch_add(req.body().len(), Ordering::SeqCst);
        Ok(None)
    });
    keratine_cors::Cors::origins(&[page]).methods(&[keratine::Method::Put]).add_to(&mut app);
    // It refuses all that the preflight's answer doesn't come before.
    app.before(|_: &keratine::Request| Err::<Option<keratine::Response>, _>(keratine::HttpError::unauthorized("log in first")));
    app.get("/made", |_: &keratine::Request| Ok(keratine::Response::text("made")));
    app.config(keratine::ServerConfig { http2: true, workers: 4, ..keratine::ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    for way in WAYS {
        let client = client(way, Duration::from_secs(LONG));
        for path in ["/nothing", "/made"] {
            for (method, status) in [("OPTIONS", 204), ("PUT", 401)] {
                let request = asking(method, &url(server.port(), path)).header("Origin", page).header("Access-Control-Request-Method", "PUT");
                let (telling, body) = Told::body(Some(5));
                telling.tell(Some(b"hello".to_vec()));
                telling.tell(None);
                let response = way.upload(&client, &request, body).unwrap();
                assert_eq!((response.status(), response.header("Access-Control-Allow-Origin")), (status, Some(page)), "{:?}: {} {}", way, method, path);
                assert_eq!(response.header("Access-Control-Allow-Methods").is_some(), method == "OPTIONS");
                // After a 2xx the client may send its body all the same, which the server drops: no filter has seen it.
                assert!(status == 204 || telling.asked.load(Ordering::SeqCst) == 0, "{:?}: {} {}", way, method, path);
                assert_eq!(bytes.load(Ordering::SeqCst), 0, "{:?}: {} {}", way, method, path);
            }
        }
    }
    server.stop();
}

#[test]
fn a_filter_of_the_head_refuses_before_the_source_is_asked_where_a_route_takes_the_body_whole() {
    let mut app = keratine::App::new();
    let signed_in = |req: &keratine::Request| if req.header("Authorization").is_some() { Ok(None) } else { Err(keratine::HttpError::unauthorized("log in first")) };
    app.path("/early", |early: &mut keratine::Routes| {
        early.before_body(signed_in);
    });
    app.path("/late", |late: &mut keratine::Routes| {
        late.before(signed_in);
    });
    for path in ["/early/mirror", "/late/mirror"] {
        app.post(path, |req: &keratine::Request| Ok(keratine::Response::bytes("application/octet-stream", req.body().to_vec())));
    }
    app.config(keratine::ServerConfig { http2: true, workers: 4, ..keratine::ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let whole = pattern(300_000);
    for way in WAYS {
        let client = client(way, Duration::from_secs(LONG));
        let started = Instant::now();
        // The filter that runs once the body has come, to tell the two apart.
        for (path, is_early) in [("/early/mirror", true), ("/late/mirror", false)] {
            for length in [Some(5), None] {
                let (telling, body) = Told::body(length);
                telling.tell(Some(b"hello".to_vec()));
                telling.tell(None);
                let response = way.upload(&client, &asking("POST", &url(server.port(), path)), body).unwrap();
                assert_eq!((response.status(), response.text().unwrap()), (401, "log in first"), "{:?}: {} {:?}", way, path, length);
                assert_eq!(telling.asked.load(Ordering::SeqCst) == 0, is_early, "{:?}: {} {:?}", way, path, length);
            }
            for length in [Some(300_000), None] {
                let chunks = whole.chunks(65_536).map(|chunk| chunk.to_vec()).collect();
                let request = asking("POST", &url(server.port(), path)).header("Authorization", "x");
                assert!(way.upload(&client, &request, pieces(length, chunks)).unwrap().body() == whole.as_slice(), "{:?}: {} {:?}", way, path, length);
            }
        }
        // None of them waited for `continue_timeout` to run out.
        assert!(is_brief(started), "{:?}: {:?}", way, started.elapsed());
    }
    server.stop();
}

#[test]
fn a_request_that_waits_holds_up_no_other_of_its_connection() {
    for by_future in [false, true] {
        let way = Way { is_h2: true, by_future };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (is_there, comes) = channel();
        let server = thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            while peer.frame().unwrap().0.kind != frame::HEADERS {}
            is_there.send(()).unwrap();
            while peer.frame().unwrap().0.kind != frame::HEADERS {}
            peer.head(3, &[(":status", "204")], true);
            // Read by whichever of the two has the turn.
            peer.head(1, &[(":status", "100")], false);
            loop {
                let (header, _) = peer.frame().unwrap();
                if header.kind == frame::DATA && header.flags & frame::END_STREAM != 0 {
                    break;
                }
            }
            peer.head(1, &[(":status", "200")], true);
            peer.drain();
        });
        let client = Arc::new(client(way, Duration::from_secs(LONG)));
        let started = Instant::now();
        let waits = {
            let client = client.clone();
            thread::spawn(move || way.upload(&client, &asking("POST", &url(port, "/")), pieces(None, vec![b"x".to_vec()])))
        };
        comes.recv().unwrap();
        assert_eq!(client.get(&url(port, "/")).unwrap().status(), 204);
        assert_eq!(waits.join().unwrap().unwrap().status(), 200);
        assert!(is_brief(started));
        assert_eq!((client.http2_connections(), client.idle_connections()), (1, 1));
        drop(client);
        server.join().unwrap();
    }
}
