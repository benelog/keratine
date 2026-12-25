//! Runs a future on the thread that asks, for tests and programs with no server.

use std::future::Future;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};

/// A thread that sleeps until its future is woken.
struct Sleeper {
    /// Set by a wake, and kept until the thread has seen it, so one that comes while the future is polled isn't lost.
    is_woken: Mutex<bool>,
    changed: Condvar,
}

impl Wake for Sleeper {
    fn wake(self: Arc<Self>) {
        *self.is_woken.lock().unwrap() = true;
        self.changed.notify_one();
    }
}

impl Sleeper {
    fn wait(&self) {
        let mut is_woken = self.is_woken.lock().unwrap();
        while !*is_woken {
            is_woken = self.changed.wait(is_woken).unwrap();
        }
        *is_woken = false;
    }
}

/// What `future` gives. The thread sleeps while the future waits.
///
/// It is for a thread that may block: called in a future, it holds the thread that polls it, and in a waker, the
/// reactor's, which then wakes nobody again.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let sleeper = Arc::new(Sleeper { is_woken: Mutex::new(false), changed: Condvar::new() });
    let waker = Waker::from(sleeper.clone());
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        sleeper.wait();
    }
}
