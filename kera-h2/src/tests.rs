use kera_hpack::Encoder;

use crate::frame::{self, FrameError, FrameHeader};
use crate::*;

// ---- A peer that plays the server, with frames written by `write`

struct Peer {
    encoder: Encoder,
}

impl Peer {
    fn new() -> Peer {
        Peer { encoder: Encoder::new() }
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

fn raw(length: usize, kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write::header(&mut out, length, kind, flags, stream);
    out.extend_from_slice(payload);
    out
}

/// The frames in what the client sent, after the preface if it is there.
fn frames(mut bytes: &[u8]) -> Vec<(FrameHeader, Vec<u8>)> {
    if bytes.starts_with(PREFACE) {
        bytes = &bytes[PREFACE.len()..];
    }
    let mut found = Vec::new();
    while let Ok(Some(frame)) = frame::split_frame(bytes, 1 << 24) {
        found.push((frame.header, frame.payload.to_vec()));
        bytes = &bytes[9 + frame.header.length as usize..];
    }
    assert!(bytes.is_empty(), "bytes left after the last frame");
    found
}

fn has_frame(bytes: &[u8], kind: u8) -> bool {
    frames(bytes).iter().any(|(header, _)| header.kind == kind)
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

fn get() -> Vec<Field> {
    vec![
        Field::new(":method", "GET"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "example.com"),
        Field::new(":path", "/"),
    ]
}

/// A connection that has the server's SETTINGS and one GET open on stream 1; its output so far is taken.
fn open() -> (Connection, Peer) {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    assert_eq!(h2.open_stream(&get(), true).unwrap(), 1);
    h2.take_output();
    (h2, Peer::new())
}

fn connection_error(h2: &mut Connection, bytes: &[u8]) -> ErrorCode {
    match h2.receive(bytes) {
        Err(H2Error::Connection(code, _)) => {
            assert_eq!(goaway_code(&h2.take_output()), Some(code.0));
            code
        }
        other => panic!("expected a connection error, got {:?}", other),
    }
}

// ---- The frame layer

#[test]
fn reads_a_frame_header_without_the_reserved_bit() {
    // RFC 9113, 4.1: length 24 bits, type, flags, R and a stream of 31 bits.
    let bytes = [0x00, 0x01, 0x02, 0x01, 0x25, 0x80, 0x00, 0x00, 0x05];
    let header = frame::read_header(&bytes).unwrap();
    assert_eq!(header, FrameHeader { length: 258, kind: 1, flags: 0x25, stream: 5 });
    assert_eq!(frame::read_header(&bytes[..8]), None);
}

#[test]
fn splits_frames_and_waits_for_whole_ones() {
    let mut bytes = data(1, b"hello", true);
    bytes.extend_from_slice(&data(3, b"!", false));
    let first = frame::split_frame(&bytes, 16384).unwrap().unwrap();
    assert_eq!(first.payload, b"hello");
    assert_eq!(first.header, FrameHeader { length: 5, kind: frame::DATA, flags: frame::END_STREAM, stream: 1 });
    assert!(frame::split_frame(&bytes[..13], 16384).unwrap().is_none());
    assert_eq!(frame::split_frame(&bytes, 4).err(), Some(FrameError::TooLong));
}

#[test]
fn removes_padding_and_priority() {
    assert_eq!(frame::unpad(0, b"abc").unwrap(), b"abc");
    assert_eq!(frame::unpad(frame::PADDED, &[2, b'a', b'b', 0, 0]).unwrap(), b"ab");
    assert_eq!(frame::unpad(frame::PADDED, &[3, 0, 0, 0]).unwrap(), b"");
    assert_eq!(frame::unpad(frame::PADDED, &[4, 0, 0, 0]).err(), Some(FrameError::BadPadding));
    assert_eq!(frame::unpad(frame::PADDED, &[]).err(), Some(FrameError::BadLength));
    let payload = [1, 0, 0, 0, 3, 16, b'x', 0];
    assert_eq!(frame::header_block(frame::PADDED | frame::PRIORITY_FLAG, &payload).unwrap(), b"x");
    assert_eq!(frame::header_block(frame::PRIORITY_FLAG, &[0, 0, 0]).err(), Some(FrameError::BadLength));
}

#[test]
fn reads_fixed_payloads() {
    let entries = frame::settings(&[0, 4, 0, 1, 0, 0, 0, 5, 0, 0, 0x40, 0]).unwrap();
    assert_eq!(entries, vec![(4, 65536), (5, 16384)]);
    assert_eq!(frame::settings(&[0, 4, 0]).err(), Some(FrameError::BadLength));
    assert_eq!(frame::window_update(&[0x80, 0, 1, 0]).unwrap(), 256);
    assert_eq!(frame::window_update(&[0, 0, 1]).err(), Some(FrameError::BadLength));
    assert_eq!(frame::rst_stream(&[0, 0, 0, 8]).unwrap(), 8);
    let goaway = frame::goaway(&[0x80, 0, 0, 7, 0, 0, 0, 1, b'x']).unwrap();
    assert_eq!((goaway.last_stream, goaway.code), (7, 1));
    assert_eq!(frame::ping(&[0; 7]).err(), Some(FrameError::BadLength));
}

// ---- A connection

#[test]
fn starts_with_the_preface_and_settings() {
    let mut h2 = Connection::new(Config::default());
    let output = h2.take_output();
    assert!(output.starts_with(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"));
    let sent = frames(&output);
    assert_eq!(sent[0].0.kind, frame::SETTINGS);
    let entries = frame::settings(&sent[0].1).unwrap();
    assert!(entries.contains(&(SETTINGS_ENABLE_PUSH, 0)));
    assert!(entries.contains(&(SETTINGS_INITIAL_WINDOW_SIZE, 256 * 1024)));
    assert_eq!(sent[1].0.kind, frame::WINDOW_UPDATE);
    assert_eq!(frame::window_update(&sent[1].1).unwrap(), 1024 * 1024 - 65535);
}

#[test]
fn reads_a_response() {
    let mut h2 = Connection::new(Config::default());
    h2.take_output();
    h2.receive(&settings(&[(SETTINGS_MAX_CONCURRENT_STREAMS, 10)])).unwrap();
    assert_eq!(frames(&h2.take_output())[0].0, FrameHeader { length: 0, kind: frame::SETTINGS, flags: frame::ACK, stream: 0 });
    let id = h2.open_stream(&get(), true).unwrap();
    let sent = frames(&h2.take_output());
    assert_eq!(sent[0].0.kind, frame::HEADERS);
    assert_eq!(sent[0].0.flags, frame::END_HEADERS | frame::END_STREAM);
    let fields = kera_hpack::Decoder::new().decode(&sent[0].1).unwrap();
    assert_eq!(fields, get());

    let mut peer = Peer::new();
    let mut bytes = peer.headers(id, &[(":status", "200"), ("content-length", "11"), ("content-type", "text/plain")], false);
    bytes.extend_from_slice(&data(id, b"hello ", false));
    // Half a frame, then the rest.
    h2.receive(&bytes[..bytes.len() - 3]).unwrap();
    h2.receive(&bytes[bytes.len() - 3..]).unwrap();
    let progress = h2.poll(id).unwrap();
    let head = progress.head.unwrap();
    assert_eq!(head.status, 200);
    assert_eq!(head.fields[1], Field::new("content-type", "text/plain"));
    assert_eq!(progress.data, b"hello ");
    assert!(!progress.ended);
    h2.receive(&data(id, b"world", true)).unwrap();
    let progress = h2.poll(id).unwrap();
    assert_eq!((progress.head, progress.data, progress.ended), (None, b"world".to_vec(), true));
    h2.release(id);
    assert_eq!(h2.active_streams(), 0);
    assert!(!has_frame(&h2.take_output(), frame::RST_STREAM));
}

#[test]
fn skips_interim_heads_and_reads_trailers() {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "103"), ("link", "</a.css>")], false);
    bytes.extend_from_slice(&peer.headers(1, &[(":status", "200")], false));
    bytes.extend_from_slice(&data(1, b"x", false));
    bytes.extend_from_slice(&peer.headers(1, &[("grpc-status", "0"), ("grpc-message", "ok")], true));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(1).unwrap();
    assert_eq!(progress.head.unwrap().status, 200);
    assert_eq!(progress.data, b"x");
    assert!(progress.ended);
    assert_eq!(progress.trailers, vec![Field::new("grpc-status", "0"), Field::new("grpc-message", "ok")]);
    // The trailers are given once, with the end.
    assert!(h2.poll(1).unwrap().trailers.is_empty());
}

#[test]
fn a_100_is_told_once_and_other_interim_heads_are_not() {
    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "103"), ("link", "</a.css>")], false)).unwrap();
    assert!(!h2.has_progress(1) && !h2.poll(1).unwrap().continues);
    h2.receive(&peer.headers(1, &[(":status", "100")], false)).unwrap();
    assert!(h2.has_progress(1));
    let progress = h2.poll(1).unwrap();
    assert!(progress.continues && progress.head.is_none() && progress.data.is_empty() && !progress.ended);
    assert!(!h2.has_progress(1) && !h2.poll(1).unwrap().continues);
    // With the head that follows it, if nobody asked between the two.
    let mut bytes = peer.headers(1, &[(":status", "100")], false);
    bytes.extend_from_slice(&peer.headers(1, &[(":status", "200")], true));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(1).unwrap();
    assert!(progress.continues && progress.ended);
    assert_eq!(progress.head.unwrap().status, 200);
}

#[test]
fn a_response_without_trailers_gives_none() {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&data(1, b"x", true));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(1).unwrap();
    assert!(progress.ended && progress.trailers.is_empty());
    // Nor does a response that its head ends.
    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "204")], true)).unwrap();
    let progress = h2.poll(1).unwrap();
    assert!(progress.ended && progress.trailers.is_empty());
}

#[test]
fn trailers_wait_for_the_end_of_the_data_before_them() {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&data(1, b"x", false));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(1).unwrap();
    assert!(!progress.ended && progress.trailers.is_empty());
    h2.receive(&peer.headers(1, &[("x-checksum", "1")], true)).unwrap();
    let progress = h2.poll(1).unwrap();
    assert!(progress.ended && progress.data.is_empty());
    assert_eq!(progress.trailers, vec![Field::new("x-checksum", "1")]);
}

#[test]
fn refuses_trailers_past_the_list_limit() {
    let mut h2 = Connection::new(Config { max_header_list_size: 4096, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.take_output();
    let mut peer = Peer::new();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&peer.headers(1, &[("x-big", &"x".repeat(5000))], true));
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::COMPRESSION_ERROR);
}

#[test]
fn reads_padded_frames() {
    let (mut h2, mut peer) = open();
    let block = peer.block(&[(":status", "200")]);
    let mut payload = vec![2, 0, 0, 0, 0, 16];
    payload.extend_from_slice(&block);
    payload.extend_from_slice(&[0, 0]);
    let mut bytes = raw(payload.len(), frame::HEADERS, frame::END_HEADERS | frame::PADDED | frame::PRIORITY_FLAG, 1, &payload);
    bytes.extend_from_slice(&raw(5, frame::DATA, frame::PADDED | frame::END_STREAM, 1, &[3, b'o', 0, 0, 0]));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(1).unwrap();
    assert_eq!(progress.data, b"o");
    assert!(progress.ended);
}

#[test]
fn answers_ping_and_settings() {
    let (mut h2, _) = open();
    h2.receive(&raw(8, frame::PING, 0, 0, b"12345678")).unwrap();
    h2.receive(&settings(&[(SETTINGS_MAX_FRAME_SIZE, 32768)])).unwrap();
    let sent = frames(&h2.take_output());
    assert_eq!(sent[0], (FrameHeader { length: 8, kind: frame::PING, flags: frame::ACK, stream: 0 }, b"12345678".to_vec()));
    assert_eq!(sent[1].0, FrameHeader { length: 0, kind: frame::SETTINGS, flags: frame::ACK, stream: 0 });
}

// ---- Refusals that end the connection

#[test]
fn refuses_a_first_frame_other_than_settings() {
    let mut h2 = Connection::new(Config::default());
    h2.take_output();
    assert_eq!(connection_error(&mut h2, &raw(8, frame::PING, 0, 0, &[0; 8])), ErrorCode::PROTOCOL_ERROR);
    assert!(!h2.is_open());
    assert!(matches!(h2.receive(&settings(&[])), Err(H2Error::Connection(..))));
}

#[test]
fn refuses_a_frame_longer_than_the_limit() {
    let (mut h2, _) = open();
    let bytes = raw(16385, frame::DATA, 0, 1, &[]);
    assert_eq!(connection_error(&mut h2, &bytes[..9]), ErrorCode::FRAME_SIZE_ERROR);
    assert!(matches!(h2.poll(1), Err(H2Error::Connection(ErrorCode::FRAME_SIZE_ERROR, _))));
}

#[test]
fn refuses_push_promise() {
    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &raw(4, frame::PUSH_PROMISE, frame::END_HEADERS, 1, &[0, 0, 0, 2])), ErrorCode::PROTOCOL_ERROR);
}

#[test]
fn refuses_frames_on_streams_the_client_did_not_open() {
    let (mut h2, mut peer) = open();
    let bytes = peer.headers(2, &[(":status", "200")], true);
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::PROTOCOL_ERROR);
    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &data(5, b"x", true)), ErrorCode::PROTOCOL_ERROR);
    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &data(0, b"x", true)), ErrorCode::PROTOCOL_ERROR);
}

#[test]
fn refuses_a_field_block_cut_by_another_frame() {
    let (mut h2, mut peer) = open();
    let block = peer.block(&[(":status", "200")]);
    let mut bytes = raw(block.len(), frame::HEADERS, 0, 1, &block);
    bytes.extend_from_slice(&raw(8, frame::PING, 0, 0, &[0; 8]));
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::PROTOCOL_ERROR);
}

#[test]
fn refuses_a_continuation_flood() {
    let (mut h2, mut peer) = open();
    let block = peer.block(&[(":status", "200")]);
    let mut bytes = raw(block.len(), frame::HEADERS, 0, 1, &block);
    for _ in 0..1001 {
        bytes.extend_from_slice(&raw(0, frame::CONTINUATION, 0, 1, &[]));
    }
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::ENHANCE_YOUR_CALM);

    // A block that grows past the limit by CONTINUATION frames, however few.
    let (mut h2, _) = open();
    let mut bytes = raw(1, frame::HEADERS, 0, 1, &[0x88]);
    for _ in 0..4 {
        bytes.extend_from_slice(&raw(16384, frame::CONTINUATION, 0, 1, &[0x88; 16384]));
    }
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn refuses_a_block_that_decodes_past_the_list_limit() {
    let mut h2 = Connection::new(Config { max_header_list_size: 4096, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.take_output();
    // One literal of 1000 bytes put in the table, then its index a hundred times: 300 bytes that decode to 100 KB.
    let mut encoder = Encoder::new().with_table_size(4096);
    let mut block = Vec::new();
    let value = "x".repeat(1000);
    encoder.encode(&[Field::new(":status", "200"), Field::new("x-bomb", &value)], &mut block);
    for _ in 0..100 {
        encoder.encode(&[Field::new("x-bomb", &value)], &mut block);
    }
    let bytes = raw(block.len(), frame::HEADERS, frame::END_HEADERS, 1, &block);
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::COMPRESSION_ERROR);
}

#[test]
fn refuses_floods_of_ping_settings_and_rst_stream() {
    let (mut h2, _) = open();
    let mut bytes = Vec::new();
    for _ in 0..1001 {
        bytes.extend_from_slice(&raw(8, frame::PING, 0, 0, &[0; 8]));
    }
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::ENHANCE_YOUR_CALM);

    let (mut h2, _) = open();
    let mut bytes = Vec::new();
    for _ in 0..1001 {
        bytes.extend_from_slice(&settings(&[(SETTINGS_HEADER_TABLE_SIZE, 4096)]));
    }
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::ENHANCE_YOUR_CALM);

    let (mut h2, _) = open();
    let mut bytes = Vec::new();
    for _ in 0..1001 {
        bytes.extend_from_slice(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 8]));
    }
    assert_eq!(connection_error(&mut h2, &bytes), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn useful_frames_reset_the_flood_count() {
    let (mut h2, mut peer) = open();
    let mut bytes = Vec::new();
    for _ in 0..900 {
        bytes.extend_from_slice(&raw(8, frame::PING, 0, 0, &[0; 8]));
    }
    bytes.extend_from_slice(&peer.headers(1, &[(":status", "200")], false));
    for _ in 0..900 {
        bytes.extend_from_slice(&raw(8, frame::PING, 0, 0, &[0; 8]));
    }
    h2.receive(&bytes).unwrap();
}

/// A connection with a request's head sent on stream 1, whose body is still to go.
fn uploading() -> Connection {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    assert_eq!(h2.open_stream(&get(), false).unwrap(), 1);
    h2.take_output();
    h2
}

fn grant(stream: u32, increment: u32) -> Vec<u8> {
    let mut out = Vec::new();
    write::window_update(&mut out, stream, increment);
    out
}

#[test]
fn a_long_upload_outlives_the_servers_pings() {
    // 900 PINGs between two DATA frames, 4,500 in all, from a server that takes the whole body (#139).
    let pings = raw(8, frame::PING, 0, 0, &[0; 8]).repeat(900);
    let mut h2 = uploading();
    let body = vec![7; 65535 + 5 * 1000];
    let mut sent = h2.send_data(1, &body, true).unwrap();
    assert_eq!(sent, 65535);
    for _ in 0..5 {
        h2.receive(&pings).unwrap();
        h2.receive(&grant(0, 1000)).unwrap();
        h2.receive(&grant(1, 1000)).unwrap();
        let count = h2.send_data(1, &body[sent..], true).unwrap();
        assert_eq!(count, 1000);
        sent += count;
    }
    assert_eq!(sent, body.len());
    let out = h2.take_output();
    assert!(frames(&out).iter().any(|(header, _)| header.kind == frame::DATA && header.flags & frame::END_STREAM != 0));
}

#[test]
fn an_upload_that_sends_nothing_doesnt_start_the_flood_count_again() {
    let ping = raw(8, frame::PING, 0, 0, &[0; 8]);
    // The body waits for the stream's window, though the connection's opens meanwhile.
    let mut h2 = uploading();
    assert_eq!(h2.send_data(1, &[7; 65535], false).unwrap(), 65535);
    h2.receive(&ping.repeat(600)).unwrap();
    h2.receive(&grant(0, 1000)).unwrap();
    assert_eq!(h2.send_data(1, &[7; 10], true).unwrap(), 0);
    h2.receive(&ping.repeat(400)).unwrap();
    h2.take_output();
    assert_eq!(connection_error(&mut h2, &ping), ErrorCode::ENHANCE_YOUR_CALM);

    // An empty DATA frame that ends the body carries nothing either.
    let mut h2 = uploading();
    assert_eq!(h2.send_data(1, &[7; 10], false).unwrap(), 10);
    h2.receive(&ping.repeat(600)).unwrap();
    assert_eq!(h2.send_data(1, &[], true).unwrap(), 0);
    h2.receive(&ping.repeat(400)).unwrap();
    h2.take_output();
    assert_eq!(connection_error(&mut h2, &ping), ErrorCode::ENHANCE_YOUR_CALM);
}

#[test]
fn refuses_windows_that_overflow() {
    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &raw(4, frame::WINDOW_UPDATE, 0, 0, &[0x7f, 0xff, 0xff, 0xff])), ErrorCode::FLOW_CONTROL_ERROR);

    let (mut h2, _) = open();
    h2.receive(&raw(4, frame::WINDOW_UPDATE, 0, 1, &[0x7f, 0xff, 0xff, 0xff])).unwrap();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
    assert!(matches!(h2.poll(1), Err(H2Error::ResetHere(ErrorCode::FLOW_CONTROL_ERROR, _))));
    assert!(h2.is_open());

    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0x8000_0000)])), ErrorCode::FLOW_CONTROL_ERROR);

    // A stream's window that a new SETTINGS_INITIAL_WINDOW_SIZE takes past 2^31 - 1 ends the connection (6.9.2).
    let (mut h2, _) = open();
    h2.receive(&raw(4, frame::WINDOW_UPDATE, 0, 1, &[0x7f, 0xfe, 0x00, 0x00])).unwrap();
    assert_eq!(connection_error(&mut h2, &settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)])), ErrorCode::FLOW_CONTROL_ERROR);

    let (mut h2, _) = open();
    assert_eq!(connection_error(&mut h2, &raw(4, frame::WINDOW_UPDATE, 0, 0, &[0, 0, 0, 0])), ErrorCode::PROTOCOL_ERROR);
}

#[test]
fn refuses_data_beyond_the_windows() {
    let mut h2 = Connection::new(Config { stream_window: 65535, connection_window: 65535, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.open_stream(&get(), true).unwrap();
    let mut peer = Peer::new();
    h2.receive(&peer.headers(1, &[(":status", "200")], false)).unwrap();
    h2.receive(&peer.headers(3, &[(":status", "200")], false)).unwrap();
    for _ in 0..3 {
        h2.receive(&data(1, &[0; 16384], false)).unwrap();
    }
    h2.receive(&data(1, &[0; 16383], false)).unwrap();
    h2.take_output();
    // Stream 1 has taken its whole window, and the connection's too, since nothing was polled.
    h2.receive(&data(1, &[0], false)).unwrap_err();
    let mut h2 = Connection::new(Config { stream_window: 65535, connection_window: 1 << 20, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.receive(&peer_head()).unwrap();
    for _ in 0..3 {
        h2.receive(&data(1, &[0; 16384], false)).unwrap();
    }
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::FLOW_CONTROL_ERROR.0));
    assert!(h2.is_open());
}

fn peer_head() -> Vec<u8> {
    Peer::new().headers(1, &[(":status", "200")], false)
}

#[test]
fn gives_window_back_only_as_the_caller_takes_data() {
    let mut h2 = Connection::new(Config { stream_window: 65536, connection_window: 1 << 20, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.receive(&peer_head()).unwrap();
    h2.take_output();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    // Nothing was taken, so nothing is given back, and a slow reader stops the server.
    assert!(!has_frame(&h2.take_output(), frame::WINDOW_UPDATE));
    assert_eq!(h2.poll(1).unwrap().data.len(), 32768);
    let sent = frames(&h2.take_output());
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.kind, sent[0].0.stream), (frame::WINDOW_UPDATE, 1));
    assert_eq!(frame::window_update(&sent[0].1).unwrap(), 32768);
}

#[test]
fn held_data_gives_window_back_only_as_the_caller_uses_it() {
    let mut h2 = Connection::new(Config { stream_window: 65536, connection_window: 65536, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.receive(&peer_head()).unwrap();
    h2.take_output();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    // Taken but not used: the windows stay spent, as if the data were still unread.
    assert_eq!(h2.poll_held(1).unwrap().data.len(), 32768);
    assert!(!has_frame(&h2.take_output(), frame::WINDOW_UPDATE));
    h2.consume(1, 16384);
    assert!(!has_frame(&h2.take_output(), frame::WINDOW_UPDATE));
    h2.consume(1, 16384);
    let sent = frames(&h2.take_output());
    let updates: Vec<(u32, u32)> = sent.iter().map(|(header, payload)| (header.stream, frame::window_update(payload).unwrap())).collect();
    assert_eq!(updates, vec![(0, 32768), (1, 32768)]);
    // What is used after the stream is gone gives the connection's window back.
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    assert_eq!(h2.poll_held(1).unwrap().data.len(), 32768);
    h2.release(1);
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::CANCEL.0));
    h2.consume(1, 32768);
    let sent = frames(&h2.take_output());
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.kind, sent[0].0.stream), (frame::WINDOW_UPDATE, 0));
    assert_eq!(frame::window_update(&sent[0].1).unwrap(), 32768);
}

#[test]
fn gives_back_no_more_than_came() {
    let mut h2 = Connection::new(Config { stream_window: 65536, connection_window: 65536, ..Config::default() });
    h2.receive(&settings(&[])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.receive(&peer_head()).unwrap();
    h2.take_output();
    // Nothing came, so a caller that gives back what it never took gives the peer no window.
    h2.consume(1, 1 << 30);
    assert!(!has_frame(&h2.take_output(), frame::WINDOW_UPDATE));
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    h2.receive(&data(1, &[0; 16384], false)).unwrap();
    assert_eq!(h2.poll_held(1).unwrap().data.len(), 32768);
    h2.consume(1, 1 << 30);
    let sent = frames(&h2.take_output());
    let updates: Vec<(u32, u32)> = sent.iter().map(|(header, payload)| (header.stream, frame::window_update(payload).unwrap())).collect();
    assert_eq!(updates, vec![(0, 32768), (1, 32768)]);
    h2.consume(1, 1 << 30);
    assert!(!has_frame(&h2.take_output(), frame::WINDOW_UPDATE));
}

#[test]
fn sends_a_body_as_the_windows_allow() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[(SETTINGS_INITIAL_WINDOW_SIZE, 10)])).unwrap();
    let id = h2.open_stream(&get(), false).unwrap();
    h2.take_output();
    let body = [7u8; 25];
    assert_eq!(h2.send_data(id, &body, true).unwrap(), 10);
    assert_eq!(h2.send_window(id).unwrap(), 0);
    assert_eq!(h2.send_data(id, &body[10..], true).unwrap(), 0);
    h2.receive(&raw(4, frame::WINDOW_UPDATE, 0, id, &[0, 0, 0, 100])).unwrap();
    assert_eq!(h2.send_data(id, &body[10..], true).unwrap(), 15);
    let sent = frames(&h2.take_output());
    assert_eq!(sent.len(), 2);
    assert_eq!((sent[0].0.length, sent[0].0.flags), (10, 0));
    assert_eq!((sent[1].0.length, sent[1].0.flags), (15, frame::END_STREAM));
    assert!(h2.send_data(id, b"more", true).is_err());
}

// ---- Malformed responses, which reset their stream and leave the connection

fn malformed(fields: &[(&str, &str)], then: &[u8]) -> H2Error {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, fields, then.is_empty());
    bytes.extend_from_slice(then);
    h2.receive(&bytes).unwrap();
    let error = h2.poll(1).unwrap_err();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::PROTOCOL_ERROR.0));
    assert!(h2.is_open());
    error
}

#[test]
fn refuses_malformed_heads() {
    for fields in [
        vec![("content-type", "text/plain")],
        vec![(":status", "200"), (":status", "200")],
        vec![(":status", "20")],
        vec![(":status", "600")],
        vec![(":status", "101")],
        vec![(":status", "200"), (":path", "/")],
        vec![(":status", "200"), ("Content-Type", "text/plain")],
        vec![(":status", "200"), ("connection", "close")],
        vec![(":status", "200"), ("transfer-encoding", "chunked")],
        vec![(":status", "200"), ("x", " padded")],
        vec![(":status", "200"), ("x", "a\0b")],
        vec![(":status", "200"), ("content-length", "1"), ("content-length", "2")],
        vec![(":status", "200"), ("content-length", "-1")],
        vec![("x", "y"), (":status", "200")],
    ] {
        assert!(matches!(malformed(&fields, &[]), H2Error::Malformed(_)), "{:?}", fields);
    }
}

#[test]
fn refuses_data_that_disagrees_with_content_length() {
    let short = data(1, b"abc", true);
    assert!(matches!(malformed(&[(":status", "200"), ("content-length", "4")], &short), H2Error::Malformed(_)));
    let long = data(1, b"abcde", true);
    assert!(matches!(malformed(&[(":status", "200"), ("content-length", "4")], &long), H2Error::Malformed(_)));
    let mut bytes = data(1, b"ab", false);
    bytes.extend_from_slice(&data(1, b"ab", true));
    let (mut h2, mut peer) = open();
    let mut all = peer.headers(1, &[(":status", "200"), ("content-length", "4")], false);
    all.extend_from_slice(&bytes);
    h2.receive(&all).unwrap();
    assert_eq!(h2.poll(1).unwrap().data, b"abab");
    let body = data(1, b"x", true);
    assert!(matches!(malformed(&[(":status", "204")], &body), H2Error::Malformed(_)));
}

#[test]
fn takes_content_length_without_data_for_head() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    let mut fields = get();
    fields[0] = Field::new(":method", "HEAD");
    let id = h2.open_stream(&fields, true).unwrap();
    h2.receive(&Peer::new().headers(id, &[(":status", "200"), ("content-length", "1000")], true)).unwrap();
    let progress = h2.poll(id).unwrap();
    assert!(progress.ended && progress.data.is_empty());
}

#[test]
fn refuses_trailers_that_do_not_end_the_stream_and_interim_heads_that_do() {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&peer.headers(1, &[("x", "y")], false));
    h2.receive(&bytes).unwrap();
    assert!(matches!(h2.poll(1), Err(H2Error::Malformed(_))));
    assert!(matches!(malformed(&[(":status", "103")], &[]), H2Error::Malformed(_)));
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&peer.headers(1, &[(":status", "200")], true));
    h2.receive(&bytes).unwrap();
    assert!(matches!(h2.poll(1), Err(H2Error::Malformed(_))));
}

// ---- Streams that end without a response

#[test]
fn reads_goaway_and_refused_streams() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    for _ in 0..3 {
        h2.open_stream(&get(), true).unwrap();
    }
    h2.receive(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 7])).unwrap();
    assert_eq!(h2.poll(1).unwrap_err(), H2Error::Refused);
    h2.receive(&raw(8, frame::GOAWAY, 0, 0, &[0, 0, 0, 3, 0, 0, 0, 0])).unwrap();
    assert!(h2.poll(3).is_ok());
    assert_eq!(h2.poll(5).unwrap_err(), H2Error::Refused);
    assert!(!h2.can_open_stream());
    assert_eq!(h2.open_stream(&get(), true).unwrap_err(), H2Error::Closed);
    h2.receive(&raw(4, frame::RST_STREAM, 0, 3, &[0, 0, 0, 2])).unwrap();
    assert_eq!(h2.poll(3).unwrap_err(), H2Error::Reset(ErrorCode::INTERNAL_ERROR));
}

#[test]
fn gives_what_came_before_a_reset_and_then_the_error() {
    let (mut h2, mut peer) = open();
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&data(1, b"half", false));
    bytes.extend_from_slice(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 2]));
    // One more frame on the stream, which is answered, and takes nothing from the caller.
    bytes.extend_from_slice(&data(1, b"late", false));
    h2.receive(&bytes).unwrap();
    assert!(h2.has_progress(1));
    let progress = h2.poll(1).unwrap();
    assert_eq!((progress.head.unwrap().status, progress.data.as_slice(), progress.ended), (200, &b"half"[..], false));
    assert!(h2.has_progress(1));
    for _ in 0..2 {
        assert_eq!(h2.poll(1).unwrap_err(), H2Error::Reset(ErrorCode::INTERNAL_ERROR));
    }
    assert!(h2.is_open());

    // A whole response that a reset follows while the request's body is still to go isn't given as ended.
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    let id = h2.open_stream(&get(), false).unwrap();
    let mut bytes = Peer::new().headers(id, &[(":status", "200")], false);
    bytes.extend_from_slice(&data(id, b"whole", true));
    bytes.extend_from_slice(&raw(4, frame::RST_STREAM, 0, id, &[0, 0, 0, 2]));
    h2.receive(&bytes).unwrap();
    let progress = h2.poll(id).unwrap();
    assert_eq!((progress.data.as_slice(), progress.ended), (&b"whole"[..], false));
    assert_eq!(h2.poll(id).unwrap_err(), H2Error::Reset(ErrorCode::INTERNAL_ERROR));
}

#[test]
fn gives_what_came_before_the_connection_failed_and_then_the_error() {
    // The peer's GOAWAY with an error, and a frame that breaks the protocol.
    for last in [raw(8, frame::GOAWAY, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 2]), raw(4, frame::RST_STREAM, 0, 0, &[0, 0, 0, 2])] {
        let (mut h2, mut peer) = open();
        let mut bytes = peer.headers(1, &[(":status", "200")], false);
        bytes.extend_from_slice(&data(1, b"half", false));
        bytes.extend_from_slice(&last);
        let _ = h2.receive(&bytes);
        let failure = h2.failure().unwrap().clone();
        let progress = h2.poll(1).unwrap();
        assert_eq!((progress.head.unwrap().status, progress.data.as_slice(), progress.ended), (200, &b"half"[..], false));
        assert_eq!(h2.poll(1).unwrap_err(), failure);
    }
}

#[test]
fn a_refused_or_malformed_response_is_an_error_at_once() {
    let ends: [(Vec<u8>, H2Error); 3] = [
        (raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 7]), H2Error::Refused),
        (raw(8, frame::GOAWAY, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 0]), H2Error::Refused),
        (data(1, b"more", false), H2Error::Malformed("more DATA than content-length")),
    ];
    for (end, error) in ends {
        let (mut h2, mut peer) = open();
        let mut bytes = peer.headers(1, &[(":status", "200"), ("content-length", "4")], false);
        bytes.extend_from_slice(&data(1, b"half", false));
        bytes.extend_from_slice(&end);
        h2.receive(&bytes).unwrap();
        assert_eq!(h2.poll(1).unwrap_err(), error);
    }
}

/// The increments of the WINDOW_UPDATEs for the connection in `h2`'s output, which has none for a stream.
fn connection_updates(h2: &mut Connection) -> Vec<u32> {
    let sent = frames(&h2.take_output());
    let updates = sent.iter().filter(|(header, _)| header.kind == frame::WINDOW_UPDATE);
    updates
        .map(|(header, payload)| {
            assert_eq!(header.stream, 0);
            frame::window_update(payload).unwrap()
        })
        .collect()
}

#[test]
fn a_reset_streams_data_gives_the_connections_window_back_once() {
    // How the caller lets go of the data that came before the reset: it takes it by `poll`, takes it by `poll_held`
    // and uses it, releases the stream with what it took held, or releases it with nothing taken.
    for way in 0..4 {
        let mut h2 = Connection::new(Config { stream_window: 65536, connection_window: 65536, ..Config::default() });
        h2.receive(&settings(&[])).unwrap();
        h2.open_stream(&get(), true).unwrap();
        let other = h2.open_stream(&get(), true).unwrap();
        h2.take_output();
        let mut peer = Peer::new();
        let mut bytes = peer.headers(1, &[(":status", "200")], false);
        bytes.extend_from_slice(&peer.headers(other, &[(":status", "200")], false));
        // The other stream's data is held too, so that bytes given back twice would be taken from what it holds.
        bytes.extend_from_slice(&data(other, &[0; 16384], false));
        bytes.extend_from_slice(&data(1, &[0; 16384], false));
        bytes.extend_from_slice(&data(1, &[0; 16384], false));
        bytes.extend_from_slice(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 2]));
        h2.receive(&bytes).unwrap();
        // The caller has taken nothing, so the window stays spent.
        assert_eq!(connection_updates(&mut h2), Vec::<u32>::new());
        match way {
            0 => assert_eq!(h2.poll(1).unwrap().data.len(), 32768),
            1 | 2 => {
                assert_eq!(h2.poll_held(1).unwrap().data.len(), 32768);
                assert_eq!(connection_updates(&mut h2), Vec::<u32>::new());
                if way == 2 {
                    h2.release(1);
                    assert_eq!(connection_updates(&mut h2), Vec::<u32>::new());
                }
                h2.consume(1, 32768);
            }
            _ => h2.release(1),
        }
        assert_eq!(connection_updates(&mut h2), vec![32768], "way {}", way);
        // Nothing is given back again: the other stream's 16,384 bytes are then all that waits, short of the half window
        // at which an update goes, which a second giving back would reach.
        h2.release(1);
        assert_eq!(connection_updates(&mut h2), Vec::<u32>::new());
        assert_eq!(h2.poll_held(other).unwrap().data.len(), 16384);
        h2.receive(&data(other, &[0; 16384], false)).unwrap();
        h2.consume(other, 16384);
        assert_eq!(connection_updates(&mut h2), Vec::<u32>::new());
    }
}

#[test]
fn refuses_data_and_headers_after_the_end_of_the_response() {
    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "200")], true)).unwrap();
    h2.receive(&data(1, b"late", false)).unwrap();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::STREAM_CLOSED.0));
    assert!(matches!(h2.poll(1), Err(H2Error::ResetHere(ErrorCode::STREAM_CLOSED, _))));
    assert!(h2.is_open());

    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "200")], true)).unwrap();
    h2.receive(&peer.headers(1, &[("x-late", "yes")], true)).unwrap();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::STREAM_CLOSED.0));
    assert!(matches!(h2.poll(1), Err(H2Error::ResetHere(ErrorCode::STREAM_CLOSED, _))));
}

#[test]
fn answers_frames_after_the_peers_reset_with_stream_closed() {
    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "200")], false)).unwrap();
    h2.receive(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 8])).unwrap();
    h2.take_output();
    h2.receive(&raw(4, frame::WINDOW_UPDATE, 0, 1, &[0, 0, 0, 1])).unwrap();
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::STREAM_CLOSED.0));
    assert!(h2.poll(1).unwrap().head.is_some());
    assert_eq!(h2.poll(1).unwrap_err(), H2Error::Reset(ErrorCode::CANCEL));
    // Once this side has reset the stream, what comes on it is ignored, and RST_STREAM is never answered (5.4.2).
    h2.receive(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 8])).unwrap();
    h2.receive(&data(1, b"later", false)).unwrap();
    assert!(!has_frame(&h2.take_output(), frame::RST_STREAM));
    assert!(h2.is_open());
}

#[test]
fn keeps_a_whole_response_that_a_late_reset_follows() {
    let (mut h2, mut peer) = open();
    h2.receive(&peer.headers(1, &[(":status", "200")], false)).unwrap();
    h2.receive(&data(1, b"body", true)).unwrap();
    // Both sides have ended the stream; WINDOW_UPDATE and RST_STREAM that were on the way are ignored (5.1).
    h2.receive(&raw(4, frame::WINDOW_UPDATE, 0, 1, &[0, 0, 0, 1])).unwrap();
    h2.receive(&raw(4, frame::RST_STREAM, 0, 1, &[0, 0, 0, 8])).unwrap();
    let progress = h2.poll(1).unwrap();
    assert_eq!((progress.data.as_slice(), progress.ended), (&b"body"[..], true));
    assert!(!has_frame(&h2.take_output(), frame::RST_STREAM));
}

#[test]
fn holds_a_closed_stream_until_it_is_released() {
    let (mut h2, mut peer) = open();
    let reset = h2.open_stream(&get(), true).unwrap();
    assert_eq!((h2.active_streams(), h2.held_streams()), (2, 2));
    // One stream ends and the other is reset by the server: neither is open, and both are kept until released.
    h2.receive(&peer.headers(1, &[(":status", "200")], true)).unwrap();
    h2.receive(&raw(4, frame::RST_STREAM, 0, reset, &[0, 0, 0, 2])).unwrap();
    assert_eq!((h2.active_streams(), h2.held_streams()), (0, 2));
    h2.release(1);
    assert_eq!(h2.held_streams(), 1);
    h2.release(reset);
    assert_eq!(h2.held_streams(), 0);
}

#[test]
fn takes_no_error_after_the_response_as_the_end_of_the_request() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[])).unwrap();
    let id = h2.open_stream(&get(), false).unwrap();
    let mut peer = Peer::new();
    h2.receive(&peer.headers(id, &[(":status", "200")], true)).unwrap();
    h2.receive(&raw(4, frame::RST_STREAM, 0, id, &[0, 0, 0, 0])).unwrap();
    assert!(h2.poll(id).unwrap().ended);
    assert!(matches!(h2.send_data(id, b"body", true), Err(H2Error::Request(_))));
    assert_eq!(h2.active_streams(), 0);
}

#[test]
fn keeps_to_the_peers_stream_limit() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[(SETTINGS_MAX_CONCURRENT_STREAMS, 2)])).unwrap();
    h2.open_stream(&get(), true).unwrap();
    h2.open_stream(&get(), true).unwrap();
    assert!(!h2.can_open_stream());
    h2.receive(&Peer::new().headers(1, &[(":status", "200")], true)).unwrap();
    assert!(h2.can_open_stream());
    assert_eq!(h2.open_stream(&get(), true).unwrap(), 5);
}

#[test]
fn ignores_frames_for_streams_it_has_forgotten() {
    let (mut h2, mut peer) = open();
    h2.reset(1, ErrorCode::CANCEL);
    assert_eq!(rst_code(&h2.take_output(), 1), Some(ErrorCode::CANCEL.0));
    let mut bytes = peer.headers(1, &[(":status", "200")], false);
    bytes.extend_from_slice(&data(1, &[0; 1000], true));
    h2.receive(&bytes).unwrap();
    assert!(h2.is_open());
    assert_eq!(h2.poll(1).unwrap_err(), H2Error::UnknownStream);
}

#[test]
fn refuses_requests_it_should_not_send() {
    let mut h2 = Connection::new(Config::default());
    h2.receive(&settings(&[(SETTINGS_MAX_HEADER_LIST_SIZE, 300)])).unwrap();
    let mut fields = get();
    fields.push(Field::new("x-long", &"y".repeat(100)));
    assert!(matches!(h2.open_stream(&fields, true), Err(H2Error::Request(_))));
    let bad = vec![Field::new(":method", "GET"), Field::new(":path", "/")];
    assert!(matches!(h2.open_stream(&bad, true), Err(H2Error::Request(_))));
    let mut upper = get();
    upper.push(Field::new("X-Upper", "y"));
    assert!(matches!(h2.open_stream(&upper, true), Err(H2Error::Request(_))));
    let mut keep = get();
    keep.push(Field::new("connection", "keep-alive"));
    assert!(matches!(h2.open_stream(&keep, true), Err(H2Error::Request(_))));
}
