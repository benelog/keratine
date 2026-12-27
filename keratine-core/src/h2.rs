//! HTTP/2 over cleartext TCP with prior knowledge (RFC 9113, 3.3): a connection whose first bytes are the client's
//! preface is handed here from the HTTP/1.1 path with every byte it has read, and `kera_h2::ServerConnection` does
//! the protocol, fed from bytes and giving bytes to send. A TLS connection whose handshake chose `h2` by ALPN comes
//! the same way, and its bytes go through its secure layer (`secure.rs`) both ways.
//!
//! The connection is shared, as an `Arc<H2Conn>`, between the thread that reads it and the workers that run its
//! requests: its protocol state sits behind one lock, held to read and to hand an answer to the protocol, which
//! encodes and frames it, and seals it over TLS, into the bytes that wait for the socket. One worker at a time writes
//! those outside the lock (#69): a worker that answers while another writes leaves its bytes for that one, which
//! sends them in its next write, so the answers of a busy connection share their system calls, and a writer that
//! finds nothing left for it lets go of the writing without taking the lock again. Nothing here blocks on the
//! socket. Bytes that the socket doesn't take wait in the connection, which is then armed for writing as well as
//! reading, and `write_timeout` closes a connection whose client stops reading them.
//!
//! A read that gives whole requests parks the connection again and puts them in the connection's own queue of jobs;
//! the connections that have jobs waiting take turns in the server's ring, one job a turn, and the worker that read
//! them runs the job whose turn it is, which is the first of its own when no other connection's waits (`server.rs`).
//! So the streams of one connection run on as many workers at once as are free, up to all but a quarter of them,
//! `workers` still bounds the requests being handled in all, `SETTINGS_MAX_CONCURRENT_STREAMS` those of one
//! connection, and `max_queued_requests` those that wait for a worker over every connection, past which a request is
//! answered 503 at once (#63). A stream's body takes its room in the server's `Budget` through `kera_h2::Room`, and
//! one that finds none is answered 503 too. A head that the HTTP/1.1 path would refuse is refused as it comes, before
//! any of that, by `HeadRules` (#140).
//!
//! A response's body that is made as it is sent (`stream.rs`, #180) is a job too: a worker asks its source for pieces while
//! the client's windows and the bytes that wait for the socket leave room, and then leaves the stream until `due` finds
//! that there is room again, or its source wakes it. The source is asked without the connection's lock, and dropped
//! without it. Everything that lets go of the lock after a change does so through `unlock`, which looks at both.
//!
//! A request's body that its handler takes as it comes (`upload.rs`, #188) is a job as well: the handler runs on the head,
//! which `kera_h2` gives out by itself, and a worker gives its sink what has come whenever `due` finds some, one piece
//! after another, with no lock held (`feed`). The stream's window opens again as the sink comes back for more, so a slow one
//! holds back its own client's stream, and the connection's window, which the streams share, isn't held at all.
//! One whose sink keeps up on a long way gets a larger window from what the `Budget` has to spare (#196).
//!
//! The future of an async handler (`later.rs`, #205) that isn't ready stays in the connection's state by its stream, and is a job
//! once its waker, or the end of its stream, asks for a worker; the connection's other streams go on.

use std::collections::VecDeque;
use std::net::{Shutdown, SocketAddr};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use kera_h2::{BodyPart, ErrorCode, Event, Field, HeadCheck, RequestHead, Room, ServerConnection, Shortfall};

use crate::app::Begun;
use crate::halfway::Halfway;
use crate::date::http_date_now;
use crate::head;
use crate::later::Later;
use crate::pieces::Pieces;
use crate::poll::{has_unread, Interest};
use crate::secure::{Arrived, Link};
use crate::server::{admit, do_work, job_done, let_go_later, make_room, park_h2, queue_jobs, rearm as rearm_in, refusal as refusal_of, take_turn, Leftover, Shared, Tracked, READS_PER_TURN};
use crate::stream::{is_turn_over, Bell, BodySource, Flow, Piece};
use crate::upload::{Given, Taking};
use crate::unsent::{Pace, Place, Unsent, Wait, Waiter};
use crate::wire;
use crate::{App, Body, Method, Refused, Request, Response, ServerConfig, Status};

/// How long a connection that has sent its GOAWAY keeps reading, and dropping, what the client still sends, so that
/// closing it doesn't reset the connection before the client has read the GOAWAY.
const LINGER_MILLIS: u64 = 1000;
/// Past this many bytes that the socket hasn't taken, the connection stops reading until it has.
const HIGH_WATER: usize = 256 * 1024;
/// The most writes that a worker makes for a connection in a row, others' bytes included, before it leaves the rest
/// to the worker that the socket's readiness for writing wakes, so that a busy connection doesn't keep one worker.
const WRITES_IN_A_ROW: usize = 16;

/// One HTTP/2 connection, shared by the thread that reads it and the workers that answer its streams.
pub(crate) struct H2Conn {
    peer: String,
    /// Whether it came over a secure layer, for `Request::is_secure`.
    is_secure: bool,
    fd: RawFd,
    /// The socket, which the worker that writes for the connection writes to without its lock.
    socket: Arc<TcpStream>,
    /// Who writes outside the lock; the state holds it too.
    writer: Arc<Writer>,
    /// The server's shard that it is parked in, the one its HTTP/1.1 beginning was (#59).
    shard: usize,
    /// Set once the socket is shut, so that the server's list can let it go without its lock.
    is_closed: AtomicBool,
    state: Mutex<State>,
    /// Its requests that wait for a worker; only the server's ring of jobs looks at it, with the ring's lock held or
    /// alone (#93).
    pub(crate) queue: Mutex<Queue>,
    /// The identifier of the state's `waiter`, to find the connection by.
    waiter: u64,
}

/// A connection's requests that wait for a worker, behind its turn in the server's ring (#60).
pub(crate) struct Queue {
    pub(crate) waiting: VecDeque<Task>,
    /// Its requests that workers have taken and not yet answered.
    pub(crate) in_hand: usize,
    /// Whether it is in the ring, which it is while a request waits and fewer than its limit are in hand.
    pub(crate) in_ring: bool,
}

/// What a connection has for a worker.
pub(crate) enum Task {
    /// A request to run, or one that the server refuses.
    Answer(Event),
    /// The body of this stream has room for more.
    Pull(u32),
    /// The future of this stream's async handler was woken, or has no one to answer (#205).
    Poll(u32),
    /// The sink of this stream's request has a piece to take, or has to hear that there is no more.
    Feed(u32),
}

/// A request whose body goes to a sink, from its handler's return to its answer.
struct Uploading {
    id: u32,
    /// `None` while a worker has it.
    taking: Option<Box<Taking>>,
    /// A `Task::Feed` for it waits or is in hand.
    is_fed: bool,
    /// Its sink isn't ready for more, and hasn't woken it since.
    is_held: bool,
    /// It is to be looked at though nothing has come: the stream's window has the last piece's bytes to get back, or the
    /// sink has had the last piece.
    is_asked: bool,
    /// Its sink has taken the last piece.
    is_whole: bool,
}

/// A request whose async handler's future isn't ready.
struct Deferred {
    id: u32,
    /// `None` while a worker polls it.
    later: Option<Box<Later>>,
    /// A `Task::Poll` for it waits or is in hand.
    is_polled: bool,
    is_woken: bool,
}

/// A body that is made as it is sent.
struct Streamed {
    id: u32,
    /// `None` while a worker asks it for a piece.
    flow: Option<Flow>,
    /// A `Task::Pull` for it waits or is in hand.
    is_pulled: bool,
    /// Its source had nothing, and hasn't woken it since.
    is_quiet: bool,
    is_endless: bool,
}

struct State {
    /// Its place among the open connections, which it keeps until it closes; `stop` doesn't wait for it once it has sent
    /// its last bytes and lingers.
    tracked: Option<Tracked>,
    link: Link,
    proto: ServerConnection,
    /// Bytes that the socket hasn't taken yet, on the wire's terms, in the order they are to go; while a worker
    /// writes, those it took out are not here, and come back to the front if the socket doesn't take them all.
    unsent: Pieces,
    /// The bytes that the worker which writes outside the lock took, some of which may have gone; it means nothing while
    /// none is out.
    in_writer: usize,
    /// The bodies that are made as they are sent and haven't ended.
    bodies: Vec<Streamed>,
    /// The requests whose async handlers' futures aren't ready.
    deferred: Vec<Deferred>,
    /// The requests whose bodies go to sinks.
    uploads: Vec<Uploading>,
    /// The requests whose filters of the head alone have let them through, and whose bodies are to come (#234).
    halfway: Vec<(u32, Box<Halfway>)>,
    /// Who writes outside the lock, shared with that worker, which looks at it without the lock; while one does, no
    /// one else writes, and what is added to `unsent` is its to send.
    writer: Arc<Writer>,
    /// Since when the socket has taken none of the bytes waiting for it; it means nothing while none wait.
    stalled_since: Option<Instant>,
    /// The token that the connection is armed under while it is parked.
    token: Option<u64>,
    /// What it was last armed for, so that an answer arms it again only when that changes.
    armed_for: Interest,
    is_watched: bool,
    /// The secure layer refused what came, after which it seals nothing: what is left to send is its alert, behind the
    /// bytes sealed before it, and what still comes is dropped (#141).
    has_layer_failed: bool,
    /// The connection has sent its last bytes and shut its side; it reads and drops until the client closes, or this.
    linger_until: Option<Instant>,
    /// Since when its client's time is up with bytes in the socket that no worker has read, and when it last had such
    /// bytes (#201).
    unread_late: Option<(Instant, Instant)>,
    is_closed: bool,
    /// Its place among the connections whose responses wait for a slow client (#122).
    waiter: Waiter,
    /// The largest response that it was given since none waited last.
    largest: usize,
    /// When the bytes in `unsent` were first seen to wait, and how many the socket took since. It lasts while a worker has
    /// them in hand to write, and until all have gone, which `add_unsent` sees, as a writer may let go without a word; it
    /// means nothing while none wait (#146).
    unsent_since: Option<Instant>,
    unsent_moved: usize,
}

/// A request of a connection, for a worker to answer.
pub(crate) struct Job {
    conn: Arc<H2Conn>,
    task: Task,
}

impl Job {
    pub(crate) fn new(conn: Arc<H2Conn>, task: Task) -> Job {
        Job { conn, task }
    }
}

/// No worker writes the connection's bytes outside its lock.
const IDLE: u8 = 0;
/// A worker does.
const WRITING: u8 = 1;
/// A worker does, and others have left it more bytes since it took its own, or the end of the connection to see to.
const MORE: u8 = 2;

/// Who writes a connection's bytes outside its lock (#69). The writer reads and changes it without the lock as it
/// finishes a write; everyone else changes it with the lock held, so a writer that finds `WRITING` still there when
/// its bytes have gone knows that nothing was left for it, and that it may let go without the lock.
struct Writer(AtomicU8);

impl Writer {
    fn is_out(&self) -> bool {
        self.0.load(Ordering::SeqCst) != IDLE
    }

    /// With the lock held: becomes the writer if no one is, and gives `true`, or tells the one that is that there is
    /// more for it.
    fn claim(&self) -> bool {
        loop {
            if self.0.compare_exchange(IDLE, WRITING, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return true;
            }
            if self.tell() {
                return false;
            }
        }
    }

    /// With the lock held: tells the writer that is out, if one is, that there is more for it.
    fn tell(&self) -> bool {
        loop {
            match self.0.load(Ordering::SeqCst) {
                IDLE => return false,
                MORE => return true,
                _ => {
                    if self.0.compare_exchange(WRITING, MORE, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                        return true;
                    }
                }
            }
        }
    }

    /// Without the lock, by the writer whose bytes have all gone: lets go if no one left it more.
    fn let_go(&self) -> bool {
        self.0.compare_exchange(WRITING, IDLE, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }

    /// With the lock held, by the writer.
    fn set(&self, to: u8) {
        self.0.store(to, Ordering::SeqCst);
    }
}

pub(crate) fn protocol_config(config: &ServerConfig) -> kera_h2::ServerConfig {
    let head_bytes = config.max_head_bytes.min(u32::MAX as usize);
    kera_h2::ServerConfig {
        max_concurrent_streams: config.max_concurrent_streams,
        max_header_list_size: head_bytes as u32,
        max_header_block: head_bytes,
        max_body_bytes: config.max_body_bytes,
        head_timeout: config.head_timeout,
        body_timeout: config.body_timeout,
        write_timeout: config.write_timeout,
        // A kept-alive HTTP/1.1 connection waits as long for its next request.
        idle_timeout: config.idle_timeout.saturating_add(config.head_timeout),
        ..kera_h2::ServerConfig::default()
    }
}

impl H2Conn {
    /// Takes a connection whose first bytes, `read`, start with the client's preface.
    pub(crate) fn start(
        tracked: Tracked,
        link: Link,
        peer: SocketAddr,
        shard: usize,
        is_watched: bool,
        read: &[u8],
        config: &ServerConfig,
        room: Arc<dyn kera_h2::Room>,
        shared: Weak<Shared>,
        unsent: &Arc<Unsent>,
    ) -> (Arc<H2Conn>, Vec<Event>) {
        let now = Instant::now();
        let fd = link.stream.as_raw_fd();
        let socket = link.stream.clone();
        let writer = Arc::new(Writer(AtomicU8::new(IDLE)));
        let is_secure = link.is_secure();
        let mut proto = ServerConnection::new(protocol_config(config), now);
        // Its streams' bodies take their room from the server's budget, shared with every other connection.
        proto.set_room(room);
        proto.set_head_check(Arc::new(HeadRules { shared }));
        let _ = proto.receive(read, now);
        let events = proto.take_events();
        let waiter = Waiter::new(unsent);
        let id = waiter.id();
        let mut state = State {
            tracked: Some(tracked),
            link,
            proto,
            unsent: Pieces::default(),
            in_writer: 0,
            bodies: Vec::new(),
            uploads: Vec::new(),
            halfway: Vec::new(),
            deferred: Vec::new(),
            writer: writer.clone(),
            stalled_since: None,
            token: None,
            armed_for: Interest::Once,
            is_watched,
            has_layer_failed: false,
            linger_until: None,
            unread_late: None,
            is_closed: false,
            waiter,
            largest: 0,
            unsent_since: None,
            unsent_moved: 0,
        };
        settle(&mut state, now);
        let queue = Queue { waiting: VecDeque::new(), in_hand: 0, in_ring: false };
        let conn = H2Conn {
            peer: peer.to_string(),
            is_secure,
            fd,
            socket,
            writer,
            shard,
            is_closed: AtomicBool::new(state.is_closed),
            state: Mutex::new(state),
            queue: Mutex::new(queue),
            waiter: id,
        };
        (Arc::new(conn), events)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::SeqCst)
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.fd
    }

    pub(crate) fn shard(&self) -> usize {
        self.shard
    }

    /// What names it among the connections whose responses wait.
    pub(crate) fn waiter(&self) -> u64 {
        self.waiter
    }

    /// What the connection waits for, as it is parked, and whether it is to be parked at all; `None` once it has
    /// closed. The caller holds the server's table, and arms the event under the token it gives back to `armed`.
    pub(crate) fn interest(&self) -> Option<(Interest, bool)> {
        let mut state = self.state.lock().unwrap();
        if state.is_closed {
            return None;
        }
        let interest = interest_of(&state);
        state.armed_for = interest;
        Some((interest, state.is_watched))
    }

    /// Notes that the connection was armed under `token`, or, with `None`, that it was taken out of the table.
    pub(crate) fn armed(&self, shared: &Shared, token: Option<u64>) {
        let mut state = self.state.lock().unwrap();
        if token.is_some() {
            state.is_watched = true;
        }
        state.token = token;
        // A worker that left bytes for the socket after `interest` looked, and before this, found no token to arm the
        // connection for writing under, so what it waits for is looked at again now that it has one (#94).
        rearm(shared, self, &mut state);
    }

    /// Whether bytes wait in the connection for the socket, with no worker out to write them.
    #[cfg(test)]
    pub(crate) fn has_unsent(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.unsent.is_empty() && !state.writer.is_out()
    }

    /// Whether a body that finds too many bytes in a writer's hands has it come back to the lock, where it would otherwise
    /// let go without a word and leave the body to the next sweep.
    #[cfg(test)]
    pub(crate) fn has_its_writer_come_back(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        // The worker that wrote last may be about to let go.
        while !state.writer.claim() {
            drop(state);
            std::thread::sleep(Duration::from_millis(1));
            state = self.state.lock().unwrap();
        }
        state.in_writer = HIGH_WATER + 1;
        let is_told = is_full(&state) && !state.writer.let_go();
        state.writer.set(IDLE);
        is_told && !is_full(&state)
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        close(&mut state);
        self.is_closed.store(true, Ordering::SeqCst);
        let gone = stopped(&mut state);
        drop(state);
        drop(gone);
    }
}

/// Takes the sources of the bodies that ended before their sources did, as when the client reset the stream or the
/// connection closed, and the sinks and the futures of a closed connection's requests, for the caller to drop without the lock,
/// since their `Drop` is the program's code. The sink or the future of a stream that ended by itself is let go by the worker
/// that `due` sends to it.
fn stopped(state: &mut State) -> Vec<Leftover> {
    let mut gone = Vec::new();
    // One whose source a worker is asking is dropped by that worker, which finds the stream gone.
    for (id, _) in state.proto.take_stopped() {
        if let Some(at) = state.bodies.iter().position(|body| body.id == id) {
            gone.extend(state.bodies.remove(at).flow.map(Leftover::Source));
        }
    }
    // One whose client reset the stream or left. A worker that has its body takes it off the list first.
    let mut at = 0;
    while let Some((id, _)) = state.halfway.get(at) {
        if !state.is_closed && state.proto.is_alive(*id) {
            at += 1;
        } else {
            gone.push(Leftover::Halfway(state.halfway.remove(at).1));
        }
    }
    if state.is_closed {
        gone.extend(std::mem::take(&mut state.bodies).into_iter().filter_map(|body| body.flow.map(Leftover::Source)));
        let now = Instant::now();
        for upload in std::mem::take(&mut state.uploads) {
            // One that a worker has is dropped by that worker, which then says so.
            if let Some(taking) = upload.taking {
                state.proto.refuse(upload.id, now);
                gone.push(Leftover::Sink(taking));
            }
        }
        for deferred in std::mem::take(&mut state.deferred) {
            if let Some(later) = deferred.later {
                state.proto.refuse(deferred.id, now);
                gone.push(Leftover::Later(later));
            }
        }
    }
    gone
}

/// Chooses the bodies that may be asked for more now, and marks them so, for the caller to queue without the lock: those
/// whose source isn't known to have nothing, and for which both the client's windows and the output leave room.
fn due(state: &mut State) -> Vec<Task> {
    let mut tasks = Vec::new();
    if state.is_closed {
        return tasks;
    }
    // What a request's sink takes adds nothing to the output, so it goes on however full that is.
    let State { uploads, proto, .. } = &mut *state;
    for upload in uploads.iter_mut().filter(|upload| !upload.is_fed && upload.taking.is_some()) {
        // One whose sink isn't ready has to hear only that its stream is gone.
        let is_due = if upload.is_held { !proto.is_in_hand(upload.id) } else { upload.is_asked || proto.has_body_part(upload.id) };
        if is_due {
            upload.is_fed = true;
            tasks.push(Task::Feed(upload.id));
        }
    }
    let State { deferred, proto, .. } = &mut *state;
    for deferred in deferred.iter_mut().filter(|deferred| !deferred.is_polled && deferred.later.is_some()) {
        if deferred.is_woken || !proto.is_in_hand(deferred.id) {
            deferred.is_polled = true;
            tasks.push(Task::Poll(deferred.id));
        }
    }
    let is_wanting = |body: &Streamed| !body.is_pulled && !body.is_quiet && body.flow.is_some();
    if !state.bodies.iter().any(is_wanting) || is_full(state) {
        return tasks;
    }
    let State { bodies, proto, .. } = state;
    for body in bodies.iter_mut() {
        if is_wanting(body) && proto.data_room(body.id).is_ok_and(|room| room > 0) {
            body.is_pulled = true;
            tasks.push(Task::Pull(body.id));
        }
    }
    tasks
}

/// Whether the bytes on their way to the socket are too many for a body to add to. Whoever makes them fewer looks again:
/// the worker that the socket wakes, or the one that writes outside the lock, which is told to come back to it.
fn is_full(state: &State) -> bool {
    let in_writer = if state.writer.is_out() { state.in_writer } else { 0 };
    if state.unsent.left().saturating_add(in_writer) <= HIGH_WATER {
        return false;
    }
    state.writer.tell() || state.unsent.left() > HIGH_WATER
}

/// Lets go of the lock after a change, and queues the bodies that have room now. It gives the sources of those that ended,
/// which the caller drops, or on the poller leaves to a worker.
fn unlock(shared: &Shared, conn: &Arc<H2Conn>, mut state: MutexGuard<'_, State>) -> Vec<Leftover> {
    let gone = stopped(&mut state);
    let tasks = due(&mut state);
    drop(state);
    queue_jobs(shared, conn, tasks);
    gone
}

/// `unlock` on the poller, and on a thread of the program's, which mustn't drop a source.
fn unlock_on_poller(shared: &Shared, conn: &Arc<H2Conn>, state: MutexGuard<'_, State>) {
    for leftover in unlock(shared, conn, state) {
        let_go_later(shared, leftover);
    }
}

/// The source of stream `id`'s body has more, the sink of its request's is ready for more, or its handler's future is to be
/// polled, says a thread that holds no lock of the server's.
pub(crate) fn woken(shared: &Shared, conn: &Arc<H2Conn>, id: u32) {
    let mut state = conn.state.lock().unwrap();
    if let Some(body) = state.bodies.iter_mut().find(|body| body.id == id) {
        body.is_quiet = false;
    }
    if let Some(upload) = state.uploads.iter_mut().find(|upload| upload.id == id) {
        upload.is_asked = upload.is_held;
        upload.is_held = false;
    }
    if let Some(deferred) = state.deferred.iter_mut().find(|deferred| deferred.id == id) {
        deferred.is_woken = true;
    }
    // That thread may hold a lock of the program's, which the `Drop` of another body's source may take.
    unlock_on_poller(shared, conn, state);
}

fn interest_of(state: &State) -> Interest {
    // A worker that writes outside the lock arms the connection for writing itself if the socket doesn't take it all.
    if state.writer.is_out() {
        Interest::Once
    } else if state.unsent.left() > HIGH_WATER {
        Interest::OnceWriting
    } else if !state.unsent.is_empty() {
        Interest::OnceBoth
    } else {
        Interest::Once
    }
}

/// Closes the connection, after close_notify if every byte before it has gone and the socket takes it at once. While
/// bytes wait here, or a worker writes them outside the lock, the socket may have taken a record in part, and the
/// layer's last bytes would land in the middle of it, or be numbered after records that never go, so the socket is only
/// shut (#145).
///
/// The state stays in memory until the last worker lets go of the connection, so the protocol gives back the room of
/// its unfinished bodies here, and what a slow client left of its responses; a body in a handler's hands keeps its room
/// until `answer` (#144).
fn close(state: &mut State) {
    state.tracked = None;
    if !state.is_closed {
        if state.writer.is_out() || !state.unsent.is_empty() {
            state.link.cut();
        } else {
            state.link.close();
        }
        state.is_closed = true;
        state.unsent = Pieces::default();
        state.proto.abandon();
        state.waiter.end();
    }
}

/// Lets go of requests that came whole and that no worker will take, since the connection closed before they were
/// queued: they give back the room of their bodies.
fn drop_requests(state: &mut State, events: &[Event], now: Instant) {
    for event in events {
        state.proto.refuse(event.stream(), now);
    }
}

/// Takes what the protocol has to send into the bytes that wait for the socket, sealed by the secure layer if there
/// is one. It runs under the lock, as the encoding does, so the bytes wait in the order that HPACK encoded the header
/// blocks and TLS numbered the records, and no writer reorders them, since one at a time sends them from the front.
fn gather(state: &mut State, now: Instant) {
    // A layer that failed would seal nothing more, and its alert is among the bytes that wait already.
    if state.is_closed || state.has_layer_failed {
        return;
    }
    // Over TLS, the frames are sealed into records after what the layer had to send of its own.
    let output = match state.link.wire(state.proto.take_output()) {
        Ok(output) => output,
        Err(_) => {
            close(state);
            return;
        }
    };
    // In cleartext the protocol's own buffer, with no copy unless it joins a small one.
    add_unsent(state, output, now);
}

/// Puts bytes, as they go on the wire, behind those that wait for the socket.
fn add_unsent(state: &mut State, bytes: Vec<u8>, now: Instant) {
    if bytes.is_empty() {
        return;
    }
    if state.unsent.is_empty() && !state.writer.is_out() {
        state.stalled_since = Some(now);
        state.unsent_since = None;
    }
    state.unsent.push(bytes);
    // A writer that is out sends them after its own.
    state.writer.tell();
}

/// The secure layer refused what came. Its alert goes behind the bytes that wait, which were sealed before it, and
/// those that a worker writes outside the lock, which sends it after them; the connection then lingers as one does
/// after its GOAWAY, so that a reset doesn't take the alert back. Nothing else can be sealed, so no stream is answered
/// any more, and the protocol lets go of the responses that wait for the client's windows, the bodies still arriving
/// and the requests that have come whole but aren't queued yet, with their room (#144).
fn fail_layer(state: &mut State, now: Instant) {
    state.has_layer_failed = true;
    state.proto.abandon();
    let alert = state.link.closing_bytes();
    add_unsent(state, alert, now);
}

/// Notes that the socket took `sent` of the bytes at the front of `unsent`, or closes a connection that broke.
fn took(state: &mut State, sent: usize, broken: bool, now: Instant) {
    if broken {
        close(state);
        return;
    }
    if sent > 0 {
        state.stalled_since = Some(now);
        state.unsent_moved = state.unsent_moved.saturating_add(sent);
    }
    if state.unsent.is_empty() && !state.writer.is_out() {
        state.stalled_since = None;
    }
}

/// Whether nothing is left to do but send the last bytes and shut the server's side: the protocol is done, or the
/// secure layer failed.
fn is_over(state: &State) -> bool {
    state.has_layer_failed || state.proto.failure().is_some() || state.proto.is_finished()
}

/// Whether the connection has yet to send its last bytes and shut its side, as `finish_if_done` sees to.
fn is_ending(state: &State) -> bool {
    state.linger_until.is_none() && is_over(state)
}

/// Gathers what the protocol has to send and writes it, as far as the socket takes it without waiting, with the lock
/// held; while a worker writes outside the lock, it only gathers, and that worker sends the bytes after its own.
fn flush(state: &mut State, now: Instant) {
    gather(state, now);
    if state.is_closed || state.writer.is_out() || state.unsent.is_empty() {
        return;
    }
    let State { unsent, link, .. } = &mut *state;
    let (sent, broken) = unsent.write_to(&link.stream);
    took(state, sent, broken, now);
}

/// What of the connection's waits for its client: the bytes that its responses hold, and the one that would wait longest,
/// a stream's, or with `None` that of the bytes on their way to the socket, which nothing but the connection's end lets go.
/// While a worker writes outside the lock, those bytes are its to see to, and it looks here when they don't all go.
fn waiting(state: &mut State) -> Option<(usize, Pace, Option<u32>)> {
    // One whose body is the program's own bytes holds nothing until they are framed, so a cut would free nothing (#159).
    let mut responses = state.proto.waiting();
    responses.retain(|response| response.held > 0);
    let has_unsent = !state.unsent.is_empty() && !state.writer.is_out();
    // The clock is read only for a connection that a client keeps waiting.
    if !has_unsent && responses.is_empty() {
        return None;
    }
    let now = Instant::now();
    let mut held = 0usize;
    let mut longest: Option<(u128, Pace, Option<u32>)> = None;
    for response in responses {
        held = held.saturating_add(response.held);
        let pace = Pace { left: response.left, moved: response.moved, since: response.since };
        let remaining = pace.remaining(now);
        if longest.as_ref().is_none_or(|(most, _, _)| remaining > *most) {
            longest = Some((remaining, pace, Some(response.stream)));
        }
    }
    if has_unsent {
        held = held.saturating_add(state.unsent.held());
        if state.unsent_since.is_none() {
            state.unsent_since = Some(now);
            state.unsent_moved = 0;
        }
        let pace = Pace { left: state.unsent.left(), moved: state.unsent_moved, since: state.unsent_since.unwrap_or(now) };
        let remaining = pace.remaining(now);
        if longest.as_ref().is_none_or(|(most, _, _)| remaining > *most) {
            longest = Some((remaining, pace, None));
        }
    }
    longest.map(|(_, pace, stream)| (held, pace, stream))
}

/// Notes what of the connection's waits for its client, or that nothing does, for `max_unsent_bytes` (#122).
fn note_waiting(state: &mut State) {
    if state.is_closed {
        return;
    }
    match waiting(state) {
        Some((held, pace, _)) => {
            let largest = state.largest.min(held);
            state.waiter.note(Wait { held, largest, pace, place: Place::Http2 });
        }
        None => {
            // What a worker has in hand to write may come back to wait, and is the largest then as it was before, and what
            // waits for windows and holds nothing yet takes memory once it is framed for a socket that is full.
            if !state.writer.is_out() && state.proto.waiting().is_empty() {
                state.largest = 0;
            }
            state.waiter.clear();
        }
    }
}

/// The responses that wait are past `max_unsent_bytes`, and the one that would wait longest is this connection's: resets
/// its stream, or, if it is the bytes that the client leaves in the socket that would, closes the connection. It says
/// whether it did either: what waited may have gone since the connection was chosen, or a worker may have it in hand to
/// write, which notes it again if it doesn't all go.
pub(crate) fn cut_longest(shared: &Shared, conn: &Arc<H2Conn>, now: Instant) -> bool {
    let mut state = conn.state.lock().unwrap();
    if state.is_closed {
        return false;
    }
    // What is left is counted again from here on, by `rearm` below or by the worker that has it in hand (#148).
    state.waiter.end();
    let Some((_, _, stream)) = waiting(&mut state) else { return false };
    match stream {
        Some(stream) => {
            state.proto.cancel(stream, now);
            settle(&mut state, now);
        }
        None => {
            // The parked connection stays in memory until a worker sees that its socket is shut; its responses don't.
            close(&mut state);
        }
    }
    if state.is_closed {
        conn.is_closed.store(true, Ordering::SeqCst);
    } else {
        rearm(shared, conn, &mut state);
    }
    drop(unlock(shared, conn, state));
    true
}

/// With the lock held, after an answer was gathered: takes the bytes that wait, to write them outside the lock, if no
/// other worker is writing; if one is, it sends them after its own.
fn take_to_write(state: &mut State) -> Option<Pieces> {
    if state.is_closed || state.unsent.is_empty() || !state.writer.claim() {
        return None;
    }
    // A connection that ends with these bytes is seen to by its writer, under the lock, once they have gone.
    if is_ending(state) {
        state.writer.set(MORE);
    }
    state.in_writer = state.unsent.left();
    Some(std::mem::take(&mut state.unsent))
}

/// Writes `bytes`, taken out of the connection by `take_to_write`, without its lock, and then what others leave for
/// this worker meanwhile, up to `WRITES_IN_A_ROW` writes; the lock is taken again only when someone left more, when
/// the socket didn't take it all, or when the connection broke.
fn write_out(shared: &Shared, conn: &Arc<H2Conn>, mut bytes: Pieces, now: Instant) {
    let writer = &conn.writer;
    let mut writes = 0;
    loop {
        writes += 1;
        let (sent, broken) = bytes.write_to(&conn.socket);
        let is_whole = bytes.is_empty() && !broken;
        if is_whole && writer.let_go() {
            return;
        }
        let mut state = conn.state.lock().unwrap();
        if state.is_closed {
            writer.set(IDLE);
            return;
        }
        if !is_whole {
            // What the socket didn't take goes back in front of what was added meanwhile.
            bytes.append(&mut state.unsent);
            state.unsent = std::mem::take(&mut bytes);
        }
        writer.set(IDLE);
        took(&mut state, sent, broken, now);
        if !state.is_closed && is_whole && !state.unsent.is_empty() && writes < WRITES_IN_A_ROW {
            writer.set(if is_ending(&state) { MORE } else { WRITING });
            state.in_writer = state.unsent.left();
            bytes = std::mem::take(&mut state.unsent);
            drop(unlock(shared, conn, state));
            continue;
        }
        finish_if_done(&mut state, now);
        end_change(shared, conn, state);
        return;
    }
}

/// Arms a connection for what it waits for after a change, or notes that it closed, and lets go of its lock, on a worker.
fn end_change(shared: &Shared, conn: &Arc<H2Conn>, mut state: MutexGuard<'_, State>) {
    if state.is_closed {
        conn.is_closed.store(true, Ordering::SeqCst);
    } else {
        rearm(shared, conn, &mut state);
    }
    drop(unlock(shared, conn, state));
}

/// Gathers what an answer or a piece of one put into the protocol, writes it outside the lock if no other worker is
/// writing, and lets go of the lock.
fn send_out(shared: &Shared, conn: &Arc<H2Conn>, mut state: MutexGuard<'_, State>, now: Instant) {
    gather(&mut state, now);
    if let Some(bytes) = take_to_write(&mut state) {
        note_waiting(&mut state);
        drop(unlock(shared, conn, state));
        write_out(shared, conn, bytes, now);
        return;
    }
    finish_if_done(&mut state, now);
    end_change(shared, conn, state);
}

/// Writes what can be written, and once the protocol has nothing left to do, shuts the server's side and lingers.
fn settle(state: &mut State, now: Instant) {
    flush(state, now);
    finish_if_done(state, now);
}

/// Once the connection is over and every byte has gone, shuts the server's side and lingers; a worker that writes
/// outside the lock does this when it is done.
fn finish_if_done(state: &mut State, now: Instant) {
    if state.is_closed || state.linger_until.is_some() || !state.unsent.is_empty() {
        return;
    }
    if is_over(state) {
        // The worker that writes outside the lock takes it again, and sees to it, once its bytes have gone.
        if state.writer.tell() {
            return;
        }
        // Over TLS, close_notify goes after the last frames, and the side is shut once it has gone.
        let last = state.link.closing_bytes();
        if !last.is_empty() {
            add_unsent(state, last, now);
            flush(state, now);
            if state.is_closed || !state.unsent.is_empty() {
                return;
            }
        }
        let _ = state.link.stream.shutdown(Shutdown::Write);
        state.linger_until = Some(now + Duration::from_millis(LINGER_MILLIS));
        // Nothing is left to send, so a server that stops doesn't wait for the client to close; the socket is open yet,
        // so the connection keeps its place under `max_connections` (#138).
        if let Some(tracked) = state.tracked.as_mut() {
            tracked.linger();
        }
    }
}

/// Arms a parked connection again for what it now waits for, as when an answer left bytes for the socket; one armed
/// for that already is left as it is. Every change to what waits ends here, so this notes it too.
fn rearm(shared: &Shared, conn: &H2Conn, state: &mut State) {
    note_waiting(state);
    if let Some(token) = state.token {
        let interest = interest_of(state);
        if !state.is_closed && level(interest) != level(state.armed_for) {
            rearm_in(shared, conn.fd, interest, token);
            state.armed_for = interest;
        }
    }
}

/// An interest as a number, to compare two.
fn level(interest: Interest) -> u8 {
    match interest {
        Interest::Always => 0,
        Interest::Once => 1,
        Interest::OnceBoth => 2,
        Interest::OnceWriting => 3,
        Interest::Paused => 4,
        Interest::OnceGone => 5,
        Interest::OnceBroken => 6,
    }
}

/// Reads up to a turn's worth of what came, without waiting, and hands it to the protocol, whose events say what it was;
/// what comes to a connection that lingers is dropped. It closes the connection if its client has.
fn read_in(state: &mut State, now: Instant) {
    let mut chunk = [0u8; 16384];
    let mut reads = 0;
    while reads < READS_PER_TURN && !state.is_closed && state.unsent.left() <= HIGH_WATER {
        match state.link.read_raw(&mut chunk) {
            Arrived::Bytes(count) => {
                if state.linger_until.is_none() && !state.has_layer_failed {
                    let Some(came) = chunk.get(..count) else { break };
                    let State { link, proto, .. } = &mut *state;
                    // A connection error is in the output as GOAWAY, which `settle` sends before it lingers.
                    let is_open = link.open(came, |bytes| {
                        let _ = proto.receive(bytes, now);
                    });
                    if !is_open {
                        fail_layer(state, now);
                        break;
                    }
                    if state.link.has_peer_closed() {
                        close(state);
                        break;
                    }
                }
                if count < chunk.len() {
                    break;
                }
                reads += 1;
            }
            Arrived::Nothing => break,
            Arrived::Ended | Arrived::Failed => {
                close(state);
                break;
            }
        }
    }
}

/// A worker got the connection's event: it writes what waits, reads what came, and parks the connection again,
/// then queues the whole requests that came and answers the one whose turn it is.
pub(crate) fn ready(shared: &Shared, conn: Arc<H2Conn>) {
    let now = Instant::now();
    let mut events = Vec::new();
    {
        let mut state = conn.state.lock().unwrap();
        if state.is_closed {
            return;
        }
        // Looked at here too, since a client that sends all the time may keep the lock from every `sweep`.
        if state.linger_until.is_some_and(|until| until <= now) {
            close(&mut state);
            conn.is_closed.store(true, Ordering::SeqCst);
            drop(unlock(shared, &conn, state));
            return;
        }
        flush(&mut state, now);
        read_in(&mut state, now);
        if !state.is_closed {
            // None if the layer failed: requests that came whole before that can't be answered, so none is begun.
            events = state.proto.take_events();
            // A connection that was accepted, or read for the first time, after the server began to stop.
            if shared.stopping.load(Ordering::SeqCst) {
                state.proto.go_away(ErrorCode::NO_ERROR);
            }
            settle(&mut state, now);
        }
        if state.is_closed {
            drop_requests(&mut state, &events, now);
            conn.is_closed.store(true, Ordering::SeqCst);
            drop(unlock(shared, &conn, state));
            return;
        }
        drop(unlock(shared, &conn, state));
    }
    park_h2(shared, conn.clone());
    take_or_refuse(shared, &conn, events);
}

/// Queues the requests that came whole, answering at once with 503 those past `max_queued_requests`, and answers the
/// one whose turn it is.
fn take_or_refuse(shared: &Shared, conn: &Arc<H2Conn>, events: Vec<Event>) {
    if events.is_empty() {
        return;
    }
    let (admitted, refused) = admit(shared, events);
    for event in refused {
        if let Some(event) = busy(event) {
            answer(shared, conn.clone(), event);
        }
    }
    if admitted.is_empty() {
        return;
    }
    if let Some(work) = take_turn(shared, conn, admitted.into_iter().map(Task::Answer).collect()) {
        do_work(shared, work);
    }
}

/// The refusal in the place of what a filter or a handler was to run for, of a request that the server has no place for; `None`
/// for what is a refusal already.
fn busy(event: Event) -> Option<Event> {
    match event {
        Event::Request { stream, head, .. } | Event::Head { stream, head } | Event::Check { stream, head } => Some(Event::Busy { stream, head }),
        Event::Body { stream, body: Ok(_) } => Some(Event::Body { stream, body: Err(Shortfall::Busy) }),
        _ => None,
    }
}

/// A connection that the HTTP/1.1 path found to start with the preface: it is parked, and its first requests queued,
/// and this worker answers the one whose turn it is. If it `is_turned_away`, this is the poller, and they are answered 503.
pub(crate) fn begin(shared: &Shared, conn: Arc<H2Conn>, events: Vec<Event>, is_turned_away: bool) {
    let now = Instant::now();
    if conn.is_closed() {
        drop_requests(&mut conn.state.lock().unwrap(), &events, now);
        return;
    }
    if shared.stopping.load(Ordering::SeqCst) {
        let mut state = conn.state.lock().unwrap();
        state.proto.go_away(ErrorCode::NO_ERROR);
        settle(&mut state, now);
        if state.is_closed {
            drop_requests(&mut state, &events, now);
            conn.is_closed.store(true, Ordering::SeqCst);
            return;
        }
    }
    park_h2(shared, conn.clone());
    if is_turned_away {
        turn_away(shared, &conn, events);
    } else {
        take_or_refuse(shared, &conn, events);
    }
}

/// Answers 503, on the poller, the requests of a connection whose bytes no worker had read in their time and in
/// `body_timeout` more (#201), and leaves the other events, which are the server's refusals, to a worker.
fn turn_away(shared: &Shared, conn: &Arc<H2Conn>, events: Vec<Event>) {
    let started = Instant::now();
    let mut answers = Vec::new();
    let mut rest = Vec::new();
    for event in events {
        let (Event::Request { stream, head, .. } | Event::Head { stream, head } | Event::Check { stream, head }) = event else {
            // One whose filters have let it through is refused by the program's error page, which a worker asks.
            rest.push(Task::Answer(match event {
                Event::Body { stream, .. } => Event::Body { stream, body: Err(Shortfall::Busy) },
                event => event,
            }));
            continue;
        };
        let (method, target) = asked(&head);
        // The observers hear of it without the lock, since they are the program's.
        let response = refusal(shared, conn, Status::SERVICE_UNAVAILABLE, method, target.as_deref(), started);
        answers.push((stream, response_parts(response, head.method.as_slice() == b"HEAD")));
    }
    queue_jobs(shared, conn, rest);
    if answers.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    for (stream, Parts { status, fields, body, .. }) in answers {
        let _ = state.proto.respond(stream, status, &fields, body.into_bytes(), now);
    }
    if !state.is_closed {
        settle(&mut state, now);
        rearm(shared, conn, &mut state);
    }
    if state.is_closed {
        conn.is_closed.store(true, Ordering::SeqCst);
    }
    unlock_on_poller(shared, conn, state);
}

/// Answers one stream, or sends more of its body, and then lets the connection take its turn again if it was at its limit.
pub(crate) fn serve(shared: &Shared, job: Job) {
    let Job { conn, task } = job;
    match task {
        Task::Answer(event) => answer(shared, conn.clone(), event),
        Task::Pull(id) => pull(shared, &conn, id),
        Task::Feed(id) => feed(shared, &conn, id),
        Task::Poll(id) => poll_again(shared, &conn, id),
    }
    // The answer may have joined those that wait for their clients.
    make_room(shared);
    job_done(shared, &conn);
}

/// Runs the app for a whole request, or for the head of one whose body comes in pieces, or answers one that the server
/// refuses, and hands the response to the connection.
fn answer(shared: &Shared, conn: Arc<H2Conn>, event: Event) {
    let started = Instant::now();
    // An answer to HEAD has no body, whether a route gives it or the server refuses the request (RFC 9110, 9.3.2).
    let head_only = match &event {
        Event::Request { head, .. }
        | Event::Head { head, .. }
        | Event::Check { head, .. }
        | Event::TooLarge { head, .. }
        | Event::TimedOut { head, .. }
        | Event::Busy { head, .. }
        | Event::Refused { head, .. } => head.method.as_slice() == b"HEAD",
        // Its request says it, below.
        Event::Body { .. } => false,
    };
    let mut served = None;
    let (id, response) = match event {
        Event::Request { stream, head, body } => match request_of(head, body, &conn.peer, conn.is_secure) {
            Some(request) => {
                match shared.app.begin_whole(request) {
                    Begun::Answered(response, request) => {
                        served = Some(request);
                        (stream, response)
                    }
                    Begun::Later(later) => return poll_first(shared, &conn, stream, later),
                    // `begin_whole` has run it.
                    Begun::Taking(taking) => return let_go(shared, &conn, stream, Leftover::Sink(taking)),
                }
            }
            // `HeadRules` lets no such head through.
            None => (stream, refusal(shared, &conn, Status::BAD_REQUEST, None, None, started)),
        },
        Event::Head { stream, head } => match request_of(head, Vec::new(), &conn.peer, conn.is_secure).map(|request| shared.app.begin(request)) {
            Some(Begun::Answered(response, request)) => {
                served = Some(request);
                (stream, response)
            }
            Some(Begun::Taking(taking)) => return begin_upload(shared, &conn, stream, taking),
            // A route of `App::upload` has no async handler.
            Some(Begun::Later(later)) => return let_go(shared, &conn, stream, Leftover::Later(later)),
            None => (stream, refusal(shared, &conn, Status::BAD_REQUEST, None, None, started)),
        },
        Event::Check { stream, head } => match request_of(head, Vec::new(), &conn.peer, conn.is_secure).map(|request| shared.app.begin_head(request)) {
            Some(Ok(halfway)) => return await_body(shared, &conn, stream, halfway),
            Some(Err((response, request))) => {
                served = Some(request);
                (stream, response)
            }
            None => (stream, refusal(shared, &conn, Status::BAD_REQUEST, None, None, started)),
        },
        Event::Body { stream, body } => return go_on(shared, &conn, stream, body),
        Event::Refused { stream, head, status } => {
            // A method that no route can name is reported without its target, as over HTTP/1.1.
            let (method, target) = asked(&head);
            let target = target.filter(|_| method.is_some());
            (stream, refusal(shared, &conn, Status(status), method, target.as_deref(), started))
        }
        Event::TooLarge { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::PAYLOAD_TOO_LARGE, method, target.as_deref(), started))
        }
        Event::TimedOut { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::REQUEST_TIMEOUT, method, target.as_deref(), started))
        }
        // No room for its body in `max_buffered_bytes`, or no place among `max_queued_requests`.
        Event::Busy { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::SERVICE_UNAVAILABLE, method, target.as_deref(), started))
        }
    };
    reply(shared, conn, id, response, served, head_only);
}

/// Hands the response to stream `id` to the connection, and sends what the client's windows and the socket take of it.
fn reply(shared: &Shared, conn: Arc<H2Conn>, id: u32, response: Response, served: Option<Request>, head_only: bool) {
    let Parts { status, fields, body, source, left_out } = response_parts(response, head_only);
    if let Some(request) = &served {
        shared.app.warn_left_out(request, &left_out);
    }
    // Made and, if the stream has gone, dropped without the lock, since both run the program's code.
    let mut flow = source.map(|source| {
        let bell = Bell::new(shared.weak(), Some((Arc::downgrade(&conn), id)));
        Flow::new(source, bell, served.as_ref().map(App::named).unwrap_or_default())
    });
    drop(served);
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    if state.is_closed || state.has_layer_failed {
        // Nothing goes to the client; the request's body has gone from memory, so its room goes back.
        let _ = state.proto.respond(id, status, &fields, body.into_bytes(), now);
        return;
    }
    // A writer whose bytes all went lets go without a word, so what it wrote is forgotten here.
    if state.unsent.is_empty() && !state.writer.is_out() && state.proto.waiting().is_empty() {
        state.largest = 0;
    }
    // The program's own bytes too, since the frames that they go in are memory.
    state.largest = state.largest.max(body.len());
    if flow.is_none() {
        let _ = state.proto.respond(id, status, &fields, body.into_bytes(), now);
    } else if state.proto.start_response(id, status, &fields, now).is_ok() {
        // `unlock` finds that it has room, and queues its first piece behind its head.
        let is_endless = flow.as_ref().is_some_and(|flow| flow.is_endless);
        state.bodies.push(Streamed { id, flow: flow.take(), is_pulled: false, is_quiet: false, is_endless });
    }
    if shared.stopping.load(Ordering::SeqCst) {
        state.proto.go_away(ErrorCode::NO_ERROR);
    } else if shared.draining.load(Ordering::SeqCst) {
        // A connection opened while the server drains is told with its first answer, as an HTTP/1.1 one is with
        // `Connection: close`, so that its client has had one request served before it goes elsewhere (#62).
        state.proto.go_away_soon();
    }
    send_out(shared, &conn, state, now);
}

/// The filters of the head alone have let stream `id`'s request through: the client is told to send the body, which comes as
/// an `Event::Body`.
fn await_body(shared: &Shared, conn: &Arc<H2Conn>, id: u32, halfway: Box<Halfway>) {
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    if state.is_closed || state.proto.accept_body(id, now).is_err() {
        drop(state);
        return let_go(shared, conn, id, Leftover::Halfway(halfway));
    }
    state.halfway.push((id, halfway));
    // The body of a client that didn't wait may have come whole, or failed, while the filters ran.
    let events = state.proto.take_events();
    send_out(shared, conn, state, now);
    if events.is_empty() {
        return;
    }
    let (admitted, refused) = admit(shared, events);
    let refused = refused.into_iter().filter_map(busy);
    queue_jobs(shared, conn, admitted.into_iter().chain(refused).map(Task::Answer).collect());
}

/// The body of a request whose filters of the head alone have let it through has come, or never will: runs the rest of what
/// it passes, or answers what became of it.
fn go_on(shared: &Shared, conn: &Arc<H2Conn>, id: u32, body: Result<Vec<u8>, Shortfall>) {
    let halfway = {
        let mut state = conn.state.lock().unwrap();
        let at = state.halfway.iter().position(|(halfway, _)| *halfway == id);
        at.map(|at| state.halfway.remove(at).1)
    };
    // Its client has gone meanwhile, and it went with its stream. Nothing of it is run again.
    let Some(halfway) = halfway else { return release(shared, conn, id) };
    let begun = match body {
        Ok(body) => halfway.finish(&shared.app, body),
        Err(Shortfall::TooLarge) => refused(halfway.refuse(&shared.app, Status::PAYLOAD_TOO_LARGE)),
        Err(Shortfall::TimedOut) => refused(halfway.refuse(&shared.app, Status::REQUEST_TIMEOUT)),
        Err(Shortfall::Busy) => refused(halfway.refuse(&shared.app, Status::SERVICE_UNAVAILABLE)),
    };
    match begun {
        Begun::Answered(response, request) => {
            let head_only = request.method() == Method::Head;
            reply(shared, conn.clone(), id, response, Some(request), head_only)
        }
        Begun::Later(later) => poll_first(shared, conn, id, later),
        // A route whose body goes to a sink is given its head by `Event::Head`.
        Begun::Taking(taking) => let_go(shared, conn, id, Leftover::Sink(taking)),
    }
}

/// The handler of stream `id`'s request gave a sink: the client is told to send the body if it waits for that, and what has
/// come of it already is a job for the next turn.
fn begin_upload(shared: &Shared, conn: &Arc<H2Conn>, id: u32, mut taking: Box<Taking>) {
    taking.listen(Bell::new(shared.weak(), Some((Arc::downgrade(conn), id))));
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    if state.is_closed || state.proto.accept_body(id, now).is_err() {
        drop(state);
        return let_go(shared, conn, id, Leftover::Sink(taking));
    }
    state.uploads.push(Uploading { id, taking: Some(taking), is_fed: false, is_held: false, is_asked: false, is_whole: false });
    send_out(shared, conn, state, now);
}

/// Polls the future of stream `id`'s async handler for the first time, on the worker that ran the filters, and lists it if it
/// isn't ready.
fn poll_first(shared: &Shared, conn: &Arc<H2Conn>, id: u32, mut later: Box<Later>) {
    later.listen(Bell::new(shared.weak(), Some((Arc::downgrade(conn), id))));
    if let Some((response, request)) = later.poll(&shared.app) {
        let head_only = request.method() == Method::Head;
        return reply(shared, conn.clone(), id, response, Some(request), head_only);
    }
    let mut state = conn.state.lock().unwrap();
    if state.is_closed {
        drop(state);
        return let_go(shared, conn, id, Leftover::Later(later));
    }
    // Woken since it was polled, when it wasn't listed: `unlock` queues it.
    let is_woken = later.is_rung();
    state.deferred.push(Deferred { id, later: Some(later), is_polled: false, is_woken });
    drop(unlock(shared, conn, state));
}

/// Polls the future of stream `id`'s async handler again, and answers the request once it is ready; drops it if its client
/// has reset the stream.
fn poll_again(shared: &Shared, conn: &Arc<H2Conn>, id: u32) {
    let mut later = {
        let mut state = conn.state.lock().unwrap();
        // One that isn't there went with its connection.
        let Some(at) = state.deferred.iter().position(|deferred| deferred.id == id) else { return };
        if !state.proto.is_in_hand(id) {
            let gone = state.deferred.remove(at).later;
            drop(state);
            if let Some(later) = gone {
                let_go(shared, conn, id, Leftover::Later(later));
            }
            return;
        }
        let Some(deferred) = state.deferred.get_mut(at) else { return };
        deferred.is_woken = false;
        let Some(later) = deferred.later.take() else { return };
        later
    };
    let answered = later.poll(&shared.app);
    let mut state = conn.state.lock().unwrap();
    let at = state.deferred.iter().position(|deferred| deferred.id == id);
    if let Some((response, request)) = answered {
        if let Some(at) = at {
            state.deferred.remove(at);
        }
        drop(state);
        drop(later);
        let head_only = request.method() == Method::Head;
        return reply(shared, conn.clone(), id, response, Some(request), head_only);
    }
    let Some(deferred) = at.and_then(|at| state.deferred.get_mut(at)) else {
        drop(state);
        return let_go(shared, conn, id, Leftover::Later(later));
    };
    // If it was woken since, `woken` has found it here and said so, and `unlock` queues it.
    deferred.is_polled = false;
    deferred.later = Some(later);
    drop(unlock(shared, conn, state));
}

/// The client of stream `id` left before its request had its answer: drops the sink or the future, without the lock, and then
/// gives the stream's place and its room back.
fn let_go(shared: &Shared, conn: &Arc<H2Conn>, id: u32, leftover: Leftover) {
    drop(leftover);
    release(shared, conn, id);
}

/// Gives back the place and the room of stream `id`, whose request no one is to answer.
fn release(shared: &Shared, conn: &Arc<H2Conn>, id: u32) {
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    state.proto.refuse(id, now);
    send_out(shared, conn, state, now);
}

/// Gives the sink of stream `id`'s request what has come of the body, a piece at a time, until nothing more has, the sink
/// isn't ready, or the turn is over; and answers the request once the body is whole or the sink says so.
fn feed(shared: &Shared, conn: &Arc<H2Conn>, id: u32) {
    let began = Instant::now();
    loop {
        let now = Instant::now();
        let (part, mut taking) = {
            let mut state = conn.state.lock().unwrap();
            // One that isn't there went with its connection.
            let Some(at) = state.uploads.iter().position(|upload| upload.id == id) else { return };
            let is_over = is_turn_over(began);
            let part = if is_over { Ok(BodyPart::Waiting) } else { state.proto.take_body(id, now) };
            let Some(upload) = state.uploads.get_mut(at) else { return };
            if is_over || (matches!(part, Ok(BodyPart::Waiting)) && !upload.is_whole) {
                // One whose turn is over is queued again by `unlock` at once, behind what else waits.
                upload.is_asked = is_over;
                upload.is_fed = false;
                return send_out(shared, conn, state, now);
            }
            upload.is_asked = false;
            let Some(taking) = upload.taking.take() else { return };
            let goes_on = matches!(&part, Ok(BodyPart::Piece { is_last: false, .. }));
            if state.proto.has_output() && goes_on {
                // The window that the piece before gave back.
                send_out(shared, conn, state, now);
            }
            (part, taking)
        };
        let begun = match part {
            Ok(BodyPart::Piece { bytes, is_last }) => {
                let given = taking.give(&shared.app, &bytes);
                shared.budget.take_back(bytes);
                match given {
                    Given::More if is_last => taking.finish(&shared.app),
                    Given::More => {
                        if !put_back(shared, conn, id, taking, false, false) {
                            return;
                        }
                        continue;
                    }
                    Given::Held => {
                        put_back(shared, conn, id, taking, true, is_last);
                        return;
                    }
                    Given::Answered(response) => Begun::Answered(response, taking.into_request()),
                }
            }
            // Its sink had the last piece before it was held.
            Ok(BodyPart::Waiting) => taking.finish(&shared.app),
            Ok(BodyPart::TooLarge) => refused(taking.refuse(&shared.app, Status::PAYLOAD_TOO_LARGE)),
            Ok(BodyPart::TimedOut) => refused(taking.refuse(&shared.app, Status::REQUEST_TIMEOUT)),
            Err(_) => {
                forget(conn, id);
                return let_go(shared, conn, id, Leftover::Sink(taking));
            }
        };
        forget(conn, id);
        return match begun {
            Begun::Answered(response, request) => {
                let head_only = request.method() == Method::Head;
                reply(shared, conn.clone(), id, response, Some(request), head_only)
            }
            Begun::Later(later) => poll_first(shared, conn, id, later),
            // A sink that has had its whole body makes no other.
            Begun::Taking(taking) => let_go(shared, conn, id, Leftover::Sink(taking)),
        };
    }
}

fn refused((response, request): (Response, Request)) -> Begun {
    Begun::Answered(response, request)
}

/// Puts back the sink that a worker took to give it a piece; `false` if the connection has closed meanwhile, and the sink is
/// dropped then. One that `is_held` is left alone until it is woken.
fn put_back(shared: &Shared, conn: &Arc<H2Conn>, id: u32, taking: Box<Taking>, is_held: bool, is_whole: bool) -> bool {
    let mut state = conn.state.lock().unwrap();
    let Some(upload) = state.uploads.iter_mut().find(|upload| upload.id == id) else {
        drop(state);
        let_go(shared, conn, id, Leftover::Sink(taking));
        return false;
    };
    upload.is_whole = is_whole;
    // Woken since it was given the piece: it goes on.
    upload.is_asked = is_held && taking.is_rung();
    upload.is_held = is_held && !upload.is_asked;
    upload.is_fed = !is_held;
    upload.taking = Some(taking);
    if is_held {
        drop(unlock(shared, conn, state));
    }
    true
}

/// Takes a request that is answered, or has gone, off the connection's list of those whose bodies go to sinks.
fn forget(conn: &H2Conn, id: u32) {
    conn.state.lock().unwrap().uploads.retain(|upload| upload.id != id);
}

/// Asks the source of stream `id`'s body for pieces, and sends each as it comes, until the windows or the output leave no
/// room, the source has nothing more for now, or the turn is over.
fn pull(shared: &Shared, conn: &Arc<H2Conn>, id: u32) {
    let began = Instant::now();
    loop {
        let mut flow = {
            let mut state = conn.state.lock().unwrap();
            let has_room = !is_full(&state) && state.proto.data_room(id).is_ok_and(|room| room > 0);
            // One that isn't there has stopped, and its source went with it.
            let Some(body) = state.bodies.iter_mut().find(|body| body.id == id) else { return };
            if !has_room || is_turn_over(began) {
                // Queued again by `unlock` at once if there is room, behind what else waits.
                body.is_pulled = false;
                drop(unlock(shared, conn, state));
                return;
            }
            let Some(flow) = body.flow.take() else { return };
            flow
        };
        let is_stopping = shared.stopping.load(Ordering::SeqCst);
        let piece = flow.pull(is_stopping);
        if let Err(error) = &piece {
            shared.app.report_body_failed(&flow.what, flow.made, error);
        }
        // Dropped without the lock, once the function has let go of it, if the body goes no further.
        let mut flow = Some(flow);
        let now = Instant::now();
        let mut state = conn.state.lock().unwrap();
        let Some(at) = state.bodies.iter().position(|body| body.id == id) else {
            drop(state);
            return;
        };
        let has_more = matches!(piece, Ok(Piece::Bytes(_)));
        let is_sent = match piece {
            Ok(Piece::Bytes(bytes)) => {
                state.largest = state.largest.max(bytes.len());
                state.proto.send_data(id, bytes, false, now).is_ok()
            }
            Ok(Piece::NotYet) => {
                let is_rung = flow.as_ref().is_some_and(|flow| flow.bell.is_rung());
                if let Some(body) = state.bodies.get_mut(at) {
                    // Woken since it was asked, or by a stop that found it in this worker's hands: asked again.
                    body.is_quiet = !(is_rung || (body.is_endless && shared.stopping.load(Ordering::SeqCst)));
                    body.is_pulled = false;
                }
                true
            }
            Ok(Piece::End) => {
                let _ = state.proto.send_data(id, Vec::new(), true, now);
                false
            }
            // END_STREAM would say that the body is whole.
            Err(_) => {
                state.proto.reset(id, ErrorCode::INTERNAL_ERROR, now);
                false
            }
        };
        if !is_sent {
            state.bodies.remove(at);
        } else if let Some(body) = state.bodies.get_mut(at) {
            body.flow = flow.take();
        }
        send_out(shared, conn, state, now);
        if !has_more || !is_sent {
            return;
        }
    }
}

/// Tells the observers of a request that the server refused, and gives the response that says so.
fn refusal(shared: &Shared, conn: &H2Conn, status: Status, method: Option<Method>, target: Option<&str>, started: Instant) -> Response {
    shared.app.report_refused(&Refused { status, method, target, peer: &conn.peer, is_secure: conn.is_secure, elapsed: started.elapsed() });
    refusal_of(status)
}

/// The method and target of a head, for the observers of a request that is refused.
fn asked(head: &RequestHead) -> (Option<Method>, Option<String>) {
    let method = std::str::from_utf8(&head.method).ok().and_then(Method::parse);
    let target = String::from_utf8(head.path.clone()).ok();
    (method, target)
}

/// What the HTTP/1.1 path refuses in a head that HTTP/2 allows, which `kera_h2` asks as the head comes, so that the
/// refusal goes before the client is told to send the body and before the body takes its room (#140): a method that no
/// route can name (501), a target that is no path, text that isn't UTF-8, no host, two `host` fields, and one that
/// differs from `:authority` (400). It also says which bodies a route takes in pieces, which no route takes (#232), and which heads have filters to pass before
/// the client is told to send the body (#234).
struct HeadRules {
    /// For its routes, which say whose bodies go in pieces.
    shared: Weak<Shared>,
}

/// The method and the path, still encoded, that a head's route is found by.
fn route_of(head: &RequestHead) -> Option<(Method, &str)> {
    let method = Method::parse(std::str::from_utf8(&head.method).ok()?)?;
    let raw_path = std::str::from_utf8(&head.path).ok()?.split('?').next()?;
    Some((method, raw_path))
}

impl HeadCheck for HeadRules {
    fn takes_pieces(&self, head: &RequestHead) -> Option<u64> {
        let (method, raw_path) = route_of(head)?;
        self.shared.upgrade()?.app.pieces_limit(method, raw_path)
    }

    fn wants_body(&self, head: &RequestHead) -> bool {
        // `refusal` has let the head through, so it has both, and a server that has gone answers nothing.
        let (Some((method, raw_path)), Some(shared)) = (route_of(head), self.shared.upgrade()) else { return true };
        shared.app.has_route(method, raw_path)
    }

    fn looks_first(&self, head: &RequestHead) -> bool {
        let (Some((_, raw_path)), Some(shared)) = (route_of(head), self.shared.upgrade()) else { return false };
        shared.app.has_head_filter(raw_path)
    }

    fn refusal(&self, head: &RequestHead) -> Option<u16> {
        let is_text = |bytes: &[u8]| std::str::from_utf8(bytes).is_ok();
        if std::str::from_utf8(&head.method).ok().and_then(Method::parse).is_none() {
            return Some(Status::NOT_IMPLEMENTED.code());
        }
        let bad = Some(Status::BAD_REQUEST.code());
        if !head.path.starts_with(b"/") || !is_text(&head.path) {
            return bad;
        }
        let mut host: Option<&[u8]> = None;
        for field in &head.fields {
            if !is_text(&field.name) || !is_text(&field.value) {
                return bad;
            }
            if field.name.as_slice() == b"host" {
                // Even one that says the same, as over HTTP/1.1 (#115, #124).
                if host.is_some() {
                    return bad;
                }
                host = Some(field.value.as_slice());
            }
        }
        match (host, head.authority.as_deref()) {
            // The two have to name the same origin (8.3.1).
            (Some(host), Some(authority)) if host != authority => bad,
            (_, Some(authority)) if !is_text(authority) => bad,
            (None, None) => bad,
            _ => None,
        }
    }
}

/// The request that a stream's head and body make, as the HTTP/1.1 path makes one: the same `Request`, with the
/// fields in the order they came, `:authority` as `host` when there is no `host`, and the `cookie` fields that
/// HTTP/2 may split joined into one (8.2.3). `HeadRules` has accepted the head, so its method and its text convert;
/// `None` if one doesn't.
fn request_of(head: RequestHead, body: Vec<u8>, peer: &str, is_secure: bool) -> Option<Request> {
    let RequestHead { method, path, authority, fields, .. } = head;
    let method = Method::parse(std::str::from_utf8(&method).ok()?)?;
    let target = String::from_utf8(path).ok()?;
    let mut request = Request::new(method, &target).with_body(body);
    let mut has_host = false;
    let mut cookies: Vec<String> = Vec::new();
    for field in fields {
        let name = String::from_utf8(field.name).ok()?;
        let value = String::from_utf8(field.value).ok()?;
        if name == "cookie" {
            cookies.push(value);
            continue;
        }
        has_host |= name == "host";
        request.headers_mut().add(&name, &value);
    }
    if let Some(authority) = authority {
        if !has_host {
            request.headers_mut().add("host", &String::from_utf8(authority).ok()?);
        }
    }
    if !cookies.is_empty() {
        request.headers_mut().add("cookie", &cookies.join("; "));
    }
    request.set_remote_addr(String::from(peer));
    request.set_secure(is_secure);
    Some(request)
}

/// Whether a response's field, by its name in lower case, is one that the server writes itself, or one of HTTP/1.1's
/// connections, which HTTP/2 has no place for (8.2.2).
fn is_ours(lower: &str) -> bool {
    matches!(lower, "content-length" | "date" | "te") || kera_h2::is_connection_specific(lower.as_bytes())
}

/// A response as it goes on a stream.
struct Parts {
    status: u16,
    fields: Vec<Field>,
    /// Empty if there is to be none, as in an answer to HEAD, or if `source` makes it.
    body: Body,
    source: Option<Box<dyn BodySource>>,
    /// The names of the fields that can't be sent and were left out, for `App::warn_left_out`.
    left_out: Vec<String>,
}

/// A response's status, its fields for HTTP/2, and its body: `date` and `content-length` as the HTTP/1.1 path writes
/// them, the names in lower case, and no name that isn't a token nor value with a CR, an LF or a NUL, as there. A
/// body that is made as it is sent has no `content-length`, and is dropped here, before anything of it is made, if it
/// isn't to be sent.
fn response_parts(mut response: Response, head_only: bool) -> Parts {
    let status = response.status();
    let source = response.take_source();
    let body = response.take_body();
    let mut left_out = Vec::new();
    let mut fields = Vec::with_capacity(response.headers().iter().count() + 2);
    for (name, value) in response.headers().iter() {
        let lower = name.to_ascii_lowercase();
        if is_ours(&lower) {
            continue;
        }
        let value = value.trim_matches(|c| c == ' ' || c == '\t');
        if !head::is_token(name.as_bytes()) || !wire::is_clean(value.as_bytes()) {
            left_out.push(name.clone());
            continue;
        }
        fields.push(Field::new(&lower, value));
    }
    fields.push(Field::new("date", &http_date_now()));
    if source.is_none() && !status.forbids_body() {
        fields.push(Field::new("content-length", &body.len().to_string()));
    }
    let has_body = !head_only && !status.forbids_body();
    Parts { status: status.code(), fields, body: if has_body { body } else { Body::default() }, source: source.filter(|_| has_body), left_out }
}

/// What the poller finds of a connection whose client may be late.
enum Lateness {
    /// The timeouts hold.
    None,
    /// Its client has sent bytes that wait for a worker, or did just now, so its time isn't up.
    Excused,
    /// No worker has read them for `body_timeout` more.
    Spent,
}

/// Tells a client that is late from one whose bytes no worker has read, which gets up to `body_timeout` more, as over
/// HTTP/1.1 (#201). Once a worker has read them, the client has `head_timeout` of that at most to send what follows, such
/// as the rest of a body for which it had no window.
fn lateness(shared: &Shared, state: &mut State, fd: RawFd, now: Instant) -> Lateness {
    if !state.proto.is_overdue(now) {
        state.unread_late = None;
        return Lateness::None;
    }
    let config = shared.app.server_config();
    // While its client leaves too many bytes in the socket, the connection isn't read, and that is the client's doing.
    let is_unread = !state.has_layer_failed && state.unsent.left() <= HIGH_WATER && has_unread(fd);
    let (since, seen) = match state.unread_late {
        Some((since, _)) if is_unread => (since, now),
        Some(late) => late,
        None if is_unread => {
            shared.unread.fetch_add(1, Ordering::SeqCst);
            (now, now)
        }
        None => return Lateness::None,
    };
    state.unread_late = Some((since, seen));
    if now.saturating_duration_since(since) < config.body_timeout {
        if now.saturating_duration_since(seen) < config.head_timeout { Lateness::Excused } else { Lateness::None }
    } else if is_unread {
        shared.turned_away.fetch_add(1, Ordering::SeqCst);
        Lateness::Spent
    } else {
        Lateness::None
    }
}

/// The poller's look at every HTTP/2 connection: the protocol's timeouts, a lingering connection whose time is up,
/// and one whose client hasn't taken its bytes in `write_timeout`. Requests that time out are queued for a 408. One whose
/// client sent what no worker has read gets more time, and after that its requests are read here and answered 503.
pub(crate) fn sweep(shared: &Shared, conns: &[Arc<H2Conn>], now: Instant) {
    #[cfg(test)]
    if shared.window.is_sweep_off.load(Ordering::SeqCst) {
        return;
    }
    let write_timeout = shared.app.server_config().write_timeout;
    let mut timed_out = Vec::new();
    let mut unread = Vec::new();
    for conn in conns {
        // A connection that a worker holds is looked at next time.
        let Ok(mut state) = conn.state.try_lock() else { continue };
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
            continue;
        }
        let lingered = state.linger_until.is_some_and(|until| until <= now);
        // Bytes wait, in the connection or in the hands of a worker that writes them.
        let is_waiting = !state.unsent.is_empty() || state.writer.is_out();
        let stalled = is_waiting && state.stalled_since.is_some_and(|since| now.saturating_duration_since(since) >= write_timeout);
        if lingered {
            // Bytes left in the socket would have it reset, which may take back the GOAWAY.
            read_in(&mut state, now);
        }
        if lingered || stalled {
            close(&mut state);
            conn.is_closed.store(true, Ordering::SeqCst);
            unlock_on_poller(shared, conn, state);
            continue;
        }
        if state.linger_until.is_none() {
            let lateness = lateness(shared, &mut state, conn.fd, now);
            let is_spent = matches!(lateness, Lateness::Spent);
            if is_spent {
                read_in(&mut state, now);
            }
            if !matches!(lateness, Lateness::Excused) {
                state.proto.expire(now);
            }
            let events = state.proto.take_events();
            settle(&mut state, now);
            if state.is_closed {
                drop_requests(&mut state, &events, now);
                conn.is_closed.store(true, Ordering::SeqCst);
                unlock_on_poller(shared, conn, state);
                continue;
            }
            if !events.is_empty() {
                if is_spent { &mut unread } else { &mut timed_out }.push((conn.clone(), events));
            }
            rearm(shared, conn, &mut state);
            unlock_on_poller(shared, conn, state);
        }
    }
    // Outside each connection's lock, which is never held while the ring's is taken.
    for (conn, events) in timed_out {
        queue_jobs(shared, &conn, events.into_iter().map(Task::Answer).collect());
    }
    for (conn, events) in unread {
        turn_away(shared, &conn, events);
    }
}

/// When the server begins to stop: each connection says GOAWAY, naming the last stream it will answer, and one with
/// no stream left sends its last bytes and lingers; the others answer their streams, a response that waits for the
/// client's windows included, until they are done or `stop_timeout` cuts them.
pub(crate) fn go_away_all(shared: &Shared, conns: &[Arc<H2Conn>]) {
    let now = Instant::now();
    for conn in conns {
        let mut state = conn.state.lock().unwrap();
        if state.is_closed {
            continue;
        }
        state.proto.go_away(ErrorCode::NO_ERROR);
        // A worker ends the bodies that have no end of their own, as `Flow::pull` says once the server stops.
        for body in state.bodies.iter_mut().filter(|body| body.is_endless) {
            body.is_quiet = false;
        }
        settle(&mut state, now);
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
        } else {
            rearm(shared, conn, &mut state);
        }
        unlock_on_poller(shared, conn, state);
    }
}

/// When the server begins to drain (#62): each connection says the first of RFC 9113's two GOAWAYs (6.8), which names
/// no last stream, so that its client opens its next streams on a new connection, and the streams already on their
/// way are still answered. `go_away_all` sends the second when the drain ends and the server stops.
pub(crate) fn go_away_soon_all(shared: &Shared, conns: &[Arc<H2Conn>]) {
    let now = Instant::now();
    for conn in conns {
        let mut state = conn.state.lock().unwrap();
        if state.is_closed || state.linger_until.is_some() {
            continue;
        }
        state.proto.go_away_soon();
        settle(&mut state, now);
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
        } else {
            rearm(shared, conn, &mut state);
        }
        unlock_on_poller(shared, conn, state);
    }
}

/// When the threads have stopped: the requests that no worker began, still in their connections' queues, are refused,
/// so that a client may send them again, and every connection is closed.
pub(crate) fn finish(conns: &[Arc<H2Conn>]) {
    let now = Instant::now();
    for conn in conns {
        let waiting: Vec<Event> = conn
            .queue
            .lock()
            .unwrap()
            .waiting
            .drain(..)
            .filter_map(|task| match task {
                Task::Answer(event) => Some(event),
                Task::Pull(_) | Task::Feed(_) | Task::Poll(_) => None,
            })
            .collect();
        if waiting.is_empty() {
            continue;
        }
        let mut state = conn.state.lock().unwrap();
        drop_requests(&mut state, &waiting, now);
        flush(&mut state, now);
    }
    for conn in conns {
        conn.close();
    }
}
