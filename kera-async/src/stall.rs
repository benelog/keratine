//! How long a peer has taken nothing, told by tries to write and not by Linux's wake.

use std::time::{Duration, Instant};

/// How many slices a limit has at least, and how many milliseconds one of them has at most.
const SLICES: u32 = 10;
const LONGEST_SLICE_MS: u64 = 1000;

/// Tells a peer that takes nothing of what waits for it from one that takes a little at a time, for whoever writes to a
/// socket under a limit. `TcpStream::write` does this by itself; it is here for a socket that is written in another way.
///
/// Linux wakes a writer, a thread or a future, only once a third of the socket's full buffer is free, which can be a
/// megabyte, while a new write takes any room that there is. So a wait for that wake which lasted as long as the limit
/// says nothing of the peer. Wait in slices instead, and try to write after each:
///
/// ```ignore
/// let mut stall = Stall::new(limit);
/// loop {
///     let tried = Instant::now();
///     match stream.try_write(rest) {
///         Ok(count) => { stall.took(); … }
///         Err(error) if error.kind() == ErrorKind::WouldBlock => {
///             if stall.is_over(tried) { return Err(…) }
///             … wait for room, until `stall.next_try()` at most …
///         }
///         Err(error) => return Err(error),
///     }
/// }
/// ```
///
/// One last try at the limit's end wouldn't do. A socket that was full has room for some 47 KB more a fifth of a second
/// later, though nobody reads, and a try that comes only at the end takes that for progress and waits as long again.
/// With slices the first of them finds it, so a peer that takes nothing is given up a slice or two after the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stall {
    limit: Duration,
    /// When the peer last took anything, as far as is known.
    since: Instant,
}

impl Stall {
    /// The peer may take nothing for `limit` from now.
    pub fn new(limit: Duration) -> Stall {
        Stall { limit, since: Instant::now() }
    }

    #[cfg(test)]
    pub(crate) fn since(limit: Duration, since: Instant) -> Stall {
        Stall { limit, since }
    }

    /// How long one wait may be under `limit`: a tenth of it, at most a second and at least a millisecond. For a socket
    /// that blocks it is the write timeout to set.
    pub fn slice(limit: Duration) -> Duration {
        (limit / SLICES).min(Duration::from_millis(LONGEST_SLICE_MS)).max(Duration::from_millis(1))
    }

    /// The peer has just taken something, so its time begins again.
    pub fn took(&mut self) {
        self.since = Instant::now();
    }

    /// Whether a try that began at `tried`, and for which there was no room, says that the peer has taken nothing for as
    /// long as it may.
    pub fn is_over(&self, tried: Instant) -> bool {
        tried.saturating_duration_since(self.since) >= self.limit
    }

    /// When to try again at the latest: at the end of the slice that it is now, or of the limit if that is sooner. It is
    /// the same for all who ask within a slice.
    pub fn next_try(&self) -> Instant {
        let now = Instant::now();
        let slice = Stall::slice(self.limit);
        let passed = now.saturating_duration_since(self.since);
        // No longer than a second, so its nanoseconds fit.
        let left = slice.saturating_sub(Duration::from_nanos((passed.as_nanos() % slice.as_nanos()) as u64));
        let left = match self.limit.checked_sub(passed) {
            Some(rest) if !rest.is_zero() => left.min(rest),
            _ => left,
        };
        now + left
    }
}
