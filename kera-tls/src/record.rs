//! The record layer (RFC 8446, 5): framing records, protecting them once there are keys, and reassembling handshake
//! messages.
//!
//! `RecordLayer` does no IO: it is given the bytes that arrived and gives the bytes to send, so the server's state
//! machine feeds it as bytes come. `Records` puts it over a stream that blocks, for the client and `accept`.

use std::io::{Read, Write};

use crate::cipher::{Protection, MAX_CIPHERTEXT, MAX_PLAINTEXT};
use crate::error::{TlsError, BAD_RECORD_MAC, CLOSE_NOTIFY, DECODE_ERROR, RECORD_OVERFLOW, UNEXPECTED_MESSAGE, USER_CANCELED};

pub(crate) const CHANGE_CIPHER_SPEC: u8 = 20;
pub(crate) const ALERT: u8 = 21;
pub(crate) const HANDSHAKE: u8 = 22;
pub(crate) const APPLICATION_DATA: u8 = 23;

/// The largest handshake message that the client accepts. A Certificate message of a long chain is the largest in
/// practice, at some kilobytes.
pub(crate) const MAX_HANDSHAKE_MESSAGE: usize = 1 << 18;

/// One record, as received and, if protected, opened.
pub(crate) struct Record {
    pub(crate) content_type: u8,
    pub(crate) content: Vec<u8>,
}

/// The record layer of one connection, with no stream under it.
pub(crate) struct RecordLayer {
    pub(crate) read: Option<Protection>,
    pub(crate) write: Option<Protection>,
    /// Bytes received and not yet taken as whole records: at most one record and what came after it.
    incoming: Vec<u8>,
    /// Handshake bytes received and not yet taken as whole messages.
    handshake: Vec<u8>,
    /// The largest handshake message accepted.
    max_handshake: usize,
    /// Whether the first record has gone, after which every record says TLS 1.2. A server's first does too.
    sent_first_record: bool,
    /// How many more bytes of protected records may fail to open and be dropped, as a server does with early data
    /// that it hasn't accepted (RFC 8446, 4.2.10); zero unless a server allows it, and zero again once one opens.
    skip_budget: usize,
}

/// The error for an alert that came unprotected once the read keys were there. A peer that failed before it had its
/// keys may send one, but so may anyone on the path, so it ends the connection as an error whatever it says: a
/// close_notify that was believed would pass data that was cut for whole. What a fatal one says goes into the error.
fn unprotected_alert(body: &[u8]) -> TlsError {
    match body {
        [_, alert] if *alert != CLOSE_NOTIFY && *alert != USER_CANCELED => TlsError::AlertReceived(*alert),
        _ => TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected alert after the keys changed"),
    }
}

impl RecordLayer {
    /// A client's layer, whose first record says TLS 1.0.
    pub(crate) fn new() -> RecordLayer {
        RecordLayer {
            read: None,
            write: None,
            incoming: Vec::new(),
            handshake: Vec::new(),
            max_handshake: MAX_HANDSHAKE_MESSAGE,
            sent_first_record: false,
            skip_budget: 0,
        }
    }

    /// A server's layer, whose records all say TLS 1.2 and which takes handshake messages of at most
    /// `max_handshake` bytes.
    pub(crate) fn for_server(max_handshake: usize) -> RecordLayer {
        RecordLayer { max_handshake, sent_first_record: true, ..RecordLayer::new() }
    }

    /// Lets protected records that fail to open be dropped, up to `bytes` of them, until one opens.
    pub(crate) fn skip_unopened(&mut self, bytes: usize) {
        self.skip_budget = bytes;
    }

    /// Takes bytes that arrived.
    pub(crate) fn receive(&mut self, bytes: &[u8]) {
        self.incoming.extend_from_slice(bytes);
    }

    /// How many more bytes the next record needs before it is whole, so that a reader that blocks asks for no more
    /// than that.
    pub(crate) fn wanted(&self) -> usize {
        if self.incoming.len() < 5 {
            return 5 - self.incoming.len();
        }
        let length = (self.incoming[3] as usize) << 8 | self.incoming[4] as usize;
        (5 + length).saturating_sub(self.incoming.len())
    }

    /// Whether bytes of a record that isn't whole are waiting.
    pub(crate) fn has_incoming(&self) -> bool {
        !self.incoming.is_empty()
    }

    /// The next whole record in the bytes received, opened if the read direction is protected; an alert that isn't
    /// protected then is an error. `Ok(None)` until
    /// one is whole. A header is checked as soon as it has come, so a record that is too long is refused before its
    /// body is waited for.
    pub(crate) fn next_record(&mut self) -> Result<Option<Record>, TlsError> {
        loop {
            if self.incoming.len() < 5 {
                return Ok(None);
            }
            let content_type = self.incoming[0];
            let length = (self.incoming[3] as usize) << 8 | self.incoming[4] as usize;
            if self.incoming[1] != 0x03 {
                return Err(TlsError::protocol(DECODE_ERROR, "a record's version is not TLS's"));
            }
            let limit = if self.read.is_some() && content_type == APPLICATION_DATA { MAX_CIPHERTEXT } else { MAX_PLAINTEXT };
            if length > limit {
                return Err(TlsError::protocol(RECORD_OVERFLOW, "a record is longer than TLS allows"));
            }
            if self.incoming.len() < 5 + length {
                return Ok(None);
            }
            let record: Vec<u8> = self.incoming.drain(..5 + length).collect();
            let (header, body) = record.split_at(5);
            if content_type == CHANGE_CIPHER_SPEC || content_type == ALERT && self.read.is_none() {
                return Ok(Some(Record { content_type, content: body.to_vec() }));
            }
            let skip_budget = self.skip_budget;
            match &mut self.read {
                None => {
                    if content_type != HANDSHAKE {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected record that isn't a handshake"));
                    }
                    if body.is_empty() {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an empty handshake record"));
                    }
                    return Ok(Some(Record { content_type, content: body.to_vec() }));
                }
                Some(protection) => {
                    if content_type == ALERT {
                        return Err(unprotected_alert(body));
                    }
                    if content_type != APPLICATION_DATA {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected record after the keys changed"));
                    }
                    let (inner_type, content) = match protection.open(header, body) {
                        Ok(opened) => opened,
                        Err(TlsError::Protocol { alert: BAD_RECORD_MAC, .. }) if body.len() <= skip_budget => {
                            self.skip_budget -= body.len();
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    self.skip_budget = 0;
                    if inner_type == HANDSHAKE && content.is_empty() || inner_type == ALERT && content.is_empty() {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an empty handshake or alert record"));
                    }
                    return Ok(Some(Record { content_type: inner_type, content }));
                }
            }
        }
    }

    /// Appends `content` to `out` in records of at most 2^14 bytes, protected if the write direction is.
    pub(crate) fn seal(&mut self, content_type: u8, content: &[u8], out: &mut Vec<u8>) -> Result<(), TlsError> {
        let mut chunks: Vec<&[u8]> = content.chunks(MAX_PLAINTEXT).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        for chunk in chunks {
            match &mut self.write {
                Some(protection) => out.extend_from_slice(&protection.seal(content_type, chunk)?),
                None => {
                    // A client's first ClientHello says TLS 1.0 in its record, as RFC 8446 (5.1) allows for
                    // middleboxes, and every other record, a second ClientHello too, says TLS 1.2.
                    let version = if self.sent_first_record { 0x03 } else { 0x01 };
                    out.extend_from_slice(&[content_type, 0x03, version, (chunk.len() >> 8) as u8, chunk.len() as u8]);
                    out.extend_from_slice(chunk);
                }
            }
        }
        self.sent_first_record = true;
        Ok(())
    }

    /// Takes handshake bytes from a record.
    pub(crate) fn add_handshake(&mut self, content: &[u8]) -> Result<(), TlsError> {
        if self.handshake.len() + content.len() > self.max_handshake + 4 {
            return Err(TlsError::protocol(DECODE_ERROR, "a handshake message is too long"));
        }
        self.handshake.extend_from_slice(content);
        Ok(())
    }

    /// The next whole handshake message in the bytes received, with its header, if there is one.
    pub(crate) fn take_handshake(&mut self) -> Result<Option<Vec<u8>>, TlsError> {
        if self.handshake.len() < 4 {
            return Ok(None);
        }
        let length = (self.handshake[1] as usize) << 16 | (self.handshake[2] as usize) << 8 | self.handshake[3] as usize;
        if length > self.max_handshake {
            return Err(TlsError::protocol(DECODE_ERROR, "a handshake message is too long"));
        }
        if self.handshake.len() < 4 + length {
            return Ok(None);
        }
        Ok(Some(self.handshake.drain(..4 + length).collect()))
    }

    /// Whether handshake bytes are waiting, which must not be so when the keys change (RFC 8446, 5.1).
    pub(crate) fn has_partial_handshake(&self) -> bool {
        !self.handshake.is_empty()
    }
}

/// A ChangeCipherSpec record, unprotected, as middlebox compatibility mode asks (RFC 8446, D.4).
pub(crate) const CHANGE_CIPHER_SPEC_RECORD: [u8; 6] = [CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01];

/// A record layer over a stream that blocks, or that says `WouldBlock` when it has no bytes yet.
pub(crate) struct Records<S> {
    pub(crate) stream: S,
    pub(crate) layer: RecordLayer,
    /// Whether the last read stopped because the stream had no bytes yet (`WouldBlock`), with what came of the record
    /// kept in the layer, so that a read after the handshake may go on from it.
    pub(crate) stalled: bool,
}

fn io_error(error: std::io::Error) -> TlsError {
    TlsError::Io(format!("{}", error))
}

impl<S: Read + Write> Records<S> {
    pub(crate) fn new(stream: S) -> Records<S> {
        Records { stream, layer: RecordLayer::new(), stalled: false }
    }

    /// Whether part of a record has come and the rest hasn't.
    pub(crate) fn is_mid_record(&self) -> bool {
        self.layer.has_incoming()
    }

    /// The next record, opened if the read direction is protected. `Ok(None)` if the stream ends between records.
    ///
    /// It reads no more than the record needs, so nothing after it is taken from the stream. A stream that has no
    /// bytes yet, by `WouldBlock`, sets `stalled`, and what came of the record stays in the layer.
    pub(crate) fn read_record(&mut self) -> Result<Option<Record>, TlsError> {
        let mut buffer = [0u8; 4096];
        self.stalled = false;
        loop {
            if let Some(record) = self.layer.next_record()? {
                return Ok(Some(record));
            }
            let wanted = self.layer.wanted().min(buffer.len());
            let read = match self.stream.read(&mut buffer[..wanted]) {
                Ok(read) => read,
                Err(error) => {
                    self.stalled = error.kind() == std::io::ErrorKind::WouldBlock;
                    return Err(io_error(error));
                }
            };
            if read == 0 {
                if !self.layer.has_incoming() {
                    return Ok(None);
                }
                return Err(TlsError::Io("the stream ended in the middle of a TLS record".to_string()));
            }
            self.layer.receive(&buffer[..read]);
        }
    }

    /// Sends `content` in records of at most 2^14 bytes, protected if the write direction is.
    pub(crate) fn write_records(&mut self, content_type: u8, content: &[u8]) -> Result<(), TlsError> {
        let mut out = Vec::with_capacity(content.len() + 32);
        self.layer.seal(content_type, content, &mut out)?;
        self.stream.write_all(&out).map_err(io_error)?;
        self.stream.flush().map_err(io_error)
    }

    /// Sends a ChangeCipherSpec record, unprotected.
    pub(crate) fn write_change_cipher_spec(&mut self) -> Result<(), TlsError> {
        self.stream.write_all(&CHANGE_CIPHER_SPEC_RECORD).map_err(io_error)?;
        self.stream.flush().map_err(io_error)
    }

    pub(crate) fn add_handshake(&mut self, content: &[u8]) -> Result<(), TlsError> {
        self.layer.add_handshake(content)
    }

    pub(crate) fn take_handshake(&mut self) -> Result<Option<Vec<u8>>, TlsError> {
        self.layer.take_handshake()
    }

    pub(crate) fn has_partial_handshake(&self) -> bool {
        self.layer.has_partial_handshake()
    }
}
