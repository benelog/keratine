//! The TCP socket under a driver that speaks a database server's protocol: it holds each wait for the server to a
//! limit, to read and to write, and says which limit it was when one runs out.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use crate::DbError;

/// How long a wait for the server may last, by the setting that says so, which the error names when it runs out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The driver's `connect_timeout`, while a connection is made and logs in.
    ConnectTimeout(Duration),
    /// What was left of the pool's `acquire_timeout`, for `Connect::connect_within`.
    AcquireTimeout(Duration),
    /// The pool's limit for `Connection::is_alive`.
    LivenessCheck(Duration),
    /// The driver's `read_timeout`, while a statement runs.
    ReadTimeout(Duration),
}

impl Limit {
    pub fn length(&self) -> Duration {
        match self {
            Limit::ConnectTimeout(length) | Limit::AcquireTimeout(length) | Limit::LivenessCheck(length) | Limit::ReadTimeout(length) => *length,
        }
    }

    /// The setting that it came from, as messages name it.
    pub fn name(&self) -> &'static str {
        match self {
            Limit::ConnectTimeout(_) => "connect_timeout",
            Limit::AcquireTimeout(_) => "what was left of acquire_timeout",
            Limit::LivenessCheck(_) => "the check of a resting connection",
            Limit::ReadTimeout(_) => "read_timeout",
        }
    }

    /// What to say of a wait for `server` to send something that lasted longer than this.
    pub fn sent_nothing(&self, server: &str) -> String {
        let mut message = format!("the {} server sent nothing for {} ({})", server, written(self.length()), self.name());
        if let Limit::ReadTimeout(_) = self {
            message.push_str(", and may still finish the statement");
        }
        message
    }

    /// What to say of a wait for `server` to take more bytes that lasted longer than this.
    pub fn took_nothing(&self, server: &str) -> String {
        format!("the {} server took nothing more for {} ({})", server, written(self.length()), self.name())
    }
}

/// `30 s`, or `1500 ms` where it is no whole number of seconds.
fn written(length: Duration) -> String {
    if length.subsec_nanos() == 0 { format!("{} s", length.as_secs()) } else { format!("{} ms", length.as_millis().max(1)) }
}

/// The most bytes that one write hands to Linux while a limit is in force.
const PART: usize = 65536;

/// A TCP stream to a database server, whose reads and writes wait no longer than the limit in force.
///
/// A write waits when the server, or the network, takes no more bytes and the socket's buffers are full. A longer one
/// goes in parts of 64 KiB, each held to the limit by itself, so a large statement may take longer than the limit in all.
///
/// Linux reports a socket's timeout as `Resource temporarily unavailable (os error 11)`, which names neither the limit
/// nor its length. So a wait that runs out of time gives an error that says both, and `failure` gives it again: what
/// lies over the socket may put an error of its own in its place, as TLS does.
pub struct Socket {
    stream: TcpStream,
    /// The server as messages call it, such as `PostgreSQL`.
    server: &'static str,
    limit: Option<Limit>,
    /// What the last read or write says if it ran out of time.
    ran_out: Option<String>,
}

impl Socket {
    /// `stream` with no limit; `server` is what messages call the server, such as `PostgreSQL`.
    pub fn new(stream: TcpStream, server: &'static str) -> Socket {
        Socket { stream, server, limit: None, ran_out: None }
    }

    /// Holds each read and each write from now on to `limit`, or to none.
    pub fn set_limit(&mut self, limit: Option<Limit>) {
        self.limit = limit;
        let length = limit.map(|limit| limit.length());
        let _ = self.stream.set_read_timeout(length);
        let _ = self.stream.set_write_timeout(length);
    }

    /// The error of kind `Connection` for a read or a write that failed with `error`, here or in what lies over the
    /// socket: the limit that ran out, if one did, and `error` otherwise.
    pub fn failure(&self, error: &io::Error) -> DbError {
        match &self.ran_out {
            Some(message) => DbError::connection(message),
            None => DbError::connection(&format!("lost the {} connection: {}", self.server, error)),
        }
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.ran_out = None;
        match (self.stream.read(buffer), self.limit) {
            (Err(error), Some(limit)) if is_timeout(&error) => {
                let message = limit.sent_nothing(self.server);
                self.ran_out = Some(message.clone());
                Err(io::Error::new(error.kind(), message))
            }
            (read, _) => read,
        }
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.ran_out = None;
        let limit = match self.limit {
            Some(limit) => limit,
            None => return self.stream.write(bytes),
        };
        let part = &bytes[..bytes.len().min(PART)];
        let started = Instant::now();
        let kind = match self.stream.write(part) {
            // A write that ran out of time after the buffers had room for some of it is a short one to Linux, and the
            // next would wait as long again. Linux counts in ticks of up to 10 ms, so it may wake a little early.
            Ok(count) if count < part.len() && started.elapsed() + Duration::from_millis(20) >= limit.length() => io::ErrorKind::TimedOut,
            Err(error) if is_timeout(&error) => error.kind(),
            written => return written,
        };
        let message = limit.took_nothing(self.server);
        self.ran_out = Some(message.clone());
        Err(io::Error::new(kind, message))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
