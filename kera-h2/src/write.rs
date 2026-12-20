//! Frames as this side writes them (RFC 9113, 6). Only the program's own data reaches these, so they are dialect
//! code; `Connection` keeps each payload within the peer's `SETTINGS_MAX_FRAME_SIZE`, and so does a test that
//! plays a server with them.

use crate::frame::{CONTINUATION, DATA, END_HEADERS, END_STREAM, GOAWAY, HEADERS, PING, RST_STREAM, SETTINGS, WINDOW_UPDATE};

/// A frame header (4.1). The length is cut to 24 bits and the stream to 31, which the callers never exceed.
pub fn header(out: &mut Vec<u8>, length: usize, kind: u8, flags: u8, stream: u32) {
    let length = length as u32;
    out.push((length >> 16) as u8);
    out.push((length >> 8) as u8);
    out.push(length as u8);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&(stream & 0x7fff_ffff).to_be_bytes());
}

/// SETTINGS with `entries`, or an acknowledgement, which has none (6.5).
pub fn settings(out: &mut Vec<u8>, ack: bool, entries: &[(u16, u32)]) {
    header(out, entries.len() * 6, SETTINGS, if ack { 0x1 } else { 0 }, 0);
    for &(id, value) in entries {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// WINDOW_UPDATE for `stream`, or for the connection if it is 0 (6.9).
pub fn window_update(out: &mut Vec<u8>, stream: u32, increment: u32) {
    header(out, 4, WINDOW_UPDATE, 0, stream);
    out.extend_from_slice(&(increment & 0x7fff_ffff).to_be_bytes());
}

/// PING, or its acknowledgement, with eight bytes of opaque data (6.7).
pub fn ping(out: &mut Vec<u8>, ack: bool, opaque: &[u8]) {
    header(out, 8, PING, if ack { 0x1 } else { 0 }, 0);
    let mut data = [0u8; 8];
    let count = opaque.len().min(8);
    data[..count].copy_from_slice(&opaque[..count]);
    out.extend_from_slice(&data);
}

/// RST_STREAM (6.4).
pub fn rst_stream(out: &mut Vec<u8>, stream: u32, code: u32) {
    header(out, 4, RST_STREAM, 0, stream);
    out.extend_from_slice(&code.to_be_bytes());
}

/// GOAWAY (6.8), with debug data, which may be empty.
pub fn goaway(out: &mut Vec<u8>, last_stream: u32, code: u32, debug: &[u8]) {
    header(out, 8 + debug.len(), GOAWAY, 0, 0);
    out.extend_from_slice(&(last_stream & 0x7fff_ffff).to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(debug);
}

/// One DATA frame (6.1), without padding. `data` must fit the peer's frame size.
pub fn data(out: &mut Vec<u8>, stream: u32, data: &[u8], end_stream: bool) {
    header(out, data.len(), DATA, if end_stream { END_STREAM } else { 0 }, stream);
    out.extend_from_slice(data);
}

/// A field block in HEADERS and as many CONTINUATION frames as `max_frame_size` needs (6.2, 6.10), the last with
/// END_HEADERS.
pub fn headers(out: &mut Vec<u8>, stream: u32, block: &[u8], end_stream: bool, max_frame_size: usize) {
    let size = max_frame_size.max(1);
    let mut rest = block;
    let mut first = true;
    loop {
        let count = rest.len().min(size);
        let (part, tail) = rest.split_at(count);
        let mut flags = if tail.is_empty() { END_HEADERS } else { 0 };
        if first && end_stream {
            flags |= END_STREAM;
        }
        header(out, part.len(), if first { HEADERS } else { CONTINUATION }, flags, stream);
        out.extend_from_slice(part);
        rest = tail;
        first = false;
        if rest.is_empty() {
            return;
        }
    }
}
