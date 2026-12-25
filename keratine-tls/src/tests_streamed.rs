//! Bodies made as they are sent, over TLS and in cleartext, over HTTP/1.1 and HTTP/2, read by `keratine-client`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use keratine::{body_channel, event_stream, App, Event, HttpError, Listen, Method, Request, Response, Server, ServerConfig, Upload};
use keratine_client::{ClientError, StreamingResponse};

use crate::tests::{client, tls, tls_port};

fn serve(app: App) -> Server {
    let mut app = app;
    app.config(ServerConfig { workers: 4, ..ServerConfig::default() });
    app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls())]).unwrap()
}

/// The ways to ask: HTTP/2 over TLS, HTTP/1.1 over TLS, and HTTP/1.1 in cleartext.
fn ways(server: &Server) -> Vec<(bool, String)> {
    let secure = format!("https://localhost:{}", tls_port(server));
    vec![(true, secure.clone()), (false, secure), (false, format!("http://127.0.0.1:{}", server.port()))]
}

fn get(http2: bool, url: &str) -> StreamingResponse {
    let response = client(http2).send_streaming(&keratine_client::Request::get(url).unwrap()).unwrap();
    assert_eq!((response.status(), response.is_http2()), (200, http2));
    response
}

fn read(response: &mut StreamingResponse, count: usize) -> Vec<u8> {
    let mut out = vec![0u8; count];
    let mut at = 0;
    while at < count {
        match response.read_body(&mut out[at..]).unwrap() {
            0 => break,
            read => at += read,
        }
    }
    out.truncate(at);
    out
}

const PIECE: usize = 100_000;
const PIECES: usize = 500;

#[test]
fn a_body_larger_than_every_buffer_comes_as_it_is_made() {
    let made = Arc::new(AtomicUsize::new(0));
    let (allow, allowed) = channel();
    let allowed = Arc::new(Mutex::new(allowed));
    let count = made.clone();
    let mut app = App::new();
    app.get("/large", move |_: &Request| {
        let (count, allowed) = (count.clone(), allowed.clone());
        count.store(0, Ordering::SeqCst);
        Ok(Response::stream("application/octet-stream", move || {
            let at = count.load(Ordering::SeqCst);
            if at == PIECES {
                return Ok(None);
            }
            if at == 1 {
                // The second is made once the client has the first.
                let _ = allowed.lock().unwrap().recv();
            }
            count.store(at + 1, Ordering::SeqCst);
            Ok(Some(vec![at as u8; PIECE]))
        }))
    });
    let server = serve(app);
    for (http2, origin) in ways(&server) {
        let mut response = get(http2, &format!("{}/large", origin));
        assert!(read(&mut response, PIECE) == vec![0u8; PIECE]);
        assert_eq!(made.load(Ordering::SeqCst), 1);
        allow.send(()).unwrap();
        // 50 MB, of which a client that reads no more has the sockets' buffers and its window filled.
        let mut seen = 0;
        loop {
            thread::sleep(Duration::from_millis(200));
            let now = made.load(Ordering::SeqCst);
            if now == seen {
                break;
            }
            seen = now;
        }
        assert!(seen < PIECES / 2, "{} pieces were made ahead over {}", seen, origin);
        for at in 1..PIECES {
            assert!(read(&mut response, PIECE) == vec![at as u8; PIECE], "piece {} over {}", at, origin);
        }
        assert!(read(&mut response, 1).is_empty());
    }
    server.stop();
}

#[test]
fn a_body_larger_than_the_limit_of_any_other_goes_to_its_handler_in_pieces() {
    let longest = Arc::new(AtomicUsize::new(0));
    let most = longest.clone();
    let mut app = App::new();
    app.upload(Method::Put, "/large", 32 << 20, move |_: &Request| {
        let most = most.clone();
        let piece = move |whole: &mut (usize, u64), piece: &[u8]| {
            most.fetch_max(piece.len(), Ordering::SeqCst);
            whole.0 += piece.len();
            for byte in piece {
                whole.1 = whole.1.wrapping_mul(31).wrapping_add(u64::from(*byte));
            }
            Ok(())
        };
        Ok(Upload::fold((0usize, 0u64), piece, |whole| Ok(Response::text(format!("{} {}", whole.0, whole.1)))))
    });
    let server = serve(app);
    let body: Vec<u8> = (0..12_000_000usize).map(|at| (at * 7 + at / 251) as u8).collect();
    let sum = body.iter().fold(0u64, |sum, byte| sum.wrapping_mul(31).wrapping_add(u64::from(*byte)));
    for (http2, origin) in ways(&server) {
        let request = keratine_client::Request::new("PUT", &format!("{}/large", origin)).unwrap().body(body.clone());
        let response = client(http2).send(&request).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, format!("{} {}", body.len(), sum).as_str()), "over {}", origin);
    }
    // A record of TLS holds 16 KiB, and a turn ends with the one that fills its room.
    assert!(longest.load(Ordering::SeqCst) <= 96 * 1024, "{:?}", longest);
    server.stop();
}

#[test]
fn a_body_that_fails_halfway_is_an_error_to_its_client() {
    // It fails at once after its first piece, so the client may find the two in one read.
    let mut app = App::new();
    app.get("/fails", |_: &Request| {
        let mut left = 1;
        Ok(Response::stream("text/plain", move || {
            left -= 1;
            if left >= 0 {
                return Ok(Some(b"half".to_vec()));
            }
            Err(HttpError::internal("the table went away"))
        }))
    });
    let server = serve(app);
    for (http2, origin) in ways(&server) {
        let mut response = get(http2, &format!("{}/fails", origin));
        assert_eq!(read(&mut response, 4), b"half");
        let failed = response.read_body(&mut [0u8; 16]);
        if http2 {
            assert!(matches!(failed, Err(ClientError::Http2(_))), "{:?}", failed);
        } else {
            assert!(matches!(failed, Err(ClientError::BodyCut { .. })), "{:?}", failed);
        }
    }
    server.stop();
}

#[test]
fn what_a_thread_sends_comes_as_it_is_sent() {
    let senders = Arc::new(Mutex::new(Vec::new()));
    let listening = senders.clone();
    let mut app = App::new();
    app.get("/events", move |_: &Request| {
        let (sender, receiver) = body_channel(1024);
        listening.lock().unwrap().push(sender);
        Ok(Response::from_source("text/plain", receiver.endless()))
    });
    let server = serve(app);
    let mut responses: Vec<StreamingResponse> = ways(&server).iter().map(|(http2, origin)| get(*http2, &format!("{}/events", origin))).collect();
    for text in ["one", "two", "three"] {
        for sender in senders.lock().unwrap().iter() {
            sender.try_send(text).unwrap();
        }
        for response in &mut responses {
            assert_eq!(read(response, text.len()), text.as_bytes());
        }
        thread::sleep(Duration::from_millis(20));
    }
    // A stop ends each in good order, so its client sees the end and no error.
    let stopped = thread::spawn(move || server.stop());
    for response in &mut responses {
        assert!(read(response, 1).is_empty() && response.is_ended());
    }
    drop(responses);
    assert_eq!(stopped.join().unwrap().cut, 0);
}

#[test]
fn events_come_as_they_are_sent_to_more_listeners_than_workers() {
    let senders = Arc::new(Mutex::new(Vec::new()));
    let listening = senders.clone();
    let mut app = App::new();
    app.get("/events", move |_: &Request| {
        let (sender, response) = event_stream();
        listening.lock().unwrap().push(sender);
        Ok(response)
    });
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    // Four workers, and six listeners each way.
    let server = serve(app);
    let ways = ways(&server);
    let mut listeners = Vec::new();
    for (http2, origin) in &ways {
        for _ in 0..6 {
            let response = get(*http2, &format!("{}/events", origin));
            assert_eq!((response.header("Content-Type"), response.header("Cache-Control")), (Some("text/event-stream"), Some("no-cache")));
            listeners.push(response);
        }
    }
    let events = [
        (Event::new("one"), "data: one\n\n"),
        (Event::new("first\r\nsecond\rthird\n").with_name("note").unwrap(), "event: note\ndata: first\ndata: second\ndata: third\ndata: \n\n"),
        (Event::new("{\"done\":3}").with_id(3).unwrap(), "id: 3\ndata: {\"done\":3}\n\n"),
    ];
    for (event, text) in &events {
        // Each is read before the next is sent.
        senders.lock().unwrap().retain(|sender| sender.send(event).is_ok());
        for listener in &mut listeners {
            assert_eq!(String::from_utf8(read(listener, text.len())).unwrap(), *text);
        }
        for (http2, origin) in &ways {
            assert_eq!(read(&mut get(*http2, &format!("{}/health", origin)), 2), b"ok");
        }
    }
    assert_eq!(senders.lock().unwrap().len(), 18);
    let stopped = thread::spawn(move || server.stop());
    for listener in &mut listeners {
        assert!(read(listener, 1).is_empty() && listener.is_ended());
    }
    drop(listeners);
    assert_eq!(stopped.join().unwrap().cut, 0);
}
