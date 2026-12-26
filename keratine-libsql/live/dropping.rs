//! Futures dropped at their waits, and many at once on one thread.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use keratine_db::DbError;

/// Wakes the thread that runs a check's future.
struct Alarm {
    rung: Mutex<bool>,
    changed: Condvar,
}

impl Wake for Alarm {
    fn wake(self: Arc<Self>) {
        if let Ok(mut rung) = self.rung.lock() {
            *rung = true;
        }
        self.changed.notify_one();
    }
}

impl Alarm {
    fn wait(&self) -> Result<(), DbError> {
        let poisoned = || DbError::statement("the alarm is broken");
        let mut rung = self.rung.lock().map_err(|_| poisoned())?;
        while !*rung {
            let (guard, timeout) = self.changed.wait_timeout(rung, Duration::from_secs(30)).map_err(|_| poisoned())?;
            rung = guard;
            if !*rung && timeout.timed_out() {
                return Err(DbError::statement("nobody wakes the future"));
            }
        }
        *rung = false;
        Ok(())
    }
}

/// How often `future` waited until it was ready, or `None` if it waited `waits` times and was dropped there.
pub fn up_to<T, F: Future<Output = Result<T, DbError>>>(waits: usize, future: F) -> Result<Option<usize>, DbError> {
    let alarm = Arc::new(Alarm { rung: Mutex::new(false), changed: Condvar::new() });
    let waker = Waker::from(alarm.clone());
    let mut future = Box::pin(future);
    let mut waited = 0;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return output.map(|_| Some(waited));
        }
        waited += 1;
        if waited >= waits {
            return Ok(None);
        }
        alarm.wait()?;
    }
}

/// Is ready once all of `futures` are.
pub async fn all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut running: Vec<(Pin<Box<F>>, Option<F::Output>)> = futures.into_iter().map(|future| (Box::pin(future), None)).collect();
    poll_fn(|context: &mut Context<'_>| {
        let mut are_done = true;
        for (future, output) in &mut running {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(given) => *output = Some(given),
                    Poll::Pending => are_done = false,
                }
            }
        }
        if are_done { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
    running.into_iter().filter_map(|(_, output)| output).collect()
}
