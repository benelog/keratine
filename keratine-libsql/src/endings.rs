//! Ends the transactions whose futures were dropped, so that none of them keeps the server's write lock.
//!
//! A dropped future can't wait for the server, and nothing else could end its transaction: the stream's next baton is in
//! the answer to the exchange that is under way. So the exchange itself is handed over, as it is, to a thread that reads
//! its answer and rolls back. The thread is there only while there is something to end.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use kera_async::{block_on, Limit, Reactor};
use keratine_client::{ClientError, Response};

use crate::session::{Ending, Exchange, Session};

/// How long the exchange that was under way may still take, in milliseconds. A statement that takes longer is given up with
/// its HTTP request, and the server ends the stream of one that is still running at once.
const ANSWER_MILLIS: u64 = 500;

/// How long the rollback may take, in milliseconds: by then the server has ended the transaction for whoever waits.
const ROLLBACK_MILLIS: u64 = 5000;

/// The most transactions that are being ended at once, each with an HTTP exchange. Those past it are left to the server's
/// own limits, so that clients that leave faster than a slow server answers don't pile up sockets here.
pub const MOST: usize = 100;

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

/// An exchange with what came of sending it.
type Answered = (Exchange, Result<Response, ClientError>);

/// An exchange under way, which owns all that it needs, so that it can outlive the call that sent it.
type Sent = Pin<Box<dyn Future<Output = Answered> + Send>>;

/// The transactions that are being ended, for all connections of the same options.
#[derive(Default)]
pub struct Endings {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Those that the thread hasn't taken up yet.
    came: Vec<Task>,
    /// How many there are, those that the thread has among them.
    count: usize,
    has_thread: bool,
    /// Wakes the thread, while it sleeps.
    waker: Option<Waker>,
}

impl Endings {
    /// Has the thread run `task`, and starts it if there is none. It never waits. If there are too many already, or no
    /// thread can be started, `task` is dropped.
    fn add(self: &Arc<Self>, task: Task) {
        let mut state = self.state.lock().unwrap();
        if state.count >= MOST {
            // Dropped after the lock is let go, since that closes a connection.
            drop(state);
            drop(task);
            return;
        }
        state.count += 1;
        state.came.push(task);
        if state.has_thread {
            let waker = state.waker.take();
            drop(state);
            if let Some(waker) = waker {
                waker.wake();
            }
            return;
        }
        let mine = self.clone();
        match thread::Builder::new().name(String::from("keratine-libsql")).spawn(move || run(&mine)) {
            Ok(_) => state.has_thread = true,
            Err(_) => {
                state.count -= 1;
                let refused = state.came.pop();
                drop(state);
                drop(refused);
            }
        }
    }

    /// How many transactions are being ended, and whether the thread is there.
    #[cfg(test)]
    pub fn waits(&self) -> (usize, bool) {
        let state = self.state.lock().unwrap();
        (state.count, state.has_thread)
    }
}

/// The thread's work: all that there is at the same time, so that none waits for another, until nothing is left.
fn run(endings: &Endings) {
    let mut tasks: Vec<Task> = Vec::new();
    block_on(poll_fn(|context: &mut Context<'_>| loop {
        {
            let mut state = endings.state.lock().unwrap();
            tasks.append(&mut state.came);
            state.waker = Some(context.waker().clone());
        }
        let before = tasks.len();
        tasks.retain_mut(|task| task.as_mut().poll(context).is_pending());
        let mut state = endings.state.lock().unwrap();
        state.count -= before - tasks.len();
        // One that came since took the waker, or found none to take: it is run now.
        if state.came.is_empty() {
            if !tasks.is_empty() {
                return Poll::Pending;
            }
            state.has_thread = false;
            state.waker = None;
            return Poll::Ready(());
        }
    }))
}

/// Ends the transaction of `session`, after what is under way in it, if anything is.
async fn end(mut session: Session, reactor: Reactor, sent: Option<Sent>) {
    if let Some(sent) = sent {
        let Ok((exchange, answered)) = reactor.timeout(Limit::new("the answer", Duration::from_millis(ANSWER_MILLIS)), sent).await else { return };
        // Its error, if it is one, was for the call that is gone.
        let _ = session.answered(&exchange, answered);
    }
    // No exchange if the one before has ended it, as a COMMIT has, or if its stream is lost.
    if let Ok(Ending { exchange: Some(exchange), .. }) = session.end(false) {
        let rollback = session.client().send_async(&reactor, &exchange.request);
        let _ = reactor.timeout(Limit::new("the rollback", Duration::from_millis(ROLLBACK_MILLIS)), rollback).await;
    }
}

/// Has the transaction of `session` ended by the thread, once nobody is left who could end it.
pub fn hand_over(session: &mut Session, reactor: &Reactor, sent: Option<Sent>) {
    let endings = session.endings().clone();
    endings.add(Box::pin(end(session.hand_over(), reactor.clone(), sent)));
}

/// Sends an exchange of a transaction. Dropped halfway, it hands the exchange over, and the transaction with it.
pub struct Sending<'a> {
    session: &'a mut Session,
    reactor: &'a Reactor,
    /// `None` once the answer is here.
    sent: Option<Sent>,
}

impl<'a> Sending<'a> {
    pub fn new(session: &'a mut Session, reactor: &'a Reactor, exchange: Exchange) -> Sending<'a> {
        let client = session.shared_client();
        let waits_on = reactor.clone();
        let sent: Sent = Box::pin(async move {
            let answered = client.send_async(&waits_on, &exchange.request).await;
            (exchange, answered)
        });
        Sending { session, reactor, sent: Some(sent) }
    }
}

impl Future for Sending<'_> {
    type Output = Answered;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Answered> {
        let Some(sent) = &mut self.sent else { return Poll::Pending };
        let polled = sent.as_mut().poll(context);
        if polled.is_ready() {
            self.sent = None;
        }
        polled
    }
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        if let Some(sent) = self.sent.take() {
            hand_over(self.session, self.reactor, Some(sent));
        }
    }
}
