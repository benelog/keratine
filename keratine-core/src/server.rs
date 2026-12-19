//! The HTTP/1.1 server: one thread waits on every connection at once, and a fixed set of worker threads runs the
//! handlers.
//!
//! A connection that waits for bytes (a new one, a kept-alive one between requests, or one whose head or body is still
//! arriving) is parked in a table, its socket watched by `epoll` for one event at a time. The poller thread reads it
//! when bytes come, and closes it when its deadline passes. Once a whole request has arrived, the poller hands the
//! connection to a worker, which runs the app, writes the response, and then closes the connection or parks it again,
//! arming its event itself. So a connection holds a thread only while its request is handled and its answer written.
//!
//! Everything that looks at the bytes is in `wire.rt` and `head.rt`, whose contracts the build proves; this module only
//! reads and writes the socket.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::mem;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::date::http_date_now;
use crate::head::{self, Refusal};
use crate::poll::{Interest, Poll};
use crate::wire::{self, Chunk, Inbox};
use crate::{App, Method, Request, Response, Status};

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
        }
    }
}

/// The listener's token; a connection's is its slot's generation and index, which never reach this.
const LISTENER: u64 = u64::MAX;
/// The most connections that one turn of the poller accepts, and the most reads it makes of one connection.
const ACCEPTS_PER_TURN: usize = 64;
const READS_PER_TURN: usize = 8;
/// How long the poller stops accepting after accept fails, as it does when the process is out of descriptors.
const ACCEPT_PAUSE_MILLIS: u64 = 50;
/// The longest the poller sleeps without looking at the clock and at `stopping`.
const LONGEST_WAIT_MILLIS: u64 = 1000;

struct Shared {
    app: App,
    listener: TcpListener,
    poll: Poll,
    stopping: AtomicBool,
    parked: Mutex<Parked>,
    queue: Mutex<Queue>,
    ready: Condvar,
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
    conn: Option<Conn>,
}

/// Requests that have arrived whole, for the workers.
struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
}

struct Job {
    conn: Conn,
    head: Head,
    body: Vec<u8>,
}

struct Conn {
    stream: TcpStream,
    peer: SocketAddr,
    inbox: Inbox,
    phase: Phase,
    /// When the head or the body now arriving has to be in.
    deadline: Instant,
    /// Whether its socket is in the `epoll` set yet.
    is_watched: bool,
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
    let poll = Poll::new()?;
    poll.add(listener.as_raw_fd(), Interest::Always, LISTENER)?;
    let count = app.server_config().workers.max(1);
    let shared = Arc::new(Shared {
        app,
        listener,
        poll,
        stopping: AtomicBool::new(false),
        parked: Mutex::new(Parked { slots: Vec::new(), free: Vec::new(), earliest: None }),
        queue: Mutex::new(Queue { jobs: VecDeque::new(), closed: false }),
        ready: Condvar::new(),
    });
    let mut threads = Vec::with_capacity(count + 1);
    let poller = shared.clone();
    threads.push(thread::spawn(move || poll_loop(&poller)));
    for _ in 0..count {
        let mine = shared.clone();
        threads.push(thread::spawn(move || work(&mine)));
    }
    Ok(Server { address: local, shared, threads })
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

    /// Stops accepting, closes the connections that wait for a request, lets each request that has arrived finish,
    /// and waits for the threads.
    pub fn stop(self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        // The poller looks at `stopping` at least once a second; a connection wakes it now.
        let mut wake = self.address;
        if wake.ip().is_unspecified() {
            wake = SocketAddr::from(([127, 0, 0, 1], wake.port()));
        }
        let _ = TcpStream::connect(wake);
        self.join();
    }
}

// ---- The poller

fn poll_loop(shared: &Shared) {
    let config = shared.app.server_config();
    let mut tokens = Vec::new();
    let mut resume_accepting: Option<Instant> = None;
    while !shared.stopping.load(Ordering::SeqCst) {
        let now = Instant::now();
        let mut wait = Duration::from_millis(LONGEST_WAIT_MILLIS);
        if let Some(earliest) = shared.parked.lock().unwrap().earliest {
            wait = wait.min(earliest.saturating_duration_since(now));
        }
        if let Some(resume) = resume_accepting {
            wait = wait.min(resume.saturating_duration_since(now));
        }
        if let Err(error) = shared.poll.wait(&mut tokens, wait) {
            eprintln!("keratine: epoll_wait failed: {}", error);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        for &token in &tokens {
            if token == LISTENER {
                if !accept_some(shared, config) {
                    let _ = shared.poll.change(shared.listener.as_raw_fd(), Interest::Paused, LISTENER);
                    resume_accepting = Some(Instant::now() + Duration::from_millis(ACCEPT_PAUSE_MILLIS));
                }
            } else if let Some(conn) = unpark(shared, token) {
                read_and_advance(shared, config, conn);
            }
        }
        let now = Instant::now();
        if resume_accepting.is_some_and(|resume| resume <= now) {
            resume_accepting = None;
            let _ = shared.poll.change(shared.listener.as_raw_fd(), Interest::Always, LISTENER);
        }
        let due = shared.parked.lock().unwrap().earliest.is_some_and(|earliest| earliest <= now);
        if due {
            expire(shared, now);
        }
    }
    // Closing: the parked connections are dropped, which closes them, and the workers finish what is queued.
    let waiting = {
        let mut parked = shared.parked.lock().unwrap();
        parked.free.clear();
        parked.earliest = None;
        mem::take(&mut parked.slots)
    };
    drop(waiting);
    let mut queue = shared.queue.lock().unwrap();
    queue.closed = true;
    shared.ready.notify_all();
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
                park(shared, Conn { stream, peer, inbox: Inbox::new(), phase: Phase::Head, deadline, is_watched: false });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                eprintln!("keratine: accept failed: {}", error);
                return false;
            }
        }
    }
    true
}

/// Puts a connection in the table and arms its event. A connection that can't be watched is closed.
fn park(shared: &Shared, mut conn: Conn) {
    let mut parked = shared.parked.lock().unwrap();
    // Under the lock, so that a connection parked after the poller has emptied the table is closed instead.
    if shared.stopping.load(Ordering::SeqCst) {
        return;
    }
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
    let fd = conn.stream.as_raw_fd();
    // The event is armed with the lock held, so the poller can't take the connection before it is in its slot.
    let armed = if conn.is_watched {
        shared.poll.change(fd, Interest::Once, token)
    } else {
        shared.poll.add(fd, Interest::Once, token)
    };
    if armed.is_err() {
        parked.free.push(index);
        return;
    }
    conn.is_watched = true;
    let deadline = conn.deadline;
    if let Some(slot) = parked.slots.get_mut(index) {
        slot.conn = Some(conn);
    }
    parked.earliest = Some(match parked.earliest {
        Some(earliest) => earliest.min(deadline),
        None => deadline,
    });
}

/// Takes the connection that `token` names out of the table, if it is still there.
fn unpark(shared: &Shared, token: u64) -> Option<Conn> {
    let index = (token & 0xffff_ffff) as usize;
    let generation = (token >> 32) as u32;
    let mut parked = shared.parked.lock().unwrap();
    let slot = parked.slots.get_mut(index)?;
    if slot.generation != generation {
        return None;
    }
    let conn = slot.conn.take()?;
    parked.free.push(index);
    Some(conn)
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
            let Some(deadline) = slot.conn.as_ref().map(|conn| conn.deadline) else { continue };
            if deadline <= now {
                if let Some(conn) = slot.conn.take() {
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
            refuse(&mut conn.stream, Failure::TimedOut);
        }
    }
}

/// Reads what has come on a connection whose event fired, and parks it again, queues its request, or closes it.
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
        Step::Ready(head, body) => queue(shared, Job { conn, head, body }),
        // A peer that has gone can't finish its request; it is closed without a word.
        Step::Wait if has_ended => {}
        Step::Wait => park(shared, conn),
        Step::Refuse(failure) => refuse(&mut conn.stream, failure),
    }
}

fn queue(shared: &Shared, job: Job) {
    let mut queue = shared.queue.lock().unwrap();
    if queue.closed {
        return;
    }
    queue.jobs.push_back(job);
    shared.ready.notify_one();
}

// ---- The workers

fn work(shared: &Shared) {
    while let Some(job) = next_job(shared) {
        serve(shared, job);
    }
}

fn next_job(shared: &Shared) -> Option<Job> {
    let mut queue = shared.queue.lock().unwrap();
    loop {
        if let Some(job) = queue.jobs.pop_front() {
            return Some(job);
        }
        if queue.closed {
            return None;
        }
        queue = shared.ready.wait(queue).unwrap();
    }
}

/// Serves a request that has arrived, and any whole one that the client sent after it, then parks the connection
/// or closes it.
fn serve(shared: &Shared, job: Job) {
    let config = shared.app.server_config();
    let Job { mut conn, mut head, mut body } = job;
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
        conn.deadline = Instant::now() + wait;
        match advance(&mut conn, config) {
            Step::Ready(next_head, next_body) => {
                head = next_head;
                body = next_body;
            }
            Step::Wait => return park(shared, conn),
            Step::Refuse(failure) => return refuse(&mut conn.stream, failure),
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
    Refuse(Failure),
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
    if let Phase::Head = conn.phase {
        conn.inbox.skip_blank_lines();
        let Some(raw_head) = conn.inbox.take_head() else {
            if conn.inbox.len() > config.max_head_bytes {
                return Step::Refuse(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE));
            }
            return Step::Wait;
        };
        let head = match parse_head(&raw_head) {
            Ok(head) => head,
            Err(failure) => return Step::Refuse(failure),
        };
        if !head.is_chunked && head.content_length.unwrap_or(0) > config.max_body_bytes {
            return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE));
        }
        let has_body = head.is_chunked || head.content_length.unwrap_or(0) > 0;
        if has_body && head.expects_continue && conn.inbox.len() == 0 && !send_continue(&mut conn.stream) {
            return Step::Refuse(Failure::Closed);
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
                Chunk::Bad => return Step::Refuse(Failure::Answer(Status::BAD_REQUEST)),
                Chunk::TooLarge => return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE)),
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

/// Answers a request that can't be served, without waiting for the client, and closes the connection.
fn refuse(stream: &mut TcpStream, failure: Failure) {
    let status = match failure {
        Failure::Answer(status) => Some(status),
        Failure::TimedOut => Some(Status::REQUEST_TIMEOUT),
        Failure::Closed => None,
    };
    if let Some(status) = status {
        let response = Response::text(status.reason()).with_status(status);
        let _ = write_response(stream, response, false, false, false, false);
    }
    let _ = stream.shutdown(Shutdown::Both);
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
/// in blocking mode, within `write_timeout`, if `may_wait`; the poller, which must never wait, passes `false`.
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
