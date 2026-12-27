//! How much a future does without a wait before it gives its thread back.

use std::future::poll_fn;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

/// How many bytes a future takes in without a wait: what the HTTP/2 client reads in one turn, too.
const MOST: usize = 256 * 1024;

/// What a piece of work counts for at least, so that many small ones end too.
const LEAST: usize = 16 * 1024;

/// How much a future has done since it last waited, so that one which always finds its bytes there gives its thread back
/// now and then: after 256 KiB, with each piece of work counted as 16 KiB at least.
///
/// `TcpStream::read` keeps one for its socket. What reads by `try_read`, or by other means, keeps one of its own:
///
/// ```ignore
/// loop {
///     budget.pause().await;
///     match try_to_read(&mut buffer) {
///         Ok(count) => { budget.spend(count); return Ok(count); }
///         Err(error) if error.kind() == ErrorKind::WouldBlock => {}
///         Err(error) => return Err(error),
///     }
///     wait_for_the_socket().await?;
///     budget.renew();
/// }
/// ```
///
/// It belongs to what is read and not to the task, so a future that reads from two connections in turn has the budget of
/// both. It takes `&self`, as a socket's `read` does, and a count that two threads lose between them costs nothing but a
/// later pause.
#[derive(Debug, Default)]
pub struct Budget {
    spent: AtomicUsize,
}

impl Budget {
    pub fn new() -> Budget {
        Budget { spent: AtomicUsize::new(0) }
    }

    /// Counts a piece of work that needed no wait and took in `bytes`.
    pub fn spend(&self, bytes: usize) {
        let spent = self.spent.load(Ordering::Relaxed);
        self.spent.store(spent.saturating_add(bytes.max(LEAST)), Ordering::Relaxed);
    }

    /// Whether the next piece of work has to come after a `pause`.
    pub fn is_spent(&self) -> bool {
        self.spent.load(Ordering::Relaxed) >= MOST
    }

    /// Begins again, after a wait, in which the thread was free.
    pub fn renew(&self) {
        self.spent.store(0, Ordering::Relaxed);
    }

    /// Gives the thread back once if the budget is spent, and begins again: the future wakes itself and isn't ready, so
    /// whoever polls it does what else waits first. Before the work and not after it, so that a future dropped here has
    /// taken nothing that it doesn't give.
    pub async fn pause(&self) {
        if !self.is_spent() {
            return;
        }
        self.renew();
        let mut has_paused = false;
        poll_fn(|context: &mut Context<'_>| {
            if has_paused {
                return Poll::Ready(());
            }
            has_paused = true;
            // Before the answer that it isn't ready, which whoever polls it has to allow for anyway.
            context.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
    }
}
