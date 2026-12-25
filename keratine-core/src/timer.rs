//! An experiment (#193): a thread that wakes futures at their times, for async handlers to wait on.

use std::collections::BTreeMap;
use std::future::{poll_fn, Future};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use crate::server::time_after;
use crate::HttpError;

/// A timer that the application makes and passes to its handlers; every clone is the same one. Its thread ends once the
/// last clone and the last `Sleep` have gone.
#[derive(Clone)]
pub struct Timer {
    ends: Arc<Ends>,
}

struct Clock {
    queue: Mutex<Queue>,
    changed: Condvar,
}

struct Queue {
    /// By time, and then by the order that they came.
    wakers: BTreeMap<(Instant, u64), Waker>,
    next: u64,
    has_ended: bool,
}

/// Ends the thread when it is dropped.
struct Ends {
    clock: Arc<Clock>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        self.clock.queue.lock().unwrap().has_ended = true;
        self.clock.changed.notify_all();
    }
}

/// The time given to `Timer::timeout` ran out, which `?` in a handler answers with 503.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed;

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the time ran out")
    }
}

impl std::error::Error for Elapsed {}

impl Timer {
    pub fn start() -> io::Result<Timer> {
        let queue = Queue { wakers: BTreeMap::new(), next: 0, has_ended: false };
        let clock = Arc::new(Clock { queue: Mutex::new(queue), changed: Condvar::new() });
        let mine = clock.clone();
        thread::Builder::new().name(String::from("keratine-timer")).spawn(move || keep_time(&mine))?;
        Ok(Timer { ends: Arc::new(Ends { clock }) })
    }

    /// Is ready once `length` has passed. Dropped before that, it leaves nothing behind.
    pub fn sleep(&self, length: Duration) -> Sleep {
        Sleep { ends: self.ends.clone(), at: time_after(Instant::now(), length), key: None }
    }

    /// What `future` gives, or `Elapsed` once `limit` has passed first, and then `future` is dropped where it was.
    pub async fn timeout<F: Future + Send>(&self, limit: Duration, future: F) -> Result<F::Output, Elapsed> {
        let mut future = Box::pin(future);
        let mut sleep = self.sleep(limit);
        poll_fn(move |context: &mut Context<'_>| {
            if let Poll::Ready(output) = future.as_mut().poll(context) {
                return Poll::Ready(Ok(output));
            }
            match Pin::new(&mut sleep).poll(context) {
                Poll::Ready(()) => Poll::Ready(Err(Elapsed)),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }

    /// How many futures wait.
    pub fn waiting(&self) -> usize {
        self.ends.clock.queue.lock().unwrap().wakers.len()
    }
}

/// What `Timer::sleep` gives.
pub struct Sleep {
    ends: Arc<Ends>,
    at: Instant,
    /// Its place in the queue, while it is there.
    key: Option<(Instant, u64)>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.at {
            return Poll::Ready(());
        }
        let at = self.at;
        let (key, is_first, replaced) = {
            let mut queue = self.ends.clock.queue.lock().unwrap();
            let key = match self.key {
                Some(key) => key,
                None => {
                    queue.next = queue.next.wrapping_add(1);
                    (at, queue.next)
                }
            };
            let replaced = queue.wakers.insert(key, context.waker().clone());
            let is_first = queue.wakers.keys().next() == Some(&key);
            (key, is_first, replaced)
        };
        // Dropped without the lock.
        drop(replaced);
        self.key = Some(key);
        if is_first {
            self.ends.clock.changed.notify_one();
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            let waker = self.ends.clock.queue.lock().unwrap().wakers.remove(&key);
            drop(waker);
        }
    }
}

fn keep_time(clock: &Clock) {
    let mut queue = clock.queue.lock().unwrap();
    while !queue.has_ended {
        let now = Instant::now();
        let mut due = Vec::new();
        while let Some((at, _)) = queue.wakers.keys().next().copied() {
            if at > now {
                break;
            }
            if let Some((_, waker)) = queue.wakers.pop_first() {
                due.push(waker);
            }
        }
        if !due.is_empty() {
            // Without the lock, since a waker runs the server's code.
            drop(queue);
            for waker in due {
                waker.wake();
            }
            queue = clock.queue.lock().unwrap();
            continue;
        }
        queue = match queue.wakers.keys().next().copied() {
            Some((at, _)) => clock.changed.wait_timeout(queue, at.saturating_duration_since(now)).unwrap().0,
            None => clock.changed.wait(queue).unwrap(),
        };
    }
}
