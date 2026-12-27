//! The TCP socket of a `Wire` that blocks, which holds each wait for the server to a limit, to read and to write.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use kera_async::Stall;

/// A TCP stream to a database server, whose reads and writes wait no longer than the limit in force.
///
/// A write waits when the server, or the network, takes no more bytes and the socket's buffers are full. The limit is for
/// how long the server takes nothing, and begins again whenever it takes some, so a large statement may take longer in all.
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
        // A write waits in slices, after each of which it looks whether the server has taken any.
        let _ = self.stream.set_write_timeout(limit.map(Stall::slice));
    }

    /// Writes all of `bytes`, and fails with what `ran_out` tells once the server has taken nothing for as long as the
    /// limit, or up to two slices more. `Stall` says why it waits in slices.
    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(limit) = self.limit else { return self.stream.write_all(bytes) };
        let mut stall = Stall::new(limit);
        let mut rest = bytes;
        while !rest.is_empty() {
            let tried = Instant::now();
            match self.stream.write(rest) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the socket took no byte")),
                Ok(count) => {
                    rest = rest.get(count..).unwrap_or(&[]);
                    // Linux gives a write that ran out of time as a short one if any of it had gone, however long before
                    // its end. That was within the slice.
                    stall.took();
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && !stall.is_over(tried) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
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
