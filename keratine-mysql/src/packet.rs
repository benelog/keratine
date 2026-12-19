//! Packets: a 3-byte length, a sequence number, and a payload. A payload of 16 MiB or more is split.

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;

use kera_tls::{TlsConfig, TlsStream};
use keratine_db::DbError;

const MAX_PAYLOAD: usize = 0xff_ffff;

pub(crate) fn broken(message: &str) -> DbError {
    DbError::connection(message)
}

/// What packets travel on: the socket, read through a buffer, or TLS over it.
enum Transport {
    Plain { reader: BufReader<TcpStream>, writer: TcpStream },
    Tls(Box<TlsStream<TcpStream>>),
    /// Only while the socket moves from plain to TLS, or after that failed.
    Gone,
}

fn lost(error: std::io::Error) -> DbError {
    broken(&format!("lost the MySQL connection: {}", error))
}

/// One connection's transport, and the sequence number that both sides count.
pub(crate) struct Channel {
    transport: Transport,
    sequence: u8,
}

impl Channel {
    pub(crate) fn new(stream: TcpStream) -> Result<Channel, DbError> {
        let reading = stream.try_clone().map_err(|e| broken(&format!("cannot clone the socket: {}", e)))?;
        Ok(Channel { transport: Transport::Plain { reader: BufReader::new(reading), writer: stream }, sequence: 0 })
    }

    /// Starts a new command, whose first packet has sequence 0.
    pub(crate) fn reset(&mut self) {
        self.sequence = 0;
    }

    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), DbError> {
        match &mut self.transport {
            Transport::Plain { reader, .. } => reader.read_exact(buffer).map_err(lost),
            Transport::Tls(tls) => tls.read_exact(buffer).map_err(lost),
            Transport::Gone => Err(broken("the MySQL connection failed during the TLS handshake")),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        match &mut self.transport {
            Transport::Plain { writer, .. } => {
                writer.write_all(bytes).map_err(lost)?;
                writer.flush().map_err(lost)
            }
            Transport::Tls(tls) => {
                tls.write_all(bytes).map_err(lost)?;
                tls.flush().map_err(lost)
            }
            Transport::Gone => Err(broken("the MySQL connection failed during the TLS handshake")),
        }
    }

    pub(crate) fn read_packet(&mut self) -> Result<Vec<u8>, DbError> {
        let mut payload = Vec::new();
        loop {
            let mut header = [0u8; 4];
            self.read_exact(&mut header)?;
            let length = header[0] as usize | (header[1] as usize) << 8 | (header[2] as usize) << 16;
            if header[3] != self.sequence {
                return Err(broken("MySQL packets arrived out of order"));
            }
            self.sequence = self.sequence.wrapping_add(1);
            let start = payload.len();
            payload.resize(start + length, 0);
            self.read_exact(&mut payload[start..])?;
            if length < MAX_PAYLOAD {
                return Ok(payload);
            }
        }
    }

    pub(crate) fn write_packet(&mut self, payload: &[u8]) -> Result<(), DbError> {
        let mut out = Vec::with_capacity(payload.len() + 4);
        let mut rest = payload;
        loop {
            let length = rest.len().min(MAX_PAYLOAD);
            out.push(length as u8);
            out.push((length >> 8) as u8);
            out.push((length >> 16) as u8);
            out.push(self.sequence);
            self.sequence = self.sequence.wrapping_add(1);
            out.extend_from_slice(&rest[..length]);
            rest = &rest[length..];
            // A payload that fills its last packet exactly is followed by an empty one.
            if length < MAX_PAYLOAD {
                break;
            }
        }
        self.write_all(&out)
    }

    /// Runs a TLS handshake on the socket, after SSLRequest; every packet after it goes over TLS.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        let socket = match std::mem::replace(&mut self.transport, Transport::Gone) {
            Transport::Plain { reader, writer } => {
                // The server says nothing between its greeting and the TLS handshake, so nothing can be buffered.
                if !reader.buffer().is_empty() {
                    return Err(broken("the MySQL server sent data before the TLS handshake"));
                }
                writer
            }
            other => {
                self.transport = other;
                return Err(broken("the MySQL connection already uses TLS"));
            }
        };
        let tls = kera_tls::connect(socket, config).map_err(|e| broken(&format!("the TLS handshake with the MySQL server failed: {}", e)))?;
        self.transport = Transport::Tls(Box::new(tls));
        Ok(())
    }

    /// The suite that TLS uses, if it does.
    pub(crate) fn tls_cipher_suite(&self) -> Option<&'static str> {
        match &self.transport {
            Transport::Tls(tls) => Some(tls.cipher_suite().name()),
            _ => None,
        }
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<std::time::Duration>) {
        let _ = match &self.transport {
            Transport::Plain { writer, .. } => writer.set_read_timeout(timeout),
            Transport::Tls(tls) => tls.get_ref().set_read_timeout(timeout),
            Transport::Gone => Ok(()),
        };
    }
}

/// Reads the fields of one payload.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8], DbError> {
        if count > self.remaining() {
            return Err(broken("a MySQL packet ended early"));
        }
        let part = &self.bytes[self.at..self.at + count];
        self.at += count;
        Ok(part)
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        let part = &self.bytes[self.at..];
        self.at = self.bytes.len();
        part
    }

    pub(crate) fn u8(&mut self) -> Result<u8, DbError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, DbError> {
        let part = self.take(2)?;
        Ok(u16::from_le_bytes([part[0], part[1]]))
    }

    pub(crate) fn u24(&mut self) -> Result<u32, DbError> {
        let part = self.take(3)?;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], 0]))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, DbError> {
        let part = self.take(4)?;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, DbError> {
        let part = self.take(8)?;
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(part);
        Ok(u64::from_le_bytes(bytes))
    }

    /// A length-encoded integer; `None` for 0xfb, which in a text row means NULL.
    pub(crate) fn lenenc(&mut self) -> Result<Option<u64>, DbError> {
        match self.u8()? {
            0xfb => Ok(None),
            0xfc => Ok(Some(self.u16()? as u64)),
            0xfd => Ok(Some(self.u24()? as u64)),
            0xfe => Ok(Some(self.u64()?)),
            0xff => Err(broken("a MySQL packet has a bad length")),
            small => Ok(Some(small as u64)),
        }
    }

    pub(crate) fn lenenc_int(&mut self) -> Result<u64, DbError> {
        match self.lenenc()? {
            Some(value) => Ok(value),
            None => Err(broken("a MySQL packet has NULL where a number belongs")),
        }
    }

    pub(crate) fn lenenc_bytes(&mut self) -> Result<&'a [u8], DbError> {
        let length = self.lenenc_int()?;
        if length > self.remaining() as u64 {
            return Err(broken("a MySQL packet ended early"));
        }
        self.take(length as usize)
    }

    /// Bytes up to a NUL, which is skipped; or to the end, if there is none.
    pub(crate) fn nul_bytes(&mut self) -> &'a [u8] {
        let start = self.at;
        while self.at < self.bytes.len() && self.bytes[self.at] != 0 {
            self.at += 1;
        }
        let part = &self.bytes[start..self.at];
        if self.at < self.bytes.len() {
            self.at += 1;
        }
        part
    }
}

pub(crate) fn put_lenenc(out: &mut Vec<u8>, value: u64) {
    if value < 0xfb {
        out.push(value as u8);
    } else if value <= 0xffff {
        out.push(0xfc);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value <= 0xff_ffff {
        out.push(0xfd);
        out.extend_from_slice(&(value as u32).to_le_bytes()[..3]);
    } else {
        out.push(0xfe);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

pub(crate) fn put_lenenc_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_lenenc(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}
