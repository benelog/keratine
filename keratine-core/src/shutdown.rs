//! Stopping on SIGTERM, which a container's runtime, Kubernetes and systemd send before they kill a process, and on
//! SIGINT, which Ctrl-C sends.
//!
//! No handler runs: Rattle's `std::signal` blocks the signals and reads them from a descriptor, which works only if
//! every thread blocks them, and a thread blocks what its parent blocked when it started. So the subscription comes
//! first in `main`, and `Signals::new` refuses once any thread has started, which `subscribe` passes on.

use std::io;
use std::os::fd::AsRawFd;
use std::signal::{Signal, Signals};
use std::time::Duration;

use crate::poll::{Interest, Poll};

/// SIGTERM and SIGINT, taken from the moment of `subscribe`, for `Server::stop_on`.
///
/// ```ignore
/// fn main() {
///     let shutdown = Shutdown::subscribe().expect("first in main, before any thread");
///     // ... tracing, the database, the app
///     let server = app.start(8080)?;
///     let stopped = server.stop_on(shutdown);
///     // flush the traces and the logs, then return
/// }
/// ```
pub struct Shutdown {
    signals: Signals,
}

impl Shutdown {
    /// Takes SIGTERM and SIGINT from now on: one that comes stays pending until `Server::stop_on` reads it, so one
    /// sent while the program starts stops the server as soon as it has started.
    ///
    /// It has to be called before anything starts a thread, such as `Otel::start` or a database's pool, and fails
    /// once a thread has started. A program that subscribes and then never calls `stop_on` can't be stopped by
    /// either signal, only killed.
    pub fn subscribe() -> io::Result<Shutdown> {
        match Signals::new(&[Signal::Terminate, Signal::Interrupt]) {
            Ok(signals) => Ok(Shutdown { signals }),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Shutdown::subscribe has to come before any thread starts, first in main",
            )),
            Err(error) => Err(error),
        }
    }

    /// Waits for SIGTERM or SIGINT, and takes it.
    pub fn wait(&self) -> io::Result<Signal> {
        self.signals.wait()
    }
}

/// A signal's name, as `kill -l` gives it.
pub(crate) fn name(signal: Signal) -> &'static str {
    match signal {
        Signal::Hangup => "SIGHUP",
        Signal::Interrupt => "SIGINT",
        Signal::Quit => "SIGQUIT",
        Signal::User1 => "SIGUSR1",
        Signal::User2 => "SIGUSR2",
        Signal::Terminate => "SIGTERM",
        Signal::WindowChange => "SIGWINCH",
    }
}

/// Watches for a second signal while the server stops.
pub(crate) struct Watch<'s> {
    poll: Poll,
    shutdown: &'s Shutdown,
}

impl<'s> Watch<'s> {
    /// `None` if Linux gives no `epoll`; the server then stops as `stop` does, and only SIGKILL cuts it short.
    pub(crate) fn new(shutdown: &'s Shutdown) -> Option<Watch<'s>> {
        let poll = Poll::new().ok()?;
        poll.add(shutdown.signals.as_raw_fd(), Interest::Always, 0).ok()?;
        Some(Watch { poll, shutdown })
    }

    /// Waits up to `wait`, and ends the process at once if a second signal comes meanwhile, with the status that a
    /// shell gives a process that the signal killed, as its default action would have.
    pub(crate) fn wait(&self, wait: Duration) {
        match self.wait_for(wait) {
            None => {}
            Some(Ok(signal)) => {
                // Not `eprintln!`, which panics on a standard error that can't be written, as on a full disk (#74).
                let _ = writeln!(std::io::stderr(), "keratine: {} came again while stopping; ending at once", name(signal));
                std::process::exit(128 + signal.number() as i32);
            }
            Some(Err(_)) => std::process::exit(1),
        }
    }

    /// Waits up to `wait` for another signal, and takes it: `None` if none came, as when the wait was interrupted.
    pub(crate) fn wait_for(&self, wait: Duration) -> Option<io::Result<Signal>> {
        let mut tokens = Vec::new();
        if self.poll.wait(&mut tokens, wait, true).is_err() {
            std::thread::sleep(wait);
            return None;
        }
        if tokens.is_empty() {
            return None;
        }
        Some(self.shutdown.wait())
    }
}
