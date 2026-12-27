//! One connection to an origin, over TCP or TLS, for a thread that blocks and for a future that must not.
//!
//! The socket itself always blocks. A thread reads and writes it as it is, within the timeouts set on it, and what a
//! future does, or a thread that holds a lock, asks Linux not to wait, at each call. So the two may use one connection,
//! one after the other from the pool, or together over HTTP/2, with no mode that one of them would have to change
//! under the other. A future waits by `Tcp::wait`, with a second handle of the socket that its reactor watches.
//!
//! What is to be sent goes into the connection's outbox first, sealed if it is TLS, and from there to the socket, so a
//! future that finds no room, or is dropped, leaves the bytes in their order.
//!
//! This is dialect code, checked by its tests.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::os::linux;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kera_async::{ran_out, Budget, Interest, Limit, Reactor};
use kera_tls::{ClientConnection, TlsConfig, TlsError, TrustAnchors};
use keratine::wire::Inbox;

use crate::client::{ClientConfig, Origin};
use crate::url::Url;
use crate::{ClientError, Phase};

/// Why a read gave no bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    /// The part's deadline passed.
    TimedOut,
    /// The stream ended where it shouldn't have: over TLS, without close_notify.
    Cut,
    Failed(String),
}

/// Where a response's bytes come from. `read_some` gives 0 when the stream ended as it should: TCP's end, or TLS's
/// close_notify.
pub(crate) trait Source {
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, ReadFailure>;
    fn set_deadline(&mut self, deadline: Instant);
}

/// Reads once from `source` into `inbox`.
pub(crate) fn read_more<S: Source>(source: &mut S, inbox: &mut Inbox) -> Result<usize, ReadFailure> {
    let mut buffer = [0u8; 16384];
    let count = source.read_some(&mut buffer)?.min(buffer.len());
    inbox.extend(&buffer[..count]);
    Ok(count)
}

// ---- The socket

/// `MSG_DONTWAIT`, alone and with `MSG_PEEK`, and `MSG_NOSIGNAL`.
const DONT_WAIT: u32 = 0x40;
const DONT_WAIT_PEEK: u32 = 0x42;
const NO_SIGNAL: u32 = 0x4000;

/// A connected socket, which blocks but where a call says that it doesn't.
pub(crate) struct Tcp {
    stream: TcpStream,
    /// A second handle of the socket, in the set of the reactor of the first future that waited for it. It is only waited
    /// for: its own reads and writes would need the socket not to block.
    watched: OnceLock<kera_async::TcpStream>,
    /// How long the server may take nothing of what a thread writes, for which the thread waits in slices.
    write_timeout: Duration,
}

fn answer(answer: isize) -> io::Result<usize> {
    if answer < 0 {
        let code = answer.checked_neg().and_then(|code| i32::try_from(code).ok()).unwrap_or(0);
        return Err(io::Error::from_raw_os_error(code));
    }
    Ok(answer as usize)
}

/// How many slices a thread's wait of `write_timeout` has at least, and how many milliseconds one of them has at most.
const WRITE_SLICES: u32 = 10;
const WRITE_SLICE_MS: u64 = 1000;

/// Whether a call that must not wait found nothing to do, or one that may waited for as long as its timeout.
fn is_not_yet(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::TimedOut
}

impl Tcp {
    /// `stream`, whose writes have no timeout until `set_write_timeout`.
    pub(crate) fn new(stream: TcpStream) -> Tcp {
        Tcp { stream, watched: OnceLock::new(), write_timeout: Duration::MAX }
    }

    pub(crate) fn set_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.write_timeout = timeout;
        self.wait_in_slices()
    }

    /// Has the socket's own timeout for a write be a slice of `write_timeout`.
    fn wait_in_slices(&self) -> io::Result<()> {
        let slice = (self.write_timeout / WRITE_SLICES).min(Duration::from_millis(WRITE_SLICE_MS));
        // No time at all is refused, as it is for the whole.
        let slice = if self.write_timeout.is_zero() { slice } else { slice.max(Duration::from_millis(1)) };
        self.stream.set_write_timeout(Some(slice))
    }

    /// Takes a socket that `kera_async` has connected, and makes it block.
    fn from_watched(watched: kera_async::TcpStream) -> io::Result<Tcp> {
        let stream = watched.get_ref().try_clone()?;
        stream.set_nonblocking(false)?;
        let tcp = Tcp::new(stream);
        let _ = tcp.watched.set(watched);
        Ok(tcp)
    }

    fn descriptor(&self) -> io::Result<u32> {
        u32::try_from(self.stream.as_raw_fd()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a descriptor"))
    }

    /// Reads what has come, or with `peeks` looks at it and leaves it there: `WouldBlock` if nothing has.
    fn receive(&self, buffer: &mut [u8], peeks: bool) -> io::Result<usize> {
        // With room for the sender's address, though a stream gives none: `recvfrom_no_address` leaves the last of the
        // call's arguments unset, which gVisor reads (`notes/decisions/client.md`, #49).
        let mut address = [0u8; 128];
        loop {
            // The call writes it, so each has one of its own.
            let mut size = [128u8, 0, 0, 0];
            // The proof asks which flags they are, so they come from here and not from the caller.
            let flags = if peeks { DONT_WAIT_PEEK } else { DONT_WAIT };
            match answer(linux::recvfrom(self.descriptor()?, buffer, flags, &mut address, &mut size)) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => return read,
            }
        }
    }

    /// Reads what has come: `WouldBlock` if nothing has.
    fn try_read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.receive(buffer, false)
    }

    /// Writes what there is room for: `WouldBlock` if there is none.
    fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match answer(linux::sendto(self.descriptor()?, bytes, DONT_WAIT | NO_SIGNAL, None, 0)) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                written => return written,
            }
        }
    }

    /// Whether the server has sent nothing that hasn't been read, its end or an error among it.
    fn is_quiet(&self) -> bool {
        let mut byte = [0u8; 1];
        match self.receive(&mut byte, true) {
            Err(error) => error.kind() == io::ErrorKind::WouldBlock,
            Ok(_) => false,
        }
    }

    /// Whether bytes, or the socket's end, come within `timeout`, for which the thread waits.
    pub(crate) fn wait_readable(&self, timeout: Duration) -> bool {
        if self.stream.set_read_timeout(Some(timeout.max(Duration::from_millis(1)))).is_err() {
            return true;
        }
        let mut byte = [0u8; 1];
        match self.stream.peek(&mut byte) {
            Ok(_) => true,
            Err(error) => !is_not_yet(&error) && error.kind() != io::ErrorKind::Interrupted,
        }
    }

    /// Writes all of `bytes`, for which the thread waits, and fails with `TimedOut` once the server has taken nothing for
    /// `write_timeout`, give or take two slices. `gone` counts what has gone, also when the rest hasn't.
    ///
    /// Linux ends a write that ran out of time as a short one, with no error, if any of it had gone into the socket's
    /// buffer, however long ago in that write. A slice keeps that time short, so what a write took counts from its end. And
    /// Linux wakes a writer only once a third of the buffer is free, while a new write takes any room there is, so one that
    /// began after the time was over and got nothing says that the server has taken nothing.
    pub(crate) fn write_waiting(&self, bytes: &[u8], gone: &mut usize) -> io::Result<()> {
        let mut since = Instant::now();
        while *gone < bytes.len() {
            let began = Instant::now();
            match (&self.stream).write(&bytes[*gone..]) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the socket took no byte")),
                Ok(count) => {
                    *gone += count.min(bytes.len() - *gone);
                    since = Instant::now();
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // At once, too, in the moment for which `watch` has the socket not block.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if began.saturating_duration_since(since) >= self.write_timeout {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "the server took no more"));
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The socket as `reactor` watches it, or as another does, if a future waited for it there before.
    fn watch(&self, reactor: &Reactor) -> io::Result<&kera_async::TcpStream> {
        if self.watched.get().is_none() {
            let watched = kera_async::TcpStream::from_std(reactor, self.stream.try_clone()?)?;
            // `from_std` has the socket not block, which the threads that share it count on.
            self.stream.set_nonblocking(false)?;
            // Another future may have been first, whose handle then stays.
            let _ = self.watched.set(watched);
        }
        match self.watched.get() {
            Some(watched) => Ok(watched),
            None => Err(io::Error::new(io::ErrorKind::Other, "the socket isn't watched")),
        }
    }

    /// A wait for the socket, which a future polls.
    pub(crate) fn wait(&self, reactor: &Reactor, interest: Interest) -> io::Result<kera_async::Wait<'_>> {
        Ok(self.watch(reactor)?.wait(interest, None))
    }

    /// Waits for the socket until `deadline`, and says whether it is worth a try.
    pub(crate) async fn wait_until(&self, reactor: &Reactor, interest: Interest, deadline: Option<Instant>) -> io::Result<bool> {
        let limit = match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(false);
                }
                Some(Limit::new("deadline", left))
            }
            None => None,
        };
        match self.watch(reactor)?.wait(interest, limit).await {
            Err(error) if ran_out(&error) => Ok(false),
            waited => waited.map(|_| true),
        }
    }

    pub(crate) fn shut_down(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Whether a call waits for the server, as a thread may, or gives `WouldBlock`.
#[derive(Clone, Copy, PartialEq)]
enum Blocking {
    Waits,
    Never,
}

/// A socket that waits no later than a deadline, and remembers why it stopped, since the client tells a timeout and an
/// end without close_notify from other failures.
struct Socket {
    tcp: Arc<Tcp>,
    deadline: Option<Instant>,
    timed_out: bool,
    ended: bool,
    /// What has been read without a wait, by calls that must not wait.
    budget: Budget,
}

impl Socket {
    fn read(&mut self, buffer: &mut [u8], blocking: Blocking) -> io::Result<usize> {
        let count = if blocking == Blocking::Never { self.tcp.try_read(buffer)? } else { self.read_waiting(buffer)? };
        if blocking == Blocking::Never {
            self.budget.spend(count);
        }
        if count == 0 && !buffer.is_empty() {
            self.ended = true;
        }
        Ok(count)
    }

    fn read_waiting(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(deadline) = self.deadline {
                let now = Instant::now();
                if now >= deadline {
                    self.timed_out = true;
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "the deadline passed"));
                }
                // A zero timeout would mean no timeout at all.
                self.tcp.stream.set_read_timeout(Some((deadline - now).max(Duration::from_millis(1))))?;
            }
            match (&self.tcp.stream).read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if is_not_yet(&error) => {
                    if self.deadline.is_none() {
                        self.timed_out = true;
                        return Err(error);
                    }
                }
                read => return read,
            }
        }
    }
}

// ---- The connection

/// How much of what is to be sent is sealed at a time over HTTP/1.1, and sent before the next.
const PIECE: usize = 64 * 1024;

/// A connection to an origin, over TCP or TLS. Dropped, it is closed.
pub(crate) struct Connection {
    socket: Socket,
    tls: Option<Box<ClientConnection>>,
    /// What waits to be sent, as the socket takes it.
    outbox: Vec<u8>,
    /// How much of the outbox has gone.
    gone: usize,
    /// How many bytes have ever been put into the outbox.
    queued: u64,
    /// The outbox is with a thread that writes it, and nothing may be written before it has.
    is_lent: bool,
    pub(crate) origin: Origin,
    /// Whether any byte of a response has come over it since it was taken for the current request.
    pub(crate) answered: bool,
    /// Whether the server chose HTTP/2 by ALPN.
    pub(crate) is_h2: bool,
    is_closed: bool,
}

impl Connection {
    fn new(tcp: Tcp, origin: Origin, deadline: Instant) -> Connection {
        Connection {
            socket: Socket { tcp: Arc::new(tcp), deadline: Some(deadline), timed_out: false, ended: false, budget: Budget::new() },
            tls: None,
            outbox: Vec::new(),
            gone: 0,
            queued: 0,
            is_lent: false,
            origin,
            answered: false,
            is_h2: false,
            is_closed: false,
        }
    }

    pub(crate) fn tcp(&self) -> &Arc<Tcp> {
        &self.socket.tcp
    }

    /// Whether the last thing that failed did because its time ran out.
    pub(crate) fn timed_out(&self) -> bool {
        self.socket.timed_out
    }

    // Sending.

    /// Puts `data` into the outbox, sealed over TLS.
    pub(crate) fn queue(&mut self, data: Vec<u8>) -> io::Result<()> {
        let Some(tls) = &mut self.tls else {
            self.put(data);
            return Ok(());
        };
        let sealed = tls.write(&data);
        self.take_tls_output();
        sealed.map_err(tls_error)
    }

    fn put(&mut self, bytes: Vec<u8>) {
        self.queued = self.queued.saturating_add(bytes.len() as u64);
        if self.unsent() == 0 {
            self.outbox = bytes;
            self.gone = 0;
        } else {
            self.outbox.extend_from_slice(&bytes);
        }
    }

    /// Moves what TLS has to send, such as data, an answer to a KeyUpdate or an alert, into the outbox.
    fn take_tls_output(&mut self) {
        if let Some(tls) = &mut self.tls {
            if !tls.output().is_empty() {
                let output = tls.take_output();
                self.put(output);
            }
        }
    }

    /// How many bytes wait to be sent, but for those that a thread is writing.
    pub(crate) fn unsent(&self) -> usize {
        self.outbox.len() - self.gone
    }

    /// Whether a thread is writing the outbox.
    pub(crate) fn is_lent(&self) -> bool {
        self.is_lent
    }

    /// How many bytes have ever been put into the outbox: once as many have gone, all of them have.
    pub(crate) fn queued(&self) -> u64 {
        self.queued
    }

    /// Whether the first `count` bytes ever put into the outbox have gone to the socket.
    pub(crate) fn has_sent(&self, count: u64) -> bool {
        !self.is_lent && self.queued.saturating_sub(self.unsent() as u64) >= count
    }

    fn sent(&mut self, count: usize) {
        self.gone += count.min(self.unsent());
        if self.unsent() == 0 {
            self.outbox = Vec::new();
            self.gone = 0;
        }
    }

    /// Sends what the socket has room for, and gives how much that was.
    pub(crate) fn try_send(&mut self) -> io::Result<usize> {
        let mut total = 0;
        while !self.is_lent && self.unsent() > 0 {
            match self.socket.tcp.try_write(&self.outbox[self.gone..]) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the socket took no byte")),
                Ok(count) => {
                    self.sent(count);
                    total += count;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(total)
    }

    /// Gives the outbox to a thread that writes it, waiting, with no lock held; `take_back` says that it has.
    pub(crate) fn lend(&mut self) -> Vec<u8> {
        self.is_lent = true;
        let mut lent = std::mem::take(&mut self.outbox);
        lent.drain(..self.gone);
        self.gone = 0;
        lent
    }

    pub(crate) fn take_back(&mut self) {
        self.is_lent = false;
    }

    /// Sends the outbox, waiting for the server to take it, for a thread that has the connection to itself.
    fn send_waiting(&mut self) -> io::Result<()> {
        let mut count = 0;
        let written = self.socket.tcp.write_waiting(&self.outbox[self.gone..], &mut count);
        self.sent(count);
        written.map_err(|error| {
            self.socket.timed_out = is_not_yet(&error);
            error
        })
    }

    /// Sends the outbox, waiting up to `timeout` whenever the server takes no more. Dropped, it leaves the rest there.
    async fn send_waking(&mut self, reactor: &Reactor, timeout: Duration) -> io::Result<()> {
        loop {
            self.try_send()?;
            if self.unsent() == 0 {
                return Ok(());
            }
            let tcp = self.socket.tcp.clone();
            if !tcp.wait_until(reactor, Interest::Write, Instant::now().checked_add(timeout)).await? {
                self.socket.timed_out = true;
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the server took no more"));
            }
        }
    }

    // For a request whose body is made as it is sent.

    /// How many of the bytes that were ever put into the outbox have gone to the socket.
    pub(crate) fn gone_in_all(&self) -> u64 {
        self.queued.saturating_sub(self.unsent() as u64)
    }

    /// Puts a part of a request into the outbox.
    pub(crate) fn queue_request(&mut self, part: Vec<u8>) -> Result<(), ClientError> {
        self.queue(part).map_err(|error| self.write_failure(error))
    }

    /// Sends what the socket has room for.
    pub(crate) fn send_ready(&mut self) -> Result<(), ClientError> {
        self.try_send().map(|_| ()).map_err(|error| self.write_failure(error))
    }

    /// Sends some of the outbox, for which the thread waits for up to `slice`, in place of the slice that the socket has
    /// otherwise.
    pub(crate) fn send_within(&mut self, slice: Duration) -> Result<(), ClientError> {
        let tcp = self.socket.tcp.clone();
        // A zero timeout would mean no timeout at all.
        let written = tcp.stream.set_write_timeout(Some(slice.max(Duration::from_millis(1)))).and_then(|()| (&tcp.stream).write(&self.outbox[self.gone..]));
        let restored = tcp.wait_in_slices();
        match written {
            Ok(0) => return Err(self.write_failure(io::Error::new(io::ErrorKind::WriteZero, "the socket took no byte"))),
            Ok(count) => self.sent(count),
            Err(error) if is_not_yet(&error) || error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(self.write_failure(error)),
        }
        restored.map_err(|error| self.write_failure(error))
    }

    fn write_failure(&self, error: io::Error) -> ClientError {
        if self.socket.timed_out {
            ClientError::TimedOut(Phase::Write)
        } else {
            ClientError::Io(format!("cannot send the request: {}", error))
        }
    }

    /// Sends a request over HTTP/1.1, waiting as a thread does.
    pub(crate) fn write_request(&mut self, head: &[u8], body: &[u8]) -> Result<(), ClientError> {
        let mut parts = Parts::of(head, body);
        while let Some(part) = parts.next() {
            let sent = match self.queue(part) {
                Ok(()) => self.send_waiting(),
                Err(error) => Err(error),
            };
            if let Err(error) = sent {
                return Err(self.write_failure(error));
            }
        }
        Ok(())
    }

    /// Sends a request over HTTP/1.1, as a future.
    pub(crate) async fn write_request_async(&mut self, reactor: &Reactor, head: &[u8], body: &[u8], timeout: Duration) -> Result<(), ClientError> {
        let mut parts = Parts::of(head, body);
        while let Some(part) = parts.next() {
            if let Err(error) = self.queue(part) {
                return Err(self.write_failure(error));
            }
            if let Err(error) = self.send_waking(reactor, timeout).await {
                return Err(self.write_failure(error));
            }
        }
        Ok(())
    }

    // Reading.

    /// Bytes that TLS has decrypted and the client hasn't read; after a whole response, any is more than it held.
    pub(crate) fn buffered(&self) -> usize {
        match &self.tls {
            Some(tls) => tls.buffered(),
            None => 0,
        }
    }

    /// Whether nothing is left in the connection after a whole response, so that the next request may take it: no data,
    /// no part of a record, no end and nothing to send.
    pub(crate) fn is_at_rest(&self) -> bool {
        let is_tls_at_rest = match &self.tls {
            Some(tls) => tls.buffered() == 0 && !tls.is_mid_record() && !tls.received_close() && tls.failure().is_none(),
            None => true,
        };
        is_tls_at_rest && self.unsent() == 0 && !self.socket.ended
    }

    /// Whether an idle connection is still open and the server has sent nothing on it. A server that closed it has
    /// sent its end, or close_notify and its end over TLS; one that sent anything else, such as a 408 before it
    /// closes, has nothing that belongs to the next request, so the connection is not used again either way.
    pub(crate) fn is_quiet(&self) -> bool {
        self.socket.tcp.is_quiet()
    }

    /// Whether part of a TLS record has come and the rest hasn't.
    pub(crate) fn is_mid_record(&self) -> bool {
        match &self.tls {
            Some(tls) => tls.is_mid_record(),
            None => false,
        }
    }

    /// Reads what has come, without waiting: `Ok(None)` once nothing more has, which over TLS includes part of a record,
    /// kept until the rest comes. Over TLS it is also `Ok(None)` once the budget is spent on records that hold no data, of
    /// which a server may send any number, and the socket still says that there is more.
    pub(crate) fn read_ready(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, ReadFailure> {
        self.read_by(buffer, Blocking::Never)
    }

    /// Reads into `inbox` as `read_ready` does.
    pub(crate) fn read_more_ready(&mut self, inbox: &mut Inbox) -> Result<Option<usize>, ReadFailure> {
        let mut buffer = [0u8; 16384];
        let Some(count) = self.read_ready(&mut buffer)? else { return Ok(None) };
        let count = count.min(buffer.len());
        inbox.extend(&buffer[..count]);
        Ok(Some(count))
    }

    fn read_by(&mut self, buffer: &mut [u8], blocking: Blocking) -> Result<Option<usize>, ReadFailure> {
        if buffer.is_empty() {
            return Ok(Some(0));
        }
        if self.tls.is_none() {
            return match self.socket.read(buffer, blocking) {
                Ok(count) => {
                    self.answered = self.answered || count > 0;
                    Ok(Some(count))
                }
                Err(error) => self.no_bytes(error, blocking),
            };
        }
        let mut incoming = [0u8; 16384];
        loop {
            let Some(tls) = &mut self.tls else { return Ok(Some(0)) };
            // What came before a failure is the caller's first.
            let count = tls.read(buffer);
            if count > 0 {
                self.answered = true;
                return Ok(Some(count));
            }
            if let Some(error) = tls.failure() {
                let error = tls_error(error.clone());
                return self.no_bytes(error, blocking);
            }
            if tls.received_close() {
                return Ok(Some(0));
            }
            if blocking == Blocking::Never && self.socket.budget.is_spent() {
                return Ok(None);
            }
            let count = match self.socket.read(&mut incoming, blocking) {
                Ok(count) => count.min(incoming.len()),
                Err(error) => return self.no_bytes(error, blocking),
            };
            // A failure is TLS's own from now on, and the loop finds it there, after the data that came before it.
            let _ = if count == 0 { tls.received_end() } else { tls.received(&incoming[..count]) };
            self.take_tls_output();
            let answered = if blocking == Blocking::Never { self.try_send().map(|_| ()) } else { self.send_waiting() };
            if let Err(error) = answered {
                if self.buffered() == 0 {
                    return self.no_bytes(error, Blocking::Waits);
                }
            }
        }
    }

    /// What it means that a read gave no bytes.
    fn no_bytes(&self, error: io::Error, blocking: Blocking) -> Result<Option<usize>, ReadFailure> {
        if blocking == Blocking::Never && error.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else if self.socket.timed_out {
            Err(ReadFailure::TimedOut)
        } else if self.socket.ended {
            Err(ReadFailure::Cut)
        } else {
            Err(ReadFailure::Failed(format!("{}", error)))
        }
    }

    /// Waits until the socket can be read, or can take what waits to be sent, until the deadline.
    async fn wait_to_read(&mut self, reactor: &Reactor) -> Result<(), ReadFailure> {
        let interest = if self.unsent() > 0 { Interest::Either } else { Interest::Read };
        let tcp = self.socket.tcp.clone();
        match tcp.wait_until(reactor, interest, self.socket.deadline).await {
            Ok(true) => {}
            Ok(false) => {
                self.socket.timed_out = true;
                return Err(ReadFailure::TimedOut);
            }
            Err(error) => return Err(ReadFailure::Failed(format!("{}", error))),
        }
        self.socket.budget.renew();
        if self.try_send().is_err() {
            // The next read says what has become of the connection, after what came before that.
            self.outbox = Vec::new();
            self.gone = 0;
        }
        Ok(())
    }

    /// Begins a budget for reads that don't wait, for a caller that counts its turns by itself.
    pub(crate) fn renew_budget(&self) {
        self.socket.budget.renew();
    }

    /// Reads as `read_some` does, as a future. Dropped while it waits, it has taken nothing that a later read doesn't give.
    /// With the budget spent it gives its thread back first, so a server that never stops sending doesn't hold it.
    pub(crate) async fn read_some_async(&mut self, reactor: &Reactor, buffer: &mut [u8]) -> Result<usize, ReadFailure> {
        loop {
            self.socket.budget.pause().await;
            if let Some(count) = self.read_ready(buffer)? {
                return Ok(count);
            }
            if !self.socket.budget.is_spent() {
                self.wait_to_read(reactor).await?;
            }
        }
    }

    /// Reads once into `inbox`, as `read_more` does, as a future.
    pub(crate) async fn read_more_async(&mut self, reactor: &Reactor, inbox: &mut Inbox) -> Result<usize, ReadFailure> {
        loop {
            self.socket.budget.pause().await;
            if let Some(count) = self.read_more_ready(inbox)? {
                return Ok(count);
            }
            if !self.socket.budget.is_spent() {
                self.wait_to_read(reactor).await?;
            }
        }
    }

    /// Clears what the last exchange left in the socket's state.
    pub(crate) fn prepare_for_reuse(&mut self) {
        self.answered = false;
        self.socket.deadline = None;
        self.socket.timed_out = false;
        self.socket.ended = false;
    }

    /// Sends close_notify over TLS, if the socket has room, and ends the TCP stream. It never waits, since a future may
    /// be dropped by it, and a failure here changes nothing for the response.
    pub(crate) fn close(&mut self) {
        if self.is_closed {
            return;
        }
        self.is_closed = true;
        if let Some(tls) = &mut self.tls {
            tls.close();
        }
        self.take_tls_output();
        let _ = self.try_send();
        self.socket.tcp.shut_down();
    }
}

/// A connection that nobody holds any more, such as that of a future dropped halfway, is of no use: what the server still
/// sends would be read as the next response.
impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

impl Source for Connection {
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, ReadFailure> {
        // It waits, so it gives bytes, the end or a failure.
        self.read_by(buffer, Blocking::Waits).map(|count| count.unwrap_or(0))
    }

    fn set_deadline(&mut self, deadline: Instant) {
        self.socket.deadline = Some(deadline);
    }
}

fn tls_error(error: TlsError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{}", error))
}

/// The parts of an HTTP/1.1 request that are sealed and sent one after the other.
struct Parts<'a> {
    head: Option<&'a [u8]>,
    body: &'a [u8],
}

impl<'a> Parts<'a> {
    fn of(head: &'a [u8], body: &'a [u8]) -> Parts<'a> {
        Parts { head: Some(head), body }
    }

    /// The head with the start of the body, so that a small request goes in as few packets and TLS records as it can, and
    /// then the rest of the body in pieces.
    fn next(&mut self) -> Option<Vec<u8>> {
        let (piece, rest) = self.body.split_at(self.body.len().min(PIECE));
        let part = match self.head.take() {
            Some(head) => {
                let mut part = Vec::with_capacity(head.len() + piece.len());
                part.extend_from_slice(head);
                part.extend_from_slice(piece);
                part
            }
            None if piece.is_empty() => return None,
            None => piece.to_vec(),
        };
        self.body = rest;
        Some(part)
    }
}

// ---- Connecting

/// What connecting needs beside the way it waits.
pub(crate) struct Target<'a> {
    pub(crate) url: &'a Url,
    pub(crate) origin: Origin,
    pub(crate) config: &'a ClientConfig,
    /// What the server's chain has to lead to; there for `https`.
    pub(crate) anchors: Option<Arc<TrustAnchors>>,
    /// Whether ALPN offers `h2` before `http/1.1`.
    pub(crate) offers_h2: bool,
}

/// The addresses that took no connection, and why.
struct Failures {
    reasons: Vec<String>,
    timed_out: bool,
}

impl Failures {
    fn add(&mut self, address: &SocketAddr, error: &io::Error) {
        if is_not_yet(error) {
            self.timed_out = true;
            self.reasons.push(format!("{}: timed out", address));
        } else {
            self.reasons.push(format!("{}: {}", address, error));
        }
    }

    fn into_error(self, deadline: Instant) -> ClientError {
        if self.timed_out && Instant::now() >= deadline {
            return ClientError::TimedOut(Phase::Connect);
        }
        ClientError::Connect(self.reasons.join(", "))
    }
}

impl Target<'_> {
    fn unresolved(&self, error: io::Error) -> ClientError {
        ClientError::Connect(format!("cannot resolve {}: {}", self.url.host_name(), error))
    }

    fn no_address(&self) -> ClientError {
        ClientError::Connect(format!("no address for {}", self.url.host_name()))
    }

    /// The connection over a socket that has just been connected, with the ClientHello in its outbox for `https`.
    fn begin(self, tcp: Tcp, deadline: Instant) -> Result<Connection, ClientError> {
        let mut tcp = tcp;
        // What is written is whole parts of requests, of which the last may be a few bytes, such as the end of a chunked body:
        // Nagle's algorithm would hold that back until the server has acknowledged the part before, which it may put off.
        let _ = tcp.stream.set_nodelay(true);
        // Set for futures too, since a thread may share the connection later.
        if let Err(error) = tcp.set_write_timeout(self.config.write_timeout) {
            return Err(ClientError::Connect(format!("cannot set a timeout: {}", error)));
        }
        let mut connection = Connection::new(tcp, self.origin, deadline);
        if self.url.is_https {
            let Some(anchors) = self.anchors else { return Err(ClientError::NoTrustAnchors) };
            // ALPN names what this client speaks; a server that chose anything else would be refused by kera-tls, since it
            // wasn't offered, and one that chose nothing gets HTTP/1.1 (RFC 9113, 3.2).
            let protocols: &[&[u8]] = if self.offers_h2 { &[kera_h2::ALPN, b"http/1.1"] } else { &[b"http/1.1"] };
            let config = TlsConfig::new(self.url.host_name(), anchors).alpn_protocols(protocols);
            connection.tls = Some(Box::new(ClientConnection::new(&config).map_err(ClientError::Tls)?));
            connection.take_tls_output();
        }
        Ok(connection)
    }
}

impl Connection {
    fn is_handshaking(&self) -> bool {
        match &self.tls {
            Some(tls) => tls.is_handshaking(),
            None => false,
        }
    }

    /// One read of the handshake, whose answer goes to the outbox: `Ok(false)` if nothing has come.
    fn read_handshake(&mut self, blocking: Blocking) -> Result<bool, TlsError> {
        let Some(tls) = &mut self.tls else { return Ok(true) };
        let mut incoming = [0u8; 16384];
        let count = match self.socket.read(&mut incoming, blocking) {
            Ok(count) => count.min(incoming.len()),
            Err(error) if blocking == Blocking::Never && error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(stream_error(error)),
        };
        let handled = if count == 0 { tls.received_end() } else { tls.received(&incoming[..count]) };
        self.take_tls_output();
        if handled.is_err() {
            // The alert that says why.
            let _ = self.try_send();
        }
        handled.map(|_| true)
    }

    fn shake_hands(&mut self) -> Result<(), TlsError> {
        loop {
            // The last of it is the client's Finished.
            self.send_waiting().map_err(stream_error)?;
            if !self.is_handshaking() {
                return Ok(());
            }
            self.read_handshake(Blocking::Waits)?;
        }
    }

    async fn shake_hands_async(&mut self, reactor: &Reactor) -> Result<(), TlsError> {
        loop {
            self.try_send().map_err(stream_error)?;
            let is_sent = self.unsent() == 0;
            if is_sent && !self.is_handshaking() {
                return Ok(());
            }
            self.socket.budget.pause().await;
            if self.is_handshaking() && self.read_handshake(Blocking::Never)? {
                continue;
            }
            let interest = match (is_sent, self.is_handshaking()) {
                (true, _) => Interest::Read,
                (false, false) => Interest::Write,
                (false, true) => Interest::Either,
            };
            let tcp = self.socket.tcp.clone();
            if !tcp.wait_until(reactor, interest, self.socket.deadline).await.map_err(stream_error)? {
                return Err(stream_error(io::Error::new(io::ErrorKind::TimedOut, "the deadline passed")));
            }
            self.socket.budget.renew();
        }
    }

    /// What came of the handshake, for a connection whose `connect_timeout` ends at `deadline`.
    fn connected(mut self, shaken: Result<(), TlsError>, deadline: Instant) -> Result<Connection, ClientError> {
        match shaken {
            Ok(()) => {
                self.is_h2 = match &self.tls {
                    Some(tls) => tls.alpn_protocol() == Some(kera_h2::ALPN),
                    None => false,
                };
                Ok(self)
            }
            Err(TlsError::Io(_)) if Instant::now() >= deadline => Err(ClientError::TimedOut(Phase::Connect)),
            Err(error) => Err(ClientError::Tls(error)),
        }
    }
}

fn stream_error(error: io::Error) -> TlsError {
    TlsError::Io(format!("{}", error))
}

/// Connects to the URL's host, trying each of its addresses in turn, and runs the TLS handshake for `https`, all
/// within `connect_timeout`.
pub(crate) fn connect(target: Target<'_>) -> Result<Connection, ClientError> {
    let deadline = Instant::now() + target.config.connect_timeout;
    let addresses: Vec<SocketAddr> = match (target.url.host_name(), target.url.port).to_socket_addrs() {
        Ok(addresses) => addresses.collect(),
        Err(error) => return Err(target.unresolved(error)),
    };
    if addresses.is_empty() {
        return Err(target.no_address());
    }
    let mut failures = Failures { reasons: Vec::new(), timed_out: false };
    for address in &addresses {
        let now = Instant::now();
        if now >= deadline {
            failures.timed_out = true;
            break;
        }
        match TcpStream::connect_timeout(address, deadline - now) {
            Ok(stream) => {
                let mut connection = target.begin(Tcp::new(stream), deadline)?;
                let shaken = connection.shake_hands();
                return connection.connected(shaken, deadline);
            }
            Err(error) => failures.add(address, &error),
        }
    }
    Err(failures.into_error(deadline))
}

/// Connects as `connect` does, as a future. Looking up the host's name is within `connect_timeout` too, since a future can
/// give up on it. Dropped, it closes the socket that it has begun with.
pub(crate) async fn connect_async(reactor: &Reactor, target: Target<'_>) -> Result<Connection, ClientError> {
    let deadline = Instant::now() + target.config.connect_timeout;
    let limit = |now: Instant| Some(Limit::new("connect_timeout", deadline.saturating_duration_since(now)));
    let addresses = match reactor.look_up(target.url.host_name(), target.url.port, limit(Instant::now())).await {
        Ok(addresses) => addresses,
        Err(error) if ran_out(&error) => return Err(ClientError::TimedOut(Phase::Connect)),
        Err(error) => return Err(target.unresolved(error)),
    };
    if addresses.is_empty() {
        return Err(target.no_address());
    }
    let mut failures = Failures { reasons: Vec::new(), timed_out: false };
    for address in &addresses {
        let now = Instant::now();
        if now >= deadline {
            failures.timed_out = true;
            break;
        }
        match kera_async::TcpStream::connect(reactor, *address, limit(now)).await {
            Ok(watched) => {
                let tcp = Tcp::from_watched(watched).map_err(|error| ClientError::Connect(format!("{}: {}", address, error)))?;
                let mut connection = target.begin(tcp, deadline)?;
                let shaken = connection.shake_hands_async(reactor).await;
                return connection.connected(shaken, deadline);
            }
            Err(error) => failures.add(address, &error),
        }
    }
    Err(failures.into_error(deadline))
}
