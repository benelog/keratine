//! The IO of packets: reading the socket into an `Inbox`, which `frame.rt` takes packets from, and writing the frames
//! that `frame::frame` makes. Nothing here looks at a packet's bytes.

use std::io::{Read, Write};
use std::net::TcpStream;

use kera_tls::{TlsConfig, TlsStream};
use keratine_db::{DbError, Limit, Socket};

use crate::fields::Malformed;
use crate::frame::{self, Inbox};

pub(crate) fn broken(message: &str) -> DbError {
    DbError::connection(message)
}

/// A packet that `replies.rt`, `rows.rt` or `fields.rt` refused breaks the connection, since what follows it can't be
/// trusted to be in step.
impl From<Malformed> for DbError {
    fn from(error: Malformed) -> DbError {
        broken(error.message())
    }
}

/// What packets travel on: the socket, or TLS over it.
enum Transport {
    Plain(Socket),
    Tls(Box<TlsStream<Socket>>),
    /// Only while the socket moves from plain to TLS, or after that failed.
    Gone,
}

impl Transport {
    /// The error for a read or a write that failed with `error`, which names the limit if one ran out.
    fn lost(&self, error: &std::io::Error) -> DbError {
        match self {
            Transport::Plain(socket) => socket.failure(error),
            Transport::Tls(tls) => tls.get_ref().failure(error),
            Transport::Gone => broken("the MySQL connection failed during the TLS handshake"),
        }
    }
}

/// One connection's transport, the bytes read from it that no packet has taken, and the sequence number that both
/// sides count.
pub(crate) struct Channel {
    transport: Transport,
    inbox: Inbox,
    /// Where reads land before they join `inbox`.
    scratch: Vec<u8>,
    /// What a write failed with, which every write after it gets at once: a part of what it had to send may have gone out,
    /// so nothing that follows would be read as what it is, and a server that takes nothing would be waited for again.
    failed: Option<DbError>,
    sequence: u8,
}

impl Channel {
    pub(crate) fn new(stream: TcpStream) -> Result<Channel, DbError> {
        Ok(Channel { transport: Transport::Plain(Socket::new(stream, "MySQL")), inbox: Inbox::new(), scratch: vec![0u8; 16384], failed: None, sequence: 0 })
    }

    /// Starts a new command, whose first packet has sequence 0.
    pub(crate) fn reset(&mut self) {
        self.sequence = 0;
    }

    /// Reads what the transport has, at most `buffer.len()` bytes; 0 at the end of the stream.
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, DbError> {
        loop {
            let read = match &mut self.transport {
                Transport::Plain(socket) => socket.read(buffer),
                Transport::Tls(tls) => tls.read(buffer),
                Transport::Gone => return Err(broken("the MySQL connection failed during the TLS handshake")),
            };
            match read {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(self.transport.lost(&error)),
            }
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        if let Some(failed) = &self.failed {
            return Err(failed.clone());
        }
        let written = match &mut self.transport {
            Transport::Plain(socket) => socket.write_all(bytes).and_then(|_| socket.flush()),
            Transport::Tls(tls) => tls.write_all(bytes).and_then(|_| tls.flush()),
            Transport::Gone => return Err(broken("the MySQL connection failed during the TLS handshake")),
        };
        match written {
            Ok(()) => Ok(()),
            Err(error) => {
                let failed = self.transport.lost(&error);
                self.failed = Some(failed.clone());
                Err(failed)
            }
        }
    }

    pub(crate) fn read_packet(&mut self) -> Result<Vec<u8>, DbError> {
        loop {
            match self.inbox.take_packet(&mut self.sequence) {
                Ok(Some(payload)) => return Ok(payload),
                Ok(None) => {}
                Err(_) => return Err(broken("MySQL packets arrived out of order")),
            }
            // Reads grow with what is waiting, so a packet of many frames isn't taken apart again for every 16 KiB.
            let mut chunk = std::mem::take(&mut self.scratch);
            if chunk.len() < self.inbox.len() {
                chunk.resize(self.inbox.len(), 0);
            }
            let read = self.read_some(&mut chunk);
            if let Ok(count) = read {
                self.inbox.extend(&chunk[..count]);
            }
            // A buffer that grew for one large packet isn't kept.
            self.scratch = if chunk.len() > 16384 { vec![0u8; 16384] } else { chunk };
            if read? == 0 {
                return Err(broken("the MySQL server closed the connection"));
            }
        }
    }

    pub(crate) fn write_packet(&mut self, payload: &[u8]) -> Result<(), DbError> {
        let out = frame::frame(payload, &mut self.sequence);
        self.write_all(&out)
    }

    /// Runs a TLS handshake on the socket, after SSLRequest; every packet after it goes over TLS.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        let socket = match std::mem::replace(&mut self.transport, Transport::Gone) {
            Transport::Plain(socket) => {
                // The server says nothing between its greeting and the TLS handshake, so nothing can be waiting.
                if self.inbox.len() > 0 {
                    return Err(broken("the MySQL server sent data before the TLS handshake"));
                }
                socket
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

    /// Holds each wait for the server from now on to `limit`, or to none.
    pub(crate) fn set_limit(&mut self, limit: Option<Limit>) {
        match &mut self.transport {
            Transport::Plain(socket) => socket.set_limit(limit),
            Transport::Tls(tls) => tls.get_mut().set_limit(limit),
            Transport::Gone => {}
        }
    }
}
