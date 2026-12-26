//! Drops a future at one of its waits.

use std::future::Future;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// Whether the future has been woken since its last poll.
struct Bell {
    is_rung: Mutex<bool>,
    rung: Condvar,
}

impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        *self.is_rung.lock().unwrap() = true;
        self.rung.notify_one();
    }
}

/// How long a future may wait for its wake before that counts as lost.
const PATIENCE_SECONDS: u64 = 30;

/// Runs `future` up to its wait number `wait`, counted from 1, and drops it there, with `None`; or gives what it gives, if it
/// is ready with fewer waits. So `drop_at(make(), wait)` for 1, 2, and so on until it gives `Some` drops one at each wait.
///
/// It panics if a wait isn't woken within 30 seconds.
pub fn drop_at<F: Future>(future: F, wait: usize) -> Option<F::Output> {
    let mut future = Box::pin(future);
    let bell = Arc::new(Bell { is_rung: Mutex::new(false), rung: Condvar::new() });
    let waker = Waker::from(bell.clone());
    let mut waits = 0;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return Some(output);
        }
        waits += 1;
        if waits >= wait {
            return None;
        }
        let since = Instant::now();
        let mut is_rung = bell.is_rung.lock().unwrap();
        while !*is_rung {
            let left = Duration::from_secs(PATIENCE_SECONDS).saturating_sub(since.elapsed());
            assert!(!left.is_zero(), "wait {} was not woken", waits);
            is_rung = bell.rung.wait_timeout(is_rung, left).unwrap().0;
        }
        *is_rung = false;
    }
}
