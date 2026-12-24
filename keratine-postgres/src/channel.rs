//! The IO of messages: the socket, or TLS over it, and the bytes read from it that no message has taken.

use std::io::{Read, Write};
use std::net::TcpStream;

use kera_tls::{TlsConfig, TlsStream};
use keratine_db::{DbError, Limit, Socket};

use crate::message::{broken, Message, MAX_MESSAGE};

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
            Transport::Gone => broken("the PostgreSQL connection failed during the TLS handshake"),
        }
    }
}

pub(crate) struct Channel {
    transport: Transport,
    /// Bytes read that no message has taken yet, from `taken` on.
    inbox: Vec<u8>,
    taken: usize,
    scratch: Vec<u8>,
    /// What a write failed with, which every write after it gets at once: a part of what it had to send may have gone out,
    /// so nothing that follows would be read as what it is, and a server that takes nothing would be waited for again.
    failed: Option<DbError>,
}

impl Channel {
    pub(crate) fn new(stream: TcpStream) -> Channel {
        Channel { transport: Transport::Plain(Socket::new(stream, "PostgreSQL")), inbox: Vec::new(), taken: 0, scratch: vec![0u8; 16384], failed: None }
    }

    fn read_some(&mut self) -> Result<(), DbError> {
        let mut chunk = std::mem::take(&mut self.scratch);
        let read = loop {
            let read = match &mut self.transport {
                Transport::Plain(socket) => socket.read(&mut chunk),
                Transport::Tls(tls) => tls.read(&mut chunk),
                Transport::Gone => break Err(broken("the PostgreSQL connection failed during the TLS handshake")),
            };
            match read {
                Ok(count) => break Ok(count),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => break Err(self.transport.lost(&error)),
            }
        };
        if let Ok(count) = read {
            self.inbox.extend_from_slice(&chunk[..count.min(chunk.len())]);
        }
        self.scratch = chunk;
        if read? == 0 {
            return Err(broken("the PostgreSQL server closed the connection"));
        }
        Ok(())
    }

    fn waiting(&self) -> &[u8] {
        &self.inbox[self.taken..]
    }

    /// The next message from the server, read whole.
    pub(crate) fn read_message(&mut self) -> Result<Message, DbError> {
        loop {
            let waiting = self.waiting();
            if waiting.len() >= 5 {
                let length = i32::from_be_bytes([waiting[1], waiting[2], waiting[3], waiting[4]]);
                if length < 4 || length as usize > MAX_MESSAGE {
                    return Err(broken("the PostgreSQL server sent a message of an impossible length"));
                }
                let whole = 1 + length as usize;
                if waiting.len() >= whole {
                    let message = Message { kind: waiting[0], body: waiting[5..whole].to_vec() };
                    self.taken += whole;
                    if self.taken == self.inbox.len() {
                        self.inbox.clear();
                        self.taken = 0;
                    } else if self.taken >= 65536 {
                        self.inbox.drain(..self.taken);
                        self.taken = 0;
                    }
                    return Ok(message);
                }
            }
            self.read_some()?;
        }
    }

    /// The one byte that answers SSLRequest. Nothing may follow it before the TLS handshake: bytes that did would have
    /// come from someone on the network, not through TLS.
    pub(crate) fn read_ssl_answer(&mut self) -> Result<u8, DbError> {
        while self.waiting().is_empty() {
            self.read_some()?;
        }
        let answer = self.waiting()[0];
        self.taken += 1;
        if answer == b'S' && !self.waiting().is_empty() {
            return Err(broken("the PostgreSQL server sent data before the TLS handshake"));
        }
        Ok(answer)
    }

    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        if let Some(failed) = &self.failed {
            return Err(failed.clone());
        }
        let written = match &mut self.transport {
            Transport::Plain(socket) => socket.write_all(bytes).and_then(|_| socket.flush()),
            Transport::Tls(tls) => tls.write_all(bytes).and_then(|_| tls.flush()),
            Transport::Gone => return Err(broken("the PostgreSQL connection failed during the TLS handshake")),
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

    /// Runs a TLS handshake on the socket, after the server agreed to SSLRequest.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        let socket = match std::mem::replace(&mut self.transport, Transport::Gone) {
            Transport::Plain(socket) => socket,
            other => {
                self.transport = other;
                return Err(broken("the PostgreSQL connection already uses TLS"));
            }
        };
        self.inbox.clear();
        self.taken = 0;
        let tls = kera_tls::connect(socket, config)
            .map_err(|e| broken(&format!("the TLS handshake with the PostgreSQL server failed: {}", e)))?;
        self.transport = Transport::Tls(Box::new(tls));
        Ok(())
    }

    pub(crate) fn is_tls(&self) -> bool {
        matches!(self.transport, Transport::Tls(_))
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
