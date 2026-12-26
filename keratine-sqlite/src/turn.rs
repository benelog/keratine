//! The turn to write to one database file.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use kera_async::{Reactor, Sleep};
use keratine_db::{DbError, ErrorKind};

use crate::SQLITE_BUSY;

/// The turn to write to one database file, which its connections take one at a time (#72).
///
/// SQLite lets one connection write at a time, and one that finds the database locked sleeps in its busy handler,
/// for 1 to 100 ms at a time, before it tries again; so with many connections, a write waited for milliseconds after
/// the one before it had finished. A connection takes this turn before it runs a statement that writes, holds it until
/// its write transaction has ended, and the next writer is woken when it gives it back.
///
/// SQLite's lock is still the one that keeps the database whole: the turn only orders the writers that share it, so
/// that they seldom meet that lock held.
///
/// A thread waits for it on a condition variable, and a future by its waker (#212). Whichever comes first when it is free
/// takes it.
#[derive(Default)]
pub(crate) struct WriteTurn {
    /// Never held while a waker is cloned, woken or dropped, since those run others' code.
    ///
    /// The lock's `unwrap`s can't fail: a lock is poisoned only by a panic that unwinds, and Rattle has no unwinding.
    state: Mutex<State>,
    given_back: Condvar,
}

#[derive(Default)]
struct State {
    is_taken: bool,
    /// The futures that wait, by the order in which they came, each until it has the turn or gives up. The waker is gone
    /// once it has been used, until the future has looked and found the turn taken again.
    waiting: BTreeMap<u64, Option<Waker>>,
    /// The last number given to a future that waits.
    last: u64,
}

impl State {
    /// The waker of the future that has waited longest among those that aren't woken yet.
    fn next_waker(&mut self) -> Option<Waker> {
        self.waiting.values_mut().find_map(|waker| waker.take())
    }
}

impl fmt::Debug for WriteTurn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WriteTurn")
    }
}

fn out_of_time() -> DbError {
    DbError::from_database(
        ErrorKind::Concurrency,
        SQLITE_BUSY as i64,
        None,
        "database is locked: another connection held the turn to write for longer than the busy timeout",
    )
}

impl WriteTurn {
    /// Waits for the turn for at most `timeout`, and takes it; a writer that comes when it is free takes it at once,
    /// even before one that has been woken, so the turn is fast rather than fair.
    pub(crate) fn take(&self, timeout: Duration) -> Result<(), DbError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.state.lock().unwrap();
        while state.is_taken {
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                return Err(out_of_time());
            }
            state = self.given_back.wait_timeout(state, left).unwrap().0;
        }
        state.is_taken = true;
        Ok(())
    }

    /// `take` as a future, which holds no thread while it waits. Whoever awaits it has the turn once it is `Ok`.
    pub(crate) fn wait<'a>(&'a self, reactor: &Reactor, timeout: Duration) -> Wait<'a> {
        Wait { turn: self, patience: reactor.sleep(timeout), key: None }
    }

    /// Gives the turn back, and wakes one thread and one future that wait for it. Both, since neither queue knows of the
    /// other; the one that comes second waits on.
    pub(crate) fn give_back(&self) {
        let woken = {
            let mut state = self.state.lock().unwrap();
            state.is_taken = false;
            state.next_waker()
        };
        self.given_back.notify_one();
        if let Some(waker) = woken {
            waker.wake();
        }
    }

    /// How many futures wait for the turn.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.state.lock().unwrap().waiting.len()
    }
}

/// What `WriteTurn::wait` gives.
pub(crate) struct Wait<'a> {
    turn: &'a WriteTurn,
    patience: Sleep,
    /// Its place among those that wait, from its first poll that found the turn taken.
    key: Option<u64>,
}

impl Wait<'_> {
    /// Takes the turn if it is free, or takes a place among those that wait, which it keeps until it has the turn: another
    /// that came later may have been first to the turn that it was woken for.
    fn take(&mut self, waker: Waker) -> bool {
        let (taken, _unused) = {
            let mut state = self.turn.state.lock().unwrap();
            if !state.is_taken {
                state.is_taken = true;
                (true, self.key.take().and_then(|key| state.waiting.remove(&key)).flatten())
            } else {
                let key = match self.key {
                    Some(key) => key,
                    None => {
                        // 2^64 of them are never reached.
                        state.last = state.last.wrapping_add(1);
                        state.last
                    }
                };
                self.key = Some(key);
                (false, state.waiting.insert(key, Some(waker)).flatten())
            }
        };
        taken
    }
}

impl Future for Wait<'_> {
    type Output = Result<(), DbError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        // Before the time, since the turn may have been given back just as the time ran out.
        if self.take(context.waker().clone()) {
            return Poll::Ready(Ok(()));
        }
        match Pin::new(&mut self.patience).poll(context) {
            Poll::Ready(()) => Poll::Ready(Err(out_of_time())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Wait<'_> {
    /// Leaves its place among those that wait. If it had been woken for a turn that it now doesn't take, the next one is
    /// woken in its stead.
    fn drop(&mut self) {
        let Some(key) = self.key.take() else { return };
        let (woken, _unused) = {
            let mut state = self.turn.state.lock().unwrap();
            let left = state.waiting.remove(&key);
            let woken = if !state.is_taken && matches!(left, Some(None)) { state.next_waker() } else { None };
            (woken, left)
        };
        if let Some(waker) = woken {
            waker.wake();
        }
    }
}
