//! The packets of one connection: reading what the server sends into an `Inbox`, which `frame.rt` takes packets from, and
//! sending the frames that `frame::frame` makes. Nothing here looks at a packet's bytes.

use kera_tls::TlsConfig;
use keratine_db::{DbError, Limit};
use keratine_db_wire::Wire;

use crate::fields::Malformed;
use crate::frame::{self, Inbox};

/// How many bytes one read takes, unless more than that wait for the rest of their packet.
const SCRATCH: usize = 16384;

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

/// The connection to the server, the bytes read from it that no packet has taken, and the sequence number that both sides
/// count.
pub(crate) struct Channel {
    wire: Wire,
    inbox: Inbox,
    /// Where reads land before they join `inbox`.
    scratch: Vec<u8>,
    sequence: u8,
}

impl Channel {
    pub(crate) fn new(wire: Wire) -> Channel {
        Channel { wire, inbox: Inbox::new(), scratch: vec![0u8; SCRATCH], sequence: 0 }
    }

    /// Starts a new command, whose first packet has sequence 0.
    pub(crate) fn reset(&mut self) {
        self.sequence = 0;
    }

    pub(crate) async fn read_packet(&mut self) -> Result<Vec<u8>, DbError> {
        loop {
            match self.inbox.take_packet(&mut self.sequence) {
                Ok(Some(payload)) => return Ok(payload),
                Ok(None) => {}
                Err(_) => return Err(broken("MySQL packets arrived out of order")),
            }
            // Reads grow with what is waiting, so a packet of many frames isn't taken apart again for every 16 KiB.
            if self.scratch.len() < self.inbox.len() {
                self.scratch.resize(self.inbox.len(), 0);
            }
            let count = self.wire.read(&mut self.scratch).await?;
            self.inbox.extend(self.scratch.get(..count).unwrap_or(&[]));
            // A buffer that grew for one large packet isn't kept.
            if self.scratch.len() > SCRATCH {
                self.scratch = vec![0u8; SCRATCH];
            }
            if count == 0 {
                return Err(broken("the MySQL server closed the connection"));
            }
        }
    }

    pub(crate) async fn write_packet(&mut self, payload: &[u8]) -> Result<(), DbError> {
        let out = frame::frame(payload, &mut self.sequence);
        self.wire.write_all(&out).await
    }

    /// Runs a TLS handshake on the connection, after SSLRequest; every packet after it goes over TLS.
    pub(crate) async fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        // The server says nothing between its greeting and the TLS handshake, so nothing can be waiting: bytes that are came
        // from someone on the network, not through TLS.
        if self.inbox.len() > 0 {
            return Err(broken("the MySQL server sent data before the TLS handshake"));
        }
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

    /// Sends `commands`, each of which starts a sequence of its own, before the connection is dropped, if that is still of
    /// use.
    pub(crate) fn goodbye(&mut self, commands: &[Vec<u8>]) {
        let mut out = Vec::new();
        for command in commands {
            out.extend_from_slice(&frame::frame(command, &mut 0));
        }
        self.wire.goodbye(&out);
    }
}
