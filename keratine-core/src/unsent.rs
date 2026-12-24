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
    /// The bytes still to go, or those that are held for them if that is fewer, as of a body that is the program's own
    /// bytes: a long download that holds little isn't cut before a shorter one that holds much (#159).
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

/// What one connection's responses hold while they wait. One that holds nothing isn't noted.
pub(crate) struct Wait {
    pub(crate) held: usize,
    /// The largest of its responses, which is `held` over HTTP/1.1.
    pub(crate) largest: usize,
    /// Of the response that would wait longest.
    pub(crate) pace: Pace,
    pub(crate) place: Place,
}

/// A connection's line in the table.
struct Line {
    wait: Wait,
    /// It was chosen to be cut, and what it holds is out of the sum until the cut is made, whatever its workers note
    /// meanwhile: counted again, it would have another response cut for the same bytes (#143, #148). Over HTTP/2 it ends
    /// with `Waiter::end`, and over HTTP/1.1 with the connection.
    is_being_cut: bool,
}

impl Line {
    /// What the sum has of it.
    fn counted(&self) -> usize {
        if self.is_being_cut { 0 } else { self.wait.held }
    }
}

/// The connections whose responses wait, and what they hold.
pub(crate) struct Unsent {
    limit: usize,
    /// The sum of what the lines of `waits` count, written with its lock held and read without it, so that an answer
    /// under the limit costs one look at it.
    held: AtomicUsize,
    /// By the identifiers of their `Waiter`s.
    waits: Mutex<HashMap<u64, Line>>,
    /// The cuts made since the poller last said so in the log.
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

    /// The bytes that the responses that wait hold now, but for those of a connection that is being cut.
    pub(crate) fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// The pace that was noted last for the connection `id`, if any of it waits.
    #[cfg(test)]
    pub(crate) fn pace(&self, id: u64) -> Option<Pace> {
        self.waits.lock().unwrap().get(&id).map(|line| line.wait.pace)
    }

    /// Whether they may hold more than the limit, which an answer asks before it reads the clock.
    pub(crate) fn may_be_past_limit(&self) -> bool {
        self.held() > self.limit
    }

    /// Chooses the connection whose response would wait longest, for the caller to cut it, if those that wait hold more
    /// than the limit without the largest of them, which may be larger than the limit alone. It isn't counted, nor
    /// chosen again, until the cut has been made. The caller asks again until there is none, holding no lock.
    pub(crate) fn past_limit(&self, now: Instant) -> Option<(u64, Place)> {
        if self.held() <= self.limit {
            return None;
        }
        let mut waits = self.waits.lock().unwrap();
        let largest = waits.values().filter(|line| !line.is_being_cut).map(|line| line.wait.largest).max().unwrap_or(0);
        if self.held().saturating_sub(largest) <= self.limit {
            return None;
        }
        let id = waits.iter().filter(|(_, line)| !line.is_being_cut).max_by_key(|(_, line)| line.wait.pace.remaining(now)).map(|(id, _)| *id)?;
        let line = waits.get_mut(&id)?;
        self.held.fetch_sub(line.counted(), Ordering::SeqCst);
        line.is_being_cut = true;
        Some((id, line.wait.place.clone()))
    }

    /// Counts a cut that was made, which `past_limit` can't, as what it chose may have gone before the cut (#147).
    pub(crate) fn count_cut(&self) {
        self.cut.fetch_add(1, Ordering::SeqCst);
    }

    /// How many cuts were made since this was last asked: each a response, or an HTTP/2 connection closed with all of
    /// its responses.
    pub(crate) fn take_cut(&self) -> usize {
        self.cut.swap(0, Ordering::SeqCst)
    }

    fn note(&self, id: u64, wait: Wait) {
        let mut waits = self.waits.lock().unwrap();
        let is_being_cut = waits.get(&id).is_some_and(|line| line.is_being_cut);
        let line = Line { wait, is_being_cut };
        self.held.fetch_add(line.counted(), Ordering::SeqCst);
        if let Some(old) = waits.insert(id, line) {
            self.held.fetch_sub(old.counted(), Ordering::SeqCst);
        }
    }

    /// Takes the connection's line out, unless it is being cut and `is_cut_kept`; says whether the line is still there.
    fn clear(&self, id: u64, is_cut_kept: bool) -> bool {
        let mut waits = self.waits.lock().unwrap();
        if is_cut_kept && waits.get(&id).is_some_and(|line| line.is_being_cut) {
            return true;
        }
        if let Some(old) = waits.remove(&id) {
            self.held.fetch_sub(old.counted(), Ordering::SeqCst);
        }
        false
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
        self.unsent.note(self.id, wait);
        self.is_noted = true;
    }

    /// Nothing of the connection waits now. One that is being cut stays so, since what a worker has in hand to write may
    /// come back to wait before the cut is made.
    pub(crate) fn clear(&mut self) {
        if self.is_noted {
            self.is_noted = self.unsent.clear(self.id, true);
        }
    }

    /// The connection's cut is being made, with the lock held under which it is noted, so what is left of it is counted
    /// again as it is noted next; or the connection has closed.
    pub(crate) fn end(&mut self) {
        if self.is_noted {
            self.is_noted = self.unsent.clear(self.id, false);
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.end();
    }
}
