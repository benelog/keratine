//! The responses that wait for clients that read slowly, over HTTP/1.1 and HTTP/2, and the limit on the bytes that they
//! hold together, `max_unsent_bytes` (#122).
//!
//! A response that goes as its client takes it never comes here. One that doesn't is noted while it waits, by its
//! HTTP/1.1 connection or, with the others of the same connection, by its HTTP/2 one. Past the limit, the one that
//! would hold its memory longest at the rate its client has taken it is cut, whoever's it is, until the rest fit.
//! `notes/decisions/limits.md` ("Responses that wait for their clients (#122)") says why that one.
//!
//! The lock here is taken last of all: with a shard's table or an HTTP/2 connection's state held or not, and nothing is
//! taken under it.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// What a client is taken to have read before it has shown its own rate: `HEAD_START_BYTES` over `HEAD_START_MILLIS`,
/// 16 KiB a second for five seconds, so that a response that has just begun to wait goes before one that has shown a
/// slower rate, and after one that has shown a faster.
const HEAD_START_BYTES: u128 = 80 * 1024;
const HEAD_START_MILLIS: u128 = 5000;

/// How fast a client takes a response, to tell which response would wait longest.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    /// The bytes still to go.
    pub(crate) left: usize,
    /// The bytes that have gone since it began to wait.
    pub(crate) moved: usize,
    pub(crate) since: Instant,
}

impl Pace {
    /// How long the rest would take, in milliseconds, at the rate so far.
    pub(crate) fn remaining(&self, now: Instant) -> u128 {
        let elapsed = now.saturating_duration_since(self.since).as_millis();
        (self.left as u128).saturating_mul(elapsed.saturating_add(HEAD_START_MILLIS)) / (self.moved as u128 + HEAD_START_BYTES)
    }
}

/// Where what waits is, for the one that cuts it.
#[derive(Clone)]
pub(crate) enum Place {
    /// A connection parked under this token, with its socket.
    Http1(u64, Arc<TcpStream>),
    /// The HTTP/2 connection whose `H2Conn::waiter` has the same identifier.
    Http2,
}

/// What one connection's responses hold while they wait.
pub(crate) struct Wait {
    pub(crate) held: usize,
    /// The largest of its responses, which is `held` over HTTP/1.1.
    pub(crate) largest: usize,
    /// Of the response that would wait longest.
    pub(crate) pace: Pace,
    pub(crate) place: Place,
}

/// The connections whose responses wait, and what they hold.
pub(crate) struct Unsent {
    limit: usize,
    /// The sum of what `waits` holds, written with its lock held and read without it, so that an answer under the limit
    /// costs one look at it.
    held: AtomicUsize,
    /// By the identifiers of their `Waiter`s.
    waits: Mutex<HashMap<u64, Wait>>,
    /// The responses cut since the poller last said so in the log.
    cut: AtomicUsize,
    next: AtomicU64,
}

impl Unsent {
    pub(crate) fn new(limit: usize) -> Unsent {
        Unsent { limit, held: AtomicUsize::new(0), waits: Mutex::new(HashMap::new()), cut: AtomicUsize::new(0), next: AtomicU64::new(0) }
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// The bytes that the responses that wait hold now.
    pub(crate) fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// Whether they may hold more than the limit, which an answer asks before it reads the clock.
    pub(crate) fn may_be_past_limit(&self) -> bool {
        self.held() > self.limit
    }

    /// Takes out the connection whose response would wait longest, for the caller to cut it, if those that wait hold
    /// more than the limit without the largest of them, which may be larger than the limit alone. The caller asks again
    /// until there is none, holding no lock.
    pub(crate) fn past_limit(&self, now: Instant) -> Option<(u64, Place)> {
        if self.held() <= self.limit {
            return None;
        }
        let mut waits = self.waits.lock().unwrap();
        let largest = waits.values().map(|wait| wait.largest).max().unwrap_or(0);
        if self.held().saturating_sub(largest) <= self.limit {
            return None;
        }
        let id = waits.iter().max_by_key(|(_, wait)| wait.pace.remaining(now)).map(|(id, _)| *id)?;
        let wait = waits.remove(&id)?;
        self.held.fetch_sub(wait.held, Ordering::SeqCst);
        self.cut.fetch_add(1, Ordering::SeqCst);
        Some((id, wait.place))
    }

    /// How many responses were cut since this was last asked; an HTTP/2 connection cut whole counts once.
    pub(crate) fn take_cut(&self) -> usize {
        self.cut.swap(0, Ordering::SeqCst)
    }

    fn note(&self, id: u64, wait: Option<Wait>, was_noted: bool) {
        let mut waits = self.waits.lock().unwrap();
        // An HTTP/1.1 connection that was noted and isn't here was cut while a worker had it in hand: its socket is
        // shut or about to be, and counted again it would have another cut in its place (#143).
        if was_noted && wait.as_ref().is_some_and(|wait| matches!(wait.place, Place::Http1(..))) && !waits.contains_key(&id) {
            return;
        }
        if let Some(wait) = &wait {
            self.held.fetch_add(wait.held, Ordering::SeqCst);
        }
        let old = match wait {
            Some(wait) => waits.insert(id, wait),
            None => waits.remove(&id),
        };
        if let Some(old) = old {
            self.held.fetch_sub(old.held, Ordering::SeqCst);
        }
    }
}

/// A connection's place among those whose responses wait, given up when it is dropped.
pub(crate) struct Waiter {
    unsent: Arc<Unsent>,
    id: u64,
    is_noted: bool,
}

impl Waiter {
    pub(crate) fn new(unsent: &Arc<Unsent>) -> Waiter {
        Waiter { unsent: unsent.clone(), id: unsent.next.fetch_add(1, Ordering::SeqCst), is_noted: false }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn note(&mut self, wait: Wait) {
        self.unsent.note(self.id, Some(wait), self.is_noted);
        self.is_noted = true;
    }

    /// Nothing of the connection waits any more.
    pub(crate) fn clear(&mut self) {
        if self.is_noted {
            self.is_noted = false;
            self.unsent.note(self.id, None, true);
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.clear();
    }
}
