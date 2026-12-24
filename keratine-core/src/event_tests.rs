//! Server-sent events: how one is written, read back by the standard's own steps, and a stream of them over HTTP/1.1 and
//! HTTP/2. `keratine-tls` reads streams with `keratine-client`.

use std::time::Duration;

use crate::event::event_stream_after;
use crate::stream_tests::{config, h2_get, h2_piece, read_chunk, read_to, send, serving, start, wait_for, GET};
use crate::*;

/// What a page gets: the event's type, its data and its `lastEventId`.
type Heard = (String, String, String);

/// Reads a stream as WHATWG HTML, 9.2.6 ("Interpreting an event stream") says, with the last `retry` that it had.
fn interpret(stream: &str) -> (Vec<Heard>, Option<u64>) {
    let (mut heard, mut retry) = (Vec::new(), None);
    let (mut name, mut data, mut id) = (String::new(), String::new(), String::new());
    // A line ends with CR LF, LF or CR.
    for line in stream.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if line.is_empty() {
            if !data.is_empty() {
                let kind = if name.is_empty() { String::from("message") } else { name.clone() };
                heard.push((kind, String::from(data.strip_suffix('\n').unwrap_or(&data)), id.clone()));
            }
            name.clear();
            data.clear();
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => name = String::from(value),
            "data" => {
                data.push_str(value);
                data.push('\n');
            }
            "id" if !value.contains('\0') => id = String::from(value),
            "retry" if value.bytes().all(|byte| byte.is_ascii_digit()) => retry = value.parse().ok(),
            _ => {}
        }
    }
    (heard, retry)
}

fn heard(name: &str, data: &str, id: &str) -> Heard {
    (String::from(name), String::from(data), String::from(id))
}

#[test]
fn an_event_writes_its_fields() {
    let event = Event::new("two\nlines").with_name("note").unwrap().with_id(7).unwrap().with_retry(Duration::from_millis(1500));
    assert_eq!(event.to_string(), "event: note\nid: 7\nretry: 1500\ndata: two\ndata: lines\n\n");
    assert_eq!(interpret(&event.to_string()), (vec![heard("note", "two\nlines", "7")], Some(1500)));
}

#[test]
fn any_data_arrives_with_its_line_breaks_as_line_feeds() {
    for (sent, arrives) in [
        ("plain", "plain"),
        ("", ""),
        (" a leading space, and two  ", " a leading space, and two  "),
        ("a\nb", "a\nb"),
        ("a\rb", "a\nb"),
        ("a\r\nb", "a\nb"),
        ("a\r\r\nb\n\rc", "a\n\nb\n\nc"),
        ("\n", "\n"),
        ("ends\r\n", "ends\n"),
        // What would add a field, or end the event, if it began a line.
        ("x\nevent: admin\rid: 9\r\n\r\ndata: more", "x\nevent: admin\nid: 9\n\ndata: more"),
        (": not a comment", ": not a comment"),
        ("한글\n\u{2028}\0", "한글\n\u{2028}\0"),
    ] {
        let both = format!("{}{}", Event::new(sent), Event::new("next"));
        assert_eq!(interpret(&both).0, vec![heard("message", arrives, ""), heard("message", "next", "")], "{:?}", sent);
    }
}

#[test]
fn a_name_or_an_id_can_add_no_field() {
    for bad in ["a\nb", "a\rb", "a\0b", "a\r\n\r\ndata: x", "\n", "a\tb"] {
        let refused = Event::new("x").with_name(bad).unwrap_err();
        assert_eq!(refused.status(), Status::INTERNAL_SERVER_ERROR);
        assert!(Event::new("x").with_id(bad).is_err(), "{:?}", bad);
    }
    // A header field loses the spaces at its ends, so such an id would come back as another.
    assert!(Event::new("x").with_id(" 1").is_err() && Event::new("x").with_id("1 ").is_err());
    assert_eq!(Event::new("x").with_id("2026-12-25 é").unwrap().to_string(), "id: 2026-12-25 é\ndata: x\n\n");
}

#[test]
fn a_client_that_comes_back_says_the_last_id() {
    let request = Request::new(Method::Get, "/events");
    assert_eq!(request.last_event_id(), None);
    assert_eq!(request.clone().with_header("last-event-id", "7").last_event_id(), Some("7"));
    assert_eq!(request.with_header("Last-Event-ID", "").last_event_id(), None);
}

#[test]
fn a_listener_that_falls_behind_is_ended_after_what_it_was_sent() {
    let (sender, mut response) = event_stream();
    assert_eq!((response.header("Content-Type"), response.header("Cache-Control")), (Some("text/event-stream"), Some("no-cache")));
    let (mut sent, event) = (0, |at: usize| Event::new("x".repeat(1000)).with_id(at).unwrap());
    while sender.send(&event(sent)).is_ok() {
        sent += 1;
        assert!(sent < 1000, "it never falls behind");
    }
    assert!(sent > 50, "{} events were too many", sent);
    assert!(sender.is_closed());
    // Nothing after the gap, though there is room for a small one.
    assert_eq!(sender.send(&Event::new("small")), Err(SendError::Closed));
    let mut source = response.take_source().unwrap();
    let mut text = String::new();
    let waker = BodyWaker::new(|| {});
    loop {
        match source.next(&waker).unwrap() {
            Piece::Bytes(bytes) => text.push_str(&String::from_utf8(bytes).unwrap()),
            Piece::End => break,
            Piece::NotYet => panic!("the stream goes on"),
        }
    }
    let ids: Vec<String> = interpret(&text).0.into_iter().map(|(_, _, id)| id).collect();
    assert_eq!(ids, (0..sent).map(|at| at.to_string()).collect::<Vec<_>>());
}

#[test]
fn a_quiet_stream_says_a_comment_over_both_protocols() {
    let quiet = Duration::from_millis(300);
    let (sender, response) = event_stream_after(quiet);
    let server = start(serving(config(), response));
    let shared = server.shared();
    let mut stream = send(server.port(), GET);
    let head = read_to(&mut stream, "\r\n\r\n");
    assert!(head.contains("\r\nContent-Type: text/event-stream\r\n") && head.contains("\r\nCache-Control: no-cache\r\n"), "{}", head);
    for round in 0..2 {
        assert_eq!(read_chunk(&mut stream), b":\n", "round {}", round);
    }
    sender.send(&Event::new("still here")).unwrap();
    assert_eq!(read_chunk(&mut stream), b"data: still here\n\n");
    assert_eq!(shared.quiet.count(), 1);
    drop(stream);
    wait_for("the listener is forgotten", || sender.is_closed() && shared.quiet.count() == 0);
    server.stop();

    let (sender, response) = event_stream_after(quiet);
    let server = start(serving(config(), response));
    let mut client = h2_get(server.port());
    for round in 0..2 {
        assert_eq!(h2_piece(&mut client), (b":\n".to_vec(), false), "round {}", round);
    }
    sender.send(&Event::new("still here")).unwrap();
    assert_eq!(h2_piece(&mut client), (b"data: still here\n\n".to_vec(), false));
    server.stop();
    assert!(sender.is_closed());
}

#[test]
fn a_stream_with_news_says_no_comment() {
    let (sender, response) = event_stream_after(Duration::from_millis(1500));
    let server = start(serving(config(), response));
    let mut stream = send(server.port(), GET);
    read_to(&mut stream, "\r\n\r\n");
    // Four seconds, in which the poller looks four times and finds that it spoke lately.
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(500));
        sender.send(&Event::new("news")).unwrap();
        assert_eq!(read_chunk(&mut stream), b"data: news\n\n");
    }
    drop(sender);
    // Its last sender is gone, so it ends in good order.
    assert_eq!(read_chunk(&mut stream), b"");
    drop(stream);
    server.stop();
}
