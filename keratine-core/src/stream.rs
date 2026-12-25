//! A response's body that is made as it is sent (#180): a source that the server pulls from, and a sender that any thread
//! pushes into, which is such a source at its other end. `server.rs` pulls for HTTP/1.1 and `h2.rs` for HTTP/2, both on
//! the workers, and only once the client has taken most of what was made before.
//!
//! `notes/decisions/responses.md` ("A body made as it is sent (#180)") says why it is so.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::h2::{self, H2Conn};
use crate::server::{queue_woken, Shared};
use crate::HttpError;

/// What a `BodySource` gives when it is asked for more of its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// The next bytes, which go to the client at once. Some KiB at a time cost less than a few bytes, and what is given
    /// is in memory until the client takes it.
    Bytes(Vec<u8>),
    /// Nothing for now. The source keeps the waker that it was given, and wakes it once there is more.
    NotYet,
    /// The body is whole.
    End,
}

/// What makes a response's body as it is sent, for `Response::from_source`.
///
/// The server calls `next` on one of its workers when the client has taken most of what came before, so a body of any
/// length takes the memory of a piece or two. A call that waits, as for a query, holds that worker; a source with nothing
/// to give says `NotYet` instead, and holds none until it wakes the server.
///
/// It is dropped once its body has ended or failed, or its client has gone, and so are the resources that it holds.
/// For a `HEAD`, or a status that has no body, it is dropped without a call.
///
/// As everywhere, a panic in it ends the process, so it returns what can fail as an error.
pub trait BodySource: Send {
    /// The next piece. An error ends the body short, so that the client sees that it isn't whole, and goes to the log as a
    /// 500's does; the status has gone by then.
    fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError>;

    /// Whether the body has no end of its own, as a stream of events has none. A server that stops ends such a body in good
    /// order at once, where it lets any other go on until `stop_timeout`, and then cuts it. Asked once, before the first
    /// `next`.
    fn is_endless(&self) -> bool {
        false
    }

    /// How long the server leaves the source alone after a `NotYet` before it asks again by itself, to within a second or
    /// so, for a source that says something when nothing has happened for a while. It takes no thread and no worker
    /// meanwhile. `None`, the default, waits for the waker however long. Asked once, as `is_endless` is.
    fn longest_quiet(&self) -> Option<Duration> {
        None
    }
}

/// Tells the server that a source which said `NotYet` has more. Any thread may wake it, as often as it likes; one body's
/// waker is the same from its first `next` to its last.
#[derive(Clone)]
pub struct BodyWaker {
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl BodyWaker {
    /// One that calls `wake`, for code that pulls from a source itself, as a test does.
    pub fn new<F: Fn() + Send + Sync + 'static>(wake: F) -> BodyWaker {
        BodyWaker { wake: Arc::new(wake) }
    }

    /// Has the server ask the source again. It doesn't wait for that, and does nothing once the body has ended. It isn't
    /// called with a lock held that the source's `next` or its `Drop` takes.
    pub fn wake(&self) {
        (*self.wake)()
    }
}

/// The source that `Response::stream` makes of a closure.
pub(crate) struct Pulled<F> {
    pub(crate) next: F,
}

impl<F: FnMut() -> Result<Option<Vec<u8>>, HttpError> + Send> BodySource for Pulled<F> {
    fn next(&mut self, _: &BodyWaker) -> Result<Piece, HttpError> {
        Ok(match (self.next)()? {
            Some(bytes) => Piece::Bytes(bytes),
            None => Piece::End,
        })
    }
}

/// Stands in the place of a source that a clone of the response has given up already.
pub(crate) struct Spent;

impl BodySource for Spent {
    fn next(&mut self, _: &BodyWaker) -> Result<Piece, HttpError> {
        Err(HttpError::internal("its source has gone to a clone of this response"))
    }
}

// ---- A sender

/// Makes a body that any thread pushes into: the sender, and the source that gives what was sent, for
/// `Response::from_source`. The two share a queue of `max_bytes`, past which the client is slower than the sender.
///
/// What a full queue does is the program's choice at each call: `BodySender::send` waits for room, as an export's own
/// thread wants, and `BodySender::try_send` says `SendError::Full` at once, as a thread that tells many clients wants.
pub fn body_channel(max_bytes: usize) -> (BodySender, BodyReceiver) {
    let queue = Queue { bytes: Vec::new(), senders: 1, end: None, is_closed: false, is_awaited: false, waker: None, waiting: 0 };
    let channel = Arc::new(Channel { queue: Mutex::new(queue), room: Condvar::new(), max_bytes });
    (BodySender { channel: channel.clone() }, BodyReceiver { channel, is_endless: false })
}

struct Channel {
    queue: Mutex<Queue>,
    /// Notified when the queue is taken, or its body ends, while a sender waits.
    room: Condvar,
    max_bytes: usize,
}

struct Queue {
    bytes: Vec<u8>,
    senders: usize,
    /// How `finish` or `fail` ended the body, until the receiver has told.
    end: Option<Result<(), HttpError>>,
    /// The body has ended, or its client has gone: nothing more is taken.
    is_closed: bool,
    /// The receiver said `NotYet`, and is to be woken by what comes next.
    is_awaited: bool,
    waker: Option<BodyWaker>,
    /// The senders that wait for room.
    waiting: usize,
}

impl Queue {
    /// Whether `count` more bytes fit. Into an empty queue any number do, so that no piece is too large to go.
    fn has_room(&self, count: usize, max_bytes: usize) -> bool {
        self.bytes.is_empty() || self.bytes.len().saturating_add(count) <= max_bytes
    }

    /// The waker to wake, once the lock is let go, if the receiver waits for one.
    fn awaited(&mut self) -> Option<BodyWaker> {
        if !std::mem::take(&mut self.is_awaited) {
            return None;
        }
        self.waker.take()
    }
}

/// Why a `BodySender` didn't take what it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// The queue holds its `max_bytes`: the client takes the body slower than it is sent. Only `try_send` says so.
    Full,
    /// The body has ended, or its client has gone. Nothing sent from now on goes anywhere.
    Closed,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SendError::Full => "the body's queue is full",
            SendError::Closed => "the body has ended or its client has gone",
        })
    }
}

impl std::error::Error for SendError {}

/// The end of a body that a program writes, from any thread; `body_channel` makes one. Each clone writes to the same body.
///
/// The body ends with `finish`. If every sender is dropped before that, as when their thread returns early for an error,
/// the body ends short, as one that failed, so that no client takes a part of it for the whole; an endless one just ends.
pub struct BodySender {
    channel: Arc<Channel>,
}

impl BodySender {
    /// Queues `bytes`, and waits for room while the queue is full: until the client has taken some, or it is gone, which
    /// is `SendError::Closed`. A client that takes nothing is gone after `write_timeout`.
    ///
    /// Call it from a thread of its own, never from the handler that makes the response: until that has returned, nothing
    /// takes from the queue, so a full one would hold the worker for ever.
    pub fn send<B: AsRef<[u8]>>(&self, bytes: B) -> Result<(), SendError> {
        self.push(bytes.as_ref(), true)
    }

    /// Queues `bytes` if there is room now, without waiting; `SendError::Full`, with nothing queued, if there isn't. A
    /// handler may call it before it returns the response.
    pub fn try_send<B: AsRef<[u8]>>(&self, bytes: B) -> Result<(), SendError> {
        self.push(bytes.as_ref(), false)
    }

    fn push(&self, bytes: &[u8], waits: bool) -> Result<(), SendError> {
        let waker = {
            let mut queue = self.channel.queue.lock().unwrap();
            loop {
                if queue.is_closed || queue.end.is_some() {
                    return Err(SendError::Closed);
                }
                if queue.has_room(bytes.len(), self.channel.max_bytes) {
                    break;
                }
                if !waits {
                    return Err(SendError::Full);
                }
                queue.waiting += 1;
                queue = self.channel.room.wait(queue).unwrap();
                queue.waiting -= 1;
            }
            if bytes.is_empty() {
                return Ok(());
            }
            queue.bytes.extend_from_slice(bytes);
            queue.awaited()
        };
        // With the queue's lock let go, since the server may ask the source at once.
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    /// Ends the body, once what was queued has gone.
    pub fn finish(self) {
        self.end(Ok(()));
    }

    /// Ends the body short, after what was queued, for an `error` that goes to the log as a source's does.
    pub fn fail(self, error: HttpError) {
        self.end(Err(error));
    }

    pub(crate) fn end(&self, end: Result<(), HttpError>) {
        let waker = {
            let mut queue = self.channel.queue.lock().unwrap();
            if queue.end.is_none() {
                queue.end = Some(end);
            }
            if queue.waiting > 0 {
                self.channel.room.notify_all();
            }
            queue.awaited()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Whether the body has ended or its client has gone, for a program that keeps a list of those it tells.
    pub fn is_closed(&self) -> bool {
        let queue = self.channel.queue.lock().unwrap();
        queue.is_closed || queue.end.is_some()
    }
}

impl Clone for BodySender {
    fn clone(&self) -> BodySender {
        self.channel.queue.lock().unwrap().senders += 1;
        BodySender { channel: self.channel.clone() }
    }
}

impl Drop for BodySender {
    fn drop(&mut self) {
        let waker = {
            let mut queue = self.channel.queue.lock().unwrap();
            queue.senders = queue.senders.saturating_sub(1);
            if queue.senders == 0 { queue.awaited() } else { None }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// The source of the body that a `BodySender` writes, for `Response::from_source`.
pub struct BodyReceiver {
    channel: Arc<Channel>,
    is_endless: bool,
}

impl BodyReceiver {
    /// The same body with no end of its own, as a stream of events: a server that stops ends it at once
    /// (`BodySource::is_endless`), and it ends in good order when its last sender is dropped, without `finish`.
    pub fn endless(mut self) -> BodyReceiver {
        self.is_endless = true;
        self
    }
}

impl BodySource for BodyReceiver {
    /// Everything that is queued goes as one piece, so what many calls sent shares a write.
    fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError> {
        let mut queue = self.channel.queue.lock().unwrap();
        if !queue.bytes.is_empty() {
            let bytes = std::mem::take(&mut queue.bytes);
            if queue.waiting > 0 {
                self.channel.room.notify_all();
            }
            return Ok(Piece::Bytes(bytes));
        }
        if let Some(end) = queue.end.take() {
            queue.is_closed = true;
            return end.map(|()| Piece::End);
        }
        if queue.is_closed || (queue.senders == 0 && self.is_endless) {
            return Ok(Piece::End);
        }
        if queue.senders == 0 {
            return Err(HttpError::internal("its BodySender was dropped before finish"));
        }
        queue.is_awaited = true;
        queue.waker = Some(waker.clone());
        Ok(Piece::NotYet)
    }

    fn is_endless(&self) -> bool {
        self.is_endless
    }
}

impl Drop for BodyReceiver {
    fn drop(&mut self) {
        // A sender may live on for long, and there is no body left to wake. Dropped once the lock is let go.
        let _waker = {
            let mut queue = self.channel.queue.lock().unwrap();
            queue.is_closed = true;
            queue.bytes = Vec::new();
            if queue.waiting > 0 {
                self.channel.room.notify_all();
            }
            queue.waker.take()
        };
    }
}

// ---- A body that the server sends

/// How long a worker goes on with one body before it lets the others have their turn, looked at after each piece.
const TURN_MILLIS: u64 = 20;
/// `Bell::token` of a connection that isn't parked.
const NOWHERE: u64 = u64::MAX;

/// A response's source while the server sends its body, over either protocol.
pub(crate) struct Flow {
    source: Box<dyn BodySource>,
    waker: BodyWaker,
    pub(crate) bell: Arc<Bell>,
    /// Asked as the body begins, so that no lock is held as the program's code runs.
    pub(crate) is_endless: bool,
    /// The request that it answers, for the log: its method and path.
    pub(crate) what: String,
    /// The bytes that the source has given.
    pub(crate) made: u64,
}

impl Flow {
    pub(crate) fn new(source: Box<dyn BodySource>, bell: Bell, what: String) -> Flow {
        let mut bell = bell;
        bell.quiet = source.longest_quiet();
        let bell = Arc::new(bell);
        if bell.quiet.is_some() {
            if let Some(shared) = bell.shared.upgrade() {
                shared.quiet.add(&bell);
            }
        }
        let rung = bell.clone();
        let is_endless = source.is_endless();
        Flow { source, waker: BodyWaker::new(move || rung.ring()), bell, is_endless, what, made: 0 }
    }

    /// Asks the source for the next piece, with no lock held; one with no end of its own ends here once the server stops.
    pub(crate) fn pull(&mut self, is_stopping: bool) -> Result<Piece, HttpError> {
        self.bell.clear();
        if is_stopping && self.is_endless {
            return Ok(Piece::End);
        }
        let piece = self.source.next(&self.waker)?;
        if let Piece::Bytes(bytes) = &piece {
            self.made = self.made.saturating_add(bytes.len() as u64);
        }
        Ok(piece)
    }
}

/// Whether a worker that began a turn at `began` leaves the rest of its body for the next.
pub(crate) fn is_turn_over(began: Instant) -> bool {
    began.elapsed() >= Duration::from_millis(TURN_MILLIS)
}

/// Where a body's connection is, for the threads that wake it.
///
/// `ring` sets `rung` and then looks for the connection; what parks the connection puts it where `ring` looks, and then
/// looks at `rung`. So one of the two sees the other, whichever comes first, and both may, which costs a turn that finds
/// nothing. A connection is told once between two pulls, however often its body is woken.
pub(crate) struct Bell {
    rung: AtomicBool,
    /// The token that an HTTP/1.1 connection is parked under while its body has nothing to give.
    token: AtomicU64,
    /// An HTTP/2 connection, and the body's stream.
    stream: Option<(Weak<H2Conn>, u32)>,
    shared: Weak<Shared>,
    /// The source's `longest_quiet`.
    quiet: Option<Duration>,
    /// When the source was last asked, in milliseconds since `began`; kept only for one with a `longest_quiet`.
    asked: AtomicU64,
    began: Instant,
}

impl Bell {
    pub(crate) fn new(shared: Weak<Shared>, stream: Option<(Weak<H2Conn>, u32)>) -> Bell {
        let (rung, token, asked) = (AtomicBool::new(false), AtomicU64::new(NOWHERE), AtomicU64::new(0));
        Bell { rung, token, stream, shared, quiet: None, asked, began: Instant::now() }
    }

    /// Before the source is asked: what was sent before now, it sees.
    pub(crate) fn clear(&self) {
        if self.quiet.is_some() {
            self.asked.store(self.now(), Ordering::SeqCst);
        }
        self.token.store(NOWHERE, Ordering::SeqCst);
        self.rung.store(false, Ordering::SeqCst);
    }

    /// Milliseconds since `began`.
    fn now(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Whether the source hasn't been asked for its `longest_quiet`. More than it, since both times are cut to a whole
    /// millisecond, and a source asked just before its time says nothing until the next.
    fn is_overdue(&self) -> bool {
        let unasked = self.now().saturating_sub(self.asked.load(Ordering::SeqCst));
        self.quiet.is_some_and(|quiet| u128::from(unasked) > quiet.as_millis())
    }

    pub(crate) fn is_rung(&self) -> bool {
        self.rung.load(Ordering::SeqCst)
    }

    /// The HTTP/1.1 connection is parked under `token`; the caller looks at `is_rung` after.
    pub(crate) fn parked(&self, token: u64) {
        self.token.store(token, Ordering::SeqCst);
    }

    /// The body has more, says a thread that holds no lock of the server's.
    pub(crate) fn ring(&self) {
        if self.rung.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(shared) = self.shared.upgrade() else { return };
        match &self.stream {
            Some((conn, id)) => {
                if let Some(conn) = conn.upgrade() {
                    h2::woken(&shared, &conn, *id);
                }
            }
            None => self.tell(&shared),
        }
    }

    /// Has a worker take the HTTP/1.1 connection from where it is parked, if it is.
    pub(crate) fn tell(&self, shared: &Shared) {
        let token = self.token.load(Ordering::SeqCst);
        if token != NOWHERE {
            queue_woken(shared, token);
        }
    }
}

/// The bodies whose sources are asked again after a `longest_quiet`, which the poller looks through about once a second.
///
/// One list for the server, since a timer or a thread for each would undo what a quiet body saves.
pub(crate) struct Quiet {
    bells: Mutex<Vec<Weak<Bell>>>,
}

impl Quiet {
    pub(crate) fn new() -> Quiet {
        Quiet { bells: Mutex::new(Vec::new()) }
    }

    fn add(&self, bell: &Arc<Bell>) {
        self.bells.lock().unwrap().push(Arc::downgrade(bell));
    }

    /// Has a worker ask each source whose time has come, and forgets the bodies that have ended. The caller holds no lock
    /// of the server's.
    pub(crate) fn ring_overdue(&self) {
        let mut overdue = Vec::new();
        self.bells.lock().unwrap().retain(|bell| match bell.upgrade() {
            Some(bell) => {
                if bell.is_overdue() {
                    overdue.push(bell);
                }
                true
            }
            None => false,
        });
        for bell in overdue {
            bell.ring();
        }
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.bells.lock().unwrap().len()
    }
}
