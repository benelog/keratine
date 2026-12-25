//! Waits for a time.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::limit::{Elapsed, Limit};
use crate::reactor::{Ends, Reactor};

/// What `Reactor::sleep` gives.
pub struct Sleep {
    ends: Arc<Ends>,
    /// `None` is later than an `Instant` can say, and never comes.
    at: Option<Instant>,
    /// Its place in the queue, while it is there.
    key: Option<u64>,
}

impl Sleep {
    pub(crate) fn new(ends: &Arc<Ends>, at: Option<Instant>) -> Sleep {
        Sleep { ends: ends.clone(), at, key: None }
    }

    pub(crate) fn lasting(ends: &Arc<Ends>, length: Duration) -> Sleep {
        Sleep::new(ends, Instant::now().checked_add(length))
    }

    fn leave(&mut self) {
        if let (Some(at), Some(key)) = (self.at, self.key.take()) {
            self.ends.core.remove_timer(at, key);
        }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        let Some(at) = self.at else { return Poll::Pending };
        if Instant::now() >= at {
            self.leave();
            return Poll::Ready(());
        }
        let key = self.ends.core.set_timer(at, self.key, context.waker().clone());
        self.key = Some(key);
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Reactor {
    /// Is ready once `length` has passed from now.
    pub fn sleep(&self, length: Duration) -> Sleep {
        Sleep::lasting(&self.ends, length)
    }

    /// Is ready once it is `at`.
    pub fn sleep_until(&self, at: Instant) -> Sleep {
        Sleep::new(&self.ends, Some(at))
    }

    /// What `future` gives, or `Elapsed` once `limit` has passed first, from the first poll. `future` is then dropped
    /// where it was, before this is ready.
    pub async fn timeout<F: Future>(&self, limit: Limit, future: F) -> Result<F::Output, Elapsed> {
        let mut future = Box::pin(future);
        let mut sleep = self.sleep(limit.length());
        let done = poll_fn(|context: &mut Context<'_>| {
            if let Poll::Ready(output) = future.as_mut().poll(context) {
                return Poll::Ready(Some(output));
            }
            match Pin::new(&mut sleep).poll(context) {
                Poll::Ready(()) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }
        })
        .await;
        done.ok_or(Elapsed::new(limit))
    }
}
