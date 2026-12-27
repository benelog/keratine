//! The server's side of a connection, driven by frames written by hand, with RFC 9113's text as what they should do.

use std::time::{Duration, Instant};

use kera_hpack::{Decoder, Encoder};

use crate::frame::{self, FrameHeader};
use crate::*;

/// A client that writes frames by hand, and reads what the server sent.
struct Client {
    encoder: Encoder,
    decoder: Decoder,
}

impl Client {
    fn new() -> Client {
        Client { encoder: Encoder::new().with_table_size(4096), decoder: Decoder::new() }
    }

    fn block(&mut self, fields: &[(&str, &str)]) -> Vec<u8> {
        let fields: Vec<Field> = fields.iter().map(|(name, value)| Field::new(name, value)).collect();
        let mut block = Vec::new();
        self.encoder.encode(&fields, &mut block);
        block
    }

    fn headers(&mut self, stream: u32, fields: &[(&str, &str)], end_stream: bool) -> Vec<u8> {
        let block = self.block(fields);
        let mut out = Vec::new();
        write::headers(&mut out, stream, &block, end_stream, 16384);
        out
    }

    fn get(&mut self, stream: u32, path: &str) -> Vec<u8> {
        self.headers(stream, &[(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", path)], true)
    }

    fn post(&mut self, stream: u32, length: usize) -> Vec<u8> {
        let length = length.to_string();
        self.headers(
            stream,
            &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/up"), ("content-length", &length)],
            false,
        )
    }

    /// The `:status` and the fields of each HEADERS that the server sent, by stream.
    fn heads(&mut self, bytes: &[u8]) -> Vec<(u32, Vec<Field>)> {
        let mut heads = Vec::new();
        for (header, payload) in frames(bytes) {
            if header.kind == frame::HEADERS {
                heads.push((header.stream, self.decoder.decode(&payload).unwrap()));
            }
        }
        heads
    }
}

fn settings(entries: &[(u16, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    write::settings(&mut out, false, entries);
    out
}

fn data(stream: u32, bytes: &[u8], end_stream: bool) -> Vec<u8> {
    let mut out = Vec::new();
    write::data(&mut out, stream, bytes, end_stream);
    out
}

fn raw(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write::header(&mut out, payload.len(), kind, flags, stream);
    out.extend_from_slice(payload);
    out
}

fn rst(stream: u32, code: ErrorCode) -> Vec<u8> {
    let mut out = Vec::new();
    write::rst_stream(&mut out, stream, code.0);
    out
}

fn window_update(stream: u32, increment: u32) -> Vec<u8> {
    let mut out = Vec::new();
    write::window_update(&mut out, stream, increment);
    out
}

fn frames(mut bytes: &[u8]) -> Vec<(FrameHeader, Vec<u8>)> {
    let mut found = Vec::new();
    while let Ok(Some(frame)) = frame::split_frame(bytes, 1 << 24) {
        found.push((frame.header, frame.payload.to_vec()));
        bytes = &bytes[9 + frame.header.length as usize..];
    }
    assert!(bytes.is_empty(), "bytes left after the last frame");
    found
}

fn goaway_code(bytes: &[u8]) -> Option<u32> {
    frames(bytes).iter().find(|(header, _)| header.kind == frame::GOAWAY).map(|(_, payload)| frame::goaway(payload).unwrap().code)
}

fn rst_code(bytes: &[u8], stream: u32) -> Option<u32> {
    frames(bytes)
        .iter()
        .find(|(header, _)| header.kind == frame::RST_STREAM && header.stream == stream)
        .map(|(_, payload)| frame::rst_stream(payload).unwrap())
}

fn data_of(bytes: &[u8], stream: u32) -> (Vec<u8>, bool) {
    let mut body = Vec::new();
    let mut ended = false;
    for (header, payload) in frames(bytes) {
        if header.kind == frame::DATA && header.stream == stream {
            body.extend_from_slice(&payload);
            ended |= header.flags & frame::END_STREAM != 0;
        }
    }
    (body, ended)
}

/// A server that has had the preface and the client's SETTINGS, with its output so far taken.
fn start(config: ServerConfig) -> (ServerConnection, Client, Instant) {
    let now = Instant::now();
    let mut server = ServerConnection::new(config, now);
    let mut bytes = PREFACE.to_vec();
    bytes.extend_from_slice(&settings(&[]));
    server.receive(&bytes, now).unwrap();
    server.take_output();
    (server, Client::new(), now)
}

fn connection_error(server: &mut ServerConnection, bytes: &[u8], now: Instant) -> ErrorCode {
    match server.receive(bytes, now) {
        Err(H2Error::Connection(code, _)) => {
            assert_eq!(goaway_code(&server.take_output()), Some(code.0));
            assert!(server.is_finished());
            code
        }
        Ok(()) => panic!("expected a connection error, got none"),
        Err(other) => panic!("expected a connection error, got {:?}", other),
    }
}

fn requests(server: &mut ServerConnection) -> Vec<(u32, RequestHead, Vec<u8>)> {
    let mut found = Vec::new();
    for event in server.take_events() {
        match event {
            Event::Request { stream, head, body } => found.push((stream, head, body)),
            _ => panic!("expected only whole requests"),
        }
    }
    found
}

// ---- The preface and SETTINGS

#[test]
fn sends_settings_first_and_reads_the_preface() {
    let now = Instant::now();
    let mut server = ServerConnection::new(ServerConfig::default(), now);
    let sent = frames(&server.take_output());
    assert_eq!(sent[0].0.kind, frame::SETTINGS);
    let entries = frame::settings(&sent[0].1).unwrap();
    assert!(entries.contains(&(SETTINGS_MAX_CONCURRENT_STREAMS, 100)));
    assert!(entries.contains(&(SETTINGS_MAX_HEADER_LIST_SIZE, 16 * 1024)));
    assert_eq!(frame::window_update(&sent[1].1).unwrap(), 16 * 1024 * 1024 - 65535);
    // The preface in two pieces, then SETTINGS, which is acknowledged.
    server.receive(&PREFACE[..10], now).unwrap();
    server.receive(&PREFACE[10..], now).unwrap();
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 1000)]), now).unwrap();
    assert_eq!(frames(&server.take_output())[0].0, FrameHeader { length: 0, kind: frame::SETTINGS, flags: frame::ACK, stream: 0 });

    let mut wrong = ServerConnection::new(ServerConfig::default(), now);
    wrong.take_output();
    assert_eq!(connection_error(&mut wrong, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n", now), ErrorCode::PROTOCOL_ERROR);

    // The first frame after the preface has to be SETTINGS (3.4).
    let mut unsettled = ServerConnection::new(ServerConfig::default(), now);
    let mut bytes = PREFACE.to_vec();
    bytes.extend_from_slice(&Client::new().get(1, "/"));
    assert_eq!(connection_error(&mut unsettled, &bytes, now), ErrorCode::PROTOCOL_ERROR);
}

#[test]
fn refuses_settings_out_of_range() {
    for (entry, code) in [
        ((SETTINGS_ENABLE_PUSH, 2), ErrorCode::PROTOCOL_ERROR),
        ((SETTINGS_INITIAL_WINDOW_SIZE, 1 << 31), ErrorCode::FLOW_CONTROL_ERROR),
        ((SETTINGS_MAX_FRAME_SIZE, 16383), ErrorCode::PROTOCOL_ERROR),
        ((SETTINGS_MAX_FRAME_SIZE, 1 << 24), ErrorCode::PROTOCOL_ERROR),
    ] {
        let (mut server, _, now) = start(ServerConfig::default());
        assert_eq!(connection_error(&mut server, &settings(&[entry]), now), code, "{:?}", entry);
    }
    let (mut server, _, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &raw(frame::SETTINGS, frame::ACK, 0, &[0; 6]), now), ErrorCode::FRAME_SIZE_ERROR);
}

// ---- Requests and responses

#[test]
fn answers_a_request() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/hello?a=b"), now).unwrap();
    let mut found = requests(&mut server);
    assert_eq!(found.len(), 1);
    let (id, head, body) = found.remove(0);
    assert_eq!((id, head.method.as_slice(), head.path.as_slice(), body.len()), (1, &b"GET"[..], &b"/hello?a=b"[..], 0));
    assert_eq!(head.authority.as_deref(), Some(&b"x"[..]));
    assert_eq!(server.in_hand(), 1);

    server.respond(1, 200, &[Field::new("content-type", "text/plain")], b"hi there".to_vec(), now).unwrap();
    let out = server.take_output();
    let heads = client.heads(&out);
    assert_eq!(heads[0].0, 1);
    assert_eq!(heads[0].1, vec![Field::new(":status", "200"), Field::new("content-type", "text/plain")]);
    assert_eq!(data_of(&out, 1), (b"hi there".to_vec(), true));
    assert_eq!(server.open_streams(), 0);

    // A response with no body ends the stream with its HEADERS.
    server.receive(&client.get(3, "/empty"), now).unwrap();
    requests(&mut server);
    server.respond(3, 204, &[], Vec::new(), now).unwrap();
    let sent = frames(&server.take_output());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.flags, frame::END_HEADERS | frame::END_STREAM);
}

#[test]
fn answers_several_streams_at_once_in_any_order() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = client.post(1, 6);
    bytes.extend_from_slice(&client.post(3, 4));
    bytes.extend_from_slice(&client.get(5, "/five"));
    bytes.extend_from_slice(&data(1, b"abc", false));
    bytes.extend_from_slice(&data(3, b"wxyz", true));
    bytes.extend_from_slice(&data(1, b"def", true));
    server.receive(&bytes, now).unwrap();
    let found = requests(&mut server);
    let order: Vec<(u32, Vec<u8>)> = found.iter().map(|(id, _, body)| (*id, body.clone())).collect();
    assert_eq!(order, vec![(5, Vec::new()), (3, b"wxyz".to_vec()), (1, b"abcdef".to_vec())]);
    assert_eq!(server.in_hand(), 3);
    for id in [3, 1, 5] {
        server.respond(id, 200, &[], format!("stream {}", id).into_bytes(), now).unwrap();
    }
    let out = server.take_output();
    for id in [1, 3, 5] {
        assert_eq!(data_of(&out, id), (format!("stream {}", id).into_bytes(), true));
    }
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn reads_a_head_in_continuation_frames_and_drops_trailers() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let block = client.block(&[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/p"), ("x-a", "1")]);
    let (first, second) = block.split_at(5);
    let mut bytes = raw(frame::HEADERS, 0, 1, first);
    bytes.extend_from_slice(&raw(frame::CONTINUATION, frame::END_HEADERS, 1, second));
    bytes.extend_from_slice(&data(1, b"body", false));
    bytes.extend_from_slice(&client.headers(1, &[("x-checksum", "1")], true));
    server.receive(&bytes, now).unwrap();
    let found = requests(&mut server);
    assert_eq!(found[0].2, b"body");
    assert_eq!(found[0].1.fields, vec![Field::new("x-a", "1")]);

    // Trailers have to end the stream, and HEADERS after the end are STREAM_CLOSED (5.1).
    let mut bytes = client.post(3, 1);
    bytes.extend_from_slice(&client.headers(3, &[("x-b", "2")], false));
    server.receive(&bytes, now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 3), Some(ErrorCode::PROTOCOL_ERROR.0));
    server.receive(&client.get(5, "/"), now).unwrap();
    server.take_output();
    server.receive(&data(5, b"late", true), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 5), Some(ErrorCode::STREAM_CLOSED.0));
}

#[test]
fn refuses_malformed_requests_as_the_http1_parser_does() {
    let good = [(":method", "GET"), (":scheme", "http"), (":authority", "x"), (":path", "/")];
    let cases: Vec<Vec<(&str, &str)>> = vec![
        // a name in upper case
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("X-Upper", "1")],
        // fields of HTTP/1.1's connections
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("connection", "close")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("transfer-encoding", "chunked")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("te", "gzip")],
        // a pseudo-field missing, repeated, unknown, a response's, or after a field
        vec![(":method", "GET"), (":scheme", "http")],
        vec![(":method", "GET"), (":method", "POST"), (":scheme", "http"), (":path", "/")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), (":protocol", "x")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), (":status", "200")],
        vec![(":method", "GET"), (":scheme", "http"), ("x-a", "1"), (":path", "/")],
        // a path that is empty, or no path; a value with a space at its end, or an LF in it
        vec![(":method", "GET"), (":scheme", "http"), (":path", "")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "hello")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("x-a", "b ")],
        vec![(":method", "GET"), (":scheme", "http"), (":path", "/"), ("x-a", "b\nc")],
        // two lengths that differ, and a length that isn't a number
        vec![(":method", "POST"), (":scheme", "http"), (":path", "/"), ("content-length", "3"), ("content-length", "4")],
        vec![(":method", "POST"), (":scheme", "http"), (":path", "/"), ("content-length", "3x")],
    ];
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut id = 1;
    for fields in &cases {
        server.receive(&client.headers(id, fields, true), now).unwrap();
        assert_eq!(rst_code(&server.take_output(), id), Some(ErrorCode::PROTOCOL_ERROR.0), "{:?}", fields);
        assert!(server.take_events().is_empty(), "{:?}", fields);
        id += 2;
    }
    // A length that disagrees with the DATA (8.1.1), more or less.
    for (length, sent) in [("3", &b"abcd"[..]), ("5", &b"abcd"[..])] {
        let mut fields = good.to_vec();
        fields.push(("content-length", length));
        let mut bytes = client.headers(id, &fields, false);
        bytes.extend_from_slice(&data(id, sent, true));
        server.receive(&bytes, now).unwrap();
        assert_eq!(rst_code(&server.take_output(), id), Some(ErrorCode::PROTOCOL_ERROR.0), "{}", length);
        assert!(server.take_events().is_empty());
        id += 2;
    }
    // A request with a length and no DATA.
    let mut fields = good.to_vec();
    fields.push(("content-length", "1"));
    server.receive(&client.headers(id, &fields, true), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), id), Some(ErrorCode::PROTOCOL_ERROR.0));
    // And the connection still serves.
    server.receive(&client.get(id + 2, "/"), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
}

#[test]
fn refuses_frames_that_a_stream_state_does_not_allow() {
    // A stream identifier that is even, or below one the client used, ends the connection (5.1.1).
    let (mut server, mut client, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &client.get(2, "/"), now), ErrorCode::PROTOCOL_ERROR);
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(5, "/"), now).unwrap();
    assert_eq!(connection_error(&mut server, &client.get(3, "/"), now), ErrorCode::PROTOCOL_ERROR);
    // DATA, WINDOW_UPDATE or RST_STREAM on an idle stream (5.1).
    for bytes in [data(1, b"x", true), window_update(1, 1), rst(1, ErrorCode::CANCEL)] {
        let (mut server, _, now) = start(ServerConfig::default());
        assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::PROTOCOL_ERROR);
    }
    // A field block cut by another frame, and CONTINUATION with no HEADERS before it (6.10).
    let (mut server, mut client, now) = start(ServerConfig::default());
    let block = client.block(&[(":method", "GET"), (":scheme", "http"), (":path", "/")]);
    let mut bytes = raw(frame::HEADERS, frame::END_STREAM, 1, &block);
    bytes.extend_from_slice(&raw(frame::PING, 0, 0, &[0; 8]));
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::PROTOCOL_ERROR);
    let (mut server, _, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &raw(frame::CONTINUATION, frame::END_HEADERS, 1, &[0x82]), now), ErrorCode::PROTOCOL_ERROR);
    // PUSH_PROMISE from a client, and a frame longer than 16,384 bytes.
    let (mut server, _, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &raw(frame::PUSH_PROMISE, 0, 1, &[0, 0, 0, 2]), now), ErrorCode::PROTOCOL_ERROR);
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = client.post(1, 20000);
    bytes.extend_from_slice(&data(1, &[0; 16385], false));
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::FRAME_SIZE_ERROR);
    // A stream that depends on itself is a stream error (5.3.1).
    let (mut server, _, now) = start(ServerConfig::default());
    server.receive(&raw(frame::PRIORITY, 0, 3, &[0, 0, 0, 3, 16]), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 3), Some(ErrorCode::PROTOCOL_ERROR.0));
}

#[test]
fn answers_ping_and_reads_priority_past() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = raw(frame::PING, 0, 0, b"12345678");
    bytes.extend_from_slice(&raw(frame::PRIORITY, 0, 1, &[0, 0, 0, 0, 16]));
    bytes.extend_from_slice(&client.get(1, "/"));
    server.receive(&bytes, now).unwrap();
    let sent = frames(&server.take_output());
    assert_eq!(sent[0].0, FrameHeader { length: 8, kind: frame::PING, flags: frame::ACK, stream: 0 });
    assert_eq!(sent[0].1, b"12345678");
    assert_eq!(requests(&mut server).len(), 1);
}

// ---- Flow control

#[test]
fn a_response_waits_for_the_windows() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/large"), now).unwrap();
    requests(&mut server);
    let body = vec![7u8; 100_000];
    server.respond(1, 200, &[], body.clone(), now).unwrap();
    let first = server.take_output();
    let (sent, ended) = data_of(&first, 1);
    assert_eq!((sent.len(), ended), (65535, false));
    // DATA frames fit the default frame size.
    assert!(frames(&first).iter().all(|(header, _)| header.length <= 16384));
    let mut bytes = window_update(0, 50_000);
    bytes.extend_from_slice(&window_update(1, 50_000));
    server.receive(&bytes, now).unwrap();
    let (rest, ended) = data_of(&server.take_output(), 1);
    assert_eq!((sent.len() + rest.len(), ended), (100_000, true));
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn responses_that_wait_tell_what_they_hold_and_can_be_cancelled() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    for (id, length) in [(1, 100_000), (3, 50_000), (5, 10)] {
        server.receive(&client.get(id, "/large"), now).unwrap();
        requests(&mut server);
        server.receive(&window_update(0, 200_000), now).unwrap();
        server.respond(id, 200, &[], vec![7u8; length], now).unwrap();
    }
    server.take_output();
    // The second and the third went whole, and the first waits, whole in memory, since its window ran out.
    let of = |server: &mut ServerConnection| -> Vec<(u32, usize, usize, usize)> {
        server.waiting().iter().map(|waiting| (waiting.stream, waiting.held, waiting.left, waiting.moved)).collect()
    };
    assert_eq!(of(&mut server), [(1, 100_000, 34_465, 0)]);
    server.receive(&window_update(1, 4465), now + Duration::from_secs(1)).unwrap();
    assert_eq!(of(&mut server), [(1, 100_000, 30_000, 4465)]);
    assert_eq!(server.waiting()[0].since, now);
    server.take_output();
    // A stream that isn't waiting is left alone, and the one that is gets RST_STREAM and lets its body go.
    server.cancel(3, now);
    assert!(!server.has_output());
    server.cancel(1, now);
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::CANCEL.0));
    assert!(server.waiting().is_empty());
    assert_eq!(server.open_streams(), 0);
    // Asked while none waits, it finds the next one that does.
    server.receive(&client.get(7, "/large"), now).unwrap();
    requests(&mut server);
    server.respond(7, 200, &[], vec![7u8; 400_000], now).unwrap();
    let waiting = of(&mut server);
    assert_eq!((waiting.len(), waiting[0].0, waiting[0].1), (1, 7, 400_000));
}

#[test]
fn a_static_body_waits_for_the_windows_and_holds_nothing() {
    static BODY: [u8; 70_000] = [7; 70_000];
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/large"), now).unwrap();
    requests(&mut server);
    let body: &'static [u8] = &BODY;
    server.respond(1, 200, &[], body, now).unwrap();
    let (sent, ended) = data_of(&server.take_output(), 1);
    assert_eq!((sent.len(), ended), (65_535, false));
    let waiting = server.waiting();
    assert_eq!((waiting.len(), waiting[0].held, waiting[0].left), (1, 0, 4465));
    let mut bytes = window_update(0, 50_000);
    bytes.extend_from_slice(&window_update(1, 50_000));
    server.receive(&bytes, now).unwrap();
    let (rest, ended) = data_of(&server.take_output(), 1);
    assert!(ended && [sent, rest].concat() == body);
    assert!(server.waiting().is_empty());
}

/// Answers each of `streams` with a body of `length` bytes, once their stream windows are opened to 2^20 bytes more.
fn answer_large(server: &mut ServerConnection, client: &mut Client, streams: &[u32], length: usize, now: Instant) {
    for &id in streams {
        let mut bytes = client.get(id, "/large");
        bytes.extend_from_slice(&window_update(id, 1 << 20));
        server.receive(&bytes, now).unwrap();
        requests(server);
        server.respond(id, 200, &[], vec![id as u8; length], now).unwrap();
    }
}

/// The DATA frames that the server sent, as their streams and lengths.
fn turns(server: &mut ServerConnection) -> Vec<(u32, u32)> {
    let sent = frames(&server.take_output());
    sent.iter().filter(|(header, _)| header.kind == frame::DATA).map(|(header, _)| (header.stream, header.length)).collect()
}

#[test]
fn responses_that_wait_for_the_connection_take_turns() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    answer_large(&mut server, &mut client, &[1, 3], 100_000, now);
    // The first took what the connection's window let go before the second came.
    let mut got = [data_of(&server.take_output(), 1).0.len(), 0];
    assert_eq!(got[0], 65535);
    // Opened by less than a frame at a time, the window feeds one and then the other.
    for step in 0..8 {
        server.receive(&window_update(0, 4000), now).unwrap();
        let id = if step % 2 == 0 { 3 } else { 1 };
        assert_eq!(turns(&mut server), [(id, 4000)]);
        got[(id / 2) as usize] += 4000;
    }
    assert_eq!(got, [81_535, 16_000]);
    // By more, it lets each send a frame, and what is left goes to the one whose turn it is.
    server.receive(&window_update(0, 34_768), now).unwrap();
    assert_eq!(turns(&mut server), [(3, 16384), (1, 16384), (3, 2000)]);
    // A response that ends leaves its turns to the other, which ends whole too.
    server.receive(&window_update(0, 1 << 20), now).unwrap();
    let out = server.take_output();
    let (first, first_ended) = data_of(&out, 1);
    let (second, second_ended) = data_of(&out, 3);
    assert_eq!((first.len(), first_ended), (100_000 - 81_535 - 16384, true));
    assert_eq!((second.len(), second_ended), (100_000 - 16_000 - 16384 - 2000, true));
    assert!(first.iter().all(|byte| *byte == 1) && second.iter().all(|byte| *byte == 3));
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn a_turn_goes_on_after_a_stream_that_has_gone() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    answer_large(&mut server, &mut client, &[1, 3, 5, 7], 100_000, now);
    server.take_output();
    server.receive(&window_update(0, 100), now).unwrap();
    server.receive(&window_update(0, 100), now).unwrap();
    assert_eq!(turns(&mut server), [(3, 100), (5, 100)]);
    // The one that sent last goes, and one before it, so every index changes and the turn is still the next one's.
    server.cancel(5, now);
    server.receive(&rst(1, ErrorCode::CANCEL), now).unwrap();
    server.take_output();
    for id in [7, 3, 7] {
        server.receive(&window_update(0, 100), now).unwrap();
        assert_eq!(turns(&mut server), [(id, 100)]);
    }
}

#[test]
fn a_response_behind_others_outlasts_write_timeout_while_the_connection_sends() {
    let config = ServerConfig { write_timeout: Duration::from_secs(5), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    let ids = [1, 3, 5, 7, 9, 11, 13, 15, 17, 19];
    answer_large(&mut server, &mut client, &ids, 100_000, now);
    server.take_output();
    // The client opens the window every 3 seconds, so each response waits up to 30 for its turn.
    let mut fed = Vec::new();
    for step in 1..=10 {
        server.expire(at(3 * step));
        server.receive(&window_update(0, 1000), at(3 * step)).unwrap();
        fed.extend(turns(&mut server).iter().map(|(id, _)| *id));
    }
    assert_eq!(fed, [3, 5, 7, 9, 11, 13, 15, 17, 19, 1]);
    // Once the connection sends nothing either, they are reset, every one, after write_timeout.
    server.expire(at(34));
    assert_eq!(server.open_streams(), 10);
    server.expire(at(35));
    let out = server.take_output();
    assert!(ids.iter().all(|id| rst_code(&out, *id) == Some(ErrorCode::CANCEL.0)));
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn a_response_whose_own_window_stays_closed_is_reset_while_the_connection_sends() {
    let config = ServerConfig { write_timeout: Duration::from_secs(5), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    // The first stream's own window is 100 bytes, and stays so; the others' are large.
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 100)]), now).unwrap();
    server.receive(&client.get(1, "/large"), now).unwrap();
    requests(&mut server);
    server.respond(1, 200, &[], vec![1; 100_000], now).unwrap();
    answer_large(&mut server, &mut client, &[3, 5], 100_000, now);
    assert_eq!(data_of(&server.take_output(), 1).0.len(), 100);
    // The third sends at 4 seconds, and the second, which has waited for the connection since the start, stays.
    server.receive(&window_update(0, 1000), at(4)).unwrap();
    assert_eq!(turns(&mut server), [(5, 1000)]);
    server.expire(at(5));
    let out = server.take_output();
    assert_eq!([1, 3, 5].map(|id| rst_code(&out, id)), [Some(ErrorCode::CANCEL.0), None, None]);
}

#[test]
fn a_response_whose_own_window_settings_close_keeps_the_time_it_had() {
    let config = ServerConfig { write_timeout: Duration::from_secs(5), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 1 << 20)]), now).unwrap();
    for id in [1, 3] {
        server.receive(&client.get(id, "/large"), now).unwrap();
        requests(&mut server);
        server.respond(id, 200, &[], vec![1; 100_000], now).unwrap();
    }
    server.receive(&window_update(0, 1000), at(4)).unwrap();
    server.take_output();
    // Until now the first waited behind the second, whose DATA went 2 seconds ago, so its time runs from there.
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0)]), at(6)).unwrap();
    server.expire(at(8));
    assert_eq!(server.open_streams(), 2);
    server.expire(at(9));
    assert_eq!(server.open_streams(), 0);
}

// ---- Bodies in parts

/// Opens `id` and answers it with a head whose body is to come in parts.
fn begin(server: &mut ServerConnection, client: &mut Client, id: u32, now: Instant) {
    server.receive(&client.get(id, "/parts"), now).unwrap();
    assert_eq!(requests(server).len(), 1);
    server.start_response(id, 200, &[Field::new("content-type", "text/csv")], now).unwrap();
}

#[test]
fn a_body_in_parts_goes_through_a_smaller_window_beside_another_stream() {
    const PIECE: usize = 10_000;
    const PIECES: usize = 40;
    let config = ServerConfig { max_waiting_data: 15_000, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    begin(&mut server, &mut client, 1, now);
    let out = server.take_output();
    assert_eq!(client.heads(&out), [(1, vec![Field::new(":status", "200"), Field::new("content-type", "text/csv")])]);
    assert_eq!(frames(&out)[0].0.flags, frame::END_HEADERS);

    let whole: Vec<u8> = (0..PIECE * PIECES).map(|at| (at / 7) as u8).collect();
    let mut made = 0;
    let mut got = Vec::new();
    let mut other = Vec::new();
    let mut first_came_at = None;
    let mut ended = false;
    let mut rounds = 0;
    while !ended {
        // Pieces are made only while the stream has room, so no more waits than the limit and what is left of a piece.
        while made < PIECES && server.data_room(1).unwrap() > 0 {
            let piece = whole[made * PIECE..(made + 1) * PIECE].to_vec();
            made += 1;
            let room = server.send_data(1, piece, made == PIECES, now).unwrap();
            if made < PIECES {
                assert_eq!(server.data_room(1).unwrap(), room);
            }
            let waits = server.waiting().iter().find(|waiting| waiting.stream == 1).map_or(0, |waiting| waiting.left);
            assert!(waits < 15_000 + PIECE);
        }
        let out = server.take_output();
        let (bytes, end) = data_of(&out, 1);
        if !bytes.is_empty() && first_came_at.is_none() {
            first_came_at = Some(made);
        }
        got.extend_from_slice(&bytes);
        ended = end;
        other.extend_from_slice(&data_of(&out, 3).0);
        rounds += 1;
        if rounds == 3 {
            // A second stream is answered whole meanwhile, and takes its turns at the connection's window.
            server.receive(&client.get(3, "/whole"), now).unwrap();
            requests(&mut server);
            server.respond(3, 200, &[], vec![3u8; 20_000], now).unwrap();
        }
        let mut bytes = window_update(0, 9000);
        if !ended {
            bytes.extend_from_slice(&window_update(1, 9000));
        }
        server.receive(&bytes, now).unwrap();
        if rounds == 12 {
            // Long before the first body has ended, the second has.
            assert_eq!((other.len(), ended), (20_000, false));
        }
        assert!(rounds < 100);
    }
    // The first bytes went out with 9 of the 40 pieces made: 7 filled the windows, and 2 waited.
    assert_eq!(first_came_at, Some(9));
    assert!(got == whole);
    assert_eq!((server.open_streams(), server.take_stopped()), (0, Vec::new()));
    // The body has ended, so the caller has nothing more to give it.
    assert_eq!(server.data_room(1), Err(H2Error::UnknownStream));
    assert_eq!(server.send_data(1, b"more".to_vec(), false, now), Err(H2Error::UnknownStream));
}

#[test]
fn a_body_in_parts_ends_with_its_last_piece_or_with_an_empty_one() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let ended = |server: &mut ServerConnection| -> Vec<(u32, bool)> {
        let sent = frames(&server.take_output());
        let data = sent.iter().filter(|(header, _)| header.kind == frame::DATA);
        data.map(|(header, _)| (header.length, header.flags & frame::END_STREAM != 0)).collect()
    };
    begin(&mut server, &mut client, 1, now);
    assert_eq!(server.send_data(1, b"one,", false, now), Ok(64 * 1024));
    // An empty piece that doesn't end the body sends nothing.
    assert_eq!(server.send_data(1, Vec::new(), false, now), Ok(64 * 1024));
    assert_eq!(server.send_data(1, b"two".to_vec(), true, now), Ok(0));
    assert_eq!(ended(&mut server), [(4, false), (3, true)]);
    assert_eq!(server.open_streams(), 0);

    // With the windows used up, the end of a body whose bytes have all gone still goes.
    begin(&mut server, &mut client, 3, now);
    server.send_data(3, vec![3u8; 65_535 - 7], false, now).unwrap();
    server.take_output();
    server.send_data(3, Vec::new(), true, now).unwrap();
    assert_eq!(ended(&mut server), [(0, true)]);

    // One whose bytes wait ends with the last of them.
    begin(&mut server, &mut client, 5, now);
    assert_eq!(server.send_data(5, vec![5u8; 100], false, now), Ok(64 * 1024 - 100));
    assert_eq!(server.send_data(5, Vec::new(), true, now), Ok(0));
    assert_eq!(ended(&mut server), []);
    server.receive(&window_update(0, 1000), now).unwrap();
    assert_eq!(ended(&mut server), [(100, true)]);
    assert_eq!((server.open_streams(), server.take_stopped()), (0, Vec::new()));
}

#[test]
fn small_pieces_that_wait_go_together_and_in_order() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    begin(&mut server, &mut client, 1, now);
    server.send_data(1, vec![0u8; 65_535], false, now).unwrap();
    server.take_output();
    let piece: &'static [u8] = b"from the program";
    let mut whole = Vec::new();
    let mut got = Vec::new();
    for step in 0..200u32 {
        whole.extend_from_slice(piece);
        server.send_data(1, piece, false, now).unwrap();
        let made = format!(" and made at {}\n", step).into_bytes();
        whole.extend_from_slice(&made);
        server.send_data(1, made, false, now).unwrap();
        if step % 5 == 4 {
            let mut bytes = window_update(0, 100);
            bytes.extend_from_slice(&window_update(1, 100));
            server.receive(&bytes, now).unwrap();
            assert_eq!(server.waiting()[0].moved, got.len() + 100);
            got.extend_from_slice(&data_of(&server.take_output(), 1).0);
        }
    }
    // What has gone doesn't stay in memory with what waits, beyond as much again.
    let waiting = server.waiting()[0];
    assert_eq!(waiting.left, whole.len() - got.len());
    assert!(waiting.held <= 2 * waiting.left + 100);
    let mut bytes = window_update(0, 1 << 20);
    bytes.extend_from_slice(&window_update(1, 1 << 20));
    server.receive(&bytes, now).unwrap();
    assert_eq!(turns(&mut server), [(1, (whole.len() - got.len()) as u32)]);
}

#[test]
fn a_body_that_fails_halfway_ends_with_rst_stream() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    begin(&mut server, &mut client, 1, now);
    server.send_data(1, vec![1u8; 100_000], false, now).unwrap();
    server.take_output();
    server.reset(1, ErrorCode::INTERNAL_ERROR, now);
    let out = server.take_output();
    assert_eq!(rst_code(&out, 1), Some(ErrorCode::INTERNAL_ERROR.0));
    assert_eq!(data_of(&out, 1), (Vec::new(), false));
    // What waited has gone, and the caller, who knows, isn't told.
    assert!(server.waiting().is_empty());
    assert_eq!((server.open_streams(), server.take_stopped()), (0, Vec::new()));
    assert_eq!(server.data_room(1), Err(H2Error::UnknownStream));
    // A stream that has ended, or is in hand, isn't the caller's to reset so.
    server.receive(&client.get(3, "/"), now).unwrap();
    server.reset(1, ErrorCode::INTERNAL_ERROR, now);
    server.reset(3, ErrorCode::INTERNAL_ERROR, now);
    assert!(!server.has_output());
    assert_eq!(server.in_hand(), 1);
}

#[test]
fn a_body_in_parts_that_the_client_resets_is_told_once() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    for id in [1, 3, 5] {
        begin(&mut server, &mut client, id, now);
    }
    server.send_data(3, vec![3u8; 100_000], false, now).unwrap();
    // One that is quiet, and one that waits for the windows.
    let mut bytes = rst(1, ErrorCode::CANCEL);
    bytes.extend_from_slice(&rst(3, ErrorCode::NO_ERROR));
    server.receive(&bytes, now).unwrap();
    // Whoever makes the body hears of it as it gives the next piece, too.
    let gone = Err(H2Error::Reset(ErrorCode::CANCEL));
    assert_eq!(server.data_room(1), gone);
    assert_eq!(server.send_data(1, b"late".to_vec(), true, now), gone);
    assert_eq!(server.take_stopped(), [(1, H2Error::Reset(ErrorCode::CANCEL)), (3, H2Error::Reset(ErrorCode::NO_ERROR))]);
    assert_eq!(server.take_stopped(), []);
    assert_eq!(server.send_data(1, b"later".to_vec(), true, now), Err(H2Error::UnknownStream));
    assert!(server.waiting().is_empty());
    server.take_output();
    // The third goes on, once the window that the second used up opens.
    server.receive(&window_update(0, 2), now).unwrap();
    server.send_data(5, b"on".to_vec(), true, now).unwrap();
    assert_eq!(server.open_streams(), 0);

    // One that was reset before its head was ready has no body to make.
    server.receive(&client.get(7, "/"), now).unwrap();
    server.receive(&rst(7, ErrorCode::CANCEL), now).unwrap();
    server.take_output();
    assert_eq!(server.start_response(7, 200, &[], now), Err(H2Error::Reset(ErrorCode::CANCEL)));
    assert_eq!((server.in_hand(), server.open_streams(), server.has_output()), (0, 0, false));
    assert_eq!(server.take_stopped(), []);
}

#[test]
fn a_body_in_parts_that_this_side_stops_is_told() {
    let config = ServerConfig { write_timeout: Duration::from_secs(5), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    for id in [1, 3, 5] {
        begin(&mut server, &mut client, id, now);
    }
    // The first two wait for the windows: one is cancelled, as past a limit on what waits, and one takes too long.
    server.send_data(1, vec![1u8; 100_000], false, now).unwrap();
    server.send_data(3, vec![3u8; 10], false, now).unwrap();
    server.cancel(1, now);
    server.expire(at(5));
    let stopped = server.take_stopped();
    assert_eq!(stopped.iter().map(|(id, _)| *id).collect::<Vec<u32>>(), [1, 3]);
    assert!(stopped.iter().all(|(_, why)| matches!(why, H2Error::ResetHere(ErrorCode::CANCEL, _))));
    // The end of the connection stops the rest, but for one whose body the caller has ended.
    begin(&mut server, &mut client, 7, at(5));
    server.send_data(7, vec![7u8; 10], true, at(5)).unwrap();
    server.take_output();
    let code = connection_error(&mut server, &raw(frame::PUSH_PROMISE, 0, 1, &[0; 4]), at(5));
    assert_eq!(code, ErrorCode::PROTOCOL_ERROR);
    assert!(matches!(server.data_room(5), Err(H2Error::Connection(ErrorCode::PROTOCOL_ERROR, _))));
    let stopped = server.take_stopped();
    assert_eq!((stopped.len(), stopped[0].0), (1, 5));
    assert!(matches!(server.send_data(5, b"x".to_vec(), false, at(5)), Err(H2Error::Connection(..))));

    let (mut server, mut client, now) = start(ServerConfig::default());
    begin(&mut server, &mut client, 1, now);
    server.receive(&client.get(3, "/"), now).unwrap();
    requests(&mut server);
    server.abandon();
    assert_eq!(server.take_stopped(), [(1, H2Error::Closed)]);
    // One in hand is answered into nothing, as by `respond`.
    assert_eq!(server.start_response(3, 200, &[], now), Err(H2Error::Closed));
    assert_eq!((server.in_hand(), server.take_stopped()), (0, Vec::new()));
}

#[test]
fn a_body_with_nothing_to_send_is_quiet_and_holds_nothing_back() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    begin(&mut server, &mut client, 1, now);
    server.send_data(1, b"data: first\n\n", false, now).unwrap();
    server.take_output();
    // An hour with no event: nothing to send, nothing that waits, no timeout and no GOAWAY.
    for minute in 1..=60 {
        server.expire(at(60 * minute));
        assert!(!server.has_output() && server.waiting().is_empty() && server.take_stopped().is_empty());
    }
    assert_eq!((server.open_streams(), server.in_hand(), server.is_finished()), (1, 0, false));
    // Another stream has the connection's window to itself, and waits only for it.
    server.receive(&client.get(3, "/whole"), at(3600)).unwrap();
    requests(&mut server);
    server.respond(3, 200, &[], vec![3u8; 80_000], at(3600)).unwrap();
    assert_eq!(data_of(&server.take_output(), 3).0.len(), 65_535 - 13);
    // The next event waits its turn, and its time runs from now and not from the last event.
    server.send_data(1, b"data: second\n\n", false, at(3601)).unwrap();
    server.expire(at(3602));
    assert_eq!(server.waiting().iter().map(|waiting| waiting.stream).collect::<Vec<u32>>(), [1, 3]);
    server.receive(&window_update(0, 14), at(3602)).unwrap();
    assert_eq!(turns(&mut server), [(1, 14)]);
    assert_eq!(server.data_room(1), Ok(64 * 1024));
    // While the server goes away, the stream is the caller's to end.
    server.go_away(ErrorCode::NO_ERROR);
    server.cancel(3, at(3602));
    assert!(!server.is_finished());
    server.send_data(1, Vec::new(), true, at(3602)).unwrap();
    assert!(server.is_finished());
}

#[test]
fn a_piece_after_a_quiet_time_has_write_timeout_from_then() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let at = |seconds: u64| now + Duration::from_secs(seconds);
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 10)]), now).unwrap();
    begin(&mut server, &mut client, 1, now);
    server.send_data(1, vec![1u8; 10], false, now).unwrap();
    // The stream's own window is used up, which its client may leave so while nothing is to be sent.
    server.expire(at(3600));
    server.send_data(1, vec![1u8; 10], false, at(3600)).unwrap();
    server.expire(at(3629));
    assert_eq!(server.open_streams(), 1);
    server.expire(at(3630));
    assert_eq!(server.take_stopped().len(), 1);
}

#[test]
fn an_endless_body_leaves_the_others_their_turns() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    begin(&mut server, &mut client, 1, now);
    server.receive(&window_update(1, 1 << 30), now).unwrap();
    let feed = |server: &mut ServerConnection| {
        while server.data_room(1).unwrap() > 0 {
            server.send_data(1, vec![1u8; 16_384], false, now).unwrap();
        }
    };
    // It takes the connection's window before the other comes, and has more waiting at every turn.
    feed(&mut server);
    server.take_output();
    server.receive(&client.get(3, "/whole"), now).unwrap();
    requests(&mut server);
    server.respond(3, 200, &[], vec![3u8; 50_000], now).unwrap();
    let mut got = [0, 0];
    for _ in 0..7 {
        server.receive(&window_update(0, 16_384), now).unwrap();
        for (id, length) in turns(&mut server) {
            got[(id / 2) as usize] += length;
        }
        feed(&mut server);
    }
    // A frame of one and then of the other, until the second ends and leaves the first the rest of the seventh.
    assert_eq!(got, [3 * 16_384 + 15_536, 50_000]);
}

#[test]
fn streams_that_leave_a_body_in_parts_are_bounded_and_not_a_flood() {
    let config = ServerConfig { max_concurrent_streams: 2, max_resets: 3, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    // Clients that leave a stream of events, one after another, end no connection, though none is ever ended.
    let mut id = 1;
    for _ in 0..50 {
        begin(&mut server, &mut client, id, now);
        server.send_data(id, b"data: hello\n\n", false, now).unwrap();
        server.receive(&rst(id, ErrorCode::CANCEL), now).unwrap();
        assert_eq!(server.take_stopped().len(), 1);
        id += 2;
    }
    server.take_output();
    // Until the caller has heard that a body stopped, it counts as open, so that no more than that are being made.
    for _ in 0..2 {
        begin(&mut server, &mut client, id, now);
        server.receive(&rst(id, ErrorCode::CANCEL), now).unwrap();
        id += 2;
    }
    server.take_output();
    server.receive(&client.get(id, "/"), now).unwrap();
    assert!(requests(&mut server).is_empty());
    assert_eq!(rst_code(&server.take_output(), id), Some(ErrorCode::REFUSED_STREAM.0));
    assert_eq!(server.take_stopped().len(), 2);
    server.receive(&client.get(id + 2, "/"), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
}

#[test]
fn a_window_pushed_past_its_limit_is_refused() {
    let (mut server, _, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &window_update(0, 0x7fff_ffff), now), ErrorCode::FLOW_CONTROL_ERROR);
    let (mut server, _, now) = start(ServerConfig::default());
    assert_eq!(connection_error(&mut server, &window_update(0, 0), now), ErrorCode::PROTOCOL_ERROR);
    // A stream's window: its stream is reset, and the connection goes on.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    requests(&mut server);
    server.receive(&window_update(1, 0x7fff_ffff), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
    // A SETTINGS_INITIAL_WINDOW_SIZE that takes an open stream's window past it ends the connection (6.9.2).
    server.receive(&client.get(3, "/"), now).unwrap();
    requests(&mut server);
    server.receive(&window_update(3, 0x7fff_0000), now).unwrap();
    assert_eq!(connection_error(&mut server, &settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0x10_0000)]), now), ErrorCode::FLOW_CONTROL_ERROR);
}

#[test]
fn data_beyond_a_window_is_refused() {
    // Beyond the connection's window, which ends the connection.
    let config = ServerConfig { connection_window: 65535, stream_window: 1 << 20, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let mut bytes = client.post(1, 200_000);
    for _ in 0..5 {
        bytes.extend_from_slice(&data(1, &[1; 16384], false));
    }
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::FLOW_CONTROL_ERROR);
    // Beyond a stream's, which resets the stream.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = client.post(1, 200_000);
    for _ in 0..5 {
        bytes.extend_from_slice(&data(1, &[1; 16384], false));
    }
    server.receive(&bytes, now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
}

#[test]
fn bodies_held_at_once_are_bounded() {
    // With room for 100,000 bytes, the second stream's window isn't given back while the first's body is held,
    // and the first, the oldest, always gets its own.
    let config = ServerConfig { max_body_bytes: 100_000, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let mut bytes = client.post(1, 100_000);
    bytes.extend_from_slice(&client.post(3, 100_000));
    for id in [1, 3] {
        for _ in 0..3 {
            bytes.extend_from_slice(&data(id, &[1; 16384], false));
        }
        bytes.extend_from_slice(&data(id, &[1; 16383], false));
    }
    server.receive(&bytes, now).unwrap();
    let updates: Vec<u32> = frames(&server.take_output())
        .iter()
        .filter(|(header, _)| header.kind == frame::WINDOW_UPDATE && header.stream != 0)
        .map(|(header, _)| header.stream)
        .collect();
    assert_eq!(updates, vec![1]);
}

// ---- Limits against the attacks that HTTP/2 servers have met

#[test]
fn rapid_reset_is_bounded() {
    // CVE-2023-44487: streams opened and reset at once. A stream in hand counts against the limit until its
    // response, so no more than 10 run at once, and the connection ends once the resets pass the limit.
    let config = ServerConfig { max_concurrent_streams: 10, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let mut given = 0;
    let mut most = 0;
    let mut ended = None;
    for i in 0..1000u32 {
        let id = 2 * i + 1;
        let mut bytes = client.get(id, "/slow");
        bytes.extend_from_slice(&rst(id, ErrorCode::CANCEL));
        match server.receive(&bytes, now) {
            Ok(()) => {}
            Err(H2Error::Connection(code, _)) => {
                ended = Some((i, code));
                break;
            }
            Err(other) => panic!("{:?}", other),
        }
        given += server.take_events().len();
        most = most.max(server.in_hand());
    }
    let (at, code) = ended.expect("the connection never ended");
    assert_eq!(code, ErrorCode::ENHANCE_YOUR_CALM);
    assert!(at <= 110, "ended after {} streams", at);
    assert_eq!(given, 10);
    assert_eq!(most, 10);
    assert_eq!(goaway_code(&server.take_output()), Some(ErrorCode::ENHANCE_YOUR_CALM.0));
}

#[test]
fn streams_past_the_limit_are_refused() {
    let config = ServerConfig { max_concurrent_streams: 2, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let mut bytes = client.get(1, "/");
    bytes.extend_from_slice(&client.get(3, "/"));
    bytes.extend_from_slice(&client.get(5, "/"));
    server.receive(&bytes, now).unwrap();
    assert_eq!(requests(&mut server).len(), 2);
    assert_eq!(rst_code(&server.take_output(), 5), Some(ErrorCode::REFUSED_STREAM.0));
    server.respond(1, 200, &[], Vec::new(), now).unwrap();
    server.receive(&client.get(7, "/"), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
}

#[test]
fn continuation_without_end_is_bounded() {
    // CVE-2024-27316 and its kin: CONTINUATION frames that never end the block.
    let config = ServerConfig { max_header_block: 4096, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config.clone());
    let block = client.block(&[(":method", "GET"), (":scheme", "http"), (":path", "/")]);
    let mut bytes = raw(frame::HEADERS, frame::END_STREAM, 1, &block);
    let mut code = None;
    for _ in 0..100 {
        bytes.extend_from_slice(&raw(frame::CONTINUATION, 0, 1, &[0x82; 100]));
        match server.receive(&bytes, now) {
            Ok(()) => bytes.clear(),
            Err(H2Error::Connection(found, _)) => {
                code = Some(found);
                break;
            }
            Err(other) => panic!("{:?}", other),
        }
    }
    assert_eq!(code, Some(ErrorCode::ENHANCE_YOUR_CALM));
    // Empty CONTINUATION frames count as frames that carry nothing.
    let (mut server, mut client, now) = start(config);
    let mut bytes = raw(frame::HEADERS, frame::END_STREAM, 1, &client.block(&[(":method", "GET")]));
    for _ in 0..1001 {
        bytes.extend_from_slice(&raw(frame::CONTINUATION, 0, 1, &[]));
    }
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn a_head_that_decodes_to_far_more_than_it_weighs_is_refused() {
    // An HPACK bomb: one field of 3,000 bytes into the table, then an index of one byte for it, many times.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let big = "a".repeat(3000);
    let mut fields = vec![(":method", "GET"), (":scheme", "http"), (":path", "/")];
    for _ in 0..20 {
        fields.push(("x-bomb", big.as_str()));
    }
    let block = client.block(&fields);
    assert!(block.len() < 3100, "the block weighs {}", block.len());
    let mut bytes = Vec::new();
    write::headers(&mut bytes, 1, &block, true, 16384);
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn floods_of_frames_that_carry_nothing_are_bounded() {
    let floods: Vec<(&str, Vec<u8>)> = vec![
        ("SETTINGS", settings(&[])),
        ("PING", raw(frame::PING, 0, 0, &[0; 8])),
        ("PRIORITY", raw(frame::PRIORITY, 0, 1, &[0, 0, 0, 0, 16])),
        ("unknown", raw(0x20, 0, 0, &[])),
    ];
    for (name, frame_bytes) in floods {
        let (mut server, _, now) = start(ServerConfig::default());
        let mut bytes = Vec::new();
        for _ in 0..1001 {
            bytes.extend_from_slice(&frame_bytes);
        }
        assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::ENHANCE_YOUR_CALM, "{}", name);
    }
    // Empty DATA on an open stream.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = client.post(1, 10);
    for _ in 0..1001 {
        bytes.extend_from_slice(&data(1, &[], false));
    }
    assert_eq!(connection_error(&mut server, &bytes, now), ErrorCode::ENHANCE_YOUR_CALM);
}

fn pings(count: usize) -> Vec<u8> {
    raw(frame::PING, 0, 0, &[0; 8]).repeat(count)
}

#[test]
fn a_long_download_outlives_its_clients_pings() {
    // 900 PINGs between two DATA frames, 4,500 in all, from a client that takes the whole response (#139).
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/long"), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    let whole: Vec<u8> = (0..65535 + 5 * 1000).map(|i| (i % 251) as u8).collect();
    server.respond(1, 200, &[], whole.clone(), now).unwrap();
    let (mut body, mut ended) = data_of(&server.take_output(), 1);
    assert_eq!(body.len(), 65535);
    for _ in 0..5 {
        assert!(!ended);
        server.receive(&pings(900), now).unwrap();
        let mut bytes = window_update(0, 1000);
        bytes.extend_from_slice(&window_update(1, 1000));
        server.receive(&bytes, now).unwrap();
        let (more, ends) = data_of(&server.take_output(), 1);
        assert_eq!(more.len(), 1000);
        body.extend_from_slice(&more);
        ended = ends;
    }
    assert!(ended);
    assert!(body == whole);
}

#[test]
fn a_window_opened_by_a_byte_gives_no_more_than_1000_pings() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0)]);
    bytes.extend_from_slice(&client.get(1, "/"));
    server.receive(&bytes, now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    server.respond(1, 200, &[], vec![1; 10], now).unwrap();
    for _ in 0..3 {
        server.take_output();
        server.receive(&window_update(1, 1), now).unwrap();
        assert_eq!(data_of(&server.take_output(), 1).0.len(), 1);
        server.receive(&pings(1000), now).unwrap();
    }
    assert_eq!(connection_error(&mut server, &pings(1), now), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn a_response_that_sends_no_data_doesnt_start_the_count_of_pings_again() {
    // Each response is asked for with 600 PINGs after it, and 401 more come once it has been given.
    // One whose stream's window is closed, though the connection's opens meanwhile.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0)]);
    bytes.extend_from_slice(&client.get(1, "/"));
    bytes.extend_from_slice(&pings(600));
    server.receive(&bytes, now).unwrap();
    server.respond(1, 200, &[], vec![1; 10], now).unwrap();
    server.receive(&window_update(0, 1000), now).unwrap();
    server.receive(&pings(400), now).unwrap();
    assert!(data_of(&server.take_output(), 1).0.is_empty());
    assert_eq!(connection_error(&mut server, &pings(1), now), ErrorCode::ENHANCE_YOUR_CALM);

    // One that waits for the connection's window, which another took whole, though its stream's opens meanwhile.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    server.respond(1, 200, &[], vec![1; 65535], now).unwrap();
    server.take_output();
    let mut bytes = client.get(3, "/");
    bytes.extend_from_slice(&pings(600));
    server.receive(&bytes, now).unwrap();
    server.respond(3, 200, &[], vec![1; 10], now).unwrap();
    server.receive(&window_update(3, 1000), now).unwrap();
    server.receive(&pings(400), now).unwrap();
    assert!(data_of(&server.take_output(), 3).0.is_empty());
    assert_eq!(connection_error(&mut server, &pings(1), now), ErrorCode::ENHANCE_YOUR_CALM);

    // One that has no body, whose HEADERS end the stream.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut bytes = client.get(1, "/");
    bytes.extend_from_slice(&pings(600));
    server.receive(&bytes, now).unwrap();
    server.respond(1, 204, &[], Vec::new(), now).unwrap();
    server.receive(&pings(400), now).unwrap();
    assert_eq!(connection_error(&mut server, &pings(1), now), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn a_client_that_never_reads_is_bounded() {
    // A window of 0 for every stream: the responses wait, and each is reset once write_timeout has passed.
    let config = ServerConfig { write_timeout: Duration::from_secs(5), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let mut bytes = settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0)]);
    for id in [1, 3, 5] {
        bytes.extend_from_slice(&client.get(id, "/"));
    }
    server.receive(&bytes, now).unwrap();
    for (id, _, _) in requests(&mut server) {
        server.respond(id, 200, &[], vec![1; 1000], now).unwrap();
    }
    let out = server.take_output();
    assert_eq!(client.heads(&out).len(), 3);
    assert!(data_of(&out, 1).0.is_empty());
    assert_eq!(server.open_streams(), 3);
    server.expire(now + Duration::from_secs(4));
    assert_eq!(server.open_streams(), 3);
    server.expire(now + Duration::from_secs(5));
    let out = server.take_output();
    for id in [1, 3, 5] {
        assert_eq!(rst_code(&out, id), Some(ErrorCode::CANCEL.0));
    }
    assert_eq!(server.open_streams(), 0);
}

// ---- Bodies too large, timeouts, and going away

#[test]
fn a_body_too_large_is_answered_and_the_stream_stopped() {
    let config = ServerConfig { max_body_bytes: 10, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    // A length that says so at once.
    server.receive(&client.post(1, 11), now).unwrap();
    let events = server.take_events();
    assert!(matches!(events.as_slice(), [Event::TooLarge { stream: 1, .. }]));
    server.respond(1, 413, &[], b"too large".to_vec(), now).unwrap();
    let out = server.take_output();
    assert_eq!(data_of(&out, 1), (b"too large".to_vec(), true));
    // The request hadn't ended, so the client is asked to stop sending it (8.1).
    assert_eq!(rst_code(&out, 1), Some(ErrorCode::NO_ERROR.0));
    // DATA still on its way is dropped.
    server.receive(&data(1, b"more", true), now).unwrap();
    assert!(server.take_output().is_empty());

    // A body with no length that grows past the limit.
    let mut bytes = client.headers(3, &[(":method", "POST"), (":scheme", "http"), (":path", "/")], false);
    bytes.extend_from_slice(&data(3, b"0123456789", false));
    bytes.extend_from_slice(&data(3, b"!", false));
    server.receive(&bytes, now).unwrap();
    assert!(matches!(server.take_events().as_slice(), [Event::TooLarge { stream: 3, .. }]));
}

/// A `Room` of a fixed size, as a server's budget is.
struct FixedRoom {
    held: std::sync::Mutex<usize>,
    limit: usize,
}

impl Room for FixedRoom {
    fn take(&self, bytes: usize) -> bool {
        let mut held = self.held.lock().unwrap();
        if *held + bytes > self.limit {
            return false;
        }
        *held += bytes;
        true
    }

    fn give(&self, bytes: usize) {
        let mut held = self.held.lock().unwrap();
        *held -= bytes;
    }
}

fn held(room: &FixedRoom) -> usize {
    *room.held.lock().unwrap()
}

#[test]
fn bodies_take_room_from_their_head_until_they_are_answered() {
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 100 });
    let (mut first, mut client, now) = start(ServerConfig::default());
    first.set_room(room.clone());
    // A body with a length takes it all as its head comes, before any of it.
    first.receive(&client.post(1, 60), now).unwrap();
    assert_eq!(held(&room), 60);
    assert_eq!(first.room_taken(), 60);
    // Another connection that shares the room has 40 left, so a body of 50 is refused at its head, as Busy.
    let (mut second, mut other, _) = start(ServerConfig::default());
    second.set_room(room.clone());
    second.receive(&other.post(1, 50), now).unwrap();
    assert!(matches!(second.take_events().as_slice(), [Event::Busy { stream: 1, .. }]));
    assert_eq!(held(&room), 60);
    second.respond(1, 503, &[], b"busy".to_vec(), now).unwrap();
    // It goes as TooLarge does: the answer, then the stream is stopped with NO_ERROR, and DATA on its way is dropped.
    assert_eq!(rst_code(&second.take_output(), 1), Some(ErrorCode::NO_ERROR.0));
    second.receive(&data(1, b"late", true), now).unwrap();
    assert!(second.take_events().is_empty());
    // A body with no length takes its room as it comes, and is refused as Busy once it doesn't fit.
    let mut bytes = other.headers(3, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/")], false);
    bytes.extend_from_slice(&data(3, &[7u8; 30], false));
    second.receive(&bytes, now).unwrap();
    assert!(second.take_events().is_empty());
    assert_eq!(held(&room), 90);
    second.receive(&data(3, &[7u8; 20], false), now).unwrap();
    assert!(matches!(second.take_events().as_slice(), [Event::Busy { stream: 3, .. }]));
    // Refused, it gives its 30 back at once.
    assert_eq!(held(&room), 60);

    // The first body keeps its room while it is in the caller's hands, and gives it back when it is answered.
    first.receive(&data(1, &[1u8; 60], true), now).unwrap();
    assert!(matches!(first.take_events().as_slice(), [Event::Request { stream: 1, .. }]));
    assert_eq!(held(&room), 60);
    first.respond(1, 200, &[], Vec::new(), now).unwrap();
    assert_eq!(held(&room), 0);
    assert_eq!(first.room_taken(), 0);

    // A stream that the client resets gives its room back, and so does a connection that is dropped.
    first.receive(&client.post(3, 40), now).unwrap();
    assert_eq!(held(&room), 40);
    first.receive(&rst(3, ErrorCode::CANCEL), now).unwrap();
    assert_eq!(held(&room), 0);
    first.receive(&client.post(5, 70), now).unwrap();
    assert_eq!(held(&room), 70);
    drop(first);
    assert_eq!(held(&room), 0);
    drop(second);
    assert_eq!(held(&room), 0);
}

#[test]
fn a_connection_that_fails_keeps_room_only_for_the_bodies_in_hand() {
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 100 });
    let fail = data(0, b"DATA on stream 0", false);

    // A body half received can never become a request.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.set_room(room.clone());
    server.receive(&client.post(1, 60), now).unwrap();
    server.receive(&data(1, &[1u8; 30], false), now).unwrap();
    assert_eq!((server.room_taken(), held(&room)), (60, 60));
    assert_eq!(connection_error(&mut server, &fail, now), ErrorCode::PROTOCOL_ERROR);
    assert_eq!((server.room_taken(), held(&room), server.open_streams()), (0, 0, 0));
    drop(server);
    assert_eq!(held(&room), 0);

    // One in the caller's hands is in memory until it is answered, though the answer goes nowhere.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.set_room(room.clone());
    let mut bytes = client.post(1, 20);
    bytes.extend_from_slice(&data(1, &[1u8; 20], true));
    bytes.extend_from_slice(&client.post(3, 60));
    server.receive(&bytes, now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    assert_eq!((server.room_taken(), held(&room)), (80, 80));
    connection_error(&mut server, &fail, now);
    assert_eq!((server.room_taken(), held(&room), server.in_hand()), (20, 20, 1));
    // The stream whose body was let go is in no one's hands.
    assert!(server.respond(3, 200, &[], Vec::new(), now).is_err());
    assert_eq!(held(&room), 20);
    // Once, however often it is answered.
    for _ in 0..2 {
        assert!(matches!(server.respond(1, 200, &[], b"late".to_vec(), now), Err(H2Error::Connection(..))));
        assert_eq!((server.room_taken(), held(&room), server.in_hand()), (0, 0, 0));
    }
    assert!(!server.has_output());

    // A timeout that ends the connection does the same: a field block that doesn't come whole, behind a body's head.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.set_room(room.clone());
    server.receive(&client.post(1, 60), now).unwrap();
    let block = client.block(&[(":method", "GET")]);
    server.receive(&raw(frame::HEADERS, 0, 3, &block), now).unwrap();
    assert_eq!(held(&room), 60);
    server.expire(now + Duration::from_secs(11));
    assert!(server.failure().is_some());
    assert_eq!((server.room_taken(), held(&room)), (0, 0));
}

#[test]
fn an_abandoned_connection_lets_go_of_what_no_one_has_in_hand() {
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 100 });
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.set_room(room.clone());
    let whole = |client: &mut Client, stream: u32| {
        let mut bytes = client.post(stream, 20);
        bytes.extend_from_slice(&data(stream, &[1u8; 20], true));
        bytes
    };
    // One request that the caller has taken, one that has come whole and waits for it, a body half received, and a
    // response that waits for the client's window.
    server.receive(&client.get(1, "/large"), now).unwrap();
    server.receive(&whole(&mut client, 3), now).unwrap();
    assert_eq!(requests(&mut server).len(), 2);
    server.respond(1, 200, &[], vec![b'x'; 100_000], now).unwrap();
    assert_eq!(server.waiting().len(), 1);
    server.receive(&whole(&mut client, 5), now).unwrap();
    server.receive(&client.post(7, 60), now).unwrap();
    assert_eq!((server.room_taken(), held(&room)), (100, 100));
    server.take_output();

    // It is called again when the connection closes.
    for _ in 0..2 {
        server.abandon();
        assert!(server.is_finished() && !server.has_output());
        assert_eq!((server.room_taken(), held(&room), server.in_hand(), server.open_streams()), (20, 20, 1, 1));
        assert!(server.take_events().is_empty() && server.waiting().is_empty());
    }
    // Nothing that comes or that is asked for after it does anything but let go of the request in hand.
    assert_eq!(server.receive(&client.post(9, 10), now), Err(H2Error::Closed));
    server.go_away(ErrorCode::NO_ERROR);
    server.refuse(3, now);
    assert_eq!((server.room_taken(), held(&room), server.open_streams()), (0, 0, 0));
    assert_eq!(server.respond(3, 200, &[], b"late".to_vec(), now), Err(H2Error::Closed));
    assert!(!server.has_output());
    drop(server);
    assert_eq!(held(&room), 0);
}

/// The HEADERS of a POST that asks with `expect` whether to send its body, of `length` bytes.
fn asking(client: &mut Client, stream: u32, length: usize, expect: &str, end_stream: bool) -> Vec<u8> {
    let length = length.to_string();
    let fields = [
        (":method", "POST"),
        (":scheme", "http"),
        (":authority", "x"),
        (":path", "/up"),
        ("content-length", length.as_str()),
        ("expect", expect),
    ];
    client.headers(stream, &fields, end_stream)
}

/// The stream and the `:status` of each HEADERS that the server sent, and whether it ended the stream.
fn statuses(server: &mut ServerConnection, client: &mut Client) -> Vec<(u32, String, bool)> {
    let out = server.take_output();
    let ends: Vec<bool> = frames(&out)
        .iter()
        .filter(|(header, _)| header.kind == frame::HEADERS)
        .map(|(header, _)| header.flags & frame::END_STREAM != 0)
        .collect();
    let heads = client.heads(&out);
    let status = |fields: &Vec<Field>| {
        assert_eq!(fields[0].name, b":status");
        String::from_utf8(fields[0].value.clone()).unwrap()
    };
    heads.iter().zip(ends).map(|((id, fields), ends)| (*id, status(fields), ends)).collect()
}

fn seen(stream: u32, status: &str, ends: bool) -> (u32, String, bool) {
    (stream, String::from(status), ends)
}

#[test]
fn a_client_that_waits_for_100_continue_gets_it_before_it_sends_the_body() {
    // RFC 9110, 10.1.1, and RFC 9113, 8.1: the 100 is HEADERS that don't end the stream.
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&asking(&mut client, 1, 5, "100-continue", false), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(1, "100", false)]);
    assert!(server.take_events().is_empty());
    // Two more at once, in any case, one answered between: each block is decoded in the order it was sent.
    let mut bytes = asking(&mut client, 3, 2, "100-Continue", false);
    bytes.extend_from_slice(&data(1, b"hello", true));
    bytes.extend_from_slice(&asking(&mut client, 5, 2, "100-continue", false));
    server.receive(&bytes, now).unwrap();
    let asked = requests(&mut server);
    assert_eq!((asked[0].0, asked[0].2.as_slice()), (1, b"hello".as_slice()));
    // The caller still sees the field, as over HTTP/1.1.
    assert!(asked[0].1.fields.iter().any(|field| field.name == b"expect"));
    server.respond(1, 201, &[Field::new("x-id", "7")], b"made".to_vec(), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(3, "100", false), seen(5, "100", false), seen(1, "201", false)]);
    server.receive(&data(3, b"ok", true), now).unwrap();
    server.respond(3, 204, &[], Vec::new(), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(3, "204", true)]);
}

#[test]
fn no_100_continue_goes_where_no_body_is_wanted() {
    let config = ServerConfig { max_body_bytes: 100, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 50 });
    server.set_room(room.clone());
    // The request ends with its head, or asks for nothing that the server knows.
    server.receive(&asking(&mut client, 1, 0, "100-continue", true), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    server.receive(&asking(&mut client, 3, 5, "a-pony", false), now).unwrap();
    server.receive(&client.post(5, 5), now).unwrap();
    assert!(!server.has_output());
    // A body refused at its head, for its length or for want of room, gets the refusal alone.
    server.receive(&asking(&mut client, 7, 101, "100-continue", false), now).unwrap();
    assert!(matches!(server.take_events().as_slice(), [Event::TooLarge { stream: 7, .. }]));
    server.respond(7, 413, &[], Vec::new(), now).unwrap();
    server.receive(&asking(&mut client, 9, 60, "100-continue", false), now).unwrap();
    assert!(matches!(server.take_events().as_slice(), [Event::Busy { stream: 9, .. }]));
    server.respond(9, 503, &[], Vec::new(), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(7, "413", true), seen(9, "503", true)]);
}

/// A `HeadCheck` that knows no path but `/up`, and counts what it was asked.
struct KnownPath {
    asked: std::sync::Mutex<usize>,
}

impl HeadCheck for KnownPath {
    fn refusal(&self, head: &RequestHead) -> Option<u16> {
        *self.asked.lock().unwrap() += 1;
        if head.path == b"/up" { None } else { Some(404) }
    }
}

#[test]
fn a_head_that_the_caller_refuses_is_given_out_at_once() {
    let config = ServerConfig { max_body_bytes: 100, ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 50 });
    server.set_room(room.clone());
    let check = std::sync::Arc::new(KnownPath { asked: std::sync::Mutex::new(0) });
    server.set_head_check(check.clone());
    // Before the 100, before the body's room (60 of 50) and before its length is held to the limit (101 of 100).
    for (stream, length) in [(1, "5"), (3, "60"), (5, "101")] {
        let fields = [
            (":method", "POST"),
            (":scheme", "http"),
            (":path", "/down"),
            ("content-length", length),
            ("expect", "100-continue"),
        ];
        server.receive(&client.headers(stream, &fields, false), now).unwrap();
        let events = server.take_events();
        let [Event::Refused { stream: refused, head, status: 404 }] = events.as_slice() else { panic!("no refusal") };
        assert_eq!((*refused, head.path.as_slice()), (stream, b"/down".as_slice()));
        assert!(!server.has_output());
        assert_eq!(held(&room), 0);
        // It goes as TooLarge does: the answer, then the stream is stopped with NO_ERROR, and DATA on its way is dropped.
        server.respond(stream, 404, &[], Vec::new(), now).unwrap();
        let out = server.take_output();
        assert_eq!(rst_code(&out, stream), Some(ErrorCode::NO_ERROR.0));
        assert_eq!(client.heads(&out).len(), 1);
        server.receive(&data(stream, b"late", true), now).unwrap();
        assert!(server.take_events().is_empty());
    }
    // One that ended with its head is refused too, and its stream just ends.
    server.receive(&client.get(7, "/down"), now).unwrap();
    assert!(matches!(server.take_events().as_slice(), [Event::Refused { stream: 7, status: 404, .. }]));
    server.respond(7, 404, &[], Vec::new(), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 7), None);
    assert_eq!(server.open_streams(), 0);
    // A head that it takes goes on as before, asked about once.
    assert_eq!(*check.asked.lock().unwrap(), 4);
    server.receive(&asking(&mut client, 9, 5, "100-continue", false), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(9, "100", false)]);
    assert_eq!(held(&room), 5);
    server.receive(&data(9, b"hello", true), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    assert_eq!(*check.asked.lock().unwrap(), 5);
}

/// A `HeadCheck` that wants the body of `/up` alone, and notes the paths that it was asked of.
struct Wanted {
    asked: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl HeadCheck for Wanted {
    fn refusal(&self, _: &RequestHead) -> Option<u16> {
        None
    }

    fn wants_body(&self, head: &RequestHead) -> bool {
        self.asked.lock().unwrap().push(head.path.clone());
        head.path == b"/up"
    }
}

#[test]
fn a_body_that_the_caller_does_not_want_is_not_asked_for() {
    let (mut server, mut client, now) = start(ServerConfig { max_body_bytes: 100, ..ServerConfig::default() });
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 50 });
    server.set_room(room.clone());
    let check = std::sync::Arc::new(Wanted { asked: std::sync::Mutex::new(Vec::new()) });
    server.set_head_check(check.clone());
    let head = |client: &mut Client, stream: u32, path: &str, more: &[(&str, &str)], ends: bool| {
        let fields = [&[(":method", "POST"), (":scheme", "http"), (":path", path)], more].concat();
        client.headers(stream, &fields, ends)
    };
    let waits = ("expect", "100-continue");
    // Before the body's room (60 of 50) and before its length is held to the limit (101 of 100), or with no length.
    for (stream, length) in [(1, Some("5")), (3, Some("60")), (5, Some("101")), (7, None)] {
        let more: Vec<(&str, &str)> = length.map(|length| ("content-length", length)).into_iter().chain([waits]).collect();
        server.receive(&head(&mut client, stream, "/down", &more, false), now).unwrap();
        let events = server.take_events();
        let [Event::Head { stream: given, head }] = events.as_slice() else { panic!("no head") };
        assert_eq!((*given, head.path.as_slice()), (stream, b"/down".as_slice()));
        assert!(!server.has_output());
        // There is no body to take, and what comes of it is dropped.
        assert!(server.accept_body(stream, now).is_err() && server.take_body(stream, now).is_err());
        server.receive(&data(stream, b"on it", false), now).unwrap();
        assert_eq!((held(&room), server.in_hand()), (0, 1));
        server.respond(stream, 404, &[], Vec::new(), now).unwrap();
        let out = server.take_output();
        assert_eq!(rst_code(&out, stream), Some(ErrorCode::NO_ERROR.0));
        assert_eq!(client.heads(&out).len(), 1);
        server.receive(&data(stream, b"late", true), now).unwrap();
        assert!(server.take_events().is_empty());
    }
    assert_eq!(server.open_streams(), 0);
    assert_eq!(check.asked.lock().unwrap().len(), 4);
    // It isn't asked of one that doesn't wait, or that has no body.
    server.receive(&head(&mut client, 9, "/down", &[("content-length", "5")], false), now).unwrap();
    server.receive(&data(9, b"hello", true), now).unwrap();
    server.receive(&head(&mut client, 11, "/down", &[waits], true), now).unwrap();
    assert_eq!(requests(&mut server).iter().map(|request| request.2.len()).collect::<Vec<usize>>(), [5, 0]);
    assert_eq!(check.asked.lock().unwrap().len(), 4);
    // One that it wants gets its 100 and comes whole.
    server.receive(&head(&mut client, 13, "/up", &[("content-length", "5"), waits], false), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(13, "100", false)]);
    server.receive(&data(13, b"hello", true), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
}

/// A `HeadCheck` whose program looks at each head that waits before it asks for the body.
struct Looking;

impl HeadCheck for Looking {
    fn refusal(&self, _: &RequestHead) -> Option<u16> {
        None
    }

    fn takes_pieces(&self, head: &RequestHead) -> Option<u64> {
        if head.path == b"/pieces" { Some(100) } else { None }
    }

    fn looks_first(&self, _: &RequestHead) -> bool {
        true
    }
}

/// The body of the one event that came of an accepted stream.
fn accepted(server: &mut ServerConnection, stream: u32) -> Result<Vec<u8>, Shortfall> {
    let mut events = server.take_events();
    assert_eq!(events.len(), 1);
    match events.remove(0) {
        Event::Body { stream: given, body } if given == stream => body,
        _ => panic!("no body of stream {}", stream),
    }
}

#[test]
fn a_head_is_looked_at_before_the_body_is_asked_for() {
    let config = ServerConfig { max_body_bytes: 100, body_timeout: Duration::from_secs(2), ..ServerConfig::default() };
    let (mut server, mut client, now) = start(config);
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 60 });
    server.set_room(room.clone());
    server.set_head_check(std::sync::Arc::new(Looking));
    let head = |client: &mut Client, stream: u32, path: &str, length: Option<&str>, waits: bool| {
        let mut fields = vec![(":method", "POST"), (":scheme", "http"), (":path", path)];
        fields.extend(length.map(|length| ("content-length", length)));
        fields.extend([("expect", "100-continue")].into_iter().filter(|_| waits));
        client.headers(stream, &fields, false)
    };
    let looked_at = |server: &mut ServerConnection, stream: u32| {
        assert!(matches!(server.take_events().as_slice(), [Event::Check { stream: given, .. }] if *given == stream));
    };

    // The body has its room, and the client no 100 until the caller has looked, however long that takes.
    server.receive(&head(&mut client, 1, "/up", Some("5"), true), now).unwrap();
    looked_at(&mut server, 1);
    assert_eq!((server.has_output(), held(&room), server.in_hand()), (false, 5, 1));
    let later = now + Duration::from_secs(5);
    assert!(!server.is_overdue(later));
    server.expire(later);
    assert!(server.take_events().is_empty() && server.is_alive(1));
    server.accept_body(1, later).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(1, "100", false)]);
    // Once, and from then on the client's time runs.
    assert!(server.accept_body(1, later).is_err());
    assert_eq!((server.has_output(), server.in_hand()), (false, 0));
    assert!(!server.is_overdue(later + Duration::from_secs(1)) && server.is_overdue(later + Duration::from_secs(2)));
    server.receive(&data(1, b"hello", true), later).unwrap();
    assert_eq!(accepted(&mut server, 1), Ok(b"hello".to_vec()));
    assert_eq!((held(&room), server.in_hand()), (5, 1));
    server.respond(1, 200, &[], Vec::new(), later).unwrap();
    assert_eq!((held(&room), server.open_streams()), (0, 0));
    server.take_output();

    // An answer in the 100's place stops the stream with no error, and what came meanwhile is dropped.
    server.receive(&head(&mut client, 3, "/up", None, true), later).unwrap();
    looked_at(&mut server, 3);
    server.receive(&data(3, b"on it", false), later).unwrap();
    assert_eq!(held(&room), 5);
    server.respond(3, 401, &[], Vec::new(), later).unwrap();
    let out = server.take_output();
    assert_eq!((rst_code(&out, 3), client.heads(&out).len(), held(&room)), (Some(ErrorCode::NO_ERROR.0), 1, 0));
    server.receive(&data(3, b"late", true), later).unwrap();
    assert!(server.take_events().is_empty());

    // Also while the answer waits for the client's window: nothing of the body is kept, nor given out.
    server.receive(&head(&mut client, 5, "/up", None, true), later).unwrap();
    looked_at(&mut server, 5);
    server.respond(5, 401, &[], vec![b'x'; 70_000], later).unwrap();
    server.receive(&data(5, b"late", false), later).unwrap();
    assert_eq!((held(&room), server.open_streams()), (0, 1));
    server.receive(&data(5, b"r", true), later).unwrap();
    assert!(server.take_events().is_empty());
    server.receive(&rst(5, ErrorCode::CANCEL), later).unwrap();
    server.take_output();

    // A client that didn't wait gets no 100, whether its body came whole while the caller looked or in part.
    server.receive(&head(&mut client, 7, "/up", None, true), later).unwrap();
    server.receive(&head(&mut client, 9, "/up", Some("10"), true), later).unwrap();
    assert_eq!(server.take_events().len(), 2);
    server.receive(&[data(7, b"whole", true), data(9, b"first", false)].concat(), later).unwrap();
    assert!(server.take_events().is_empty());
    server.accept_body(7, later).unwrap();
    assert_eq!(accepted(&mut server, 7), Ok(b"whole".to_vec()));
    server.accept_body(9, later).unwrap();
    server.receive(&data(9, b"-then", true), later).unwrap();
    assert_eq!(accepted(&mut server, 9), Ok(b"first-then".to_vec()));
    assert!(!server.has_output());
    for stream in [7, 9] {
        server.respond(stream, 200, &[], Vec::new(), later).unwrap();
    }

    // What ends a body before its end is told once the caller asks for it, or as it happens after that.
    for (stream, count, why) in [(11, 101, Shortfall::TooLarge), (13, 61, Shortfall::Busy)] {
        server.receive(&head(&mut client, stream, "/up", None, true), later).unwrap();
        looked_at(&mut server, stream);
        server.receive(&data(stream, &vec![b'x'; count], false), later).unwrap();
        assert!(server.take_events().is_empty());
        server.accept_body(stream, later).unwrap();
        assert_eq!(accepted(&mut server, stream), Err(why));
        server.respond(stream, 413, &[], Vec::new(), later).unwrap();
    }
    for (stream, count) in [(15, 101), (17, 61), (19, 0)] {
        server.receive(&head(&mut client, stream, "/up", None, true), later).unwrap();
        looked_at(&mut server, stream);
        server.accept_body(stream, later).unwrap();
        server.receive(&data(stream, &vec![b'x'; count], false), later).unwrap();
        server.expire(later + Duration::from_secs(2));
        let why = if count == 101 { Shortfall::TooLarge } else if count == 61 { Shortfall::Busy } else { Shortfall::TimedOut };
        assert_eq!(accepted(&mut server, stream), Err(why));
        server.respond(stream, 413, &[], Vec::new(), later).unwrap();
    }
    assert_eq!((held(&room), server.open_streams()), (0, 0));

    // A client that resets while the caller looks, and one that does after.
    for (stream, is_early) in [(21, true), (23, false)] {
        server.receive(&head(&mut client, stream, "/up", Some("5"), true), later).unwrap();
        looked_at(&mut server, stream);
        if !is_early {
            server.accept_body(stream, later).unwrap();
            assert!(server.is_alive(stream));
        }
        server.receive(&rst(stream, ErrorCode::CANCEL), later).unwrap();
        assert!(!server.is_alive(stream) && server.accept_body(stream, later).is_err());
        server.refuse(stream, later);
        assert_eq!((held(&room), server.open_streams()), (0, 0));
    }

    // Its length and its room come first, and one that doesn't wait, or whose body goes in pieces, isn't looked at.
    server.receive(&head(&mut client, 25, "/up", Some("101"), true), later).unwrap();
    server.receive(&head(&mut client, 27, "/up", Some("61"), true), later).unwrap();
    server.receive(&head(&mut client, 29, "/pieces", Some("5"), true), later).unwrap();
    server.receive(&[head(&mut client, 31, "/up", Some("5"), false), data(31, b"hello", true)].concat(), later).unwrap();
    let events = server.take_events();
    assert!(matches!(
        events.as_slice(),
        [Event::TooLarge { stream: 25, .. }, Event::Busy { stream: 27, .. }, Event::Head { stream: 29, .. }, Event::Request { stream: 31, .. }]
    ));
}

#[test]
fn interim_answers_are_bounded_as_the_streams_are() {
    // A client that asks and resets at once, over and over, without ever reading.
    let (mut server, mut client, now) = start(ServerConfig::default());
    let mut asked = 0;
    for i in 0..1000u32 {
        let id = 2 * i + 1;
        let mut bytes = asking(&mut client, id, 5, "100-continue", false);
        bytes.extend_from_slice(&rst(id, ErrorCode::CANCEL));
        asked += 1;
        if server.receive(&bytes, now).is_err() {
            break;
        }
    }
    assert_eq!(asked, 101);
    let out = server.take_output();
    assert_eq!(client.heads(&out).len(), 101);
    assert_eq!(goaway_code(&out), Some(ErrorCode::ENHANCE_YOUR_CALM.0));
}

#[test]
fn timeouts_hold_for_each_stream_and_for_an_idle_connection() {
    let config = ServerConfig {
        head_timeout: Duration::from_secs(1),
        body_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(3),
        ..ServerConfig::default()
    };
    // A body that doesn't come in time is given out as TimedOut, for a 408.
    let (mut server, mut client, now) = start(config.clone());
    server.receive(&client.post(1, 10), now).unwrap();
    server.expire(now + Duration::from_secs(1));
    assert!(server.take_events().is_empty());
    server.expire(now + Duration::from_secs(2));
    assert!(matches!(server.take_events().as_slice(), [Event::TimedOut { stream: 1, .. }]));
    server.respond(1, 408, &[], Vec::new(), now + Duration::from_secs(2)).unwrap();
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::NO_ERROR.0));
    // Once no stream is open, idle_timeout ends the connection with GOAWAY and NO_ERROR.
    let later = now + Duration::from_secs(2);
    server.expire(later + Duration::from_secs(2));
    assert!(!server.is_finished());
    server.expire(later + Duration::from_secs(3));
    assert_eq!(goaway_code(&server.take_output()), Some(ErrorCode::NO_ERROR.0));
    assert!(server.is_finished());

    // A field block whose CONTINUATION never comes ends the connection.
    let (mut server, mut client, now) = start(config);
    let block = client.block(&[(":method", "GET"), (":scheme", "http"), (":path", "/")]);
    server.receive(&raw(frame::HEADERS, frame::END_STREAM, 1, &block), now).unwrap();
    server.expire(now + Duration::from_secs(1));
    assert!(server.failure().is_some());
    assert_eq!(goaway_code(&server.take_output()), Some(ErrorCode::ENHANCE_YOUR_CALM.0));
}

#[test]
fn going_away_answers_the_streams_in_hand_and_takes_no_new_one() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    requests(&mut server);
    server.go_away(ErrorCode::NO_ERROR);
    let out = server.take_output();
    let goaway = frames(&out).into_iter().find(|(header, _)| header.kind == frame::GOAWAY).unwrap();
    assert_eq!(frame::goaway(&goaway.1).unwrap().last_stream, 1);
    server.receive(&client.get(3, "/"), now).unwrap();
    assert!(server.take_events().is_empty());
    assert!(!server.is_finished());
    server.respond(1, 200, &[], b"ok".to_vec(), now).unwrap();
    assert_eq!(data_of(&server.take_output(), 1), (b"ok".to_vec(), true));
    assert!(server.is_finished());

    // A stream in hand that the server never begins is refused, so the client may send it again (8.7).
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    requests(&mut server);
    server.refuse(1, now);
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::REFUSED_STREAM.0));
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn going_away_soon_takes_the_streams_on_their_way_until_going_away() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    requests(&mut server);
    server.take_output();
    // The first GOAWAY names 2^31 - 1 with NO_ERROR (RFC 9113, 6.8), and only once.
    server.go_away_soon();
    server.go_away_soon();
    let out = server.take_output();
    let goaways: Vec<frame::GoAway> =
        frames(&out).into_iter().filter(|(header, _)| header.kind == frame::GOAWAY).map(|(_, payload)| frame::goaway(&payload).unwrap()).collect();
    assert_eq!(goaways.len(), 1);
    assert_eq!((goaways[0].last_stream, goaways[0].code), (0x7fff_ffff, ErrorCode::NO_ERROR.0));
    // A stream that was on its way is still taken, and answering every stream doesn't finish the connection.
    server.receive(&client.get(3, "/"), now).unwrap();
    assert_eq!(requests(&mut server).len(), 1);
    server.respond(1, 200, &[], b"one".to_vec(), now).unwrap();
    server.respond(3, 200, &[], b"three".to_vec(), now).unwrap();
    server.take_output();
    assert!(!server.is_finished());
    // The second names the last stream the server took, and then the connection is finished.
    server.go_away(ErrorCode::NO_ERROR);
    let out = server.take_output();
    let goaway = frames(&out).into_iter().find(|(header, _)| header.kind == frame::GOAWAY).unwrap();
    assert_eq!(frame::goaway(&goaway.1).unwrap().last_stream, 3);
    assert!(server.is_finished());
    // After it, the first one is not sent.
    server.go_away_soon();
    assert!(server.take_output().is_empty());
}

#[test]
fn a_reset_stream_in_hand_is_answered_into_nothing() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.get(1, "/"), now).unwrap();
    requests(&mut server);
    server.receive(&rst(1, ErrorCode::CANCEL), now).unwrap();
    assert_eq!(server.open_streams(), 1);
    server.respond(1, 200, &[], b"ok".to_vec(), now).unwrap();
    assert!(server.take_output().is_empty());
    assert_eq!(server.open_streams(), 0);
}

// ---- The rules, one by one

#[test]
fn the_rules_read_the_preface_and_the_states() {
    use crate::rules::{self, Preface, StreamState};
    assert_eq!(rules::preface(b""), Preface::Partial);
    assert_eq!(rules::preface(b"PRI * HTTP/2.0\r\n"), Preface::Partial);
    assert_eq!(rules::preface(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\nmore"), Preface::Whole);
    assert_eq!(rules::preface(b"PRI * HTTP/1.1\r\n"), Preface::Other);
    assert_eq!(rules::preface(b"GET / HTTP/1.1\r\n"), Preface::Other);
    assert!(rules::opens_stream(3, 1) && !rules::opens_stream(1, 1) && !rules::opens_stream(4, 1));
    assert_eq!(rules::receive(StreamState::Open, true), Ok(StreamState::RemoteEnded));
    assert!(rules::receive(StreamState::RemoteEnded, false).is_err());
    assert_eq!(rules::send_end(StreamState::RemoteEnded), StreamState::Ended);
    assert_eq!(rules::grow_window(0x7fff_fffe, 1), Some(0x7fff_ffff));
    assert_eq!(rules::grow_window(0x7fff_fffe, 2), None);
    assert_eq!(rules::grow_window(-5, 10), Some(5));
    assert_eq!(rules::take_window(10, 10), Some(0));
    assert_eq!(rules::take_window(10, 11), None);
    assert_eq!(rules::setting_fault(2, 1), None);
    assert_eq!(rules::setting_fault(4, 0x8000_0000), Some(3));
    assert_eq!(rules::setting_fault(5, 16384), None);
    assert_eq!(rules::setting_fault(9, u32::MAX), None);
}

// ---- Bodies that the caller takes in pieces

/// A `HeadCheck` that takes the bodies of `/up` in pieces, 200,000 bytes of them at most.
struct InPieces;

impl HeadCheck for InPieces {
    fn refusal(&self, _: &RequestHead) -> Option<u16> {
        None
    }

    fn takes_pieces(&self, head: &RequestHead) -> Option<u64> {
        if head.path == b"/up" { Some(200_000) } else { None }
    }
}

fn start_in_pieces(config: ServerConfig) -> (ServerConnection, Client, Instant) {
    let (mut server, client, now) = start(config);
    server.set_head_check(std::sync::Arc::new(InPieces));
    (server, client, now)
}

/// The heads given out before their bodies, and nothing else.
fn heads_out(server: &mut ServerConnection) -> Vec<u32> {
    let events = server.take_events();
    assert!(events.iter().all(|event| matches!(event, Event::Head { .. })));
    events.iter().map(|event| event.stream()).collect()
}

fn piece(bytes: &[u8], is_last: bool) -> Result<BodyPart, H2Error> {
    Ok(BodyPart::Piece { bytes: bytes.to_vec(), is_last })
}

/// The sum of the WINDOW_UPDATEs for `stream`.
fn granted(bytes: &[u8], stream: u32) -> u32 {
    let updates = frames(bytes).into_iter().filter(|(header, _)| header.kind == frame::WINDOW_UPDATE && header.stream == stream);
    updates.map(|(_, payload)| frame::window_update(&payload).unwrap()).sum()
}

#[test]
fn a_body_is_given_in_pieces_as_it_comes() {
    // `max_body_bytes` is for bodies taken whole: the check's own limit bounds this one.
    let (mut server, mut client, now) = start_in_pieces(ServerConfig { max_body_bytes: 100, ..ServerConfig::default() });
    server.receive(&client.post(1, 1000), now).unwrap();
    assert_eq!(heads_out(&mut server), [1]);
    assert_eq!(server.in_hand(), 1);
    assert!(!server.has_body_part(1));
    server.accept_body(1, now).unwrap();
    assert_eq!(server.take_body(1, now), Ok(BodyPart::Waiting));
    // What came in several frames is one piece.
    server.receive(&data(1, &[1u8; 300], false), now).unwrap();
    server.receive(&data(1, &[2u8; 200], false), now).unwrap();
    assert!(server.has_body_part(1));
    let expected = [[1u8; 300].as_slice(), [2u8; 200].as_slice()].concat();
    assert_eq!(server.take_body(1, now), piece(&expected, false));
    assert!(!server.has_body_part(1));
    assert_eq!(server.take_body(1, now), Ok(BodyPart::Waiting));
    // The last piece says so, and nothing comes after it.
    server.receive(&data(1, &[3u8; 500], true), now).unwrap();
    assert_eq!(server.take_body(1, now), piece(&[3u8; 500], true));
    assert!(!server.has_body_part(1));
    assert_eq!(server.take_body(1, now), Ok(BodyPart::Waiting));
    assert!(server.take_events().is_empty());
    server.respond(1, 201, &[], Vec::new(), now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(1, "201", true)]);
    assert_eq!(server.open_streams(), 0);
    // One that ends with its head comes whole, and one of another path too.
    let fields = [(":method", "PUT"), (":scheme", "http"), (":path", "/up")];
    let mut bytes = client.headers(3, &fields, true);
    bytes.extend_from_slice(&client.headers(5, &[(":method", "PUT"), (":scheme", "http"), (":path", "/")], false));
    bytes.extend_from_slice(&data(5, b"whole", true));
    server.receive(&bytes, now).unwrap();
    let whole = requests(&mut server);
    assert_eq!((whole[0].0, whole[0].2.as_slice()), (3, b"".as_slice()));
    assert_eq!((whole[1].0, whole[1].2.as_slice()), (5, b"whole".as_slice()));
}

#[test]
fn trailers_and_an_empty_frame_end_a_body_in_pieces_with_an_empty_one() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    for (id, has_trailers) in [(1, true), (3, false)] {
        server.receive(&client.headers(id, &[(":method", "PUT"), (":scheme", "http"), (":path", "/up")], false), now).unwrap();
        assert_eq!(heads_out(&mut server), [id]);
        server.accept_body(id, now).unwrap();
        server.receive(&data(id, b"abc", false), now).unwrap();
        assert_eq!(server.take_body(id, now), piece(b"abc", false));
        let end = if has_trailers { client.headers(id, &[("x-sum", "7")], true) } else { data(id, b"", true) };
        server.receive(&end, now).unwrap();
        assert!(server.has_body_part(id));
        assert_eq!(server.take_body(id, now), piece(b"", true));
        server.respond(id, 204, &[], Vec::new(), now).unwrap();
    }
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn a_body_in_pieces_opens_its_window_as_the_caller_takes_it() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig { connection_window: 100_000, ..ServerConfig::default() });
    let mut bytes = client.post(1, 200_000);
    bytes.extend_from_slice(&client.headers(3, &[(":method", "PUT"), (":scheme", "http"), (":path", "/")], false));
    server.receive(&bytes, now).unwrap();
    assert_eq!(server.take_events().len(), 1);
    server.accept_body(1, now).unwrap();
    server.take_output();
    // The whole window comes, and only the connection's goes back: another stream isn't held back by this one.
    for _ in 0..3 {
        server.receive(&data(1, &[7u8; 16_384], false), now).unwrap();
    }
    server.receive(&data(1, &[7u8; 16_383], false), now).unwrap();
    let out = server.take_output();
    assert_eq!((granted(&out, 0) >= 50_000, granted(&out, 1)), (true, 0));
    server.receive(&data(3, &[1u8; 16_384], false), now).unwrap();
    // Not as the piece is taken either, while the caller has it in its hands.
    assert_eq!(server.take_body(1, now), piece(&[7u8; 65_535], false));
    assert_eq!(granted(&server.take_output(), 1), 0);
    // It comes back for more, and the window opens, without a call of `receive`.
    assert_eq!(server.take_body(1, now), Ok(BodyPart::Waiting));
    assert_eq!(granted(&server.take_output(), 1), 65_535);
    // A client that sends past its window has its stream reset, and the caller hears of it.
    for _ in 0..4 {
        server.receive(&data(1, &[7u8; 16_384], false), now).unwrap();
    }
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
    assert!(server.has_body_part(1));
    assert!(matches!(server.take_body(1, now), Err(H2Error::ResetHere(ErrorCode::FLOW_CONTROL_ERROR, _))));
    assert_eq!(server.in_hand(), 1);
    server.refuse(1, now);
    assert_eq!(server.in_hand(), 0);
    assert!(!server.has_output());
}

#[test]
fn padding_of_a_body_in_pieces_goes_back_to_the_window_too() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    server.receive(&client.post(1, 200_000), now).unwrap();
    server.accept_body(1, now).unwrap();
    server.take_output();
    let mut padded = vec![255u8];
    padded.extend_from_slice(b"x");
    padded.extend_from_slice(&[0u8; 255]);
    let mut back = 0;
    for _ in 0..1000 {
        server.receive(&raw(frame::DATA, frame::PADDED, 1, &padded), now).unwrap();
        assert_eq!(server.take_body(1, now), piece(b"x", false));
        back += granted(&server.take_output(), 1);
    }
    // 257,000 bytes came, more than the window, and all but the last half window has gone back.
    assert!(back >= 257_000 - 32_768, "{} came back", back);
}

#[test]
fn a_body_in_pieces_past_its_limit_is_answered() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    // One whose length says so never reaches the caller as a head.
    server.receive(&client.post(1, 200_001), now).unwrap();
    assert!(matches!(server.take_events().as_slice(), [Event::TooLarge { stream: 1, .. }]));
    server.respond(1, 413, &[], Vec::new(), now).unwrap();
    // One without a length is found out as it comes, after 200,000 bytes were taken.
    server.receive(&client.headers(3, &[(":method", "PUT"), (":scheme", "http"), (":path", "/up")], false), now).unwrap();
    assert_eq!(heads_out(&mut server), [3]);
    server.accept_body(3, now).unwrap();
    for _ in 0..200 {
        server.receive(&data(3, &[7u8; 1000], false), now).unwrap();
        assert_eq!(server.take_body(3, now), piece(&[7u8; 1000], false));
    }
    assert_eq!(server.take_body(3, now), Ok(BodyPart::Waiting));
    server.receive(&data(3, &[7u8; 1], false), now).unwrap();
    assert!(server.has_body_part(3));
    assert_eq!(server.take_body(3, now), Ok(BodyPart::TooLarge));
    assert!(server.take_events().is_empty());
    server.take_output();
    server.respond(3, 413, &[], b"no".to_vec(), now).unwrap();
    let out = server.take_output();
    assert_eq!(data_of(&out, 3), (b"no".to_vec(), true));
    assert_eq!(rst_code(&out, 3), Some(ErrorCode::NO_ERROR.0));
    // A length that the body doesn't keep to resets the stream.
    let mut bytes = client.post(5, 10);
    bytes.extend_from_slice(&data(5, b"short", true));
    server.receive(&bytes, now).unwrap();
    assert_eq!(heads_out(&mut server), [5]);
    assert!(matches!(server.accept_body(5, now), Err(H2Error::ResetHere(ErrorCode::PROTOCOL_ERROR, _))));
    server.refuse(5, now);
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn a_caller_may_answer_before_a_body_in_pieces_has_come() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    // Without the body, whose 100 then never goes.
    server.receive(&asking(&mut client, 1, 5, "100-continue", false), now).unwrap();
    assert_eq!(heads_out(&mut server), [1]);
    assert!(!server.has_output());
    server.respond(1, 401, &[], Vec::new(), now).unwrap();
    let out = server.take_output();
    assert_eq!(rst_code(&out, 1), Some(ErrorCode::NO_ERROR.0));
    assert_eq!(client.heads(&out).len(), 1);
    // With it, the 100 goes as the caller says so.
    server.receive(&asking(&mut client, 3, 5, "100-continue", false), now).unwrap();
    server.accept_body(3, now).unwrap();
    server.accept_body(3, now).unwrap();
    assert_eq!(statuses(&mut server, &mut client), [seen(3, "100", false)]);
    // Halfway, while the response waits for the client's window, the rest is dropped and its window goes back.
    server.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0)]), now).unwrap();
    server.receive(&client.headers(5, &[(":method", "PUT"), (":scheme", "http"), (":path", "/up")], false), now).unwrap();
    server.accept_body(5, now).unwrap();
    server.receive(&data(5, &[7u8; 100], false), now).unwrap();
    server.respond(5, 400, &[], b"no".to_vec(), now).unwrap();
    server.take_output();
    for _ in 0..3 {
        server.receive(&data(5, &[7u8; 16_000], false), now).unwrap();
    }
    assert!(granted(&server.take_output(), 5) > 32_000);
    server.receive(&window_update(5, 10), now).unwrap();
    let out = server.take_output();
    assert_eq!(data_of(&out, 5), (b"no".to_vec(), true));
    assert_eq!(rst_code(&out, 5), Some(ErrorCode::NO_ERROR.0));
}

#[test]
fn a_client_that_leaves_a_body_in_pieces_is_told_of() {
    let (mut server, mut client, now) = start_in_pieces(ServerConfig { max_concurrent_streams: 1, ..ServerConfig::default() });
    server.receive(&client.post(1, 100), now).unwrap();
    server.accept_body(1, now).unwrap();
    server.receive(&data(1, b"abc", false), now).unwrap();
    assert!(server.is_in_hand(1));
    server.receive(&rst(1, ErrorCode::CANCEL), now).unwrap();
    assert!(server.has_body_part(1) && !server.is_in_hand(1));
    assert_eq!(server.take_body(1, now), Err(H2Error::Reset(ErrorCode::CANCEL)));
    // Until the caller has let go of what took the body, the stream counts.
    server.take_output();
    server.receive(&client.post(3, 100), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 3), Some(ErrorCode::REFUSED_STREAM.0));
    server.refuse(1, now);
    assert!(!server.has_output());
    server.take_events();
    server.receive(&client.post(5, 100), now).unwrap();
    assert_eq!(heads_out(&mut server), [5]);
    server.accept_body(5, now).unwrap();
    // So with a connection that ends, for either reason.
    server.abandon();
    assert!(server.has_body_part(5));
    assert_eq!(server.take_body(5, now), Err(H2Error::Closed));
    server.refuse(5, now);
    assert_eq!(server.open_streams(), 0);
}

#[test]
fn a_wait_for_more_of_a_body_in_pieces_is_bounded_and_the_callers_own_time_is_not() {
    let (mut server, mut client, start) = start_in_pieces(ServerConfig::default());
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    server.receive(&client.post(1, 100), at(0)).unwrap();
    // Before the caller has said that it wants the body, no time runs.
    server.expire(at(100));
    server.accept_body(1, at(100)).unwrap();
    server.expire(at(159));
    server.receive(&data(1, b"a", false), at(159)).unwrap();
    server.expire(at(300));
    assert_eq!(server.take_body(1, at(300)), piece(b"a", false));
    server.expire(at(500));
    assert_eq!(server.take_body(1, at(500)), Ok(BodyPart::Waiting));
    // Asking again gives the client no more time.
    assert_eq!(server.take_body(1, at(550)), Ok(BodyPart::Waiting));
    server.expire(at(559));
    assert!(!server.has_body_part(1));
    server.expire(at(560));
    assert!(server.has_body_part(1));
    assert_eq!(server.take_body(1, at(560)), Ok(BodyPart::TimedOut));
    server.respond(1, 408, &[], Vec::new(), at(560)).unwrap();
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::NO_ERROR.0));
}

#[test]
fn a_body_in_pieces_takes_a_windows_room_at_most() {
    let room = std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit: 65_535 + 1000 });
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    server.set_room(room.clone());
    server.receive(&client.post(1, 200_000), now).unwrap();
    assert_eq!(held(&room), 65_535);
    server.receive(&client.post(3, 700), now).unwrap();
    assert_eq!(held(&room), 65_535 + 700);
    server.receive(&client.post(5, 700), now).unwrap();
    let events = server.take_events();
    assert!(matches!(
        events.as_slice(),
        [Event::Head { stream: 1, .. }, Event::Head { stream: 3, .. }, Event::Busy { stream: 5, .. }]
    ));
    server.accept_body(1, now).unwrap();
    server.receive(&data(1, &[7u8; 10_000], false), now).unwrap();
    assert_eq!(held(&room), 65_535 + 700);
    server.respond(1, 200, &[], Vec::new(), now).unwrap();
    assert_eq!(held(&room), 700);
    server.refuse(3, now);
    assert_eq!(held(&room), 0);
}

/// A client `round_trip` away, whose upload on stream 1 the server has begun at the instant that is given back.
fn start_far(config: ServerConfig, round_trip: Duration, length: usize, room: &std::sync::Arc<FixedRoom>) -> (ServerConnection, Instant) {
    let (mut server, mut client, start) = start_in_pieces(config);
    server.set_head_check(std::sync::Arc::new(AllInPieces));
    server.set_room(room.clone());
    let now = start + round_trip;
    server.receive(&raw(frame::SETTINGS, frame::ACK, 0, &[]), now).unwrap();
    server.receive(&client.post(1, length), now).unwrap();
    server.accept_body(1, now).unwrap();
    server.take_output();
    (server, now)
}

/// A `HeadCheck` that takes every body in pieces.
struct AllInPieces;

impl HeadCheck for AllInPieces {
    fn refusal(&self, _: &RequestHead) -> Option<u16> {
        None
    }

    fn takes_pieces(&self, _: &RequestHead) -> Option<u64> {
        Some(1 << 30)
    }
}

/// Sends `count` bytes on stream 1.
fn send_body(server: &mut ServerConnection, count: usize, now: Instant) {
    for piece in vec![7u8; count].chunks(16_384) {
        server.receive(&data(1, piece, false), now).unwrap();
    }
}

/// Takes all that has come, in pieces that are never longer than the first window, and gives how much it was.
fn take_all(server: &mut ServerConnection, now: Instant) -> usize {
    let mut taken = 0;
    loop {
        match server.take_body(1, now).unwrap() {
            BodyPart::Piece { bytes, .. } => {
                assert!(!bytes.is_empty() && bytes.len() <= 65_535 && bytes.capacity() <= 65_535);
                taken += bytes.len();
            }
            BodyPart::Waiting => return taken,
            other => panic!("expected a piece, got {:?}", other),
        }
    }
}

fn wide_room(limit: usize) -> std::sync::Arc<FixedRoom> {
    std::sync::Arc::new(FixedRoom { held: std::sync::Mutex::new(0), limit })
}

#[test]
fn the_window_of_a_body_in_pieces_grows_while_the_caller_keeps_up() {
    let round_trip = Duration::from_millis(100);
    let room = wide_room(1 << 30);
    const MOST: usize = 15 * 65_535;
    let config = ServerConfig { max_piece_window: MOST as u32, ..ServerConfig::default() };
    let (mut server, mut now) = start_far(config, round_trip, 100_000_000, &room);
    let mut window = 65_535;
    // Each round trip the client sends all that its window allows, and what it may send then is what is counted.
    for expected in [2, 4, 8, 15, 15, 15] {
        now += round_trip;
        send_body(&mut server, window, now);
        assert_eq!(held(&room), window);
        assert_eq!(take_all(&mut server, now), window);
        window = granted(&server.take_output(), 1) as usize;
        assert_eq!((window, held(&room)), (expected * 65_535, expected * 65_535));
    }
    // A part of it goes back as it is taken and not only half of it at once, which a client would wait a round trip for.
    send_body(&mut server, 65_535, now);
    assert_eq!(take_all(&mut server, now), 65_535);
    assert_eq!(granted(&server.take_output(), 1), 65_535);
    // A caller that takes nothing holds what the window lets the client send, and a client that sends more is still reset.
    send_body(&mut server, MOST, now);
    assert_eq!(granted(&server.take_output(), 1), 0);
    assert_eq!(held(&room), MOST);
    server.receive(&data(1, b"x", false), now).unwrap();
    assert_eq!(rst_code(&server.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
    server.refuse(1, now);
    assert_eq!(held(&room), 0);
}

#[test]
fn the_window_of_a_body_in_pieces_stays_where_more_would_not_help() {
    let round_trip = Duration::from_millis(100);
    // What the client may send in all once it has sent one window, which took `took` until the caller had taken it.
    let after = |config: ServerConfig, length: usize, took: Duration, room: usize| {
        let room = wide_room(room);
        let (mut server, now) = start_far(config, round_trip, length, &room);
        let now = now + took;
        send_body(&mut server, 65_535, now);
        assert_eq!(take_all(&mut server, now), 65_535);
        let window = granted(&server.take_output(), 1) as usize;
        assert_eq!(held(&room), window);
        window
    };
    let config = ServerConfig::default;
    assert_eq!(after(config(), 10_000_000, round_trip, 1 << 30), 131_070);
    // A line, or a caller, that is slower than the window.
    assert_eq!(after(config(), 10_000_000, round_trip * 2, 1 << 30), 65_535);
    // The rest of the body fits the window as it is.
    assert_eq!(after(config(), 131_070, round_trip, 1 << 30), 65_535);
    // There is room for the body and not for more, and the upload goes on.
    assert_eq!(after(config(), 10_000_000, round_trip, 131_069), 65_535);
    // The caller says that it stays.
    assert_eq!(after(ServerConfig { max_piece_window: 0, ..config() }, 10_000_000, round_trip, 1 << 30), 65_535);
}

/// A POST of a body whose length its head doesn't say.
fn post_unsized(client: &mut Client, stream: u32) -> Vec<u8> {
    client.headers(stream, &[(":method", "POST"), (":scheme", "http"), (":authority", "x"), (":path", "/up")], false)
}

#[test]
fn the_window_of_the_oldest_whole_body_grows_with_what_has_come() {
    const LONG: usize = 1 << 20;
    let (mut server, mut client, now) = start(ServerConfig { max_body_bytes: LONG, ..ServerConfig::default() });
    let mut bytes = client.post(1, LONG);
    bytes.extend_from_slice(&client.post(3, LONG));
    bytes.extend_from_slice(&data(3, &[3u8; 1000], false));
    server.receive(&bytes, now).unwrap();
    // Nothing more with the head, of which nothing may ever come.
    let out = server.take_output();
    assert_eq!((granted(&out, 1), granted(&out, 3)), (0, 0));
    let (mut window, mut sent, mut round_trips) = (65_535usize, 0, 0);
    while sent < LONG {
        // One round trip: all that the window lets go, and what the server says to it.
        let mut more = 0;
        for piece in vec![1u8; window.min(LONG - sent)].chunks(16_384) {
            sent += piece.len();
            server.receive(&data(1, piece, sent == LONG), now).unwrap();
            let out = server.take_output();
            more += granted(&out, 1) as usize;
            // The next stream keeps its first window until this one has come.
            assert_eq!(granted(&out, 3), 0);
        }
        window = more;
        round_trips += 1;
        assert!(window <= LONG - sent, "{} open for {}", window, LONG - sent);
    }
    // 64 KiB, 128, 256 and 512, and the last 64; the first window alone took 17, as the next stream shows.
    assert!(round_trips <= 5, "{} round trips", round_trips);
    assert_eq!(requests(&mut server)[0].2, vec![1u8; LONG]);
    // It is the oldest now, and its window grows once more of it comes.
    server.receive(&data(3, &[3u8; 16_384], false), now).unwrap();
    server.receive(&data(3, &[3u8; 16_384], false), now).unwrap();
    assert!(granted(&server.take_output(), 3) >= 2 * 32_768);
    server.receive(&rst(3, ErrorCode::CANCEL), now).unwrap();
    // One that fits the first window needs no more, and one that is refused gets none.
    server.receive(&client.post(5, 65_535), now).unwrap();
    for _ in 0..3 {
        server.receive(&data(5, &[5u8; 16_384], false), now).unwrap();
    }
    assert_eq!(granted(&server.take_output(), 5), 0);
    server.receive(&rst(5, ErrorCode::CANCEL), now).unwrap();
    server.receive(&client.post(7, LONG + 1), now).unwrap();
    // Without a length half of the first window goes back once it has come, and no more.
    server.receive(&post_unsized(&mut client, 9), now).unwrap();
    server.receive(&data(9, &[9u8; 16_384], false), now).unwrap();
    let out = server.take_output();
    assert_eq!((granted(&out, 7), granted(&out, 9)), (0, 0));
    server.receive(&data(9, &[9u8; 16_384], false), now).unwrap();
    assert_eq!(granted(&server.take_output(), 9), 32_768);
}

#[test]
fn padding_takes_nothing_from_the_window_of_a_whole_body() {
    let (mut server, mut client, now) = start(ServerConfig::default());
    server.receive(&client.post(1, 200_000), now).unwrap();
    let mut window = 65_535 + granted(&server.take_output(), 1);
    let mut left = 200_000u32;
    while left > 0 {
        // There is always a window for more of it, if with less padding at the end.
        assert!(window > 0, "{} bytes are left and no window", left);
        let count = left.min(100).min(window);
        let padding = (window - count).saturating_sub(1).min(255);
        let mut payload = vec![padding as u8];
        payload.extend_from_slice(&vec![b'x'; count as usize]);
        payload.extend_from_slice(&vec![0u8; padding as usize]);
        let bytes = if window > count { raw(frame::DATA, frame::PADDED, 1, &payload) } else { data(1, &payload[1..=count as usize], false) };
        server.receive(&bytes, now).unwrap();
        window -= if window > count { count + padding + 1 } else { count };
        window += granted(&server.take_output(), 1);
        left -= count;
    }
    server.receive(&data(1, b"", true), now).unwrap();
    assert_eq!(requests(&mut server)[0].2.len(), 200_000);
}

/// A client that sends on each of its streams, the youngest first, for as long as the server's windows let it, and holds
/// the server to what its `Room` and its limit say after each frame.
struct Greedy {
    room: std::sync::Arc<FixedRoom>,
    /// Each stream's identifier, its body's length, what has gone and what its window has left.
    streams: Vec<(u32, usize, usize, usize)>,
    most: usize,
}

impl Greedy {
    fn read(&mut self, server: &mut ServerConnection) {
        let out = server.take_output();
        for (id, _, _, window) in &mut self.streams {
            *window += granted(&out, *id) as usize;
        }
    }

    /// Sends on the streams above `above` until no window of theirs is open, or all but `kept` bytes of each have gone, so
    /// that the server goes on holding those that lack a byte.
    fn send(&mut self, server: &mut ServerConnection, above: u32, kept: usize, now: Instant) {
        while let Some(at) = (0..self.streams.len()).rev().find(|&at| {
            let (id, length, sent, window) = self.streams[at];
            id > above && sent < length - kept && window > 0
        }) {
            let (id, length, sent, window) = &mut self.streams[at];
            let count = (*window).min(16_384).min(*length - kept - *sent);
            *sent += count;
            *window -= count;
            server.receive(&data(*id, &vec![7u8; count], *sent == *length), now).unwrap();
            self.read(server);
            // None has been answered, so the server holds all that has gone.
            let sent: usize = self.streams.iter().map(|(_, _, sent, _)| *sent).sum();
            assert!(sent <= held(&self.room), "{} sent, {} counted", sent, held(&self.room));
            // What it may still send without another WINDOW_UPDATE belongs to what the server may come to hold.
            let unfinished = self.streams.iter().filter(|(_, length, sent, _)| sent < length);
            let may_hold: usize = unfinished.map(|(_, length, sent, window)| sent + (*window).min(length - sent)).sum();
            assert!(may_hold <= self.most, "{} may come, of {}", may_hold, self.most);
        }
    }
}

#[test]
fn whole_bodies_at_once_hold_no_more_than_the_room_counts_and_the_connection_may() {
    const LONG: usize = 1 << 20;
    let room = wide_room(16 << 20);
    let (mut server, mut client, now) = start(ServerConfig { max_body_bytes: LONG, ..ServerConfig::default() });
    server.set_room(room.clone());
    // Twelve bodies of 1 MiB, every third of which doesn't say so: `max_body_bytes`, the oldest's own, and a window each.
    let mut greedy = Greedy { room: room.clone(), streams: Vec::new(), most: 2 * LONG + 12 * 65_535 };
    for id in (1..24).step_by(2) {
        let head = if id % 3 == 0 { post_unsized(&mut client, id) } else { client.post(id, LONG) };
        server.receive(&head, now).unwrap();
        greedy.streams.push((id, LONG, 0, 65_535));
    }
    greedy.read(&mut server);
    assert_eq!(held(&room), 8 * LONG);
    // The oldest sends nothing at first: the others go on until the connection holds its limit, as if it weren't there.
    greedy.send(&mut server, 1, 1, now);
    let others: usize = greedy.streams[1..].iter().map(|(_, _, sent, _)| *sent).sum();
    assert!(others > LONG, "{} came beside a body that doesn't", others);
    // Then the oldest does too, but for its last byte, and then all of them come, whole.
    greedy.send(&mut server, 0, 1, now);
    greedy.send(&mut server, 0, 0, now);
    let whole = requests(&mut server);
    assert_eq!(whole.len(), 12);
    assert!(whole.iter().all(|(_, _, body)| body.len() == LONG));
    for (id, _, _) in whole {
        server.respond(id, 200, &[], Vec::new(), now).unwrap();
    }
    assert_eq!(held(&room), 0);
}

#[test]
fn small_frames_of_a_body_in_pieces_wait_in_no_more_memory_than_their_window() {
    let room = wide_room(1 << 30);
    let (mut server, now) = start_far(ServerConfig::default(), Duration::ZERO, 1_000_000, &room);
    let mut bytes = Vec::new();
    for at in 0..9_362 {
        bytes.extend_from_slice(&data(1, &[at as u8; 7], false));
    }
    server.receive(&bytes, now).unwrap();
    // `take_all` holds each piece's memory to a window's.
    assert_eq!(take_all(&mut server, now), 65_534);
}

/// A `Room` with no limit that counts the buffers that it gave out and that came back.
#[derive(Default)]
struct CountedBuffers {
    out: std::sync::atomic::AtomicUsize,
    back: std::sync::atomic::AtomicUsize,
}

impl Room for CountedBuffers {
    fn take(&self, _: usize) -> bool {
        true
    }

    fn give(&self, _: usize) {}

    fn buffer(&self, bytes: usize) -> Vec<u8> {
        self.out.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // More than was asked for, as one that was kept may have.
        Vec::with_capacity(bytes + 1)
    }

    fn take_back(&self, _: Vec<u8>) {
        self.back.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn a_rooms_buffers_come_back_from_a_body_in_pieces_however_it_ends() {
    let room = std::sync::Arc::new(CountedBuffers::default());
    let counts = || (room.out.load(std::sync::atomic::Ordering::SeqCst), room.back.load(std::sync::atomic::Ordering::SeqCst));
    let (mut server, mut client, now) = start_in_pieces(ServerConfig::default());
    server.set_room(room.clone());
    let mut begin = |server: &mut ServerConnection, id: u32, length: usize| {
        server.receive(&client.post(id, length), now).unwrap();
        server.accept_body(id, now).unwrap();
        server.take_output();
    };
    // The caller has the one that it took, and hands it in itself.
    begin(&mut server, 1, 100_000);
    server.receive(&data(1, &[1u8; 10_000], false), now).unwrap();
    server.receive(&data(1, &[1u8; 10_000], false), now).unwrap();
    assert_eq!(counts(), (1, 0));
    assert_eq!(server.take_body(1, now), piece(&[1u8; 20_000], false));
    assert_eq!(counts(), (1, 0));
    // One that nobody took, because of an answer, a reset, or the connection's end.
    server.receive(&data(1, &[1u8; 10], false), now).unwrap();
    server.respond(1, 200, &[], Vec::new(), now).unwrap();
    assert_eq!(counts(), (2, 1));
    begin(&mut server, 3, 100_000);
    server.receive(&data(3, &[1u8; 10], false), now).unwrap();
    server.receive(&rst(3, ErrorCode::CANCEL), now).unwrap();
    server.refuse(3, now);
    assert_eq!(counts(), (3, 2));
    // A body that is shorter than a piece has less room than a buffer takes, and gets none.
    begin(&mut server, 5, 1000);
    server.receive(&data(5, &[1u8; 1000], true), now).unwrap();
    assert_eq!(server.take_body(5, now), piece(&[1u8; 1000], true));
    assert_eq!(counts(), (3, 2));
    begin(&mut server, 7, 100_000);
    server.receive(&data(7, &[1u8; 10], false), now).unwrap();
    drop(server);
    assert_eq!(counts(), (4, 3));
}
