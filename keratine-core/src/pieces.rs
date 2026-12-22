//! The bytes that an HTTP/2 connection has for its socket, in order, in pieces: small ones are joined, so that the
//! answers of a busy connection share a write, and large ones are kept as they came, so that adding to those that a
//! slow client leaves waiting copies none of them, and each is let go once it has gone (#122).

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::TcpStream;

/// Bytes are added to the last piece while it stays within this.
const JOINED: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Pieces {
    /// The first piece, which is empty only when there is none, so that one piece costs no queue.
    first: Vec<u8>,
    /// How much of the first piece has gone.
    at: usize,
    rest: VecDeque<Vec<u8>>,
    /// The bytes of every piece, those of the first that have gone included.
    held: usize,
}

impl Pieces {
    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_empty()
    }

    /// The bytes that the pieces take in memory.
    pub(crate) fn held(&self) -> usize {
        self.held
    }

    /// The bytes that have yet to go.
    pub(crate) fn left(&self) -> usize {
        self.held.saturating_sub(self.at)
    }

    pub(crate) fn push(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.held = self.held.saturating_add(bytes.len());
        if self.first.is_empty() {
            self.first = bytes;
            return;
        }
        let last = self.rest.back_mut().unwrap_or(&mut self.first);
        if last.len().saturating_add(bytes.len()) <= JOINED {
            last.extend_from_slice(&bytes);
        } else {
            self.rest.push_back(bytes);
        }
    }

    /// Puts what `later` has behind these, and leaves it empty.
    pub(crate) fn append(&mut self, later: &mut Pieces) {
        if self.is_empty() {
            *self = std::mem::take(later);
            return;
        }
        let Pieces { first, at, rest, .. } = std::mem::take(later);
        // Nothing of these has gone where a writer took all that waited before them; what has is left out.
        self.push(if at == 0 { first } else { first.get(at..).unwrap_or_default().to_vec() });
        for piece in rest {
            self.push(piece);
        }
    }

    /// Writes as much as `socket` takes without waiting: how many bytes it took, and whether the connection broke.
    pub(crate) fn write_to(&mut self, socket: &TcpStream) -> (usize, bool) {
        let mut writer = socket;
        let mut sent = 0;
        while let Some(rest) = self.first.get(self.at..).filter(|rest| !rest.is_empty()) {
            match Write::write(&mut writer, rest) {
                Ok(0) => return (sent, true),
                Ok(count) => {
                    sent += count;
                    self.at += count;
                    if self.at >= self.first.len() {
                        self.held = self.held.saturating_sub(self.first.len());
                        self.first = self.rest.pop_front().unwrap_or_default();
                        self.at = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return (sent, true),
            }
        }
        (sent, false)
    }
}
