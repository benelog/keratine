//! Readiness of sockets, through Linux's `epoll`, and an `eventfd` to wake its waiters, made with the system calls in
//! Rattle's `std::os::linux`.
//!
//! Each descriptor is watched for reading, or for writing too, and reports a 64-bit token that the caller chose.
//! Nothing here owns a watched descriptor: closing one takes it out of the set, as Linux does.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::linux;
use std::time::Duration;

const EPOLL_CLOEXEC: u32 = 0x80000;
const EPOLLIN: u32 = 0x1;
const EPOLLOUT: u32 = 0x4;
/// The peer has shut its side of the connection.
const EPOLLRDHUP: u32 = 0x2000;
/// After one event, the descriptor reports nothing until it is armed again.
const EPOLLONESHOT: u32 = 1 << 30;
/// Linux's `EINTR`, negated, as a system call answers it.
const INTERRUPTED: isize = -4;

/// An `epoll` instance, closed when it is dropped.
pub(crate) struct Poll {
    descriptor: u32,
    _owned: OwnedFd,
}

/// What a watched descriptor waits for.
#[derive(Clone, Copy)]
pub(crate) enum Interest {
    /// Every time it can be read, until it is changed.
    Always,
    /// The first time it can be read, and then nothing until it is armed again.
    Once,
    /// The first time it can be read or written, and then nothing until it is armed again.
    OnceBoth,
    /// The first time it can be written, and then nothing until it is armed again.
    OnceWriting,
    /// The first time its peer ends its side or it breaks, and then nothing until it is armed again; what comes to be read
    /// stays unread.
    OnceGone,
    /// The first time it breaks, as when its peer resets it, and then nothing until it is armed again; that its peer ended its
    /// side stays to be read behind what came before.
    OnceBroken,
    /// Nothing, while it stays in the set.
    Paused,
}

impl Interest {
    fn events(self) -> u32 {
        match self {
            Interest::Always => EPOLLIN,
            Interest::Once => EPOLLIN | EPOLLONESHOT,
            Interest::OnceBoth => EPOLLIN | EPOLLOUT | EPOLLONESHOT,
            Interest::OnceWriting => EPOLLOUT | EPOLLONESHOT,
            Interest::OnceGone => EPOLLRDHUP | EPOLLONESHOT,
            // Linux reports an error and a hang-up whatever is asked for (epoll_ctl(2)).
            Interest::OnceBroken => EPOLLONESHOT,
            Interest::Paused => 0,
        }
    }
}

/// Linux's `struct epoll_event`, which is packed on x86-64: the events, then the token.
fn event(interest: Interest, token: u64) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    bytes[..4].copy_from_slice(&interest.events().to_le_bytes());
    bytes[4..].copy_from_slice(&token.to_le_bytes());
    bytes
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

impl Poll {
    pub(crate) fn new() -> io::Result<Poll> {
        let made = answer(linux::epoll_create1(EPOLL_CLOEXEC))?;
        let descriptor = u32::try_from(made).ok().filter(|&fd| fd <= i32::MAX as u32);
        let Some(descriptor) = descriptor else {
            return Err(io::Error::new(io::ErrorKind::Other, "epoll gave no descriptor"));
        };
        // The descriptor is new and nothing else has it, so this is its only owner.
        let owned = unsafe { OwnedFd::from_raw_fd(descriptor as RawFd) };
        Ok(Poll { descriptor, _owned: owned })
    }

    /// Adds `fd` to the set.
    pub(crate) fn add(&self, fd: RawFd, interest: Interest, token: u64) -> io::Result<()> {
        let bytes = event(interest, token);
        answer(linux::epoll_ctl_add(self.descriptor, 1, descriptor(fd)?, Some(&bytes[..]))).map(|_| ())
    }

    /// Changes what `fd`, already in the set, waits for and reports; for `Once`, this arms it again.
    pub(crate) fn change(&self, fd: RawFd, interest: Interest, token: u64) -> io::Result<()> {
        let bytes = event(interest, token);
        answer(linux::epoll_ctl_mod(self.descriptor, 3, descriptor(fd)?, Some(&bytes[..]))).map(|_| ())
    }

    /// Waits up to `timeout` for descriptors that can be read, and puts their tokens in `tokens`: up to 256 of
    /// them, or one if `just_one`, which leaves the rest to other threads that wait on the same set.
    /// An interrupted wait gives no tokens.
    pub(crate) fn wait(&self, tokens: &mut Vec<u64>, timeout: Duration, just_one: bool) -> io::Result<()> {
        tokens.clear();
        // Rounded up, so that a deadline is never woken for a little early, over and over.
        let millis = timeout.as_micros().saturating_add(999) / 1000;
        let millis = u32::try_from(millis).unwrap_or(u32::MAX).min(i32::MAX as u32);
        if just_one {
            let mut buffer = [0u8; 12];
            let made = linux::epoll_wait(self.descriptor, &mut buffer, 1, millis);
            return collect(made, &buffer, tokens);
        }
        let mut buffer = [0u8; 3072];
        let made = linux::epoll_wait(self.descriptor, &mut buffer, 256, millis);
        collect(made, &buffer, tokens)
    }
}

/// Whether a socket holds bytes that came and weren't read yet, looked at without reading them. The end of what the peer
/// sends isn't one.
pub(crate) fn has_unread(fd: RawFd) -> bool {
    const FIONREAD: u32 = 0x541b;
    let mut count = [0u8; 4];
    let Ok(descriptor) = u32::try_from(fd) else { return false };
    linux::ioctl_fionread(descriptor, FIONREAD, &mut count) == 0 && i32::from_le_bytes(count) > 0
}

/// The tokens of the events that `epoll_wait` answered `made` for.
fn collect(made: isize, buffer: &[u8], tokens: &mut Vec<u64>) -> io::Result<()> {
    if made == INTERRUPTED {
        return Ok(());
    }
    let count = answer(made)?;
    for index in 0..count {
        let start = index * 12 + 4;
        let Some(bytes) = buffer.get(start..start + 8) else { break };
        let mut token = [0u8; 8];
        token.copy_from_slice(bytes);
        tokens.push(u64::from_le_bytes(token));
    }
    Ok(())
}

/// An `eventfd` that, once raised, stays readable until it is cleared: every thread that waits on a set with it in wakes.
pub(crate) struct Signal {
    descriptor: u32,
    _owned: OwnedFd,
}

impl Signal {
    pub(crate) fn new() -> io::Result<Signal> {
        const EFD_CLOEXEC: u32 = 0x80000;
        const EFD_NONBLOCK: u32 = 0x800;
        let made = answer(linux::eventfd2(0, EFD_CLOEXEC | EFD_NONBLOCK))?;
        let descriptor = u32::try_from(made).ok().filter(|&fd| fd <= i32::MAX as u32);
        let Some(descriptor) = descriptor else {
            return Err(io::Error::new(io::ErrorKind::Other, "eventfd gave no descriptor"));
        };
        // As in `Poll::new`, the descriptor is new and this is its only owner.
        let owned = unsafe { OwnedFd::from_raw_fd(descriptor as RawFd) };
        Ok(Signal { descriptor, _owned: owned })
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.descriptor as RawFd
    }

    pub(crate) fn raise(&self) {
        let _ = linux::write(self.descriptor, &1u64.to_le_bytes());
    }

    /// Makes it unreadable again, for a signal watched with `Interest::Always` that is raised more than once.
    pub(crate) fn clear(&self) {
        let mut count = [0u8; 8];
        let _ = linux::read(self.descriptor, &mut count);
    }
}
