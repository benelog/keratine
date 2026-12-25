//! The addresses of a name, looked up on threads, since std's `to_socket_addrs` blocks.
//!
//! A thread starts with each question, up to a limit, and ends when no question is left.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;

use crate::limit::Limit;
use crate::reactor::Reactor;

type Answer = io::Result<Vec<SocketAddr>>;

pub(crate) struct Names {
    most_threads: usize,
    /// What a thread runs: std's resolver, or a test's.
    resolve: Arc<dyn Fn(String, u16) -> Answer + Send + Sync>,
    state: Mutex<State>,
}

struct State {
    questions: VecDeque<Question>,
    /// Those that ask, by the question's key. One that was dropped has no place here, and its answer goes nowhere.
    asking: BTreeMap<u64, Asking>,
    threads: usize,
    last: u64,
}

struct Question {
    key: u64,
    host: String,
    port: u16,
}

enum Asking {
    Waiting(Waker),
    Answered(Answer),
}

impl Names {
    pub(crate) fn new(most_threads: usize) -> Names {
        Names::by(most_threads, Arc::new(|host: String, port: u16| Ok((host.as_str(), port).to_socket_addrs()?.collect())))
    }

    pub(crate) fn by(most_threads: usize, resolve: Arc<dyn Fn(String, u16) -> Answer + Send + Sync>) -> Names {
        let state = State { questions: VecDeque::new(), asking: BTreeMap::new(), threads: 0, last: 0 };
        Names { most_threads: most_threads.max(1), resolve, state: Mutex::new(state) }
    }

    pub(crate) fn waits(&self) -> usize {
        self.state.lock().unwrap().asking.len()
    }

    #[cfg(test)]
    pub(crate) fn threads(&self) -> usize {
        self.state.lock().unwrap().threads
    }
}

/// Puts a question, starts a thread for it if it may, and gives its key.
fn ask(names: &Arc<Names>, host: &str, port: u16, waker: Waker) -> io::Result<u64> {
    let mut state = names.state.lock().unwrap();
    state.last = state.last.wrapping_add(1);
    let key = state.last;
    state.questions.push_back(Question { key, host: String::from(host), port });
    state.asking.insert(key, Asking::Waiting(waker));
    // Every thread has a question in hand, or is about to take one of those before this.
    if state.threads < names.most_threads {
        let mine = names.clone();
        match thread::Builder::new().name(String::from("kera-async-names")).spawn(move || answer(&mine)) {
            Ok(_) => state.threads += 1,
            // One of the others will come to it.
            Err(_) if state.threads > 0 => {}
            Err(error) => {
                state.questions.pop_back();
                let asked = state.asking.remove(&key);
                drop(state);
                drop(asked);
                return Err(error);
            }
        }
    }
    Ok(key)
}

/// A thread's work: every question that it finds.
fn answer(names: &Names) {
    loop {
        let question = {
            let mut state = names.state.lock().unwrap();
            match state.questions.pop_front() {
                Some(question) => question,
                None => {
                    state.threads -= 1;
                    return;
                }
            }
        };
        let answer = (*names.resolve)(question.host, question.port);
        let woken = {
            let mut state = names.state.lock().unwrap();
            match state.asking.get_mut(&question.key) {
                Some(asking) => Some(std::mem::replace(asking, Asking::Answered(answer))),
                None => None,
            }
        };
        if let Some(Asking::Waiting(waker)) = woken {
            waker.wake();
        }
    }
}

/// A question that waits for its answer.
struct LookUp<'a> {
    names: Arc<Names>,
    host: &'a str,
    port: u16,
    key: Option<u64>,
}

impl Future for LookUp<'_> {
    type Output = Answer;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Answer> {
        let waker = context.waker().clone();
        let Some(key) = self.key else {
            self.key = Some(ask(&self.names, self.host, self.port, waker)?);
            return Poll::Pending;
        };
        let found = {
            let mut state = self.names.state.lock().unwrap();
            match state.asking.remove(&key) {
                Some(Asking::Waiting(old)) => {
                    state.asking.insert(key, Asking::Waiting(waker));
                    Some(Asking::Waiting(old))
                }
                found => found,
            }
        };
        match found {
            Some(Asking::Answered(answer)) => {
                self.key = None;
                Poll::Ready(answer)
            }
            _ => Poll::Pending,
        }
    }
}

impl Drop for LookUp<'_> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else { return };
        let asked = {
            let mut state = self.names.state.lock().unwrap();
            state.questions.retain(|question| question.key != key);
            state.asking.remove(&key)
        };
        drop(asked);
    }
}

impl Reactor {
    /// The addresses of `host` with `port`, in the order that std's resolver gives them. An IP address is its own answer,
    /// with no thread.
    ///
    /// Dropped, or out of time, it leaves a thread that has begun to its end, which a resolver's own timeouts bring.
    pub async fn look_up(&self, host: &str, port: u16, limit: Option<Limit>) -> io::Result<Vec<SocketAddr>> {
        if let Ok(address) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(address, port)]);
        }
        let asking = LookUp { names: self.ends.names.clone(), host, port, key: None };
        let Some(limit) = limit else { return asking.await };
        match self.timeout(limit, asking).await {
            Ok(answer) => answer,
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("no address of {} for {}", host, limit))),
        }
    }
}
