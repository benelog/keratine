//! The HTTP/1.1 server: a fixed set of worker threads that wait on every connection at once, and a poller thread that
//! accepts connections and closes those whose time is up.
//!
//! A connection that waits for bytes (a new one, a kept-alive one between requests, or one whose head or body is still
//! arriving) is parked in a table, its socket in an `epoll` set that reports it once and then not until it is armed
//! again. The workers all wait on that set. The one that gets a connection's event reads what has come; if that makes
//! a whole request, it runs the app and writes the response, and either way it then closes the connection or parks it
//! again. So a connection holds a thread only while its bytes are read, its request handled and its answer written.
//!
//! Everything that looks at the bytes is in `wire.rt` and `head.rt`, whose contracts the build proves; this module only
//! reads and writes the socket.
//!
//! With `ServerConfig::http2`, a connection whose first bytes are HTTP/2's preface goes to `h2.rs` with every byte
//! read so far, and is parked in the same table; its requests run on the workers as jobs.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::mem;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_log::error;

use crate::date::http_date_now;
use crate::h2::{self, H2Conn, Job};
use crate::head::{self, Refusal};
use crate::poll::{Interest, Poll, Signal};
use crate::wire::{self, Chunk, Inbox};
use kera_h2::rules::Preface;
use crate::{App, Method, Refused, Request, Response, Status};

/// Limits and sizes for the server.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Threads that run handlers and write responses.
    /// A connection holds one only while its request is handled; one that waits for bytes holds none.
    pub workers: usize,
    /// The request line and header fields together.
    pub max_head_bytes: usize,
    pub max_body_bytes: usize,
    /// How long the request line and header fields may take to arrive, in all.
    /// A client that stalls or sends a byte at a time gets a 408 when it runs out.
    pub head_timeout: Duration,
    /// How long the body may take to arrive, in all.
    pub body_timeout: Duration,
    /// How long a write of the response may wait for the client.
    pub write_timeout: Duration,
    /// How long a kept-alive connection may wait for its next request, before its head_timeout starts.
    pub idle_timeout: Duration,
    /// Serve HTTP/2 to a client that opens with its preface, without TLS and without asking (RFC 9113, 3.3), as a
    /// proxy or a gRPC client does. Off by default: browsers speak HTTP/2 only over TLS, so a server that they reach
    /// directly gains nothing from it.
    pub http2: bool,
    /// The most streams that one HTTP/2 connection may have open, counting those whose requests are being handled.
    pub max_concurrent_streams: u32,
}

impl Default for ServerConfig {
    fn default() -> ServerConfig {
        ServerConfig {
            workers: 32,
            max_head_bytes: 16 * 1024,
            max_body_bytes: 10 * 1024 * 1024,
            head_timeout: Duration::from_secs(10),
            body_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(10),
            http2: false,
            max_concurrent_streams: 100,
        }
    }
}

/// The tokens of the listener and of the signal to stop; a connection's is its slot's generation and index, which
/// never reach these.
const LISTENER: u64 = u64::MAX;
const STOP: u64 = u64::MAX - 1;
/// The token of the signal that a job waits; it is armed once for each job, so it wakes one worker each time.
const JOBS: u64 = u64::MAX - 2;
/// The most connections that one turn of the poller accepts, and the most reads a worker makes of one connection
/// before it serves or parks it.
const ACCEPTS_PER_TURN: usize = 64;
pub(crate) const READS_PER_TURN: usize = 8;
/// How long the poller stops accepting after accept fails, as it does when the process is out of descriptors.
const ACCEPT_PAUSE_MILLIS: u64 = 50;
/// The longest the poller sleeps without looking at the clock. A worker that parks a connection doesn't wake the
/// poller, so a deadline earlier than the poller knew of is kept late by up to this.
const LONGEST_WAIT_MILLIS: u64 = 250;
/// How often, at most, the poller looks at the HTTP/2 connections for their timeouts.
const SWEEP_MILLIS: u64 = 100;

pub(crate) struct Shared {
    pub(crate) app: App,
    listener: TcpListener,
    /// The listener, for the poller.
    accepting: Poll,
    /// The parked connections and the signal to stop, for the workers.
    pub(crate) waiting: Poll,
    stop: Signal,
    pub(crate) stopping: AtomicBool,
    parked: Mutex<Parked>,
    /// HTTP/2 requests that wait for a worker, and whether `jobs_signal` is armed to wake one.
    jobs: Mutex<(VecDeque<Job>, bool)>,
    /// Stays readable once raised; armed once per job.
    jobs_signal: Signal,
    /// Every HTTP/2 connection that hasn't closed, for the poller's timeouts and for `stop`.
    h2s: Mutex<Vec<Arc<H2Conn>>>,
}

/// The connections that wait for bytes, each in a slot whose index and generation make its `epoll` token.
struct Parked {
    slots: Vec<Slot>,
    free: Vec<usize>,
    /// No parked connection's deadline is earlier than this; `None` if none is parked.
    earliest: Option<Instant>,
}

struct Slot {
    generation: u32,
    conn: Option<Waiting>,
}

/// A parked connection: one that speaks HTTP/1.1, which the slot owns, or an HTTP/2 one, which it shares with the
/// workers that answer its streams.
enum Waiting {
    Http1(Conn),
    Http2(Arc<H2Conn>),
}

struct Conn {
    stream: TcpStream,
    peer: SocketAddr,
    inbox: Inbox,
    phase: Phase,
    /// When the head or the body now arriving has to be in.
    deadline: Instant,
    /// When the server began to wait for the request now arriving, for observers of one that it refuses.
    started: Instant,
    /// Whether its socket is in the `epoll` set yet.
    is_watched: bool,
    /// Until its first request: the first bytes, which may be HTTP/2's preface.
    opening: Option<Vec<u8>>,
}

enum Phase {
    Head,
    /// The head has been read; a chunked body gathers its chunks here.
    Body(Head, Vec<u8>),
}

/// A running server. `join` waits for it, and `stop` ends it.
pub struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

pub(crate) fn start(app: App, address: &str) -> io::Result<Server> {
    let listener = TcpListener::bind(address)?;
    let local = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let accepting = Poll::new()?;
    accepting.add(listener.as_raw_fd(), Interest::Always, LISTENER)?;
    let waiting = Poll::new()?;
    let stop = Signal::new()?;
    // Once raised, it stays readable, so every worker wakes for it.
    waiting.add(stop.fd(), Interest::Always, STOP)?;
    accepting.add(stop.fd(), Interest::Always, STOP)?;
    let jobs_signal = Signal::new()?;
    jobs_signal.raise();
    waiting.add(jobs_signal.fd(), Interest::Paused, JOBS)?;
    let count = app.server_config().workers.max(1);
    let shared = Arc::new(Shared {
        app,
        listener,
        accepting,
        waiting,
        stop,
        stopping: AtomicBool::new(false),
        parked: Mutex::new(Parked { slots: Vec::new(), free: Vec::new(), earliest: None }),
        jobs: Mutex::new((VecDeque::new(), false)),
        jobs_signal,
        h2s: Mutex::new(Vec::new()),
    });
    let mut server = Server { address: local, shared, threads: Vec::with_capacity(count + 1) };
    // Named, so that a log's `%thread` tells the poller from the workers.
    let poller = server.shared.clone();
    let mut spawned = thread::Builder::new().name("keratine-poller".to_string()).spawn(move || poll_loop(&poller));
    for i in 0..count {
        match spawned {
            Ok(thread) => server.threads.push(thread),
            Err(_) => break,
        }
        let mine = server.shared.clone();
        spawned = thread::Builder::new().name(format!("keratine-worker-{}", i + 1)).spawn(move || work(&mine));
    }
    match spawned {
        Ok(thread) => {
            server.threads.push(thread);
            Ok(server)
        }
        Err(error) => {
            // Linux refused a thread: the ones already running are stopped, so that none is left behind.
            server.stop();
            Err(error)
        }
    }
}

impl Server {
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits until the server stops, which for most programs is forever.
    pub fn join(self) {
        for thread in self.threads {
            let _ = thread.join();
        }
    }

    /// Stops accepting, closes the connections that wait for a request, lets each request being handled finish, and
    /// waits for the threads.
    pub fn stop(self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.stop.raise();
        let shared = self.shared.clone();
        self.join();
        // HTTP/2 requests that no worker began are refused, so that their clients may send them again.
        let jobs: Vec<Job> = shared.jobs.lock().unwrap().0.drain(..).collect();
        let conns = mem::take(&mut *shared.h2s.lock().unwrap());
        h2::finish(jobs, &conns);
    }
}

// ---- The poller

fn poll_loop(shared: &Shared) {
    let config = shared.app.server_config();
    let mut tokens = Vec::new();
    let mut resume_accepting: Option<Instant> = None;
    let mut last_sweep = Instant::now();
    while !shared.stopping.load(Ordering::SeqCst) {
        let now = Instant::now();
        let mut wait = Duration::from_millis(LONGEST_WAIT_MILLIS);
        if let Some(earliest) = shared.parked.lock().unwrap().earliest {
            wait = wait.min(earliest.saturating_duration_since(now));
        }
        if let Some(resume) = resume_accepting {
            wait = wait.min(resume.saturating_duration_since(now));
        }
        if let Err(error) = shared.accepting.wait(&mut tokens, wait, false) {
            error!(shared.app.logs().server, "keratine: epoll_wait failed: {}", error);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        if tokens.contains(&LISTENER) && !accept_some(shared, config) {
            let _ = shared.accepting.change(shared.listener.as_raw_fd(), Interest::Paused, LISTENER);
            resume_accepting = Some(Instant::now() + Duration::from_millis(ACCEPT_PAUSE_MILLIS));
        }
        let now = Instant::now();
        if resume_accepting.is_some_and(|resume| resume <= now) {
            resume_accepting = None;
            let _ = shared.accepting.change(shared.listener.as_raw_fd(), Interest::Always, LISTENER);
        }
        let due = shared.parked.lock().unwrap().earliest.is_some_and(|earliest| earliest <= now);
        if due {
            expire(shared, now);
        }
        if now.saturating_duration_since(last_sweep) >= Duration::from_millis(SWEEP_MILLIS) {
            last_sweep = now;
            let conns = {
                let mut h2s = shared.h2s.lock().unwrap();
                h2s.retain(|conn| !conn.is_closed());
                h2s.clone()
            };
            if !conns.is_empty() {
                h2::sweep(shared, &conns, now);
            }
        }
    }
    // HTTP/2 connections say GOAWAY, and those with requests in hand stay open for their answers.
    let conns = shared.h2s.lock().unwrap().clone();
    h2::go_away_all(&conns);
    // Closing: the parked connections are dropped, which closes them.
    let waiting = {
        let mut parked = shared.parked.lock().unwrap();
        parked.free.clear();
        parked.earliest = None;
        mem::take(&mut parked.slots)
    };
    drop(waiting);
}

/// Accepts the connections that are waiting, up to a turn's worth; `false` if accept failed and should rest.
fn accept_some(shared: &Shared, config: &ServerConfig) -> bool {
    for _ in 0..ACCEPTS_PER_TURN {
        match shared.listener.accept() {
            Ok((stream, peer)) => {
                if stream.set_nonblocking(true).is_err() {
                    continue;
                }
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(config.write_timeout));
                let deadline = Instant::now() + config.head_timeout;
                let started = Instant::now();
                let opening = if config.http2 { Some(Vec::new()) } else { None };
                let conn = Conn { stream, peer, inbox: Inbox::new(), phase: Phase::Head, deadline, started, is_watched: false, opening };
                park(shared, conn);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                error!(shared.app.logs().server, "keratine: accept failed: {}", error);
                return false;
            }
        }
    }
    true
}

/// Puts a connection in the table and arms its event. A connection that can't be watched is closed.
fn park(shared: &Shared, conn: Conn) {
    park_waiting(shared, Waiting::Http1(conn));
}

/// Puts an HTTP/2 connection in the table and arms its event for what it waits for; one that has closed is let go.
pub(crate) fn park_h2(shared: &Shared, conn: Arc<H2Conn>) {
    park_waiting(shared, Waiting::Http2(conn));
}

fn park_waiting(shared: &Shared, mut waiting: Waiting) {
    let mut parked = shared.parked.lock().unwrap();
    // Under the lock, so that a connection parked after the poller has emptied the table is closed instead. An
    // HTTP/2 connection is closed by `stop`, which has the list of them.
    if shared.stopping.load(Ordering::SeqCst) {
        return;
    }
    let (fd, interest, is_watched) = match &waiting {
        Waiting::Http1(conn) => (conn.stream.as_raw_fd(), Interest::Once, conn.is_watched),
        Waiting::Http2(conn) => match conn.interest() {
            Some((interest, is_watched)) => (conn.fd(), interest, is_watched),
            None => return,
        },
    };
    let index = match parked.free.pop() {
        Some(index) => index,
        None => {
            parked.slots.push(Slot { generation: 0, conn: None });
            parked.slots.len() - 1
        }
    };
    let generation = match parked.slots.get_mut(index) {
        Some(slot) => {
            slot.generation = slot.generation.wrapping_add(1);
            slot.generation
        }
        None => return,
    };
    let token = (u64::from(generation) << 32) | index as u64;
    // The event is armed with the lock held, so no worker can take the connection before it is in its slot.
    let armed = if is_watched { shared.waiting.change(fd, interest, token) } else { shared.waiting.add(fd, interest, token) };
    if armed.is_err() {
        parked.free.push(index);
        if let Waiting::Http2(conn) = &waiting {
            conn.close();
        }
        return;
    }
    let deadline = match &mut waiting {
        Waiting::Http1(conn) => {
            conn.is_watched = true;
            Some(conn.deadline)
        }
        Waiting::Http2(conn) => {
            conn.armed(Some(token));
            None
        }
    };
    if let Some(slot) = parked.slots.get_mut(index) {
        slot.conn = Some(waiting);
    }
    if let Some(deadline) = deadline {
        parked.earliest = Some(match parked.earliest {
            Some(earliest) => earliest.min(deadline),
            None => deadline,
        });
    }
}

/// Takes the connection that `token` names out of the table, if it is still there.
fn unpark(shared: &Shared, token: u64) -> Option<Waiting> {
    let index = (token & 0xffff_ffff) as usize;
    let generation = (token >> 32) as u32;
    let waiting = {
        let mut parked = shared.parked.lock().unwrap();
        let slot = parked.slots.get_mut(index)?;
        if slot.generation != generation {
            return None;
        }
        let waiting = slot.conn.take()?;
        parked.free.push(index);
        waiting
    };
    // Outside the table's lock, which is never taken while a connection's own is held.
    if let Waiting::Http2(conn) = &waiting {
        conn.armed(None);
    }
    Some(waiting)
}

/// Queues HTTP/2 requests for the workers, and arms the signal that wakes one if it isn't armed.
pub(crate) fn queue_jobs(shared: &Shared, more: Vec<Job>) {
    if more.is_empty() {
        return;
    }
    let mut jobs = shared.jobs.lock().unwrap();
    jobs.0.extend(more);
    if !jobs.1 {
        jobs.1 = shared.waiting.change(shared.jobs_signal.fd(), Interest::Once, JOBS).is_ok();
    }
}

/// Takes one queued job, after the signal woke this worker, and arms the signal again for the next if there is one.
fn take_job(shared: &Shared) -> Option<Job> {
    let mut jobs = shared.jobs.lock().unwrap();
    jobs.1 = false;
    let job = jobs.0.pop_front();
    if !jobs.0.is_empty() {
        jobs.1 = shared.waiting.change(shared.jobs_signal.fd(), Interest::Once, JOBS).is_ok();
    }
    job
}

/// Closes the parked connections whose deadline has passed: a request that had begun gets a 408, and an idle
/// connection is just closed.
fn expire(shared: &Shared, now: Instant) {
    let mut late = Vec::new();
    {
        let mut parked = shared.parked.lock().unwrap();
        let mut earliest: Option<Instant> = None;
        let mut freed = Vec::new();
        for (index, slot) in parked.slots.iter_mut().enumerate() {
            let Some(Waiting::Http1(conn)) = slot.conn.as_ref() else { continue };
            let deadline = conn.deadline;
            if deadline <= now {
                if let Some(Waiting::Http1(conn)) = slot.conn.take() {
                    late.push(conn);
                    freed.push(index);
                }
            } else {
                earliest = Some(earliest.map_or(deadline, |earliest| earliest.min(deadline)));
            }
        }
        parked.free.extend(freed);
        parked.earliest = earliest;
    }
    for mut conn in late {
        let has_begun = matches!(conn.phase, Phase::Body(..)) || conn.inbox.len() > 0;
        if has_begun {
            let asked = match &conn.phase {
                Phase::Body(head, _) => Some(Asked::of(head)),
                Phase::Head => None,
            };
            refuse(shared, &mut conn, Failure::TimedOut, asked);
        }
    }
}

/// Reads what has come on a connection whose event fired, and serves its request, parks it again, or closes it.
fn read_and_advance(shared: &Shared, config: &ServerConfig, mut conn: Conn) {
    let mut chunk = [0u8; 8192];
    let mut has_ended = false;
    let mut reads = 0;
    while reads < READS_PER_TURN {
        match conn.stream.read(&mut chunk) {
            Ok(0) => {
                has_ended = true;
                break;
            }
            Ok(count) => {
                conn.inbox.extend(&chunk[..count]);
                if let Some(opening) = conn.opening.as_mut() {
                    let wanted = kera_h2::PREFACE.len().saturating_sub(opening.len()).min(count);
                    opening.extend_from_slice(&chunk[..wanted]);
                }
                if count < chunk.len() {
                    break;
                }
                reads += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => return,
        }
    }
    match advance(&mut conn, config) {
        Step::Ready(head, body) => serve(shared, conn, head, body),
        Step::Http2 => begin_h2(shared, conn),
        // A peer that has gone can't finish its request; it is closed without a word.
        Step::Wait if has_ended => {}
        Step::Wait => park(shared, conn),
        Step::Refuse(failure, asked) => refuse(shared, &mut conn, failure, asked),
    }
}

/// Hands a connection that opened with HTTP/2's preface to `h2.rs`, with every byte it has read.
fn begin_h2(shared: &Shared, mut conn: Conn) {
    let read = conn.inbox.take(conn.inbox.len()).unwrap_or_default();
    let (h2_conn, events) = H2Conn::start(conn.stream, conn.peer, conn.is_watched, &read, shared.app.server_config());
    shared.h2s.lock().unwrap().push(h2_conn.clone());
    h2::begin(shared, h2_conn, events);
}

// ---- The workers

fn work(shared: &Shared) {
    let config = shared.app.server_config();
    let mut tokens = Vec::new();
    while !shared.stopping.load(Ordering::SeqCst) {
        // The stop signal wakes every worker, so the timeout only guards against a lost wakeup.
        if let Err(error) = shared.waiting.wait(&mut tokens, Duration::from_secs(10), true) {
            error!(shared.app.logs().server, "keratine: epoll_wait failed: {}", error);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        for &token in &tokens {
            if token == STOP {
                return;
            }
            if token == JOBS {
                if let Some(job) = take_job(shared) {
                    h2::serve(shared, job);
                }
                continue;
            }
            match unpark(shared, token) {
                Some(Waiting::Http1(conn)) => read_and_advance(shared, config, conn),
                Some(Waiting::Http2(conn)) => h2::ready(shared, conn),
                None => {}
            }
        }
    }
}

/// Serves a request that has arrived, and any whole one that the client sent after it, then parks the connection
/// or closes it.
fn serve(shared: &Shared, mut conn: Conn, mut head: Head, mut body: Vec<u8>) {
    let config = shared.app.server_config();
    // Past the first request, the preface is an HTTP/1.1 request like any other.
    conn.opening = None;
    loop {
        let keep_alive = head.keep_alive && !shared.stopping.load(Ordering::SeqCst);
        let mut request = Request::new(head.method, &head.target).with_body(body);
        for (name, value) in &head.headers {
            request.headers_mut().add(name, value);
        }
        request.set_remote_addr(conn.peer.to_string());
        let response = shared.app.handle(request);
        let head_only = head.method == Method::Head;
        if write_response(&mut conn.stream, response, head_only, keep_alive, head.is_http10, true).is_err() || !keep_alive {
            let _ = conn.stream.shutdown(Shutdown::Both);
            return;
        }
        let wait = if conn.inbox.len() == 0 { config.idle_timeout + config.head_timeout } else { config.head_timeout };
        conn.started = Instant::now();
        conn.deadline = conn.started + wait;
        match advance(&mut conn, config) {
            Step::Ready(next_head, next_body) => {
                head = next_head;
                body = next_body;
            }
            Step::Wait => return park(shared, conn),
            Step::Refuse(failure, asked) => return refuse(shared, &mut conn, failure, asked),
            Step::Http2 => return,
        }
    }
}

// ---- Requests, from the bytes in a connection's inbox

enum Failure {
    /// Answer with this status, then close.
    Answer(Status),
    /// The connection broke; close it without a word.
    Closed,
    /// The request's deadline passed.
    TimedOut,
}

enum Step {
    /// A whole request.
    Ready(Head, Vec<u8>),
    /// More bytes are needed.
    Wait,
    /// The connection opened with HTTP/2's preface.
    Http2,
    /// A request that can't be served, with what it asked for if its head was read.
    Refuse(Failure, Option<Asked>),
}

/// The method and target of a request that is refused after its head was read.
struct Asked {
    method: Method,
    target: String,
}

impl Asked {
    fn of(head: &Head) -> Asked {
        Asked { method: head.method, target: head.target.clone() }
    }
}

struct Head {
    method: Method,
    target: String,
    is_http10: bool,
    headers: Vec<(String, String)>,
    keep_alive: bool,
    content_length: Option<usize>,
    is_chunked: bool,
    expects_continue: bool,
}

/// Takes as much of a request from the inbox as has arrived, with no read: the head, then the body.
fn advance(conn: &mut Conn, config: &ServerConfig) -> Step {
    if let Some(opening) = &conn.opening {
        // Until the first bytes tell, nothing goes to the HTTP/1.1 parser, which would take `PRI * HTTP/2.0` for a
        // request line; bytes that stop matching the preface go to it whole.
        match kera_h2::rules::preface(opening) {
            Preface::Whole => return Step::Http2,
            Preface::Partial => return Step::Wait,
            Preface::Other => conn.opening = None,
        }
    }
    if let Phase::Head = conn.phase {
        conn.inbox.skip_blank_lines();
        let Some(raw_head) = conn.inbox.take_head() else {
            if conn.inbox.len() > config.max_head_bytes {
                return Step::Refuse(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE), None);
            }
            return Step::Wait;
        };
        // A head that came whole in one read is held to the limit too, not only one that is still arriving.
        if raw_head.len() > config.max_head_bytes {
            return Step::Refuse(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE), None);
        }
        let head = match parse_head(&raw_head) {
            Ok(head) => head,
            Err(failure) => return Step::Refuse(failure, None),
        };
        if !head.is_chunked && head.content_length.unwrap_or(0) > config.max_body_bytes {
            return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE), Some(Asked::of(&head)));
        }
        let has_body = head.is_chunked || head.content_length.unwrap_or(0) > 0;
        if has_body && head.expects_continue && conn.inbox.len() == 0 && !send_continue(&mut conn.stream) {
            return Step::Refuse(Failure::Closed, None);
        }
        conn.deadline = Instant::now() + config.body_timeout;
        conn.phase = Phase::Body(head, Vec::new());
    }
    let Phase::Body(head, mut body) = mem::replace(&mut conn.phase, Phase::Head) else { return Step::Wait };
    if head.is_chunked {
        loop {
            match conn.inbox.take_chunk(&mut body, config.max_body_bytes) {
                Chunk::Data => {}
                Chunk::Last => return Step::Ready(head, body),
                Chunk::Bad | Chunk::TrailersTooLarge => return Step::Refuse(Failure::Answer(Status::BAD_REQUEST), Some(Asked::of(&head))),
                Chunk::TooLarge => return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE), Some(Asked::of(&head))),
                Chunk::More => break,
            }
        }
    } else if let Some(whole) = conn.inbox.take(head.content_length.unwrap_or(0)) {
        return Step::Ready(head, whole);
    }
    conn.phase = Phase::Body(head, body);
    Step::Wait
}

/// Writes `100 Continue` without waiting; `false` if the socket didn't take it all at once, which a client that
/// has read its earlier responses never causes.
fn send_continue(stream: &mut TcpStream) -> bool {
    const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    loop {
        match stream.write(CONTINUE) {
            Ok(count) => return count == CONTINUE.len(),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// Answers a request that can't be served, without waiting for the client, and closes the connection. The app's
/// observers hear of it first, so that what the client sees next is already observed.
fn refuse(shared: &Shared, conn: &mut Conn, failure: Failure, asked: Option<Asked>) {
    let status = match failure {
        Failure::Answer(status) => Some(status),
        Failure::TimedOut => Some(Status::REQUEST_TIMEOUT),
        Failure::Closed => None,
    };
    if let Some(status) = status {
        let peer = conn.peer.to_string();
        shared.app.report_refused(&Refused {
            status,
            method: asked.as_ref().map(|asked: &Asked| asked.method),
            target: asked.as_ref().map(|asked: &Asked| asked.target.as_str()),
            peer: &peer,
            elapsed: conn.started.elapsed(),
        });
        let response = Response::text(status.reason()).with_status(status);
        let _ = write_response(&mut conn.stream, response, false, false, false, false);
    }
    let _ = conn.stream.shutdown(Shutdown::Both);
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn parse_head(raw: &[u8]) -> Result<Head, Failure> {
    let bad = Failure::Answer(Status::BAD_REQUEST);
    let parsed = match head::parse_head(raw) {
        Ok(parsed) => parsed,
        Err(Refusal::BadRequest) => return Err(bad),
        Err(Refusal::NotImplemented) => return Err(Failure::Answer(Status::NOT_IMPLEMENTED)),
        Err(Refusal::VersionNotSupported) => return Err(Failure::Answer(Status::HTTP_VERSION_NOT_SUPPORTED)),
    };
    let method = match std::str::from_utf8(&parsed.method).ok().and_then(Method::parse) {
        Some(method) => method,
        None => return Err(Failure::Answer(Status::NOT_IMPLEMENTED)),
    };
    // The parser has checked the bytes; a request's text has to be UTF-8 as well.
    let Ok(target) = String::from_utf8(parsed.target) else { return Err(bad) };
    let mut headers = Vec::with_capacity(parsed.fields.len());
    for field in parsed.fields {
        let (Ok(name), Ok(value)) = (String::from_utf8(field.name), String::from_utf8(field.value)) else { return Err(bad) };
        headers.push((name, value));
    }
    Ok(Head {
        method,
        target,
        is_http10: parsed.is_http10,
        headers,
        keep_alive: parsed.keep_alive,
        content_length: parsed.content_length,
        is_chunked: parsed.is_chunked,
        expects_continue: parsed.expects_continue,
    })
}

// ---- Responses

/// Writes a response. The socket doesn't block, so a response that doesn't fit in its buffer at once is finished
/// in blocking mode, within `write_timeout`, if `may_wait`. A refusal passes `false`: it is a few bytes, and the
/// poller, which sends a 408, must never wait.
fn write_response(
    stream: &mut TcpStream,
    mut response: Response,
    head_only: bool,
    keep_alive: bool,
    is_http10: bool,
    may_wait: bool,
) -> io::Result<()> {
    let status = response.status();
    let body = response.take_body();
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(response.headers().iter().count() + 4);
    lines.push(format!("HTTP/1.1 {} {}", status.code(), status.reason()).into_bytes());
    for (name, value) in response.headers().iter() {
        let is_ours = name.eq_ignore_ascii_case("Content-Length")
            || name.eq_ignore_ascii_case("Transfer-Encoding")
            || name.eq_ignore_ascii_case("Connection")
            || name.eq_ignore_ascii_case("Date");
        if is_ours || name.is_empty() || !name.bytes().all(is_token_byte) {
            continue;
        }
        let mut line = Vec::with_capacity(name.len() + 2 + value.len());
        line.extend_from_slice(name.as_bytes());
        line.extend_from_slice(b": ");
        line.extend_from_slice(value.as_bytes());
        lines.push(line);
    }
    lines.push(format!("Date: {}", http_date_now()).into_bytes());
    if !status.forbids_body() {
        lines.push(format!("Content-Length: {}", body.len()).into_bytes());
    }
    if !keep_alive {
        lines.push(b"Connection: close".to_vec());
    } else if is_http10 {
        lines.push(b"Connection: keep-alive".to_vec());
    }
    // A line with a CR, an LF or a NUL in it is left out, so no value can add a header of its own.
    let mut out = wire::head_bytes(&lines);
    if !head_only && !status.forbids_body() {
        out.extend_from_slice(&body);
    }
    send(stream, &out, may_wait)
}

fn send(stream: &mut TcpStream, bytes: &[u8], may_wait: bool) -> io::Result<()> {
    let mut sent = 0;
    let mut is_blocking = false;
    let result = loop {
        let Some(rest) = bytes.get(sent..) else { break Ok(()) };
        if rest.is_empty() {
            break Ok(());
        }
        match stream.write(rest) {
            Ok(0) => break Err(io::Error::new(io::ErrorKind::WriteZero, "the client took no bytes")),
            Ok(count) => sent += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && may_wait && !is_blocking => {
                if let Err(error) = stream.set_nonblocking(false) {
                    break Err(error);
                }
                is_blocking = true;
            }
            // In blocking mode, this is `write_timeout` running out.
            Err(error) => break Err(error),
        }
    };
    if is_blocking {
        stream.set_nonblocking(true)?;
    }
    result
}
