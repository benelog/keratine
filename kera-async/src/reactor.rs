//! The thread that wakes futures, and what it knows of those that wait.
//!
//! There is one `epoll` set, and one queue of timers by their time, whose first says how long the thread may sleep.
//! Each socket is in the set from its making to its drop, and reports nothing unless a future waits for it: a wait arms
//! it for one event (`EPOLLONESHOT`), and Linux looks at the socket's state as it does, so what came just before the wait
//! began is reported too.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::RawFd;
use std::sync::{Arc, Mutex};
use std::task::Waker;
use std::thread;
use std::time::{Duration, Instant};

use crate::names::Names;
use crate::system::{Epoll, Event, Signal, EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLONESHOT, EPOLLOUT, EPOLLRDHUP};
use crate::tcp::Interest;

/// The token of the thread's own signal; sockets' begin at 1.
const SIGNAL: u64 = 0;

/// Wakes the futures that wait for sockets, times and names. Every clone is the same one.
///
/// Its thread ends once the last clone is gone, and the last `TcpStream` and future made with it.
#[derive(Clone)]
pub struct Reactor {
    pub(crate) ends: Arc<Ends>,
}

/// What a reactor is started with.
#[derive(Clone, Debug)]
pub struct ReactorConfig {
    /// The most threads that look names up at once, 4 by default and at least 1. More questions than that wait for one
    /// of them, which can take a resolver's whole timeout if no name server answers. A thread ends when no question is left.
    pub lookup_threads: usize,
}

impl Default for ReactorConfig {
    fn default() -> ReactorConfig {
        ReactorConfig { lookup_threads: 4 }
    }
}

/// How many wait, for logs and for tests that nothing was left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    /// Waits for a socket, of which one socket may have several.
    pub sockets: usize,
    /// Sleeps, those that time a wait for a socket among them.
    pub timers: usize,
    /// Questions for a name's addresses.
    pub names: usize,
}

/// What the reactor's users share: the last of them ends the thread.
pub(crate) struct Ends {
    pub(crate) core: Arc<Core>,
    pub(crate) names: Arc<Names>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        self.core.end();
    }
}

impl Reactor {
    /// Starts the thread. It comes after `Shutdown::subscribe` and `std::signal::Signals::new`, which refuse once any
    /// thread has started.
    pub fn start() -> io::Result<Reactor> {
        Reactor::start_with(ReactorConfig::default())
    }

    pub fn start_with(config: ReactorConfig) -> io::Result<Reactor> {
        Reactor::over(Names::new(config.lookup_threads))
    }

    pub(crate) fn over(names: Names) -> io::Result<Reactor> {
        let core = Arc::new(Core::new()?);
        let mine = core.clone();
        thread::Builder::new().name(String::from("kera-async")).spawn(move || run(&mine))?;
        Ok(Reactor { ends: Arc::new(Ends { core, names: Arc::new(names) }) })
    }

    /// How many wait now.
    pub fn waits(&self) -> Waits {
        let (sockets, timers) = self.ends.core.waits();
        Waits { sockets, timers, names: self.ends.names.waits() }
    }
}

fn run(core: &Core) {
    let mut events = Vec::new();
    while let Some(longest) = core.plan() {
        core.turn(&mut events, longest);
    }
}

/// The set, the timers and the waits, without the thread.
pub(crate) struct Core {
    pub(crate) epoll: Epoll,
    signal: Signal,
    /// Never held while a waker is cloned, woken or dropped, since those run its owner's code.
    state: Mutex<State>,
}

struct State {
    /// By time, and then by the order that they came.
    timers: BTreeMap<(Instant, u64), Waker>,
    /// By token.
    sockets: BTreeMap<u64, Socket>,
    /// The last number given to a timer, a socket or a wait. None is given twice.
    last: u64,
    /// When the thread wakes by itself, if it does.
    wakes_at: Option<Instant>,
    has_ended: bool,
    /// How often the thread has looked.
    turns: u64,
}

struct Socket {
    fd: RawFd,
    /// What the set reports of it, until it has: what all its waits ask for, or 0.
    armed: u32,
    waits: Vec<Waiting>,
}

struct Waiting {
    key: u64,
    events: u32,
    waker: Waker,
}

impl State {
    fn number(&mut self) -> u64 {
        // 2^64 of them are never reached.
        self.last = self.last.wrapping_add(1);
        self.last
    }
}

fn events_of(interest: Interest) -> u32 {
    match interest {
        Interest::Read => EPOLLIN | EPOLLRDHUP,
        Interest::Write => EPOLLOUT,
        Interest::Either => EPOLLIN | EPOLLRDHUP | EPOLLOUT,
    }
}

impl Core {
    pub(crate) fn new() -> io::Result<Core> {
        let epoll = Epoll::new()?;
        let signal = Signal::new()?;
        epoll.add(signal.fd(), EPOLLIN, SIGNAL)?;
        let state = State {
            timers: BTreeMap::new(),
            sockets: BTreeMap::new(),
            last: SIGNAL,
            wakes_at: None,
            has_ended: false,
            turns: 0,
        };
        Ok(Core { epoll, signal, state: Mutex::new(state) })
    }

    fn end(&self) {
        self.state.lock().unwrap().has_ended = true;
        self.signal.raise();
    }

    fn waits(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap();
        (state.sockets.values().map(|socket| socket.waits.len()).sum(), state.timers.len())
    }

    // What the thread does, over and over: `plan`, and a `turn` of that length.

    /// How long the thread may sleep, or `None` once it has to end.
    pub(crate) fn plan(&self) -> Option<Duration> {
        let mut state = self.state.lock().unwrap();
        if state.has_ended {
            return None;
        }
        state.turns = state.turns.wrapping_add(1);
        state.wakes_at = state.timers.keys().next().map(|(at, _)| *at);
        Some(match state.wakes_at {
            Some(at) => at.saturating_duration_since(Instant::now()),
            None => Duration::MAX,
        })
    }

    /// Sleeps for up to `longest`, and wakes those whose sockets or times have come. `events` is only room to use again.
    pub(crate) fn turn(&self, events: &mut Vec<Event>, longest: Duration) {
        if self.epoll.wait(events, longest).is_err() {
            // Nothing that a program does here makes it fail; if it did, the timers would still be woken.
            events.clear();
            thread::sleep(longest.min(Duration::from_millis(10)));
        }
        self.handle(events);
    }

    /// Wakes those whom `events` concern, and those whose times have come.
    pub(crate) fn handle(&self, events: &[Event]) {
        if events.iter().any(|event| event.token == SIGNAL) {
            // Before the next `plan`, which finds what it was raised for until now; after it, a raise would be lost.
            self.signal.clear();
        }
        let mut woken: Vec<Waker> = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            for event in events {
                // A socket that was dropped since has no entry, and none that came after it has its token, even if it
                // has its descriptor.
                if let Some(socket) = state.sockets.get_mut(&event.token) {
                    self.report(socket, *event, &mut woken);
                }
            }
            let now = Instant::now();
            while let Some((at, _)) = state.timers.keys().next().copied() {
                if at > now {
                    break;
                }
                if let Some((_, waker)) = state.timers.pop_first() {
                    woken.push(waker);
                }
            }
        }
        for waker in woken {
            waker.wake();
        }
    }

    /// Moves the wakers of the waits that `event` ends to `woken`, and arms the socket for those that are left.
    fn report(&self, socket: &mut Socket, event: Event, woken: &mut Vec<Waker>) {
        socket.armed = 0;
        let is_broken = event.events & (EPOLLERR | EPOLLHUP) != 0;
        let mut left = Vec::new();
        for wait in std::mem::take(&mut socket.waits) {
            if is_broken || wait.events & event.events != 0 {
                woken.push(wait.waker);
            } else {
                left.push(wait);
            }
        }
        socket.waits = left;
        if self.arm(socket, event.token).is_err() {
            // They try, and wait again, and are told why they can't.
            woken.extend(std::mem::take(&mut socket.waits).into_iter().map(|wait| wait.waker));
        }
    }

    /// Has the set report what the socket's waits ask for, once.
    fn arm(&self, socket: &mut Socket, token: u64) -> io::Result<()> {
        let wanted = socket.waits.iter().fold(0, |events, wait| events | wait.events);
        if wanted != socket.armed {
            self.epoll.change(socket.fd, wanted | EPOLLONESHOT, token)?;
            socket.armed = wanted;
        }
        Ok(())
    }

    // Sockets.

    /// Puts `fd` in the set, and gives its token.
    pub(crate) fn add_socket(&self, fd: RawFd) -> io::Result<u64> {
        let mut state = self.state.lock().unwrap();
        let token = state.number();
        self.epoll.add(fd, EPOLLONESHOT, token)?;
        state.sockets.insert(token, Socket { fd, armed: 0, waits: Vec::new() });
        Ok(token)
    }

    /// Takes a socket out of the set, before its descriptor is closed: Linux keeps one there whose descriptor was copied,
    /// after which it can't be taken out.
    pub(crate) fn remove_socket(&self, token: u64) {
        let removed = {
            let mut state = self.state.lock().unwrap();
            let removed = state.sockets.remove(&token);
            if let Some(socket) = &removed {
                let _ = self.epoll.remove(socket.fd);
            }
            removed
        };
        drop(removed);
    }

    /// Begins a wait for the socket, and gives its key.
    pub(crate) fn add_wait(&self, token: u64, interest: Interest, waker: Waker) -> io::Result<u64> {
        let mut state = self.state.lock().unwrap();
        let key = state.number();
        let Some(socket) = state.sockets.get_mut(&token) else {
            drop(state);
            return Err(io::Error::new(io::ErrorKind::NotConnected, "the socket is closed"));
        };
        socket.waits.push(Waiting { key, events: events_of(interest), waker });
        if let Err(error) = self.arm(socket, token) {
            let refused = socket.waits.pop();
            drop(state);
            drop(refused);
            return Err(error);
        }
        Ok(key)
    }

    /// Whether the wait is over. If it isn't, `waker` is the one to wake from now on.
    pub(crate) fn is_over(&self, token: u64, key: u64, waker: Waker) -> bool {
        let unused = {
            let mut state = self.state.lock().unwrap();
            let waits = state.sockets.get_mut(&token).map(|socket| &mut socket.waits);
            match waits.and_then(|waits| waits.iter_mut().find(|wait| wait.key == key)) {
                Some(wait) => Ok(std::mem::replace(&mut wait.waker, waker)),
                None => Err(waker),
            }
        };
        unused.is_err()
    }

    /// Takes back a wait that is given up.
    pub(crate) fn remove_wait(&self, token: u64, key: u64) {
        let removed = {
            let mut state = self.state.lock().unwrap();
            let Some(socket) = state.sockets.get_mut(&token) else { return };
            let Some(index) = socket.waits.iter().position(|wait| wait.key == key) else { return };
            let removed = socket.waits.swap_remove(index);
            // If it fails, the thread is woken once for nobody.
            let _ = self.arm(socket, token);
            removed
        };
        drop(removed);
    }

    // Timers.

    /// Has `waker` woken at `at`: in the place that `key` names, or in a new one, whose key it gives.
    pub(crate) fn set_timer(&self, at: Instant, key: Option<u64>, waker: Waker) -> u64 {
        let (key, is_first, replaced) = {
            let mut state = self.state.lock().unwrap();
            let key = match key {
                Some(key) => key,
                None => state.number(),
            };
            let replaced = state.timers.insert((at, key), waker);
            let is_first = state.wakes_at.is_none_or(|wakes_at| at < wakes_at);
            if is_first {
                state.wakes_at = Some(at);
            }
            (key, is_first, replaced)
        };
        drop(replaced);
        if is_first {
            self.signal.raise();
        }
        key
    }

    pub(crate) fn remove_timer(&self, at: Instant, key: u64) {
        let removed = self.state.lock().unwrap().timers.remove(&(at, key));
        drop(removed);
    }

    #[cfg(test)]
    pub(crate) fn turns(&self) -> u64 {
        self.state.lock().unwrap().turns
    }
}
