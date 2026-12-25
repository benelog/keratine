//! Linux's `epoll`, an `eventfd` to wake the thread that waits on it, and a `connect` that doesn't wait, by the system
//! calls in Rattle's `std::os::linux`.
//!
//! `keratine-core` has `epoll` calls of its own, since its poller asks for other things (`notes/decisions/async.md`).

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::linux;
use std::time::Duration;

pub(crate) const EPOLLIN: u32 = 0x1;
pub(crate) const EPOLLOUT: u32 = 0x4;
pub(crate) const EPOLLERR: u32 = 0x8;
pub(crate) const EPOLLHUP: u32 = 0x10;
/// The peer has ended its side of the connection.
pub(crate) const EPOLLRDHUP: u32 = 0x2000;
/// After one event, the descriptor reports nothing until it is armed again.
pub(crate) const EPOLLONESHOT: u32 = 1 << 30;
/// `EINTR` and `EINPROGRESS`, negated, as a system call answers them.
const INTERRUPTED: isize = -4;
const IN_PROGRESS: isize = -115;

/// What happened to a descriptor, by the token that it was added with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Event {
    pub(crate) events: u32,
    pub(crate) token: u64,
}

fn answer(answer: isize) -> io::Result<usize> {
    if answer < 0 {
        let code = answer.checked_neg().and_then(|code| i32::try_from(code).ok()).unwrap_or(0);
        return Err(io::Error::from_raw_os_error(code));
    }
    Ok(answer as usize)
}

fn descriptor(fd: RawFd) -> io::Result<u32> {
    u32::try_from(fd).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a descriptor"))
}

/// The owner of the descriptor that a system call has just made.
fn made(answered: isize) -> io::Result<OwnedFd> {
    let made = answer(answered)?;
    let Some(fd) = i32::try_from(made).ok() else {
        return Err(io::Error::new(io::ErrorKind::Other, "Linux gave no descriptor"));
    };
    // It is new and nothing else has it, so this is its only owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Linux's `struct epoll_event`, which is packed on x86-64: the events, then the token.
fn entry(events: u32, token: u64) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    bytes[..4].copy_from_slice(&events.to_le_bytes());
    bytes[4..].copy_from_slice(&token.to_le_bytes());
    bytes
}

/// An `epoll` set, closed when it is dropped.
pub(crate) struct Epoll {
    owned: OwnedFd,
}

impl Epoll {
    pub(crate) fn new() -> io::Result<Epoll> {
        const EPOLL_CLOEXEC: u32 = 0x80000;
        Ok(Epoll { owned: made(linux::epoll_create1(EPOLL_CLOEXEC))? })
    }

    pub(crate) fn fd(&self) -> RawFd {
        use std::os::fd::AsRawFd;
        self.owned.as_raw_fd()
    }

    pub(crate) fn add(&self, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        let bytes = entry(events, token);
        answer(linux::epoll_ctl_add(descriptor(self.fd())?, 1, descriptor(fd)?, Some(&bytes[..]))).map(|_| ())
    }

    /// Changes what `fd`, already in the set, reports. What it has already is reported again.
    pub(crate) fn change(&self, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        let bytes = entry(events, token);
        answer(linux::epoll_ctl_mod(descriptor(self.fd())?, 3, descriptor(fd)?, Some(&bytes[..]))).map(|_| ())
    }

    pub(crate) fn remove(&self, fd: RawFd) -> io::Result<()> {
        answer(linux::epoll_ctl_del(descriptor(self.fd())?, 2, descriptor(fd)?)).map(|_| ())
    }

    /// Waits up to `longest`, and puts up to 256 events in `events`. An interrupted wait gives none.
    pub(crate) fn wait(&self, events: &mut Vec<Event>, longest: Duration) -> io::Result<()> {
        events.clear();
        // Rounded up, so that a timer is never woken for a little early, over and over.
        let millis = longest.as_micros().saturating_add(999) / 1000;
        let millis = u32::try_from(millis).unwrap_or(u32::MAX).min(i32::MAX as u32);
        let mut buffer = [0u8; 3072];
        let answered = linux::epoll_wait(descriptor(self.fd())?, &mut buffer, 256, millis);
        if answered == INTERRUPTED {
            return Ok(());
        }
        let count = answer(answered)?;
        for bytes in buffer.chunks_exact(12).take(count) {
            let (mut happened, mut token) = ([0u8; 4], [0u8; 8]);
            happened.copy_from_slice(&bytes[..4]);
            token.copy_from_slice(&bytes[4..]);
            events.push(Event { events: u32::from_le_bytes(happened), token: u64::from_le_bytes(token) });
        }
        Ok(())
    }
}

/// An `eventfd` that can be read once it was raised, until it is cleared, so a thread that waits on a set with it in it
/// wakes even if it was raised before the wait began.
pub(crate) struct Signal {
    owned: OwnedFd,
}

impl Signal {
    pub(crate) fn new() -> io::Result<Signal> {
        const EFD_CLOEXEC: u32 = 0x80000;
        const EFD_NONBLOCK: u32 = 0x800;
        Ok(Signal { owned: made(linux::eventfd2(0, EFD_CLOEXEC | EFD_NONBLOCK))? })
    }

    pub(crate) fn fd(&self) -> RawFd {
        use std::os::fd::AsRawFd;
        self.owned.as_raw_fd()
    }

    pub(crate) fn raise(&self) {
        if let Ok(fd) = descriptor(self.fd()) {
            let _ = linux::write(fd, &1u64.to_le_bytes());
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(fd) = descriptor(self.fd()) {
            let mut count = [0u8; 8];
            let _ = linux::read(fd, &mut count);
        }
    }
}

/// A non-blocking socket that has begun to connect to `address`, and whether it is connected already. If it isn't, it can
/// be written once it is, or once it has failed, and `take_error` then says which.
pub(crate) fn begin_to_connect(address: &SocketAddr) -> io::Result<(TcpStream, bool)> {
    /// `SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK`.
    const STREAM: u32 = 1 | 0x80000 | 0x800;
    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 10;
    let (owned, answered) = match address {
        SocketAddr::V4(address) => {
            let owned = made(linux::socket(AF_INET as u32, STREAM, 0))?;
            // `struct sockaddr_in`: the family in the machine's order, and the port in the network's.
            let mut bytes = [0u8; 16];
            bytes[..2].copy_from_slice(&AF_INET.to_le_bytes());
            bytes[2..4].copy_from_slice(&address.port().to_be_bytes());
            bytes[4..8].copy_from_slice(&address.ip().octets());
            let answered = linux::connect(descriptor(raw(&owned))?, Some(&bytes[..]), 16);
            (owned, answered)
        }
        SocketAddr::V6(address) => {
            let owned = made(linux::socket(AF_INET6 as u32, STREAM, 0))?;
            // `struct sockaddr_in6`.
            let mut bytes = [0u8; 28];
            bytes[..2].copy_from_slice(&AF_INET6.to_le_bytes());
            bytes[2..4].copy_from_slice(&address.port().to_be_bytes());
            bytes[4..8].copy_from_slice(&address.flowinfo().to_le_bytes());
            bytes[8..24].copy_from_slice(&address.ip().octets());
            bytes[24..28].copy_from_slice(&address.scope_id().to_le_bytes());
            let answered = linux::connect(descriptor(raw(&owned))?, Some(&bytes[..]), 28);
            (owned, answered)
        }
    };
    // An interrupted `connect` goes on by itself, as one in progress does (connect(2)).
    let is_connected = answered != IN_PROGRESS && answered != INTERRUPTED;
    if is_connected {
        answer(answered)?;
    }
    Ok((TcpStream::from(owned), is_connected))
}

fn raw(owned: &OwnedFd) -> RawFd {
    use std::os::fd::AsRawFd;
    owned.as_raw_fd()
}
