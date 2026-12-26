//! The messages of one connection: those the server sends, taken from the bytes that have been read, and the bytes of those
//! that the driver sends.

use kera_tls::TlsConfig;
use keratine_db::{DbError, Limit};
use keratine_db_wire::Wire;

use crate::message::{broken, Message, MAX_MESSAGE};

pub(crate) struct Channel {
    wire: Wire,
    /// Bytes read that no message has taken yet, from `taken` on.
    inbox: Vec<u8>,
    taken: usize,
    scratch: Vec<u8>,
}

impl Channel {
    pub(crate) fn new(wire: Wire) -> Channel {
        Channel { wire, inbox: Vec::new(), taken: 0, scratch: vec![0u8; 16384] }
    }

    async fn read_some(&mut self) -> Result<(), DbError> {
        let count = self.wire.read(&mut self.scratch).await?;
        if count == 0 {
            return Err(broken("the PostgreSQL server closed the connection"));
        }
        self.inbox.extend_from_slice(self.scratch.get(..count).unwrap_or(&[]));
        Ok(())
    }

    fn waiting(&self) -> &[u8] {
        &self.inbox[self.taken..]
    }

    /// The next message, if all of it has been read.
    fn take_message(&mut self) -> Result<Option<Message>, DbError> {
        let waiting = self.waiting();
        if waiting.len() < 5 {
            return Ok(None);
        }
        let length = i32::from_be_bytes([waiting[1], waiting[2], waiting[3], waiting[4]]);
        if length < 4 || length as usize > MAX_MESSAGE {
            return Err(broken("the PostgreSQL server sent a message of an impossible length"));
        }
        let whole = 1 + length as usize;
        if waiting.len() < whole {
            return Ok(None);
        }
        let message = Message { kind: waiting[0], body: waiting[5..whole].to_vec() };
        self.taken += whole;
        if self.taken == self.inbox.len() {
            self.inbox.clear();
            self.taken = 0;
        } else if self.taken >= 65536 {
            self.inbox.drain(..self.taken);
            self.taken = 0;
        }
        Ok(Some(message))
    }

    /// The next message from the server, read whole.
    pub(crate) async fn read_message(&mut self) -> Result<Message, DbError> {
        loop {
            if let Some(message) = self.take_message()? {
                return Ok(message);
            }
            self.read_some().await?;
        }
    }

    /// The one byte that answers SSLRequest. Nothing may follow it before the TLS handshake: bytes that did would have
    /// come from someone on the network, not through TLS.
    pub(crate) async fn read_ssl_answer(&mut self) -> Result<u8, DbError> {
        while self.waiting().is_empty() {
            self.read_some().await?;
        }
        let answer = self.waiting()[0];
        self.taken += 1;
        if answer == b'S' && !self.waiting().is_empty() {
            return Err(broken("the PostgreSQL server sent data before the TLS handshake"));
        }
        Ok(answer)
    }

    pub(crate) async fn write_all(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        self.wire.write_all(bytes).await
    }

    /// Runs a TLS handshake on the connection, after the server agreed to SSLRequest.
    pub(crate) async fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        self.inbox.clear();
        self.taken = 0;
        self.wire.start_tls(config).await
    }

    pub(crate) fn is_tls(&self) -> bool {
        self.wire.is_tls()
    }

    /// The suite that TLS uses, if it does.
    pub(crate) fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.wire.tls_cipher_suite()
    }

    /// Holds each wait for the server from now on to `limit`, or to none.
    pub(crate) fn set_limit(&mut self, limit: Option<Limit>) {
        self.wire.set_limit(limit);
    }

    /// Sends `bytes` before the connection is dropped, if that is still of use.
    pub(crate) fn goodbye(&mut self, bytes: &[u8]) {
        self.wire.goodbye(bytes);
    }
}
