//! HTTP/2 over cleartext TCP with prior knowledge (RFC 9113, 3.3): a connection whose first bytes are the client's
//! preface is handed here from the HTTP/1.1 path with every byte it has read, and `kera_h2::ServerConnection` does
//! the protocol, fed from bytes and giving bytes to send. A TLS connection whose handshake chose `h2` by ALPN comes
//! the same way, and its bytes go through its secure layer (`secure.rs`) both ways.
//!
//! The connection is shared, as an `Arc<H2Conn>`, between the thread that reads it and the workers that run its
//! requests: its socket and its protocol state sit behind one lock, held only to read, to answer, and to write what
//! the socket takes at once. Nothing here blocks on the socket. Bytes that the socket doesn't take wait in the
//! connection, which is then armed for writing as well as reading, and `write_timeout` closes a connection whose
//! client stops reading them.
//!
//! A read that gives whole requests parks the connection again and puts them in the connection's own queue of jobs;
//! the connections that have jobs waiting take turns in the server's ring, one job a turn, and the worker that read
//! them runs the job whose turn it is, which is the first of its own when no other connection's waits (`server.rs`).
//! So the streams of one connection run on as many workers at once as are free, up to all but a quarter of them,
//! `workers` still bounds the requests being handled in all, `SETTINGS_MAX_CONCURRENT_STREAMS` those of one
//! connection, and `max_queued_requests` those that wait for a worker over every connection, past which a request is
//! answered 503 at once (#63). A stream's body takes its room in the server's `Budget` through `kera_h2::Room`, and
//! one that finds none is answered 503 too.

use std::collections::VecDeque;
use std::io;
use std::net::{Shutdown, SocketAddr};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kera_h2::{ErrorCode, Event, Field, RequestHead, ServerConnection};

use crate::date::http_date_now;
use crate::poll::Interest;
use crate::secure::{Arrived, Link};
use crate::server::{admit, job_done, park_h2, queue_jobs, rearm as rearm_in, refusal as refusal_of, take_turn, Shared, Tracked, READS_PER_TURN};
use crate::{Method, Refused, Request, Response, ServerConfig, Status};

/// How long a connection that has sent its GOAWAY keeps reading, and dropping, what the client still sends, so that
/// closing it doesn't reset the connection before the client has read the GOAWAY.
const LINGER_MILLIS: u64 = 1000;
/// Past this many bytes that the socket hasn't taken, the connection stops reading until it has.
const HIGH_WATER: usize = 256 * 1024;

/// One HTTP/2 connection, shared by the thread that reads it and the workers that answer its streams.
pub(crate) struct H2Conn {
    peer: String,
    /// Whether it came over a secure layer, for `Request::is_secure`.
    is_secure: bool,
    fd: RawFd,
    /// The server's shard that it is parked in, the one its HTTP/1.1 beginning was (#59).
    shard: usize,
    /// Set once the socket is shut, so that the server's list can let it go without its lock.
    is_closed: AtomicBool,
    state: Mutex<State>,
    /// Its requests that wait for a worker; only the server's ring of jobs looks at it, with the ring's lock held.
    pub(crate) queue: Mutex<Queue>,
}

/// A connection's requests that wait for a worker, behind its turn in the server's ring (#60).
pub(crate) struct Queue {
    pub(crate) waiting: VecDeque<Event>,
    /// Its requests that workers have taken and not yet answered.
    pub(crate) in_hand: usize,
    /// Whether it is in the ring, which it is while a request waits and fewer than its limit are in hand.
    pub(crate) in_ring: bool,
}

struct State {
    /// Its place among the open connections that `stop` waits for, given up once it has sent its last bytes.
    tracked: Option<Tracked>,
    link: Link,
    proto: ServerConnection,
    /// Bytes that the socket hasn't taken yet.
    unsent: Vec<u8>,
    /// Since when the socket has taken none of `unsent`.
    stalled_since: Option<Instant>,
    /// The token that the connection is armed under while it is parked.
    token: Option<u64>,
    is_watched: bool,
    /// The connection has sent its last bytes and shut its side; it reads and drops until the client closes, or this.
    linger_until: Option<Instant>,
    is_closed: bool,
}

/// A request of a connection, for a worker to answer.
pub(crate) struct Job {
    conn: Arc<H2Conn>,
    event: Event,
}

impl Job {
    pub(crate) fn new(conn: Arc<H2Conn>, event: Event) -> Job {
        Job { conn, event }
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
        idle_timeout: config.idle_timeout + config.head_timeout,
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
    ) -> (Arc<H2Conn>, Vec<Event>) {
        let now = Instant::now();
        let fd = link.stream.as_raw_fd();
        let is_secure = link.is_secure();
        let mut proto = ServerConnection::new(protocol_config(config), now);
        // Its streams' bodies take their room from the server's budget, shared with every other connection.
        proto.set_room(room);
        let _ = proto.receive(read, now);
        let events = proto.take_events();
        let mut state = State {
            tracked: Some(tracked),
            link,
            proto,
            unsent: Vec::new(),
            stalled_since: None,
            token: None,
            is_watched,
            linger_until: None,
            is_closed: false,
        };
        settle(&mut state, now);
        let queue = Queue { waiting: VecDeque::new(), in_hand: 0, in_ring: false };
        let conn = H2Conn {
            peer: peer.to_string(),
            is_secure,
            fd,
            shard,
            is_closed: AtomicBool::new(state.is_closed),
            state: Mutex::new(state),
            queue: Mutex::new(queue),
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

    /// What the connection waits for, as it is parked, and whether it is to be parked at all; `None` once it has
    /// closed. The caller holds the server's table, and arms the event under the token it gives back to `armed`.
    pub(crate) fn interest(&self) -> Option<(Interest, bool)> {
        let state = self.state.lock().unwrap();
        if state.is_closed {
            return None;
        }
        Some((interest_of(&state), state.is_watched))
    }

    /// Notes that the connection was armed under `token`, or, with `None`, that it was taken out of the table.
    pub(crate) fn armed(&self, token: Option<u64>) {
        let mut state = self.state.lock().unwrap();
        if token.is_some() {
            state.is_watched = true;
        }
        state.token = token;
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        close(&mut state);
        self.is_closed.store(true, Ordering::SeqCst);
    }
}

fn interest_of(state: &State) -> Interest {
    if state.unsent.len() > HIGH_WATER {
        Interest::OnceWriting
    } else if !state.unsent.is_empty() {
        Interest::OnceBoth
    } else {
        Interest::Once
    }
}

/// Closes the connection, after close_notify or an alert if the socket takes it at once.
fn close(state: &mut State) {
    state.tracked = None;
    if !state.is_closed {
        state.link.close();
        state.is_closed = true;
        state.unsent = Vec::new();
    }
}

/// Writes what the protocol has to send, as far as the socket takes it without waiting.
fn flush(state: &mut State, now: Instant) {
    if state.is_closed {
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
    if !output.is_empty() {
        if state.unsent.is_empty() {
            state.stalled_since = Some(now);
        }
        state.unsent.extend_from_slice(&output);
    }
    let mut sent = 0;
    while sent < state.unsent.len() {
        let Some(rest) = state.unsent.get(sent..) else { break };
        match io::Write::write(&mut state.link.stream, rest) {
            Ok(0) => {
                close(state);
                return;
            }
            Ok(count) => sent += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                close(state);
                return;
            }
        }
    }
    if sent > 0 {
        state.unsent.drain(..sent);
        state.stalled_since = Some(now);
    }
    if state.unsent.is_empty() {
        state.stalled_since = None;
    }
}

/// Writes what can be written, and once the protocol has nothing left to do, shuts the server's side and lingers.
fn settle(state: &mut State, now: Instant) {
    flush(state, now);
    if state.is_closed || state.linger_until.is_some() || !state.unsent.is_empty() {
        return;
    }
    if state.proto.failure().is_some() || state.proto.is_finished() {
        // Over TLS, close_notify goes after the last frames, and the side is shut once it has gone.
        let last = state.link.closing_bytes();
        if !last.is_empty() {
            state.stalled_since = Some(now);
            state.unsent.extend_from_slice(&last);
            flush(state, now);
            if state.is_closed || !state.unsent.is_empty() {
                return;
            }
        }
        let _ = state.link.stream.shutdown(Shutdown::Write);
        state.linger_until = Some(now + Duration::from_millis(LINGER_MILLIS));
        // Nothing is left to send, so a server that stops doesn't wait for the client to close.
        state.tracked = None;
    }
}

/// Arms a parked connection again for what it now waits for, as when an answer left bytes for the socket.
fn rearm(shared: &Shared, conn: &H2Conn, state: &State) {
    if let Some(token) = state.token {
        if !state.is_closed {
            rearm_in(shared, conn.fd, interest_of(state), token);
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
        flush(&mut state, now);
        let mut chunk = [0u8; 16384];
        let mut reads = 0;
        while reads < READS_PER_TURN && !state.is_closed && state.unsent.len() <= HIGH_WATER {
            match state.link.read_raw(&mut chunk) {
                Arrived::Bytes(count) => {
                    if state.linger_until.is_none() {
                        let Some(came) = chunk.get(..count) else { break };
                        let State { link, proto, .. } = &mut *state;
                        // A connection error is in the output as GOAWAY, which `settle` sends before it lingers.
                        let is_open = link.open(came, |bytes| {
                            let _ = proto.receive(bytes, now);
                        });
                        // A layer that failed has its alert waiting, which `close` sends if it can.
                        if !is_open || state.link.has_peer_closed() {
                            close(&mut state);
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
                    close(&mut state);
                    break;
                }
            }
        }
        if !state.is_closed {
            events = state.proto.take_events();
            // A connection that was accepted, or read for the first time, after the server began to stop.
            if shared.stopping.load(Ordering::SeqCst) {
                state.proto.go_away(ErrorCode::NO_ERROR);
            }
            settle(&mut state, now);
        }
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
            return;
        }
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
        if let Event::Request { stream, head, .. } = event {
            answer(shared, Job::new(conn.clone(), Event::Busy { stream, head }));
        }
    }
    if admitted.is_empty() {
        return;
    }
    if let Some(job) = take_turn(shared, conn, admitted) {
        serve(shared, job);
    }
}

/// A connection that the HTTP/1.1 path found to start with the preface: it is parked, and its first requests queued,
/// and this worker answers the one whose turn it is.
pub(crate) fn begin(shared: &Shared, conn: Arc<H2Conn>, events: Vec<Event>) {
    if conn.is_closed() {
        return;
    }
    if shared.stopping.load(Ordering::SeqCst) {
        let mut state = conn.state.lock().unwrap();
        state.proto.go_away(ErrorCode::NO_ERROR);
        settle(&mut state, Instant::now());
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
            return;
        }
    }
    park_h2(shared, conn.clone());
    take_or_refuse(shared, &conn, events);
}

/// Answers one stream, and then lets the connection take its turn again if it was at its limit.
pub(crate) fn serve(shared: &Shared, job: Job) {
    let conn = job.conn.clone();
    answer(shared, job);
    job_done(shared, &conn);
}

/// Runs the app for a whole request, or answers one that the server refuses, and hands the response to the
/// connection.
fn answer(shared: &Shared, job: Job) {
    let started = Instant::now();
    let Job { conn, event } = job;
    let (id, response, head_only) = match event {
        Event::Request { stream, head, body } => {
            let head_only = head.method.as_slice() == b"HEAD";
            match request_of(head, body, &conn.peer, conn.is_secure) {
                Ok(request) => (stream, shared.app.handle(request), head_only),
                Err((status, method, target)) => {
                    (stream, refusal(shared, &conn, status, method, target.as_deref(), started), false)
                }
            }
        }
        Event::TooLarge { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::PAYLOAD_TOO_LARGE, method, target.as_deref(), started), false)
        }
        Event::TimedOut { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::REQUEST_TIMEOUT, method, target.as_deref(), started), false)
        }
        // No room for its body in `max_buffered_bytes`, or no place among `max_queued_requests`.
        Event::Busy { stream, head } => {
            let (method, target) = asked(&head);
            (stream, refusal(shared, &conn, Status::SERVICE_UNAVAILABLE, method, target.as_deref(), started), false)
        }
    };
    let (status, fields, body) = response_parts(response, head_only);
    let now = Instant::now();
    let mut state = conn.state.lock().unwrap();
    if state.is_closed {
        return;
    }
    let _ = state.proto.respond(id, status, &fields, body, now);
    if shared.stopping.load(Ordering::SeqCst) {
        state.proto.go_away(ErrorCode::NO_ERROR);
    } else if shared.draining.load(Ordering::SeqCst) {
        // A connection opened while the server drains is told with its first answer, as an HTTP/1.1 one is with
        // `Connection: close`, so that its client has had one request served before it goes elsewhere (#62).
        state.proto.go_away_soon();
    }
    settle(&mut state, now);
    if state.is_closed {
        conn.is_closed.store(true, Ordering::SeqCst);
        return;
    }
    rearm(shared, &conn, &state);
}

/// Tells the observers of a request that the server refused, and gives the response that says so.
fn refusal(shared: &Shared, conn: &H2Conn, status: Status, method: Option<Method>, target: Option<&str>, started: Instant) -> Response {
    shared.app.report_refused(&Refused { status, method, target, peer: &conn.peer, elapsed: started.elapsed() });
    refusal_of(status)
}

/// The method and target of a head, for the observers of a request that is refused.
fn asked(head: &RequestHead) -> (Option<Method>, Option<String>) {
    let method = std::str::from_utf8(&head.method).ok().and_then(Method::parse);
    let target = String::from_utf8(head.path.clone()).ok();
    (method, target)
}

/// The request that a stream's head and body make, as the HTTP/1.1 path makes one: the same `Request`, with the
/// fields in the order they came, `:authority` as `host` when there is no `host`, and the `cookie` fields that
/// HTTP/2 may split joined into one (8.2.3). A request that the HTTP/1.1 path would refuse is refused alike: a
/// method that no route can name (501), a target that is no path, text that isn't UTF-8, and no host (400).
fn request_of(head: RequestHead, body: Vec<u8>, peer: &str, is_secure: bool) -> Result<Request, (Status, Option<Method>, Option<String>)> {
    let RequestHead { method, path, authority, fields, .. } = head;
    let Some(method) = std::str::from_utf8(&method).ok().and_then(Method::parse) else {
        return Err((Status::NOT_IMPLEMENTED, None, None));
    };
    let bad = |target: Option<String>| (Status::BAD_REQUEST, Some(method), target);
    let Ok(target) = String::from_utf8(path) else { return Err(bad(None)) };
    if !target.starts_with('/') {
        return Err(bad(Some(target)));
    }
    let mut request = Request::new(method, &target).with_body(body);
    let mut host: Option<String> = None;
    let mut cookies: Vec<String> = Vec::new();
    for field in fields {
        let (Ok(name), Ok(value)) = (String::from_utf8(field.name), String::from_utf8(field.value)) else {
            return Err(bad(Some(target)));
        };
        if name == "cookie" {
            cookies.push(value);
            continue;
        }
        if name == "host" {
            if host.as_ref().is_some_and(|earlier| *earlier != value) {
                return Err(bad(Some(target)));
            }
            host = Some(value.clone());
        }
        request.headers_mut().add(&name, &value);
    }
    let authority = match authority {
        Some(authority) => match String::from_utf8(authority) {
            Ok(authority) => Some(authority),
            Err(_) => return Err(bad(Some(target))),
        },
        None => None,
    };
    match (&host, &authority) {
        // The two have to name the same origin (8.3.1).
        (Some(host), Some(authority)) if host != authority => return Err(bad(Some(target))),
        (None, Some(authority)) => request.headers_mut().add("host", authority),
        (None, None) => return Err(bad(Some(target))),
        _ => {}
    }
    if !cookies.is_empty() {
        request.headers_mut().add("cookie", &cookies.join("; "));
    }
    request.set_remote_addr(peer.to_string());
    request.set_secure(is_secure);
    Ok(request)
}

/// Whether a response's field may go into HTTP/2 as it is written: a token, which goes in lower case, that isn't
/// one the server writes itself, nor one of HTTP/1.1's connections (8.2.2).
fn is_passed_on(name: &str) -> bool {
    let is_token = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
    let lower = name.to_ascii_lowercase();
    let is_ours = matches!(lower.as_str(), "content-length" | "date" | "te") || kera_h2::is_connection_specific(lower.as_bytes());
    is_token && !is_ours
}

/// A response's status, its fields for HTTP/2, and its body: `date` and `content-length` as the HTTP/1.1 path writes
/// them, the names in lower case, and no value with a CR, an LF or a NUL, as there.
fn response_parts(mut response: Response, head_only: bool) -> (u16, Vec<Field>, Vec<u8>) {
    let status = response.status();
    let body = response.take_body();
    let mut fields = Vec::with_capacity(response.headers().iter().count() + 2);
    for (name, value) in response.headers().iter() {
        let value = value.trim_matches(|c| c == ' ' || c == '\t');
        if !is_passed_on(name) || value.bytes().any(|byte| byte == 0 || byte == b'\r' || byte == b'\n') {
            continue;
        }
        fields.push(Field::new(&name.to_ascii_lowercase(), value));
    }
    fields.push(Field::new("date", &http_date_now()));
    if status.forbids_body() {
        return (status.code(), fields, Vec::new());
    }
    fields.push(Field::new("content-length", &body.len().to_string()));
    (status.code(), fields, if head_only { Vec::new() } else { body })
}

/// The poller's look at every HTTP/2 connection: the protocol's timeouts, a lingering connection whose time is up,
/// and one whose client hasn't taken its bytes in `write_timeout`. Requests that time out are queued for a 408.
pub(crate) fn sweep(shared: &Shared, conns: &[Arc<H2Conn>], now: Instant) {
    let write_timeout = shared.app.server_config().write_timeout;
    let mut timed_out = Vec::new();
    for conn in conns {
        // A connection that a worker holds is looked at next time.
        let Ok(mut state) = conn.state.try_lock() else { continue };
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
            continue;
        }
        let lingered = state.linger_until.is_some_and(|until| until <= now);
        let stalled = state.stalled_since.is_some_and(|since| now.saturating_duration_since(since) >= write_timeout);
        if lingered || stalled {
            close(&mut state);
            conn.is_closed.store(true, Ordering::SeqCst);
            continue;
        }
        if state.linger_until.is_none() {
            state.proto.expire(now);
            let events = state.proto.take_events();
            if !events.is_empty() {
                timed_out.push((conn.clone(), events));
            }
            settle(&mut state, now);
            rearm(shared, conn, &state);
        }
    }
    // Outside each connection's lock, which is never held while the ring's is taken.
    for (conn, events) in timed_out {
        queue_jobs(shared, &conn, events);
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
        settle(&mut state, now);
        if state.is_closed {
            conn.is_closed.store(true, Ordering::SeqCst);
            continue;
        }
        rearm(shared, conn, &state);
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
            continue;
        }
        rearm(shared, conn, &state);
    }
}

/// When the threads have stopped: the requests that no worker began, still in their connections' queues, are refused,
/// so that a client may send them again, and every connection is closed.
pub(crate) fn finish(conns: &[Arc<H2Conn>]) {
    let now = Instant::now();
    for conn in conns {
        let waiting: Vec<Event> = conn.queue.lock().unwrap().waiting.drain(..).collect();
        if waiting.is_empty() {
            continue;
        }
        let mut state = conn.state.lock().unwrap();
        for event in &waiting {
            let id = match event {
                Event::Request { stream, .. }
                | Event::TooLarge { stream, .. }
                | Event::TimedOut { stream, .. }
                | Event::Busy { stream, .. } => *stream,
            };
            state.proto.refuse(id, now);
        }
        flush(&mut state, now);
    }
    for conn in conns {
        conn.close();
    }
}
