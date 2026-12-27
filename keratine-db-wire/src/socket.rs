//! The TCP socket of a `Wire` that blocks, which holds each wait for the server to a limit, to read and to write.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// The most bytes that one write hands to Linux while a limit is in force.
const PART: usize = 65536;

/// A TCP stream to a database server, whose reads and writes wait no longer than the limit in force.
///
/// A write waits when the server, or the network, takes no more bytes and the socket's buffers are full. A longer one
/// goes in parts of 64 KiB, each held to the limit by itself, so a large statement may take longer than the limit in all.
///
/// A wait that runs out of time gives the bare error, which `ran_out` tells from others. Linux's says `Resource
/// temporarily unavailable (os error 11)`, so the `Wire` puts a message in its place that names the limit and the server.
pub(crate) struct Socket {
    stream: TcpStream,
    /// How long each wait may last.
    limit: Option<Duration>,
}

impl Socket {
    /// `stream` with no limit.
    pub(crate) fn new(stream: TcpStream) -> Socket {
        Socket { stream, limit: None }
    }

    /// Holds each read and each write from now on to `limit`, or to none.
    pub(crate) fn set_limit(&mut self, limit: Option<Duration>) {
        self.limit = limit;
        let _ = self.stream.set_read_timeout(limit);
        let _ = self.stream.set_write_timeout(limit);
    }
}

/// Whether `error`, from a `Socket` with a limit, says that a wait ran out of time. The kernel's `ETIMEDOUT`, for a server
/// that it has given up by itself, is of the same kind and counts too.
pub(crate) fn ran_out(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buffer)
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let limit = match self.limit {
            Some(limit) => limit,
            None => return self.stream.write(bytes),
        };
        let part = &bytes[..bytes.len().min(PART)];
        let started = Instant::now();
        match self.stream.write(part) {
            // A write that ran out of time after the buffers had room for some of it is a short one to Linux, and the
            // next would wait as long again. Linux counts in ticks of up to 10 ms, so it may wake a little early.
            Ok(count) if count < part.len() && started.elapsed() + Duration::from_millis(20) >= limit => Err(io::Error::from(io::ErrorKind::TimedOut)),
            written => written,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
