//! How long a wait may last, by the setting that says so, which the error names when it runs out.

use std::fmt;
use std::io;
use std::time::Duration;

/// A length of time and the name of what set it, such as `read_timeout`, for the error of a wait that lasted longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    name: &'static str,
    length: Duration,
}

impl Limit {
    pub fn new(name: &'static str, length: Duration) -> Limit {
        Limit { name, length }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn length(&self) -> Duration {
        self.length
    }
}

/// `30 s (read_timeout)`, or `1500 ms (read_timeout)` where it is no whole number of seconds.
impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.length.subsec_nanos() == 0 {
            write!(f, "{} s ({})", self.length.as_secs(), self.name)
        } else {
            write!(f, "{} ms ({})", self.length.as_millis().max(1), self.name)
        }
    }
}

/// The limit given to `Reactor::timeout` ran out before the future was ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed {
    limit: Limit,
}

impl Elapsed {
    pub(crate) fn new(limit: Limit) -> Elapsed {
        Elapsed { limit }
    }

    pub fn limit(&self) -> Limit {
        self.limit
    }
}

impl fmt::Display for Elapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not done within {}", self.limit)
    }
}

impl std::error::Error for Elapsed {}

impl From<Elapsed> for io::Error {
    fn from(elapsed: Elapsed) -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, elapsed.to_string())
    }
}

/// Whether `error` says that a `Limit` ran out, and not that the kernel gave the connection up, as it does with
/// `ETIMEDOUT` for a peer that has vanished; the kind of both is `TimedOut`.
pub fn ran_out(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut && error.raw_os_error().is_none()
}
