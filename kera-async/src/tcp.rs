//! A TCP socket whose waits are futures.

use std::future::Future;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use crate::budget::Budget;
use crate::limit::{ran_out, Limit};
use crate::reactor::{Ends, Reactor};
use crate::stall::Stall;
use crate::system::begin_to_connect;
use crate::timer::Sleep;

/// A connected TCP socket. It takes `&self` to read and to write, so one future may read while another writes; two that
/// read at once each get a part of what comes.
///
/// A `limit` holds each wait for the peer by itself, and begins again with every byte that gets through; `Reactor::timeout`
/// holds several together. With `None`, a wait lasts for as long as the kernel keeps the connection.
///
/// TLS and the like go over it by `read` and `write`, or by `try_read`, `try_write` and `wait`: try what the layer above
/// wants, and wait for the socket when it says `WouldBlock`, with a `Budget` for what never says it.
pub struct TcpStream {
    stream: std::net::TcpStream,
    ends: Arc<Ends>,
    token: u64,
    /// What `read` has read since it last waited.
    budget: Budget,
}

/// What to wait for. An error, or the end of the connection, ends every wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    /// Bytes to read, or the end of what the peer sends.
    Read,
    /// Room to write.
    Write,
    /// The first of the two.
    Either,
}

impl TcpStream {
    /// Connects to one address. The caller goes on to a name's next address if this one fails.
    pub async fn connect(reactor: &Reactor, address: SocketAddr, limit: Option<Limit>) -> io::Result<TcpStream> {
        let (stream, is_connected) = begin_to_connect(&address)?;
        // Into the set only now: Linux says of a socket that hasn't begun to connect that it is hung up and can be written.
        let stream = TcpStream::register(reactor, stream)?;
        if is_connected {
            return Ok(stream);
        }
        match (stream.wait(Interest::Write, limit).await, limit) {
            (Err(error), Some(limit)) if ran_out(&error) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("no connection to {} for {}", address, limit)));
            }
            (waited, _) => waited?,
        }
        match stream.stream.take_error()? {
            Some(error) => Err(error),
            None => Ok(stream),
        }
    }

    /// Takes a connected socket, such as one that a listener accepted, and makes it non-blocking.
    pub fn from_std(reactor: &Reactor, stream: std::net::TcpStream) -> io::Result<TcpStream> {
        stream.set_nonblocking(true)?;
        TcpStream::register(reactor, stream)
    }

    fn register(reactor: &Reactor, stream: std::net::TcpStream) -> io::Result<TcpStream> {
        let token = reactor.ends.core.add_socket(stream.as_raw_fd())?;
        Ok(TcpStream { stream, ends: reactor.ends.clone(), token, budget: Budget::new() })
    }

    /// The socket, for its addresses and options, and for `shutdown`. It has to stay non-blocking.
    pub fn get_ref(&self) -> &std::net::TcpStream {
        &self.stream
    }

    /// Reads up to `buffer.len()` bytes, waiting for the first, and gives their number: 0 once the peer has ended its side.
    /// Dropped while it waits, it has read nothing.
    ///
    /// Reads that find their bytes there have a `Budget` together, and the one after it is spent gives the thread back
    /// first, which `limit` doesn't count, since nobody waits for the peer.
    pub async fn read(&self, buffer: &mut [u8], limit: Option<Limit>) -> io::Result<usize> {
        loop {
            self.budget.pause().await;
            match self.try_read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Ok(count) => {
                    self.budget.spend(count);
                    return Ok(count);
                }
                Err(error) => return Err(error),
            }
            self.wait(Interest::Read, limit).await?;
            self.budget.renew();
        }
    }

    /// Writes what there is room for, waiting for the first byte's, and gives the number of bytes.
    /// Dropped while it waits, it has written nothing.
    ///
    /// Under a limit it tries again after each tenth of that, a second at most, since Linux says that there is room only
    /// once a third of the buffer is free; so a peer that takes a little at a time isn't given up. See `Stall`.
    pub async fn write(&self, bytes: &[u8], limit: Option<Limit>) -> io::Result<usize> {
        let mut stall: Option<Stall> = None;
        loop {
            let tried = stall.map(|_| Instant::now());
            match self.try_write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                written => return written,
            }
            let Some(limit) = limit else {
                self.wait(Interest::Write, None).await?;
                continue;
            };
            let now = *stall.get_or_insert_with(|| Stall::new(limit.length()));
            if tried.is_some_and(|tried| now.is_over(tried)) {
                return Err(gave_up(Interest::Write, limit));
            }
            let slice = Limit::new(limit.name(), now.next_try().saturating_duration_since(Instant::now()));
            match self.wait(Interest::Write, Some(slice)).await {
                Err(error) if ran_out(&error) => {}
                waited => waited?,
            }
        }
    }

    /// Writes all of `bytes`. Dropped while it waits, or failed, it may have written a part of them, so nothing more can
    /// be said to the peer on this connection.
    pub async fn write_all(&self, bytes: &[u8], limit: Option<Limit>) -> io::Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let count = self.write(rest, limit).await?;
            if count == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "the socket took no byte"));
            }
            rest = rest.get(count..).unwrap_or(&[]);
        }
        Ok(())
    }

    /// Reads without waiting: `WouldBlock` if nothing has come.
    pub fn try_read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match (&self.stream).read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => return read,
            }
        }
    }

    /// Writes without waiting: `WouldBlock` if there is no room.
    pub fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match (&self.stream).write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                written => return written,
            }
        }
    }

    /// Waits until the socket can probably be read or written. Another future may be first, so it is only a reason to try
    /// again. Several may wait at once, each for itself.
    ///
    /// For `Interest::Write` that is once a third of the socket's full buffer is free, though a try takes any room that
    /// there is. So a limit that runs out here says nothing of a peer that takes a little at a time: see `Stall`.
    pub fn wait(&self, interest: Interest, limit: Option<Limit>) -> Wait<'_> {
        Wait { stream: self, interest, limit, key: None, sleep: None }
    }

    #[cfg(test)]
    pub(crate) fn token(&self) -> u64 {
        self.token
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        // Before the descriptor is closed, which comes after this.
        self.ends.core.remove_socket(self.token);
    }
}

/// What `TcpStream::wait` gives.
pub struct Wait<'a> {
    stream: &'a TcpStream,
    interest: Interest,
    limit: Option<Limit>,
    /// Its place among the socket's waits, from its first poll until it is ready.
    key: Option<u64>,
    sleep: Option<Sleep>,
}

impl Wait<'_> {
    fn leave(&mut self) {
        self.sleep = None;
        if let Some(key) = self.key.take() {
            self.stream.ends.core.remove_wait(self.stream.token, key);
        }
    }
}

impl Future for Wait<'_> {
    type Output = io::Result<()>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let stream = self.stream;
        let core = &stream.ends.core;
        match self.key {
            None => {
                self.key = Some(core.add_wait(stream.token, self.interest, context.waker().clone())?);
                self.sleep = self.limit.map(|limit| Sleep::lasting(&stream.ends, limit.length()));
            }
            Some(key) => {
                if core.is_over(stream.token, key, context.waker().clone()) {
                    self.leave();
                    return Poll::Ready(Ok(()));
                }
            }
        }
        let has_passed = match &mut self.sleep {
            Some(sleep) => Pin::new(sleep).poll(context).is_ready(),
            None => false,
        };
        let Some(limit) = self.limit.filter(|_| has_passed) else { return Poll::Pending };
        self.leave();
        Poll::Ready(Err(gave_up(self.interest, limit)))
    }
}

/// The error of a wait that lasted as long as `limit`.
fn gave_up(interest: Interest, limit: Limit) -> io::Error {
    let message = match interest {
        Interest::Read => format!("nothing came for {}", limit),
        Interest::Write => format!("the peer took nothing more for {}", limit),
        Interest::Either => format!("the peer neither sent nor took anything for {}", limit),
    };
    io::Error::new(io::ErrorKind::TimedOut, message)
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}
