//! The record layer (RFC 8446, 5): framing records on the stream, protecting them once there are keys, and
//! reassembling handshake messages.

use std::io::{Read, Write};

use crate::cipher::{Protection, MAX_CIPHERTEXT, MAX_PLAINTEXT};
use crate::error::{TlsError, DECODE_ERROR, RECORD_OVERFLOW, UNEXPECTED_MESSAGE};

pub(crate) const CHANGE_CIPHER_SPEC: u8 = 20;
pub(crate) const ALERT: u8 = 21;
pub(crate) const HANDSHAKE: u8 = 22;
pub(crate) const APPLICATION_DATA: u8 = 23;

/// The largest handshake message that is accepted. A Certificate message of a long chain is the largest in practice,
/// at some kilobytes.
pub(crate) const MAX_HANDSHAKE_MESSAGE: usize = 1 << 18;

/// One record, as received and, if protected, opened.
pub(crate) struct Record {
    pub(crate) content_type: u8,
    pub(crate) content: Vec<u8>,
}

pub(crate) struct Records<S> {
    pub(crate) stream: S,
    pub(crate) read: Option<Protection>,
    pub(crate) write: Option<Protection>,
    incoming: Vec<u8>,
    /// Handshake bytes received and not yet taken as whole messages.
    handshake: Vec<u8>,
    /// Whether the first ClientHello has gone, after which every record says TLS 1.2.
    sent_first_record: bool,
    /// Whether the last read stopped because the stream had no bytes yet (`WouldBlock`), with what came of the record
    /// kept in `incoming`, so that a read after the handshake may go on from it.
    pub(crate) stalled: bool,
}

fn io_error(error: std::io::Error) -> TlsError {
    TlsError::Io(format!("{}", error))
}

impl<S: Read + Write> Records<S> {
    pub(crate) fn new(stream: S) -> Records<S> {
        Records { stream, read: None, write: None, incoming: Vec::new(), handshake: Vec::new(), sent_first_record: false, stalled: false }
    }

    /// Whether part of a record has come and the rest hasn't.
    pub(crate) fn is_mid_record(&self) -> bool {
        !self.incoming.is_empty()
    }

    /// Reads until `incoming` holds `count` bytes. `Ok(false)` if the stream ends before any byte of a record. A
    /// stream that has no bytes yet, by `WouldBlock`, sets `stalled` and keeps what came.
    fn fill(&mut self, count: usize) -> Result<bool, TlsError> {
        let mut buffer = [0u8; 4096];
        self.stalled = false;
        while self.incoming.len() < count {
            let wanted = (count - self.incoming.len()).min(buffer.len());
            let read = match self.stream.read(&mut buffer[..wanted]) {
                Ok(read) => read,
                Err(error) => {
                    self.stalled = error.kind() == std::io::ErrorKind::WouldBlock;
                    return Err(io_error(error));
                }
            };
            if read == 0 {
                if self.incoming.is_empty() {
                    return Ok(false);
                }
                return Err(TlsError::Io("the stream ended in the middle of a TLS record".to_string()));
            }
            self.incoming.extend_from_slice(&buffer[..read]);
        }
        Ok(true)
    }

    /// The next record, opened if the read direction is protected. `Ok(None)` if the stream ends between records.
    pub(crate) fn read_record(&mut self) -> Result<Option<Record>, TlsError> {
        if !self.fill(5)? {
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
        if !self.fill(5 + length)? {
            return Err(TlsError::Io("the stream ended in the middle of a TLS record".to_string()));
        }
        let record: Vec<u8> = self.incoming.drain(..5 + length).collect();
        let (header, body) = record.split_at(5);
        if content_type == CHANGE_CIPHER_SPEC || content_type == ALERT && self.read.is_none() {
            return Ok(Some(Record { content_type, content: body.to_vec() }));
        }
        match &mut self.read {
            None => {
                if content_type != HANDSHAKE {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected record that isn't a handshake"));
                }
                if body.is_empty() {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an empty handshake record"));
                }
                Ok(Some(Record { content_type, content: body.to_vec() }))
            }
            Some(protection) => {
                if content_type == ALERT {
                    // Some servers send an unprotected alert when they can't open a record; it ends the connection.
                    return Ok(Some(Record { content_type, content: body.to_vec() }));
                }
                if content_type != APPLICATION_DATA {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected record after the keys changed"));
                }
                let (inner_type, content) = protection.open(header, body)?;
                if inner_type == HANDSHAKE && content.is_empty() || inner_type == ALERT && content.is_empty() {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "an empty handshake or alert record"));
                }
                Ok(Some(Record { content_type: inner_type, content }))
            }
        }
    }

    /// Sends `content` in records of at most 2^14 bytes, protected if the write direction is.
    pub(crate) fn write_records(&mut self, content_type: u8, content: &[u8]) -> Result<(), TlsError> {
        let mut out = Vec::with_capacity(content.len() + 32);
        let mut chunks: Vec<&[u8]> = content.chunks(MAX_PLAINTEXT).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        for chunk in chunks {
            match &mut self.write {
                Some(protection) => out.extend_from_slice(&protection.seal(content_type, chunk)?),
                None => {
                    // The first ClientHello says TLS 1.0 in its record, as RFC 8446 (5.1) allows for middleboxes, and
                    // every other record, a second ClientHello too, says TLS 1.2.
                    let version = if self.sent_first_record { 0x03 } else { 0x01 };
                    out.extend_from_slice(&[content_type, 0x03, version, (chunk.len() >> 8) as u8, chunk.len() as u8]);
                    out.extend_from_slice(chunk);
                }
            }
        }
        self.sent_first_record = true;
        self.stream.write_all(&out).map_err(io_error)?;
        self.stream.flush().map_err(io_error)
    }

    /// Sends a ChangeCipherSpec record, unprotected, as middlebox compatibility mode asks (RFC 8446, D.4).
    pub(crate) fn write_change_cipher_spec(&mut self) -> Result<(), TlsError> {
        self.stream.write_all(&[CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01]).map_err(io_error)?;
        self.stream.flush().map_err(io_error)
    }

    /// Takes handshake bytes from a record.
    pub(crate) fn add_handshake(&mut self, content: &[u8]) -> Result<(), TlsError> {
        if self.handshake.len() + content.len() > MAX_HANDSHAKE_MESSAGE + 4 {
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
        if length > MAX_HANDSHAKE_MESSAGE {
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
