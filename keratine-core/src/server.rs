//! The HTTP/1.1 server: a fixed set of worker threads that wait on every connection at once, and a poller thread that
//! accepts connections and closes those whose time is up.
//!
//! A connection that waits for bytes (a new one, a kept-alive one between requests, or one whose head or body is still
//! arriving) is parked in a table, its socket in an `epoll` set that reports it once and then not until it is armed
//! again. The one that gets a connection's event reads what has come; if that makes a whole request, it runs the app
//! and writes the response, and either way it then closes the connection or parks it again. A response that the socket
//! doesn't take whole is parked with its connection too, until the socket takes more (#101). So a connection holds a
//! thread only while its bytes are read, its request is handled and its answer moves.
//!
//! The tables, their sets and the workers are split into shards, about one for each processor (#59): the poller gives
//! each new connection to the next shard in turn, and each worker waits on its own shard's set alone, so that no lock
//! or set is shared by every worker. When every worker of a shard is held, as by handlers that wait on a slow query,
//! the poller marks it stuck, and the other shards' workers take its events too until one of its own is free.
//!
//! Everything that looks at the bytes is in `wire.rt` and `head.rt`, whose contracts the build proves; this module only
//! reads and writes the socket.
//!
//! With `ServerConfig::http2`, a connection whose first bytes are HTTP/2's preface goes to `h2.rs` with every byte
//! read so far, and is parked in the same table; its requests run on the workers as jobs, which the connections that
//! have some waiting take in turns, one a turn (`Ring`).
//!
//! A listener may put a secure layer, such as TLS from `keratine-tls`, under its connections (`secure.rs`). The
//! handshake runs as the bytes come, on a parked connection like any other, against `head_timeout`; what the layer
//! lets through goes into the same `Inbox`, so the proved parser reads the same bytes, and a connection whose
//! handshake chose `h2` by ALPN goes to `h2.rs`.
//!
//! A request that is refused may still be coming, so its connection isn't closed with the answer: the server's side is
//! shut, and the connection is parked to read and drop what comes, for a while (`linger`, #131); so is one whose bytes
//! the secure layer refused, once its alert has gone (#141).
//!
//! A request may wait in its socket because every worker is held, and not because its client is slow. So the poller looks
//! for unread bytes before it ends a connection whose time is up: one that has some gets `body_timeout` more for a worker
//! to read them, and then the poller answers it 503 (`expire`, `turn_away`, #201).
//!
//! Three limits bound what many clients together can hold (#63): `max_connections` over every listener, past which
//! the poller stops accepting and the excess waits in the kernel's backlog; `max_buffered_bytes` over the bodies of
//! every request from its head until its answer, past which a body is refused with 503; and `max_queued_requests`
//! over HTTP/2's requests that wait for a worker, past which one is refused with 503 too.
//!
//! A fourth bounds what clients that read slowly hold (#122): `max_unsent_bytes` over the responses that wait for their
//! clients over both protocols, past which the one that would wait longest is cut (`unsent.rs`).
//!
//! A client that vanishes without closing is found out by what it doesn't acknowledge: Linux ends its connection within a
//! time that follows `write_timeout` (`acknowledge_within`, #187). One to which nothing is sent, as while a streamed body
//! is quiet, is sent probes to acknowledge (`probe_quiet`, #195).
//!
//! A response's body may be made as it is sent (`stream.rs`, #180): the worker that sends it asks its source for a piece
//! once the socket has taken the one before. One whose source has nothing for now is parked with no deadline, and the
//! thread that wakes it puts it among the ring's turns, for a worker to take it from its slot.
//!
//! A request's body may go to its handler as it comes (`upload.rs`, #188): the handler runs once the head has come, and a
//! worker gives what it made each piece as it is read, and then parks the connection for more (`feed`). While the sink
//! says that it isn't ready, nothing is read, so the client is held back by its own socket.
//!
//! A handler may be a future (`later.rs`, #205): the worker that ran the filters polls it, and one that isn't ready is parked
//! with its connection, with no deadline, until its waker has a worker poll it again, as a quiet body is.
//!
//! `stop` closes the listeners and the connections that wait for a request, lets the requests in hand finish within
//! `stop_timeout`, and then cuts what is left; `stop_on` does it when SIGTERM or SIGINT comes (`shutdown.rs`), after
//! `drain_after_signal`, during which the server goes on accepting and serving and tells each client to go elsewhere,
//! and `stop_after` does it after a drain that the program asks for.

use std::collections::VecDeque;
use std::io;
use std::mem;
use std::net::{SocketAddr, TcpListener};
use std::os::fd::{AsRawFd, RawFd};
use std::os::linux;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_log::{error, info, warn};

use crate::app::Begun;
use crate::halfway::Halfway;
use crate::date::http_date_now;
use crate::h2::{self, H2Conn, Job, Task};
use kera_h2::Event;
use crate::head::{self, Refusal};
use crate::later::Later;
use crate::poll::{has_unread, Interest, Poll, Signal};
use crate::secure::{Arrived, Link, Outgoing, Secure};
use crate::shutdown::{self, Shutdown};
use crate::stream::{is_turn_over, Bell, BodySource, Flow, Piece, Quiet};
use crate::unsent::{Pace, Place, Unsent, Wait, Waiter};
use crate::upload::{Given, Taking};
use crate::wire::{self, Chunk, ChunkStart, Inbox};
use kera_h2::rules::Preface;
use crate::{App, Body, Method, Refused, Request, Response, Status};

/// Limits and sizes for the server.
///
/// A timeout of `Duration::MAX` is no timeout: what it bounds may then take for ever, and hold its connection as long.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Threads that run handlers and write responses.
    /// A connection holds one only while its request is handled; one that waits for bytes holds none.
    /// Four for each processor by default, at least 8 and at most 256, so that handlers that wait on a database leave
    /// the processors work to do; a control group's CPU quota, as a container's, counts as its processors, rounded up.
    ///
    /// A plain handler that waits holds its worker, so for many that wait, take the requests a second at the peak times the
    /// seconds that each waits, and add the default for the rest: 200 a second that wait 500 ms are 100, so 132 on 8
    /// processors. With too few, requests queue, and past their time and `body_timeout` more get a 503. Each worker that
    /// has served takes about 72 KiB of memory, and more if its handlers use more stack. `workers_per_connection` follows
    /// this, and a database's pool doesn't: handlers that wait for its connections gain nothing past its size.
    pub workers: usize,
    /// The request line and header fields together.
    pub max_head_bytes: usize,
    /// A request's body, but for one of a route of `App::upload`, which has a limit of its own.
    pub max_body_bytes: usize,
    /// How long the request line and header fields may take to arrive, in all.
    /// A client that stalls or sends a byte at a time gets a 408 when it runs out, and one that sends nothing is closed.
    /// One whose bytes no worker has read by then, as when every worker is held, isn't late: it waits up to `body_timeout`
    /// more for a worker, and is then answered 503 with `Retry-After`, or closed if its TLS handshake hasn't ended.
    pub head_timeout: Duration,
    /// How long the body may take to arrive, in all. A request that is refused before its body has come is answered at
    /// once, and what still comes of it is dropped for no longer than this.
    /// For a route of `App::upload` it bounds each wait for more of the body, and not the whole, which may take hours; the
    /// time that the handler's sink takes doesn't count.
    /// It is also how much longer a client waits whose bytes no worker has read when its time is up (`head_timeout`).
    pub body_timeout: Duration,
    /// How long a response may wait with its client taking none of it, before its connection is closed. It bounds each
    /// wait and not the whole response, so a slow download of a large file goes on, and holds no worker.
    /// A client that has vanished, as one whose machine lost power, is found out by what was sent to it and never
    /// acknowledged: Linux ends its connection after twice this and a second, about a minute by default, whatever was
    /// sent, an event of a stream included. So it does one of a client that is alive and reads nothing for as long. With
    /// more than some seven minutes here, Linux's own time holds, about 15 minutes.
    pub write_timeout: Duration,
    /// How long a kept-alive connection may wait for its next request: it is closed if none has begun `head_timeout`
    /// after that. One that has begun, however late, has `head_timeout` for its head from its first byte; the empty
    /// lines that a client may send before a request don't begin it.
    pub idle_timeout: Duration,
    /// Serve HTTP/2 on a cleartext listener to a client that opens with its preface, without asking (RFC 9113, 3.3),
    /// as a proxy or a gRPC client does. Off by default: there the first bytes choose for any client, and HTTP/2 adds
    /// a surface that has been attacked many times. A TLS listener offers `h2` by ALPN whatever this says, since there
    /// the client asks for it and the server agrees; `keratine_tls::Tls::http2(false)` turns that off.
    pub http2: bool,
    /// The most streams that one HTTP/2 connection may have open, counting those whose requests are being handled.
    pub max_concurrent_streams: u32,
    /// The most requests of one HTTP/2 connection that workers handle at once, while the connections with requests
    /// waiting take turns for the workers (#60). `None` by default, which is all but a quarter of `workers`, the
    /// quarter rounded up, so that one connection's streams leave workers to read the others: 24 of 32, 3 of 4, 1 of 2.
    /// `Some(n)` is held to between 1 and `workers`, so `Some(usize::MAX)` gives one connection every worker, as a
    /// server behind a single proxy connection may want for long handlers, and a lower one a tighter share (#87).
    pub workers_per_connection: Option<usize>,
    /// How long `stop` lets the requests in hand finish before it cuts their connections. Below the 10 seconds that
    /// Cloud Run waits after SIGTERM, with room for a program to flush its traces and logs after.
    pub stop_timeout: Duration,
    /// How long `stop_on` goes on accepting and serving after the signal, before it stops as `stop` does, with
    /// `stop_timeout` counted from the drain's end. Meanwhile every HTTP/1.1 response says `Connection: close` and
    /// HTTP/2 connections get a GOAWAY that names no last stream, so that clients go elsewhere without a failed
    /// request, while a load balancer that hasn't yet heard of the signal still sends new connections here, as under
    /// Kubernetes. Zero by default, which stops at once, as where nothing sends traffic after the signal, such as
    /// Cloud Run; the drain and `stop_timeout` together stay under the platform's grace period.
    pub drain_after_signal: Duration,
    /// The most connections open at once, over every listener: at the limit the server stops accepting, and a new
    /// connection waits in the kernel's backlog until one closes. One whose request was refused, or whose bytes TLS
    /// refused, counts until its client has closed it or has sent nothing for a second, and an HTTP/2 one that was sent
    /// away with GOAWAY until its client has closed it or a second has passed. By default three quarters of the
    /// descriptors that `ulimit -n` allows, keeping a quarter, at most 1,024, for the program's files and database
    /// connections, so that the connections run out before the descriptors do; `usize::MAX` for no limit but the
    /// descriptors.
    pub max_connections: usize,
    /// The most bytes of request bodies that the server holds at once, over every connection and both protocols: a
    /// body counts from its head, at its `Content-Length` or as its bytes come if it has none, until its response has
    /// been written, or as much of it as the client takes at once. One that finds no room is answered 503 with
    /// `Retry-After`, before its client sends it if it waits for `100 Continue`. By default a quarter of the memory that the process may use, as the control group's
    /// `memory.max` or the machine's says, or 1 GiB if neither says; never less than `max_body_bytes`.
    /// A body that goes to its handler as it comes, by `App::upload`, counts as 64 KiB at most, whatever its length;
    /// over HTTP/2 as up to 4 MiB while its client is far away and its sink keeps up, if no more than half of this is held.
    pub max_buffered_bytes: usize,
    /// The most HTTP/2 requests that have come whole and wait for a worker, over every connection; one past it is
    /// answered 503 with `Retry-After`. Over HTTP/1.1 a request waits in its socket, which costs the server nothing,
    /// and `workers` bounds those in hand.
    pub max_queued_requests: usize,
    /// The most bytes that the responses waiting for clients that read slowly hold at once, over every connection and
    /// both protocols, besides the largest of them, so that a single one of any size always goes. Past it, the one that
    /// would wait longest at the rate its client has taken it is cut: its connection over HTTP/1.1, its stream over
    /// HTTP/2. A response that goes as it is written doesn't count. By default a quarter of the memory that the process
    /// may use, as `max_buffered_bytes`' is; `usize::MAX` for no limit.
    pub max_unsent_bytes: usize,
}

impl Default for ServerConfig {
    fn default() -> ServerConfig {
        ServerConfig {
            workers: default_workers(),
            max_head_bytes: 16 * 1024,
            max_body_bytes: 10 * 1024 * 1024,
            head_timeout: Duration::from_secs(10),
            body_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(10),
            http2: false,
            max_concurrent_streams: 100,
            workers_per_connection: None,
            stop_timeout: Duration::from_secs(STOP_TIMEOUT_SECONDS),
            drain_after_signal: Duration::ZERO,
            max_connections: default_max_connections(),
            max_buffered_bytes: default_max_buffered_bytes(),
            max_queued_requests: MAX_QUEUED_REQUESTS,
            max_unsent_bytes: default_max_buffered_bytes(),
        }
    }
}

/// `max_queued_requests`' default.
const MAX_QUEUED_REQUESTS: usize = 4096;
/// `max_buffered_bytes`' default when the memory isn't known.
const BUFFERED_BYTES_UNKNOWN: usize = 1 << 30;
/// The most descriptors that `max_connections`' default keeps for the rest of the program.
const MAX_KEPT_DESCRIPTORS: u64 = 1024;
/// How long a client that gets a 503 for a limit is asked to wait, in seconds.
pub(crate) const RETRY_AFTER_SECONDS: &str = "1";

/// `stop_timeout`'s default.
const STOP_TIMEOUT_SECONDS: u64 = 5;
/// The tokens of the signals to stop and to quit, and of the listeners, the first listener's and the next ones' below
/// it; a connection's is its slot's generation and index, which never reach these.
const STOP: u64 = u64::MAX - 1;
const QUIT: u64 = u64::MAX - 3;
const FIRST_LISTENER: u64 = u64::MAX - 4;
/// The token of the signal that a connection closed while the server was at `max_connections`; the listeners' tokens
/// are below `FIRST_LISTENER` and above it.
const ROOM: u64 = u64::MAX - 21;
/// The token of the signal that a shard's last waiting worker was taken while the poller didn't look at the shards.
const HELD: u64 = u64::MAX - 22;
/// The most listeners that one server has.
const MAX_LISTENERS: usize = 16;
/// The token of the signal that a job waits; it is armed once for each job, so it wakes one worker each time.
const JOBS: u64 = u64::MAX - 2;
/// The token of a shard's nudge, which wakes one of its workers to help a stuck shard.
const NUDGE: u64 = u64::MAX - 20;
/// The most shards, whose index takes 8 bits of a connection's token; the signals' tokens have 255 there.
const MAX_SHARDS: usize = 64;
/// The most slots in one shard's table, whose index takes the token's low 24 bits.
const MAX_SLOTS: usize = 1 << 24;
/// The default workers for each processor, and the bounds of that default.
const WORKERS_PER_CORE: usize = 4;
const MIN_WORKERS: usize = 8;
const MAX_DEFAULT_WORKERS: usize = 256;
/// The fewest workers that wait in one shard.
const WORKERS_PER_SHARD: usize = 4;
/// The most connections that one turn of the poller accepts, and the most reads a worker makes of one connection
/// before it serves or parks it.
const ACCEPTS_PER_TURN: usize = 64;
pub(crate) const READS_PER_TURN: usize = 8;
/// The most bytes of a response that a worker sends in one turn, so that a client that takes a large one as fast as it
/// comes doesn't keep the worker from the others; the rest waits its turn in the `epoll` set (#101).
const SENT_PER_TURN: usize = 1024 * 1024;
/// How long the poller stops accepting after accept fails, as it does when the process is out of descriptors.
const ACCEPT_PAUSE_MILLIS: u64 = 50;
/// How often, at most, `stop` looks whether the requests in hand are done.
const STOP_LOOK_MILLIS: u64 = 10;
/// How long past `stop_timeout`, at most, `stop` waits for the workers to let go of the sinks and the futures of the requests that it cut.
const LET_GO_MILLIS: u64 = 250;
/// The longest the poller sleeps without looking at the clock. A worker that parks a connection doesn't wake the
/// poller, so a deadline earlier than the poller knew of is kept late by up to this.
const LONGEST_WAIT_MILLIS: u64 = 250;
/// How often, at most, the poller looks at the HTTP/2 connections for their timeouts.
const SWEEP_MILLIS: u64 = 100;
/// What a body in pieces counts against `max_buffered_bytes` from its head, if it isn't shorter: what one turn reads over
/// HTTP/1.1, and a stream's first window over HTTP/2, which takes more as it grows.
const PIECE_ROOM: usize = 64 * 1024;
/// How often, at most, the poller logs how many responses were cut for `max_unsent_bytes`, and how many clients waited for
/// a worker past their time.
const SAY_CUT_MILLIS: u64 = 1000;
/// How often, at most, the poller looks for quiet bodies to ask again.
const QUIET_LOOK_MILLIS: u64 = 1000;
/// How often the poller looks again at a shard whose workers are all out, to tell whether it is stuck.
const STUCK_LOOK_MILLIS: u64 = 20;
/// A century, as far off as a deadline is that doesn't fit in an `Instant`.
const FAR_OFF_SECONDS: u64 = 100 * 365 * 24 * 60 * 60;
/// What Linux's time for a client that acknowledges nothing has over twice `write_timeout`, in seconds, for the
/// poller's delays.
const UNACKNOWLEDGED_MARGIN_SECONDS: u64 = 1;
/// The longest that such a time is set, in seconds. Linux gives up after about 15 minutes by itself
/// (`net.ipv4.tcp_retries2`), and a longer one would replace that.
const LONGEST_UNACKNOWLEDGED_SECONDS: u64 = 15 * 60;
/// How long a connection is quiet before Linux probes whether its client is still there, at the longest: past the comment
/// that a stream of events says after 15 quiet seconds, so that such a stream is sent no probe as well.
const LONGEST_UNPROBED_SECONDS: u32 = 30;
/// The longest between two probes that aren't answered.
const LONGEST_BETWEEN_PROBES_SECONDS: u32 = 10;
/// How many probes in a row go unanswered before Linux ends a connection for which `unacknowledged_millis` sets no time;
/// where it sets one, that time counts instead.
const PROBES: u32 = 4;
/// How a HEAD request begins; a method is written in capitals (RFC 9110, 9.1).
const HEAD_REQUEST: &[u8] = b"HEAD ";
/// How long a connection whose request was refused may stay silent before it is closed, while the server drops what its
/// client still sends, so that closing it doesn't reset the connection before the client has read the refusal (#131).
const LINGER_MILLIS: u64 = 1000;
/// How many events of its own shard a worker takes while another is stuck, before it takes one of a stuck shard though its
/// own has more (#235).
const OWN_PER_HELP: usize = 16;
/// The longest that a worker waits on its shard's set. The quit signal wakes every worker, so this only guards against a
/// lost wakeup.
const LONGEST_WORKER_WAIT_SECONDS: u64 = 10;

pub(crate) struct Shared {
    /// Itself, for what outlives a call and mustn't keep it, as a body's waker does.
    this: OnceLock<Weak<Shared>>,
    pub(crate) app: App,
    /// The listeners and the signal to stop, for the poller.
    accepting: Poll,
    /// The parked connections, each in one shard, and the workers, each waiting on one (#59).
    shards: Vec<Shard>,
    /// Set while `stop_on` or `stop_after` drains, before it stops (#62): each response tells its client to go
    /// elsewhere, and the server goes on accepting. `App::draining`, which a program reads, is set with it, and by the
    /// stop too (#75).
    pub(crate) draining: AtomicBool,
    /// Raised when the server begins to stop: the poller closes the listeners and the connections that wait for a
    /// request, and the requests in hand go on.
    stop: Signal,
    pub(crate) stopping: AtomicBool,
    /// Raised when the requests in hand are done or `stop_timeout` has run out: every thread ends.
    quit: Signal,
    quitting: AtomicBool,
    /// The connections that are open, which `stop` waits for.
    open: Arc<Open>,
    /// What waits for a worker without a socket's event, in the order of its turns: the HTTP/2 connections whose requests
    /// or bodies wait, and the HTTP/1.1 ones whose bodies were woken.
    jobs: Mutex<Ring>,
    /// Stays readable once raised; armed once per job, in one shard's set at a time.
    jobs_signal: Signal,
    /// Whether a request of an HTTP/2 connection waits in the ring, for a worker that is about to wait for sockets.
    has_jobs: AtomicBool,
    /// How many shards are stuck (`Shard::is_stuck`).
    stuck: AtomicUsize,
    /// Whether the poller looks at the shards every `STUCK_LOOK_MILLIS`, as it does from a shard's having no worker
    /// waiting until `LONGEST_WAIT_MILLIS` after; while it doesn't, the worker that takes a shard's last waiting place
    /// raises `held` to start it (#68).
    is_watching: AtomicBool,
    /// Stays readable once raised, in the poller's set; the poller clears it.
    held: Signal,
    /// The most requests of one HTTP/2 connection that workers answer at once: `workers_per_connection`, held to the
    /// workers, or `per_connection` of them (`connection_limit`).
    per_connection: usize,
    /// The bytes of request bodies held, against `max_buffered_bytes`.
    pub(crate) budget: Arc<Budget>,
    /// The responses that wait for clients that read slowly, against `max_unsent_bytes`.
    pub(crate) unsent: Arc<Unsent>,
    /// The HTTP/2 requests that have come whole and wait for a worker, against `max_queued_requests`.
    queued: AtomicUsize,
    /// The connections whose client's time ran out with bytes that no worker had read, and those that were turned away
    /// after `body_timeout` more, since the poller last logged them (#201).
    pub(crate) unread: AtomicUsize,
    pub(crate) turned_away: AtomicUsize,
    /// Every HTTP/2 connection that hasn't closed, for the poller's timeouts and for `stop`.
    h2s: Mutex<Vec<Arc<H2Conn>>>,
    /// The bodies whose sources ask to be asked again when they have been quiet for a while (#181).
    pub(crate) quiet: Quiet,
    /// For tests, what holds a worker where another may come between (#94, #148), and what stays off meanwhile.
    #[cfg(test)]
    pub(crate) window: Window,
    /// For a test of #91, how many wakes of the poller have passed its look for deadlines.
    #[cfg(test)]
    wakes: AtomicUsize,
}

impl Shared {
    /// Itself, for what mustn't keep it.
    pub(crate) fn weak(&self) -> Weak<Shared> {
        self.this.get().cloned().unwrap_or_default()
    }
}

#[cfg(test)]
impl Shared {
    /// The HTTP/2 requests that wait for a worker now.
    pub(crate) fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// The connections open now.
    pub(crate) fn connections(&self) -> usize {
        self.open.count()
    }

    /// The HTTP/2 connections that haven't closed.
    pub(crate) fn h2_conns(&self) -> Vec<Arc<H2Conn>> {
        self.h2s.lock().unwrap().clone()
    }

    /// How many wakes of the poller have passed its look for deadlines.
    pub(crate) fn wakes(&self) -> usize {
        self.wakes.load(Ordering::SeqCst)
    }

    /// The shards, and how many of them have a parked connection's deadline.
    pub(crate) fn shards_with_deadlines(&self) -> (usize, usize) {
        (self.shards.len(), self.shards.iter().filter(|shard| shard.earliest().is_some()).count())
    }

    /// Runs `during` while every shard's table lock is held, as a worker that parks or takes a connection holds one.
    pub(crate) fn with_tables_held<T>(&self, during: impl FnOnce() -> T) -> T {
        let guards: Vec<_> = self.shards.iter().map(|shard| shard.parked.lock().unwrap()).collect();
        let result = during();
        drop(guards);
        result
    }
}

/// For tests of what a worker might do in a window that another leaves open.
#[cfg(test)]
pub(crate) struct Window {
    /// Between an HTTP/2 connection's look at what it waits for, as it is parked, and `armed` (#94).
    pub(crate) parking: Gate,
    /// Between the choice of an HTTP/2 connection to cut and the cut (#148).
    pub(crate) cut: Gate,
    /// Leaves out the poller's sweep, which would otherwise send, within `SWEEP_MILLIS`, bytes that the window left
    /// behind, and note again what waits.
    pub(crate) is_sweep_off: AtomicBool,
    /// Leaves out the poller's warning about cuts, so that a test can take their count.
    pub(crate) is_say_cut_off: AtomicBool,
}

/// Holds the next worker that comes to it, once a test asks for that.
#[cfg(test)]
pub(crate) struct Gate {
    /// 0 while nothing is to be held, 1 for the next worker, 2 while one is held, and 3 once the test lets it go.
    step: AtomicUsize,
}

#[cfg(test)]
impl Window {
    fn new() -> Window {
        Window { parking: Gate::new(), cut: Gate::new(), is_sweep_off: AtomicBool::new(false), is_say_cut_off: AtomicBool::new(false) }
    }
}

#[cfg(test)]
impl Gate {
    fn new() -> Gate {
        Gate { step: AtomicUsize::new(0) }
    }

    /// Holds the next worker that comes.
    pub(crate) fn hold_next(&self) {
        self.step.store(1, Ordering::SeqCst);
    }

    /// Waits up to 5 seconds for a worker to be held, and gives whether one is.
    pub(crate) fn wait_held(&self) -> bool {
        let started = Instant::now();
        while self.step.load(Ordering::SeqCst) != 2 && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(1));
        }
        self.step.load(Ordering::SeqCst) == 2
    }

    /// Lets the held worker go on.
    pub(crate) fn release(&self) {
        self.step.store(3, Ordering::SeqCst);
    }

    /// Waits, if this is the worker to hold, until the test lets it go, or 10 seconds.
    fn pass(&self) {
        if self.step.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        let started = Instant::now();
        while self.step.load(Ordering::SeqCst) == 2 && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The HTTP/2 connections that have a request waiting in their queue (`h2::Queue`) and fewer than `per_connection` in
/// hand, in the order that they take turns, and whether `jobs_signal` is armed to wake a worker. A worker takes one
/// request from the connection at the front, which goes to the back if it may have another (#60).
///
/// Its lock is taken before a connection's queue's, and neither while a connection's state is held; a queue's lock is
/// also taken alone, and let go before the ring's is taken. It is held only to change the ring, once for each job
/// taken, and the signal is armed after it is let go (#93).
struct Ring {
    turns: VecDeque<Turn>,
    is_armed: bool,
    /// The shard whose set the signal is armed in next, so that the jobs wake each shard's workers in turn.
    next_shard: usize,
}

/// One turn in the ring.
enum Turn {
    /// The next request or body of an HTTP/2 connection.
    Http2(Arc<H2Conn>),
    /// The body of the HTTP/1.1 connection parked under this token has more.
    Woken(u64),
    /// What the poller took from a connection that ended, which it is not to wait for: its `Drop` is the program's code.
    Gone(Leftover),
    /// The HTTP/1.1 connection of an upload whose client sent nothing for `body_timeout`, to be answered 408 by the program's
    /// own error page, or 503 if what it sent waited for a worker for as long again; or that of another request whose filters
    /// of the head have let it through, and whose body failed.
    Late(Box<Conn>, Status),
}

/// What makes or takes a body, or answers a request, once its connection has ended.
pub(crate) enum Leftover {
    Source(Flow),
    Sink(Box<Taking>),
    Later(Box<Later>),
    Halfway(Box<Halfway>),
}

/// What a worker does with a turn.
pub(crate) enum Work {
    Job(Job),
    Woken(u64),
    Gone(Leftover),
    Late(Box<Conn>, Status),
}

/// A share of the parked connections, with its own `epoll` set and table, and the workers that wait on that set
/// alone (#59). A connection stays in the shard that the poller gave it at its accept, over HTTP/2 too.
pub(crate) struct Shard {
    /// The parked connections' sockets, the signal to quit, the signal that a job waits, and the nudge.
    waiting: Poll,
    parked: Mutex<Parked>,
    /// Its workers that wait on its set now.
    idle: AtomicUsize,
    /// How often its workers have come back from waiting, so that the poller can tell a shard whose workers are all
    /// held, such as by handlers that wait on a slow query, from one whose workers are all busy.
    woken: AtomicU64,
    /// Set by the poller while no worker of the shard waits and none has come back since its last look: then workers
    /// of the other shards take the shard's events too, before they wait on their own.
    is_stuck: AtomicBool,
    /// Stays readable once raised; the poller arms it to wake one of the shard's workers to help a stuck shard.
    nudge: Signal,
    /// No parked connection's deadline is earlier than this many nanoseconds after `epoch`; `NO_DEADLINE` if none is
    /// parked. Written only while `parked`'s lock is held, so that a raise at `expire` can't undo a park's lower value,
    /// and read without it, so that a wake of the poller where no deadline has come takes no lock (#91).
    earliest: AtomicU64,
    /// What `earliest` counts from.
    epoch: Instant,
}

/// `Shard::earliest` when no connection is parked.
const NO_DEADLINE: u64 = u64::MAX;

impl Shard {
    fn new(waiting: Poll, nudge: Signal) -> Shard {
        let parked = Mutex::new(Parked { slots: Vec::new(), free: Vec::new() });
        let earliest = AtomicU64::new(NO_DEADLINE);
        Shard { waiting, parked, idle: AtomicUsize::new(0), woken: AtomicU64::new(0), is_stuck: AtomicBool::new(false), nudge, earliest, epoch: Instant::now() }
    }

    /// No parked connection's deadline is earlier than this; `None` if none is parked. Takes no lock.
    fn earliest(&self) -> Option<Instant> {
        let at = self.earliest.load(Ordering::SeqCst);
        if at == NO_DEADLINE {
            return None;
        }
        self.epoch.checked_add(Duration::from_nanos(at))
    }

    /// Whether a parked connection's deadline may have come by `now`. Takes no lock.
    fn is_due(&self, now: Instant) -> bool {
        self.earliest().is_some_and(|earliest| earliest <= now)
    }

    /// Lowers `earliest` to `deadline`, if it is earlier; the table's lock is held.
    fn keep_earliest(&self, deadline: Instant) {
        self.earliest.fetch_min(self.nanos(deadline), Ordering::SeqCst);
    }

    /// Sets `earliest` to what `expire` found; the table's lock is held.
    fn set_earliest(&self, earliest: Option<Instant>) {
        self.earliest.store(earliest.map_or(NO_DEADLINE, |earliest| self.nanos(earliest)), Ordering::SeqCst);
    }

    /// `at` as nanoseconds after `epoch`, kept below `NO_DEADLINE`, which is 584 years.
    fn nanos(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_nanos()).unwrap_or(NO_DEADLINE - 1).min(NO_DEADLINE - 1)
    }
}

/// The connections of one shard that wait for bytes, each in a slot whose index, with its shard and its generation,
/// makes its `epoll` token (`token`).
struct Parked {
    slots: Vec<Slot>,
    free: Vec<usize>,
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

/// A bound listener, and the layer that it puts under its connections.
struct Listening {
    listener: TcpListener,
    secure: Option<Box<dyn Secure>>,
}

/// Where the server listens: an address such as `0.0.0.0:8080`, in cleartext or under a secure layer such as TLS.
pub struct Listen {
    address: String,
    secure: Option<Box<dyn Secure>>,
}

impl Listen {
    /// Cleartext at `address`, such as `0.0.0.0:8080`; port 0 picks a free one, which `Server::addresses` tells.
    pub fn plain(address: &str) -> Listen {
        Listen { address: String::from(address), secure: None }
    }

    /// Under `secure` at `address`, such as `keratine_tls::Tls` at `0.0.0.0:8443`.
    pub fn tls<S: Secure + 'static>(address: &str, secure: S) -> Listen {
        Listen { address: String::from(address), secure: Some(Box::new(secure)) }
    }
}

/// The bytes of request bodies that the server holds, from each one's head until its response has been written, against
/// `max_buffered_bytes` (#63). HTTP/1.1 connections hold theirs in a `Held`, and HTTP/2 connections through `kera_h2`'s
/// `Room`, which this is.
///
/// It keeps the buffers of HTTP/2 uploads' pieces for the next piece too, whichever connection or worker that is for. Each
/// was allocated by the worker that read it and freed by the one whose sink took it before, and Rattle's heaps, one a
/// thread, keep what another thread has freed until their own thread asks for that size again, so every worker's heap came
/// to hold pages for a window of its own (#199).
pub(crate) struct Budget {
    held: AtomicUsize,
    limit: usize,
    buffers: Mutex<Vec<Vec<u8>>>,
}

/// What a buffer that the `Budget` keeps has memory for, which is a piece of an upload's body.
const BUFFER_BYTES: usize = 64 * 1024;

/// The most buffers that the `Budget` keeps while nothing uses them: this share of its limit, and no more than 64 MiB. It
/// comes to hold as many only once so many were in use at one time.
const BUFFERS_SHARE: usize = 8;
const MAX_BUFFERS: usize = 1024;

impl Budget {
    fn new(limit: usize) -> Budget {
        Budget { held: AtomicUsize::new(0), limit, buffers: Mutex::new(Vec::new()) }
    }

    /// Takes `bytes` more if they fit under the limit; `false`, and nothing taken, if they don't.
    fn hold(&self, bytes: usize) -> bool {
        self.hold_within(bytes, self.limit)
    }

    /// Takes `bytes` more if all that is held then fits under `limit`.
    fn hold_within(&self, bytes: usize, limit: usize) -> bool {
        let mut seen = self.held.load(Ordering::SeqCst);
        loop {
            let Some(next) = seen.checked_add(bytes).filter(|&next| next <= limit) else { return false };
            match self.held.compare_exchange(seen, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(found) => seen = found,
            }
        }
    }

    /// Gives back `bytes` that `hold` took.
    fn release(&self, bytes: usize) {
        let mut seen = self.held.load(Ordering::SeqCst);
        loop {
            match self.held.compare_exchange(seen, seen.saturating_sub(bytes), Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return,
                Err(found) => seen = found,
            }
        }
    }

    /// How many buffers wait for the next piece.
    #[cfg(test)]
    pub(crate) fn kept_buffers(&self) -> usize {
        self.buffers.lock().unwrap().len()
    }

    /// The bytes held now.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }
}

impl kera_h2::Room for Budget {
    fn take(&self, bytes: usize) -> bool {
        self.hold(bytes)
    }

    /// For the windows of uploads that grow: no more than half of the limit is held once it is taken, so that fast uploads
    /// leave the other half to the requests that would be refused without room.
    fn take_spare(&self, bytes: usize) -> bool {
        self.hold_within(bytes, self.limit / 2)
    }

    fn give(&self, bytes: usize) {
        self.release(bytes);
    }

    fn buffer(&self, bytes: usize) -> Vec<u8> {
        if bytes > BUFFER_BYTES {
            return Vec::with_capacity(bytes);
        }
        let kept = self.buffers.lock().unwrap().pop();
        kept.unwrap_or_else(|| Vec::with_capacity(BUFFER_BYTES))
    }

    fn take_back(&self, mut buffer: Vec<u8>) {
        if buffer.capacity() != BUFFER_BYTES {
            return;
        }
        buffer.clear();
        let mut buffers = self.buffers.lock().unwrap();
        if buffers.len() < (self.limit / BUFFERS_SHARE / BUFFER_BYTES).min(MAX_BUFFERS) {
            buffers.push(buffer);
            return;
        }
        // Freed without the lock.
        drop(buffers);
    }
}

/// What one HTTP/1.1 connection holds of the `Budget` for the body of its request, given back when it is dropped.
struct Held {
    budget: Arc<Budget>,
    count: usize,
}

impl Held {
    fn new(budget: &Arc<Budget>) -> Held {
        Held { budget: budget.clone(), count: 0 }
    }

    /// Holds `count` bytes in all, taking what more it needs; `false`, holding what it did, if they don't fit.
    fn grow_to(&mut self, count: usize) -> bool {
        if count <= self.count {
            return true;
        }
        if !self.budget.hold(count - self.count) {
            return false;
        }
        self.count = count;
        true
    }

    fn release(&mut self) {
        if self.count > 0 {
            self.budget.release(self.count);
            self.count = 0;
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}

/// The sockets of the open connections, by descriptor: `stop` waits until there are none, and shuts those that are
/// left at its deadline. A connection is counted from its accept until it closes, over both protocols; one that has sent
/// its last bytes and only lingers is still counted, but `stop` doesn't wait for it.
///
/// A descriptor is here only while the `Tracked` that put it here lives, and each `Tracked` lives in the struct that
/// owns its socket and is dropped no later than the socket is closed, so a number here never names a descriptor that
/// has been closed and given out again, which `stop` would shut in its place.
///
/// It is also what `max_connections` counts: the poller asks `has_room` before each accept, and a connection that closes
/// while the server is at the limit raises `room`, which wakes the poller to accept again.
pub(crate) struct Open {
    sockets: Mutex<Sockets>,
    limit: usize,
    /// Raised when a connection closes while the poller waits for room; the poller clears it.
    room: Signal,
}

struct Sockets {
    /// Whether each descriptor is a counted connection's.
    is_open: Vec<bool>,
    count: usize,
    /// How many of `count` have sent their last bytes and only drop what their clients still send.
    lingering: usize,
    /// Whether the poller found no room and waits for a connection to close.
    is_full: bool,
}

/// A connection's place in `Open`, given up when it is dropped.
pub(crate) struct Tracked {
    open: Arc<Open>,
    index: Option<usize>,
    is_lingering: bool,
}

impl Tracked {
    /// Its connection has sent its last bytes and only lingers: `stop` no longer waits for it.
    pub(crate) fn linger(&mut self) {
        if self.index.is_some() && !self.is_lingering {
            self.is_lingering = true;
            self.open.sockets.lock().unwrap().lingering += 1;
        }
    }
}

impl Open {
    fn new(limit: usize) -> io::Result<Open> {
        let sockets = Mutex::new(Sockets { is_open: Vec::new(), count: 0, lingering: 0, is_full: false });
        Ok(Open { sockets, limit, room: Signal::new()? })
    }

    /// Whether another connection may be accepted under `max_connections`; if not, a connection that closes will
    /// raise `room`.
    fn has_room(&self) -> bool {
        let mut sockets = self.sockets.lock().unwrap();
        let has_room = sockets.count < self.limit;
        sockets.is_full = !has_room;
        has_room
    }

    fn track(open: &Arc<Open>, fd: RawFd) -> Tracked {
        let mut index = None;
        if let Ok(at) = usize::try_from(fd) {
            let mut guard = open.sockets.lock().unwrap();
            let sockets = &mut *guard;
            if sockets.is_open.len() <= at {
                sockets.is_open.resize(at + 1, false);
            }
            if let Some(slot) = sockets.is_open.get_mut(at) {
                if !*slot {
                    *slot = true;
                    sockets.count += 1;
                    index = Some(at);
                }
            }
        }
        Tracked { open: open.clone(), index, is_lingering: false }
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.sockets.lock().unwrap().count
    }

    /// The connections that `stop` waits for: those open but for the ones that only linger.
    fn awaited(&self) -> usize {
        self.sockets.lock().unwrap().awaited()
    }

    /// Shuts both sides of every counted connection's socket, with no close_notify, so that its client sees the cut;
    /// the threads that hold them close them when they next look. Gives how many there were that didn't only linger.
    fn cut_all(&self) -> usize {
        const SHUT_RDWR: u32 = 2;
        let sockets = self.sockets.lock().unwrap();
        for (fd, &is_open) in sockets.is_open.iter().enumerate() {
            if is_open {
                if let Ok(fd) = u32::try_from(fd) {
                    let _ = linux::shutdown(fd, SHUT_RDWR);
                }
            }
        }
        sockets.awaited()
    }
}

impl Sockets {
    fn awaited(&self) -> usize {
        self.count.saturating_sub(self.lingering)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if let Some(at) = self.index {
            let mut guard = self.open.sockets.lock().unwrap();
            let sockets = &mut *guard;
            if let Some(slot) = sockets.is_open.get_mut(at) {
                if *slot {
                    *slot = false;
                    sockets.count = sockets.count.saturating_sub(1);
                    if self.is_lingering {
                        sockets.lingering = sockets.lingering.saturating_sub(1);
                    }
                }
            }
            if sockets.is_full && sockets.count < self.open.limit {
                sockets.is_full = false;
                self.open.room.raise();
            }
        }
    }
}

pub(crate) struct Conn {
    /// First, so that it is dropped before `link` closes the socket.
    tracked: Tracked,
    link: Link,
    peer: SocketAddr,
    /// The shard that it is parked in, always the same.
    shard: usize,
    inbox: Inbox,
    phase: Phase,
    /// When the head or the body now arriving has to be in, or the response being sent has to have moved.
    deadline: Instant,
    /// Its time ran out with bytes in its socket that no worker had read, and `deadline` came to be `body_timeout` later:
    /// once for each part of a request, so that a client can't have more time for ever (#201).
    is_unread_late: bool,
    /// When the server began to wait for the request now arriving, for observers of one that it refuses.
    started: Instant,
    /// Whether its socket is in the `epoll` set yet.
    is_watched: bool,
    /// Until its first request: the first bytes, which may be HTTP/2's preface.
    opening: Option<Vec<u8>>,
    /// From an answer until the first byte of the next request, which gives its head `head_timeout` (#132).
    is_idle: bool,
    /// Until the server has seen its secure layer's handshake end.
    awaits_handshake: bool,
    /// What it holds of the server's `Budget` for the body of the request now arriving or in hand.
    held: Held,
    /// Whether the request now arriving or in hand is a HEAD, whose answer has no body, a refusal among them (#134).
    is_head: bool,
    /// What makes the body of the response being sent, if it is made as it is sent and hasn't ended.
    flow: Option<Flow>,
    /// Whether that body goes in chunks; to an HTTP/1.0 client it goes as it is.
    is_chunked: bool,
    /// Whether the request in hand was answered before its body had come, so that the rest of it is dropped after the answer.
    is_unread: bool,
}

impl Conn {
    /// Gives the client `wait` from now for the next part of what it sends.
    fn give(&mut self, wait: Duration) {
        self.deadline = time_after(Instant::now(), wait);
        self.is_unread_late = false;
    }

    /// Whether the client has sent bytes that wait in the socket for a worker to read them. While the layer's own bytes wait
    /// for the client, or its sink isn't ready, nothing is read, and no worker is waited for.
    fn waits_for_worker(&self) -> bool {
        let is_reading = match &self.phase {
            Phase::Head | Phase::Body(..) | Phase::Lingering(_) => true,
            Phase::Upload(upload) => !upload.is_held,
            // The wait is the handler's own, and what the client has sent after the request waits for its answer.
            Phase::Answer(..) | Phase::Quiet(_) | Phase::Later(_) => false,
        };
        is_reading && !self.link.owes() && has_unread(self.link.stream.as_raw_fd())
    }
}

enum Phase {
    Head,
    /// A handler has begun on the head, and its sink takes the body as it comes.
    Upload(Box<Receiving>),
    /// The head has been read; a chunked body gathers its chunks here. With the request, if its filters of the head alone have
    /// run already (#234).
    Body(Head, Vec<u8>, Option<Box<Halfway>>),
    /// A response that the socket hasn't taken whole, and whether the connection is kept after it. Nothing is read until
    /// it has gone, so the requests that the client sent ahead wait for it.
    Answer(Outgoing, bool, Slow),
    /// Everything that the response's source has given has gone, and it has nothing for now; whether the connection is kept
    /// after it. Nothing is read, and a client that ends its side is taken to have gone.
    Quiet(bool),
    /// The request in hand has an async handler, whose future isn't ready (#205). Nothing is read, and a client that ends its
    /// side is taken to have gone, as Go's `net/http` takes it.
    Later(Box<Deferred>),
    /// The request, or what came for the secure layer, was refused, and the server's side is shut: what still comes is
    /// read and dropped, until the client closes, says nothing for `LINGER_MILLIS`, or this comes.
    Lingering(Instant),
}

/// A request whose async handler's future isn't ready.
struct Deferred {
    later: Box<Later>,
    keep_alive: bool,
    is_http10: bool,
}

/// A request whose body goes to a sink (`App::upload`).
struct Receiving {
    taking: Box<Taking>,
    framing: Framing,
    /// The bytes that a chunked body may still have.
    room: u64,
    /// The sink isn't ready for more, and nothing is read until it wakes the connection.
    is_held: bool,
    keep_alive: bool,
    is_http10: bool,
}

/// Where a body that is taken as it comes stands.
#[derive(Clone, Copy)]
enum Framing {
    /// So many bytes of `Content-Length` are left.
    Length(u64),
    /// A chunk's size line comes next.
    Line,
    /// So many bytes of a chunk's data are left.
    Data(usize),
    /// The CR LF after a chunk's data comes next.
    Gap,
    Whole,
}

/// What of a body has come.
enum Part {
    Piece(Vec<u8>),
    End,
    Nothing,
    /// It goes past its limit, or isn't framed as HTTP/1.1 says.
    Refused(Status),
}

impl Receiving {
    /// Takes what has come of the body out of the inbox, as one piece however many chunks it came in.
    fn next_part(&mut self, inbox: &mut Inbox) -> Part {
        let mut piece: Vec<u8> = Vec::new();
        loop {
            match self.framing {
                Framing::Length(0) => self.framing = Framing::Whole,
                Framing::Length(left) => {
                    let count = usize::try_from(left).unwrap_or(usize::MAX).min(inbox.len());
                    self.framing = Framing::Length(left - count as u64);
                    piece = inbox.take(count).unwrap_or_default();
                    break;
                }
                Framing::Line => match inbox.take_chunk_line() {
                    ChunkStart::Size(size) => {
                        if size as u64 > self.room {
                            return Part::Refused(Status::PAYLOAD_TOO_LARGE);
                        }
                        self.room -= size as u64;
                        self.framing = Framing::Data(size);
                    }
                    ChunkStart::End => self.framing = Framing::Whole,
                    ChunkStart::Waits => break,
                    ChunkStart::Invalid => return Part::Refused(Status::BAD_REQUEST),
                },
                Framing::Data(left) => {
                    let count = left.min(inbox.len());
                    if count == 0 {
                        break;
                    }
                    let data = inbox.take(count).unwrap_or_default();
                    if piece.is_empty() {
                        piece = data;
                    } else {
                        piece.extend_from_slice(&data);
                    }
                    self.framing = if count == left { Framing::Gap } else { Framing::Data(left - count) };
                }
                Framing::Gap => match inbox.take_chunk_end() {
                    Some(true) => self.framing = Framing::Line,
                    Some(false) => return Part::Refused(Status::BAD_REQUEST),
                    None => break,
                },
                Framing::Whole => break,
            }
        }
        if !piece.is_empty() {
            return Part::Piece(piece);
        }
        if matches!(self.framing, Framing::Whole) { Part::End } else { Part::Nothing }
    }

    /// Drops what has come of a body that no one takes, and gives whether that was the rest of it.
    fn skip(&mut self, inbox: &mut Inbox) -> bool {
        loop {
            match self.next_part(inbox) {
                Part::Piece(_) => {}
                Part::End => return true,
                Part::Nothing | Part::Refused(_) => return false,
            }
        }
    }
}

/// A parked response's place among those that wait, and how fast its client takes it.
struct Slow {
    waiter: Waiter,
    since: Instant,
    /// The bytes that the socket took since it was first parked.
    moved: usize,
}

/// A running server. `join` waits for it, `stop` ends it, `stop_after` drains and then ends it, and `stop_on` ends it
/// when SIGTERM or SIGINT comes.
pub struct Server {
    addresses: Vec<SocketAddr>,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

/// What `stop` did.
#[derive(Clone, Copy, Debug)]
pub struct Stopped {
    /// From the call, or from the signal, until the server stopped, `stop_on`'s drain included.
    pub took: Duration,
    /// The connections still open when `stop_timeout` ran out, which were cut then: a response being written stops
    /// short, and a request whose handler still runs gets none.
    pub cut: usize,
    /// The signal that `stop_on` stopped on; `None` from `stop`, or if waiting for one failed.
    pub signal: Option<std::signal::Signal>,
}

/// The time `wait` after `from`, for every deadline that a program's configuration sets. A sum past what an `Instant`
/// holds, as with `Duration::MAX`, gives a time too far off to come, where `+` would panic and end the process (#137).
pub(crate) fn time_after(from: Instant, wait: Duration) -> Instant {
    from.checked_add(wait).or_else(|| from.checked_add(Duration::from_secs(FAR_OFF_SECONDS))).unwrap_or(from)
}

fn listener_token(index: usize) -> u64 {
    FIRST_LISTENER - index as u64
}

/// A parked connection's token: its slot's generation, its shard and its slot's index.
fn token(generation: u32, shard: usize, index: usize) -> u64 {
    (u64::from(generation) << 32) | (((shard & 0xff) as u64) << 24) | (index & 0xff_ffff) as u64
}

fn shard_of(token: u64) -> usize {
    ((token >> 24) & 0xff) as usize
}

fn index_of(token: u64) -> usize {
    (token & 0xff_ffff) as usize
}

/// The default of `ServerConfig::workers`: four for each processor that the process may use, so that handlers that
/// wait, such as on a database, leave the processors work to do (#59); 32 if Linux doesn't say.
/// The processors are those that its threads may run on, no more than its control group's CPU quota allows (#67).
pub(crate) fn default_workers() -> usize {
    match kera_cgroup::available_parallelism() {
        Ok(cores) => cores.get().saturating_mul(WORKERS_PER_CORE).clamp(MIN_WORKERS, MAX_DEFAULT_WORKERS),
        Err(_) => 32,
    }
}

/// `max_connections`' default: the descriptors that `ulimit -n` allows, less a quarter of them, at most 1,024, which
/// stay for the program's files, its database's connections and the server's own `epoll` sets; no limit if Linux
/// doesn't say, or allows any number.
/// It follows the soft limit, which Rattle's std can't raise to the hard one as Go does at startup, so `start` says so
/// when the soft one holds it lower (#79).
pub(crate) fn default_max_connections() -> usize {
    match descriptor_limits() {
        Some((soft, _)) => connections_under(soft),
        None => usize::MAX,
    }
}

/// The soft and the hard limits on descriptors, `RLIMIT_NOFILE`, with `u64::MAX` for none; `None` if Linux doesn't say.
/// std's `prlimit64` only reads a limit: its precondition wants the new limit's pointer to be 0.
pub(crate) fn descriptor_limits() -> Option<(u64, u64)> {
    const RLIMIT_NOFILE: u32 = 7;
    let mut limits = [0u8; 16];
    if linux::prlimit64(0, RLIMIT_NOFILE, 0, &mut limits) != 0 {
        return None;
    }
    let mut soft = [0u8; 8];
    soft.copy_from_slice(&limits[..8]);
    let mut hard = [0u8; 8];
    hard.copy_from_slice(&limits[8..]);
    Some((u64::from_le_bytes(soft), u64::from_le_bytes(hard)))
}

/// `max_connections`' default under a limit of `descriptors`: a quarter less, at most 1,024 less; none for no limit.
pub(crate) fn connections_under(descriptors: u64) -> usize {
    if descriptors == u64::MAX {
        return usize::MAX;
    }
    let kept = (descriptors / 4).min(MAX_KEPT_DESCRIPTORS);
    usize::try_from(descriptors - kept).unwrap_or(usize::MAX).max(1)
}

/// What `start` logs when the soft limit on descriptors, and not the program, holds the connections below what the hard
/// limit would allow: `None` when the two limits are the same, or `max_connections` is already below the soft one's
/// default.
pub(crate) fn soft_limit_note(soft: u64, hard: u64, max_connections: usize) -> Option<String> {
    if soft >= hard || max_connections < connections_under(soft) {
        return None;
    }
    // Linux keeps the hard limit at `/proc/sys/fs/nr_open` or below, so it is a number.
    Some(format!(
        "keratine: the soft limit of {} descriptors holds max_connections' default at {}, where the hard limit of {} would allow {}; \
         `ulimit -n {}` before the server starts, or LimitNOFILE= in its systemd unit, raises it",
        soft,
        connections_under(soft),
        hard,
        connections_under(hard),
        hard
    ))
}

/// `max_buffered_bytes`' default: a quarter of the memory that the process may use, the smaller of its control group's
/// limit (`memory.max`, or v1's `memory.limit_in_bytes`) and the machine's `MemTotal`; 1 GiB if neither can be read.
pub(crate) fn default_max_buffered_bytes() -> usize {
    let group = kera_cgroup::memory_limit();
    let machine = std::fs::read_to_string("/proc/meminfo").ok().and_then(|text| mem_total(&text));
    buffered_bytes_for(group, machine)
}

/// `max_buffered_bytes`' default for a control group's limit and a machine's memory, in bytes, either unknown.
pub(crate) fn buffered_bytes_for(group: Option<u64>, machine: Option<u64>) -> usize {
    let memory = match (group, machine) {
        (Some(group), Some(machine)) => group.min(machine),
        (Some(memory), None) | (None, Some(memory)) => memory,
        (None, None) => return BUFFERED_BYTES_UNKNOWN,
    };
    usize::try_from(memory / 4).unwrap_or(usize::MAX).max(1)
}

/// What `start` logs of the bytes of request bodies that it holds at most, `max_buffered_bytes` or `max_body_bytes` if
/// that is more, so that the default that the memory chose shows in every program's log, as the workers do (#80).
pub(crate) fn buffered_note(limit: usize) -> String {
    format!("keratine: request bodies held to {} bytes ({} MiB) at once", limit, limit >> 20)
}

/// What `start` logs of the bytes that the responses waiting for their clients hold at most, `max_unsent_bytes` (#122).
pub(crate) fn unsent_note(limit: usize) -> String {
    format!("keratine: responses that wait for slow clients held to {} bytes ({} MiB) at once", limit, limit >> 20)
}

/// What `start` logs of each listener, once it is bound, so that port 0's real port shows in every program's log (#169).
fn listening_note(address: SocketAddr, is_secure: bool) -> String {
    format!("keratine: listening on {}://{}", if is_secure { "https" } else { "http" }, address)
}

/// Binds `address`; the error names it, which std's doesn't, and keeps its kind, such as `AddrInUse` (#169).
fn bind(address: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address).map_err(|error| io::Error::new(error.kind(), format!("cannot listen on {}: {}", address, error)))
}

/// The bytes that `/proc/meminfo`'s `MemTotal` line gives, in kB there.
pub(crate) fn mem_total(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let number = line.trim_start_matches("MemTotal:").trim().trim_end_matches("kB").trim();
    number.parse::<u64>().ok()?.checked_mul(1024)
}

/// How many shards `workers` workers wait in: one for each processor that the process may use, as `default_workers`
/// counts them, but at least `WORKERS_PER_SHARD` workers in each, so that a handler that waits leaves its shard's
/// other connections workers to be read by (#59).
fn shard_count(workers: usize) -> usize {
    shards_for(workers, kera_cgroup::available_parallelism().map(|cores| cores.get()).unwrap_or(1))
}

/// `shard_count` on `processors` processors.
pub(crate) fn shards_for(workers: usize, processors: usize) -> usize {
    let by_workers = (workers / WORKERS_PER_SHARD).max(1);
    processors.min(by_workers).clamp(1, MAX_SHARDS)
}

pub(crate) fn start(app: App, listens: Vec<Listen>) -> io::Result<Server> {
    if listens.is_empty() || listens.len() > MAX_LISTENERS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a server listens on 1 to 16 addresses"));
    }
    // The application protocols, for ALPN, in the server's order; a layer may offer fewer.
    let protocols: Vec<&[u8]> = vec![&b"h2"[..], &b"http/1.1"[..]];
    let mut listens = listens;
    // Every layer starts before any port is open, so that a mistake in one stops the server before it listens.
    for listen in listens.iter_mut() {
        if let Some(secure) = listen.secure.as_mut() {
            secure.start(&protocols)?;
        }
    }
    let accepting = Poll::new()?;
    let config = app.server_config();
    let open = Arc::new(Open::new(config.max_connections.max(1))?);
    accepting.add(open.room.fd(), Interest::Always, ROOM)?;
    let held = Signal::new()?;
    accepting.add(held.fd(), Interest::Always, HELD)?;
    // One body of the largest size always fits when no other is held, and so does one in pieces if a route takes any.
    let least = config.max_body_bytes.max(if app.has_pieces() { PIECE_ROOM } else { 0 });
    let budget = Arc::new(Budget::new(config.max_buffered_bytes.max(least)));
    // The poller owns the listeners, and drops them, which closes the ports, as soon as the server begins to stop.
    let mut listeners = Vec::with_capacity(listens.len());
    let mut addresses = Vec::with_capacity(listens.len());
    let mut notes = Vec::with_capacity(listens.len());
    for (index, listen) in listens.into_iter().enumerate() {
        let listener = bind(&listen.address)?;
        let address = listener.local_addr()?;
        addresses.push(address);
        notes.push(listening_note(address, listen.secure.is_some()));
        listener.set_nonblocking(true)?;
        probe_quiet(listener.as_raw_fd(), unacknowledged_millis(app.server_config().write_timeout));
        accepting.add(listener.as_raw_fd(), Interest::Always, listener_token(index))?;
        listeners.push(Listening { listener, secure: listen.secure });
    }
    // Once raised, each stays readable: `stop` wakes the poller, which then pauses it, and `quit` every thread.
    let stop = Signal::new()?;
    accepting.add(stop.fd(), Interest::Always, STOP)?;
    let quit = Signal::new()?;
    accepting.add(quit.fd(), Interest::Always, QUIT)?;
    let jobs_signal = Signal::new()?;
    jobs_signal.raise();
    let count = app.server_config().workers.max(1);
    let per_connection = connection_limit(app.server_config().workers_per_connection, count);
    let mut shards = Vec::new();
    for _ in 0..shard_count(count) {
        let waiting = Poll::new()?;
        waiting.add(quit.fd(), Interest::Always, QUIT)?;
        waiting.add(jobs_signal.fd(), Interest::Paused, JOBS)?;
        let nudge = Signal::new()?;
        nudge.raise();
        waiting.add(nudge.fd(), Interest::Paused, NUDGE)?;
        shards.push(Shard::new(waiting, nudge));
    }
    let shard_total = shards.len();
    let unsent = Arc::new(Unsent::new(app.server_config().max_unsent_bytes));
    let shared = Arc::new(Shared {
        this: OnceLock::new(),
        app,
        accepting,
        shards,
        draining: AtomicBool::new(false),
        stop,
        stopping: AtomicBool::new(false),
        quit,
        quitting: AtomicBool::new(false),
        open,
        jobs: Mutex::new(Ring { turns: VecDeque::new(), is_armed: false, next_shard: 0 }),
        jobs_signal,
        has_jobs: AtomicBool::new(false),
        stuck: AtomicUsize::new(0),
        is_watching: AtomicBool::new(false),
        held,
        per_connection,
        budget,
        unsent,
        queued: AtomicUsize::new(0),
        unread: AtomicUsize::new(0),
        turned_away: AtomicUsize::new(0),
        h2s: Mutex::new(Vec::new()),
        quiet: Quiet::new(),
        #[cfg(test)]
        window: Window::new(),
        #[cfg(test)]
        wakes: AtomicUsize::new(0),
    });
    let _ = shared.this.set(Arc::downgrade(&shared));
    let mut server = Server { addresses, shared, threads: Vec::with_capacity(count + 1) };
    info!(server.shared.app.logs().server, "keratine: {} workers in {} {}", count, shard_total, if shard_total == 1 { "shard" } else { "shards" });
    info!(server.shared.app.logs().server, "{}", buffered_note(server.shared.budget.limit));
    info!(server.shared.app.logs().server, "{}", unsent_note(server.shared.unsent.limit()));
    // Rattle's std can't raise the soft limit on descriptors to the hard one, as Go and the JVM do, so it says how (#79).
    if let Some((soft, hard)) = descriptor_limits() {
        if let Some(note) = soft_limit_note(soft, hard, server.shared.app.server_config().max_connections) {
            warn!(server.shared.app.logs().server, "{}", note);
        }
    }
    // Last of the startup lines, where a person looks for them, and before the poller, so that no request is logged first.
    for note in &notes {
        info!(server.shared.app.logs().server, "{}", note);
    }
    // Named, so that a log's `%thread` tells the poller from the workers.
    let poller = server.shared.clone();
    let mut spawned = thread::Builder::new().name(String::from("keratine-poller")).spawn(move || poll_loop(&poller, listeners));
    for i in 0..count {
        match spawned {
            Ok(thread) => server.threads.push(thread),
            Err(_) => break,
        }
        let mine = server.shared.clone();
        // Each shard gets its share of the workers, the first ones one more when they don't divide evenly.
        let shard = i % shard_total;
        spawned = thread::Builder::new().name(format!("keratine-worker-{}", i + 1)).spawn(move || work(&mine, shard));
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
    /// The port of the first address that it listens on.
    pub fn port(&self) -> u16 {
        self.address().port()
    }

    /// The first address that it listens on.
    pub fn address(&self) -> SocketAddr {
        match self.addresses.first() {
            Some(address) => *address,
            None => SocketAddr::from(([0, 0, 0, 0], 0)),
        }
    }

    /// Every address that it listens on, in the order that `App::serve` was given them.
    pub fn addresses(&self) -> &[SocketAddr] {
        &self.addresses
    }

    /// Waits until the server stops, which for most programs is forever.
    pub fn join(self) {
        for thread in self.threads {
            let _ = thread.join();
        }
    }

    /// Stops the server, within `stop_timeout`.
    ///
    /// It closes the listeners, so a new connection is refused, and the connections that wait for a request; a request
    /// whose head has come is served, with `Connection: close`, and an HTTP/2 connection says GOAWAY and answers the
    /// streams it has. Once those are done, or when `stop_timeout` runs out, the connections left are cut and the
    /// threads end; a thread still in a handler then is left to the process's end.
    pub fn stop(self) -> Stopped {
        let now = Instant::now();
        self.stop_watching(now, now, None)
    }

    /// Waits for SIGTERM or SIGINT, which `shutdown` took, drains for `drain_after_signal`, and then stops as `stop`
    /// does. A second signal while it drains ends the drain and stops at once; one while it stops ends the process at
    /// once, with the status 128 + the signal's number that a shell gives a process the signal killed.
    pub fn stop_on(self, shutdown: Shutdown) -> Stopped {
        let signal = match shutdown.wait() {
            Ok(signal) => Some(signal),
            Err(error) => {
                error!(self.shared.app.logs().server, "keratine: waiting for a signal failed, so the server stops: {}", error);
                None
            }
        };
        let came = Instant::now();
        let config = self.shared.app.server_config();
        // A server whose wait failed has no signal to drain for, and stops at once.
        let drain = if signal.is_some() { config.drain_after_signal } else { Duration::ZERO };
        if let Some(signal) = signal {
            let within = config.stop_timeout.as_millis();
            if drain.is_zero() {
                info!(self.shared.app.logs().server, "keratine: {} came; stopping within {} ms", shutdown::name(signal), within);
            } else {
                let name = shutdown::name(signal);
                info!(self.shared.app.logs().server, "keratine: {} came; draining for {} ms, then stopping within {} ms", name, drain.as_millis(), within);
            }
        }
        let watch = shutdown::Watch::new(&shutdown);
        let mut stopped = self.drain_then_stop(came, drain, watch.as_ref());
        stopped.signal = signal;
        stopped
    }

    /// `stop_on` once a signal has come at `came`: drains for `drain`, unless another signal comes first, then stops.
    fn drain_then_stop(self, came: Instant, drain: Duration, watch: Option<&shutdown::Watch>) -> Stopped {
        if drain.is_zero() {
            return self.stop_watching(came, came, watch);
        }
        begin_draining(&self.shared);
        let until = time_after(came, drain);
        let mut stopping_from = until;
        loop {
            let now = Instant::now();
            if now >= until {
                break;
            }
            let wait = until.saturating_duration_since(now);
            let Some(watch) = watch else {
                thread::sleep(wait);
                continue;
            };
            match watch.wait_for(wait) {
                None => {}
                Some(Ok(again)) => {
                    let within = self.shared.app.server_config().stop_timeout.as_millis();
                    info!(self.shared.app.logs().server, "keratine: {} came again while draining; stopping within {} ms", shutdown::name(again), within);
                    stopping_from = Instant::now();
                    break;
                }
                Some(Err(error)) => {
                    error!(self.shared.app.logs().server, "keratine: waiting for a second signal failed, so the drain ends: {}", error);
                    stopping_from = Instant::now();
                    break;
                }
            }
        }
        self.stop_watching(came, stopping_from, watch)
    }

    /// What it shares with its threads, for tests that watch its limits.
    #[cfg(test)]
    pub(crate) fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// Drains for `drain`, then stops as `stop` does, with `stop_timeout` counted from the drain's end: what `stop_on`
    /// does after its signal, for a program that stops for a reason of its own, such as a deploy hook (#75).
    ///
    /// While it drains, the ports stay open and every connection is served, but each HTTP/1.1 response says
    /// `Connection: close` and each HTTP/2 connection gets a GOAWAY that names no last stream, and `App::draining`
    /// reads true, so that a readiness route can answer 503. A zero `drain` stops at once, as `stop` does.
    /// It takes the server, so there is no second call; it watches no signal, so SIGTERM and SIGINT, if `Shutdown`
    /// took them, wait unread until the process ends, and the drain runs its whole length.
    pub fn stop_after(self, drain: Duration) -> Stopped {
        if !drain.is_zero() {
            let within = self.shared.app.server_config().stop_timeout.as_millis();
            info!(self.shared.app.logs().server, "keratine: draining for {} ms, then stopping within {} ms", drain.as_millis(), within);
        }
        self.drain_then_stop(Instant::now(), drain, None)
    }

    /// Stops, with `stop_timeout` counted from `started` and `took` from `began`.
    fn stop_watching(self, began: Instant, started: Instant, watch: Option<&shutdown::Watch>) -> Stopped {
        let Server { shared, threads, .. } = self;
        shared.app.draining().begin();
        let deadline = time_after(started, shared.app.server_config().stop_timeout);
        shared.stopping.store(true, Ordering::SeqCst);
        shared.stop.raise();
        while shared.open.awaited() > 0 && Instant::now() < deadline {
            rest(watch, deadline);
        }
        let cut = shared.open.cut_all();
        if cut > 0 {
            let after = shared.app.server_config().stop_timeout.as_millis();
            warn!(shared.app.logs().server, "keratine: stop_timeout ran out after {} ms, and cut the connections still open: {}", after, cut);
        }
        shared.quitting.store(true, Ordering::SeqCst);
        shared.quit.raise();
        while threads.iter().any(|thread| !thread.is_finished()) && Instant::now() < deadline {
            rest(watch, deadline);
        }
        // A thread still in a handler is let go, and ends with the process.
        for thread in threads {
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
        // HTTP/2 requests that no worker began are refused, so that their clients may send them again.
        let left = mem::take(&mut shared.jobs.lock().unwrap().turns);
        drop(left);
        // The parked connections, which closes them, here and not on the poller, since a sink or a source goes with each.
        for shard in &shared.shards {
            let waiting = {
                let mut parked = shard.parked.lock().unwrap();
                parked.free.clear();
                shard.set_earliest(None);
                mem::take(&mut parked.slots)
            };
            drop(waiting);
        }
        let conns = mem::take(&mut *shared.h2s.lock().unwrap());
        h2::finish(&conns);
        // A sink undoes a part of a body as it is dropped, and a handler's future what it had begun, which the process's end
        // would cut short: a worker that had one in hand when its connection was cut gets a moment to be done with it.
        let until = time_after(Instant::now(), Duration::from_millis(LET_GO_MILLIS));
        while shared.app.unfinished() > 0 && Instant::now() < until {
            rest(watch, until);
        }
        Stopped { took: began.elapsed(), cut, signal: None }
    }
}

/// When `stop_on` or `stop_after` begins to drain: from now each HTTP/1.1 response says `Connection: close`, and each HTTP/2 connection
/// says the first GOAWAY of two, at once for those open now and with its first answer for those that open later;
/// the listeners stay open, and every connection is served as before.
fn begin_draining(shared: &Shared) {
    shared.draining.store(true, Ordering::SeqCst);
    shared.app.draining().begin();
    let conns = shared.h2s.lock().unwrap().clone();
    h2::go_away_soon_all(shared, &conns);
}

/// Waits a little, up to `deadline`, for the requests in hand; a second signal meanwhile ends the process.
fn rest(watch: Option<&shutdown::Watch>, deadline: Instant) {
    let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(STOP_LOOK_MILLIS));
    match watch {
        Some(watch) => watch.wait(wait),
        None => thread::sleep(wait),
    }
}

// ---- The poller

fn poll_loop(shared: &Shared, listeners: Vec<Listening>) {
    let config = shared.app.server_config();
    let mut listeners = listeners;
    let mut tokens = Vec::new();
    let mut resume_accepting: Option<Instant> = None;
    let mut last_sweep = Instant::now();
    let mut last_said = Instant::now();
    let mut last_quiet_look = Instant::now();
    let mut has_begun_stopping = false;
    // The shard that the next connection goes to: they take turns.
    let mut next_shard = 0usize;
    // Each shard's `woken` at the last look, to tell a stuck shard.
    let mut last_woken: Vec<u64> = shared.shards.iter().map(|shard| shard.woken.load(Ordering::SeqCst)).collect();
    // Whether the poller looks at the shards every `STUCK_LOOK_MILLIS`, which it does from a worker's `held` or a look
    // that finds a shard held until it has found none held for `LONGEST_WAIT_MILLIS` (#68).
    let mut is_looking = false;
    let mut last_held: Option<Instant> = None;
    let mut last_look = Instant::now();
    // Whether the listeners are watched, and whether they rest because the server is at `max_connections`.
    let mut is_listening = true;
    let mut is_full = false;
    while !shared.quitting.load(Ordering::SeqCst) {
        if !has_begun_stopping && shared.stopping.load(Ordering::SeqCst) {
            has_begun_stopping = true;
            // The ports close, so a new connection is refused, and the signal stops waking this thread.
            listeners = Vec::new();
            let _ = shared.accepting.change(shared.stop.fd(), Interest::Paused, STOP);
            begin_stopping(shared);
        }
        let now = Instant::now();
        let mut wait = Duration::from_millis(LONGEST_WAIT_MILLIS);
        if let Some(earliest) = earliest(shared) {
            wait = wait.min(earliest.saturating_duration_since(now));
        }
        if let Some(resume) = resume_accepting {
            wait = wait.min(resume.saturating_duration_since(now));
        }
        if is_looking {
            wait = wait.min(Duration::from_millis(STUCK_LOOK_MILLIS));
        }
        if let Err(error) = shared.accepting.wait(&mut tokens, wait, false) {
            error!(shared.app.logs().server, "keratine: epoll_wait failed: {}", error);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let mut has_failed = false;
        for (index, listening) in listeners.iter().enumerate() {
            if !is_listening || !tokens.contains(&listener_token(index)) {
                continue;
            }
            match accept_some(shared, config, listening, &mut next_shard) {
                Accepted::Waiting => {}
                Accepted::Failed => has_failed = true,
                Accepted::Full => is_full = true,
            }
        }
        if has_failed {
            resume_accepting = Some(Instant::now() + Duration::from_millis(ACCEPT_PAUSE_MILLIS));
        }
        if tokens.contains(&ROOM) {
            shared.open.room.clear();
        }
        // A shard's last waiting worker was taken: the looks begin now, not after the rest of a long sleep (#68).
        if tokens.contains(&HELD) {
            shared.held.clear();
            is_looking = true;
            last_held = Some(Instant::now());
        }
        // At `max_connections` the listeners rest until a connection closes, and the new ones wait in the backlog.
        if is_full && shared.open.has_room() {
            is_full = false;
        }
        let now = Instant::now();
        if resume_accepting.is_some_and(|resume| resume <= now) {
            resume_accepting = None;
        }
        let should_listen = resume_accepting.is_none() && !is_full;
        if should_listen != is_listening {
            is_listening = should_listen;
            listen_all(shared, &listeners, if should_listen { Interest::Always } else { Interest::Paused });
        }
        // Each shard's earliest deadline is read without its table's lock, which is taken only once one has come (#91).
        for shard in &shared.shards {
            if shard.is_due(now) {
                expire(shared, shard, now);
            }
        }
        #[cfg(test)]
        shared.wakes.fetch_add(1, Ordering::SeqCst);
        if now.saturating_duration_since(last_look) >= Duration::from_millis(STUCK_LOOK_MILLIS) {
            last_look = now;
            // Cleared before the shards are read, so that a worker that takes a shard's last place after this read
            // finds it cleared and raises `held`: of its taking and this read, one sees the other.
            shared.is_watching.store(false, Ordering::SeqCst);
            if look_for_stuck(shared, &mut last_woken) {
                last_held = Some(now);
            }
            // A busy server's shards are held now and then, so the looks go on for a while after the last, rather
            // than stop and be woken again (#68).
            is_looking = last_held.is_some_and(|held| now.saturating_duration_since(held) < Duration::from_millis(LONGEST_WAIT_MILLIS));
            if is_looking {
                shared.is_watching.store(true, Ordering::SeqCst);
            }
        }
        if now.saturating_duration_since(last_said) >= Duration::from_millis(SAY_CUT_MILLIS) {
            last_said = now;
            say_cut(shared);
            say_unread(shared, config);
        }
        if now.saturating_duration_since(last_quiet_look) >= Duration::from_millis(QUIET_LOOK_MILLIS) {
            last_quiet_look = now;
            shared.quiet.ring_overdue();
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
    // Quitting: `stop` closes the parked connections.
}

/// Marks each shard stuck whose workers are all out and none of whom has come back since the last look, and wakes a
/// worker of the shard with the most waiting to help it; unmarks the others. Says whether any shard's workers are all
/// out, so that the poller looks again soon.
fn look_for_stuck(shared: &Shared, last_woken: &mut [u64]) -> bool {
    let mut is_any_held = false;
    for (index, shard) in shared.shards.iter().enumerate() {
        let woken = shard.woken.load(Ordering::SeqCst);
        let is_held = shard.idle.load(Ordering::SeqCst) == 0;
        let Some(last) = last_woken.get_mut(index) else { continue };
        let is_stuck = is_held && woken == *last && shared.shards.len() > 1;
        *last = woken;
        is_any_held |= is_held;
        if shard.is_stuck.swap(is_stuck, Ordering::SeqCst) != is_stuck {
            if is_stuck {
                shared.stuck.fetch_add(1, Ordering::SeqCst);
            } else {
                shared.stuck.fetch_sub(1, Ordering::SeqCst);
            }
        }
        if is_stuck {
            let helper = shared.shards.iter().filter(|other| !other.is_stuck.load(Ordering::SeqCst)).max_by_key(|other| other.idle.load(Ordering::SeqCst));
            if let Some(helper) = helper.filter(|helper| helper.idle.load(Ordering::SeqCst) > 0) {
                let _ = helper.waiting.change(helper.nudge.fd(), Interest::Once, NUDGE);
            }
        }
    }
    is_any_held
}

/// Logs how many cuts were made for `max_unsent_bytes` since the last look, if any were: one line for all of them, since
/// they come in floods, and their observers and request log have taken them for answered. An HTTP/2 connection that was
/// closed is one cut, however many responses it had, as its bytes don't say.
fn say_cut(shared: &Shared) {
    #[cfg(test)]
    if shared.window.is_say_cut_off.load(Ordering::SeqCst) {
        return;
    }
    let count = shared.unsent.take_cut();
    if count > 0 {
        let limit = shared.unsent.limit();
        warn!(shared.app.logs().server, "keratine: cut {} {} that slow clients kept waiting, to hold them to max_unsent_bytes, {} bytes ({} MiB)", count, if count == 1 { "response or HTTP/2 connection" } else { "responses or HTTP/2 connections" }, limit, limit >> 20);
    }
}

/// Logs how many clients had sent bytes that no worker read in their time since the last look, and how many were turned
/// away: one line for all of them, since they come together and have one remedy (#201).
fn say_unread(shared: &Shared, config: &ServerConfig) {
    let unread = shared.unread.swap(0, Ordering::SeqCst);
    let turned_away = shared.turned_away.swap(0, Ordering::SeqCst);
    if unread == 0 && turned_away == 0 {
        return;
    }
    warn!(
        shared.app.logs().server,
        "keratine: no worker read what clients had sent before their time ran out: {} wait up to {} ms longer, and {} that had waited so long were answered 503 or closed; more `workers` than {} would handle more at once",
        unread,
        config.body_timeout.as_millis(),
        turned_away,
        config.workers.max(1)
    );
}

/// The earliest deadline of a parked connection, in any shard, read without the tables' locks.
fn earliest(shared: &Shared) -> Option<Instant> {
    shared.shards.iter().filter_map(|shard| shard.earliest()).min()
}

/// When the server begins to stop: the HTTP/1.1 connections that wait for a request are closed, those whose request
/// has begun to arrive with it, since none was handled, and the HTTP/2 connections say GOAWAY; a body that is
/// arriving, and the streams that a connection has, go on.
fn begin_stopping(shared: &Shared) {
    let mut idle = Vec::new();
    let mut endless = Vec::new();
    for shard in &shared.shards {
        let mut parked = shard.parked.lock().unwrap();
        let mut freed = Vec::new();
        for (index, slot) in parked.slots.iter_mut().enumerate() {
            let Some(Waiting::Http1(conn)) = slot.conn.as_ref() else { continue };
            if let Some(flow) = conn.flow.as_ref().filter(|flow| flow.is_endless && matches!(conn.phase, Phase::Quiet(_))) {
                endless.push(flow.bell.clone());
            }
            if matches!(conn.phase, Phase::Head) {
                if let Some(Waiting::Http1(conn)) = slot.conn.take() {
                    idle.push(conn);
                    freed.push(index);
                }
            }
        }
        parked.free.extend(freed);
    }
    // Without a word but close_notify, as an idle connection is closed.
    for mut conn in idle {
        conn.link.close();
    }
    // A worker ends each, as `Flow::pull` says once the server stops.
    for bell in endless {
        bell.tell(shared);
    }
    let conns = shared.h2s.lock().unwrap().clone();
    h2::go_away_all(shared, &conns);
}

/// Watches every listener for `interest`: when accept fails, they rest together.
fn listen_all(shared: &Shared, listeners: &[Listening], interest: Interest) {
    for (index, listening) in listeners.iter().enumerate() {
        let _ = shared.accepting.change(listening.listener.as_raw_fd(), interest, listener_token(index));
    }
}

/// How a turn of accepting at one listener ended.
enum Accepted {
    /// It took what waited, or a turn's worth.
    Waiting,
    /// Accept failed, as it does when the process is out of descriptors, and should rest.
    Failed,
    /// The server is at `max_connections`.
    Full,
}

/// Accepts the connections that are waiting at one listener, up to a turn's worth and `max_connections`.
fn accept_some(shared: &Shared, config: &ServerConfig, listening: &Listening, next_shard: &mut usize) -> Accepted {
    let unacknowledged = unacknowledged_millis(config.write_timeout);
    for _ in 0..ACCEPTS_PER_TURN {
        if !shared.open.has_room() {
            return Accepted::Full;
        }
        match listening.listener.accept() {
            Ok((stream, peer)) => {
                if stream.set_nonblocking(true).is_err() {
                    continue;
                }
                let _ = stream.set_nodelay(true);
                if let Some(millis) = unacknowledged {
                    acknowledge_within(stream.as_raw_fd(), millis);
                }
                let secure = match &listening.secure {
                    Some(secure) => match secure.open() {
                        Ok(layer) => Some(layer),
                        Err(error) => {
                            error!(shared.app.logs().server, "keratine: a secure connection could not begin: {}", error);
                            continue;
                        }
                    },
                    None => None,
                };
                // The handshake counts against `head_timeout`, and the first request gets it again once it is done.
                let deadline = time_after(Instant::now(), config.head_timeout);
                let started = Instant::now();
                // Over TLS, HTTP/2 is chosen by ALPN, never by the first bytes (RFC 9113, 3.2 and 3.3).
                let opening = if config.http2 && secure.is_none() { Some(Vec::new()) } else { None };
                let awaits_handshake = secure.is_some();
                let tracked = Open::track(&shared.open, stream.as_raw_fd());
                let link = Link::new(stream, secure);
                let shard = *next_shard % shared.shards.len().max(1);
                *next_shard = shard + 1;
                let held = Held::new(&shared.budget);
                let conn = Conn { tracked, link, peer, shard, inbox: Inbox::new(), phase: Phase::Head, deadline, is_unread_late: false, started, is_watched: false, opening, is_idle: false, awaits_handshake, held, is_head: false, flow: None, is_chunked: false, is_unread: false };
                park(shared, conn);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Accepted::Waiting,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                error!(shared.app.logs().server, "keratine: accept failed: {}", error);
                return Accepted::Failed;
            }
        }
    }
    Accepted::Waiting
}

/// How long what was sent to a client may go unacknowledged before Linux ends its connection, in milliseconds, or `None`
/// for Linux's own time.
///
/// Linux counts a client that acknowledges but has closed its window, since it doesn't read, as it does one that has
/// vanished, and from the moment that the window closed. The server's own time for it, `write_timeout`, begins later,
/// when its socket last took something, which may be as much as a `write_timeout` after (`look_again`). So twice that
/// leaves a client that is alive to the server, and this ends only what the server can't see.
pub(crate) fn unacknowledged_millis(write_timeout: Duration) -> Option<u32> {
    let time = write_timeout.saturating_mul(2).saturating_add(Duration::from_secs(UNACKNOWLEDGED_MARGIN_SECONDS));
    if time > Duration::from_secs(LONGEST_UNACKNOWLEDGED_SECONDS) {
        return None;
    }
    u32::try_from(time.as_millis()).ok()
}

/// Has Linux end a connection whose peer has acknowledged nothing for `millis` (`TCP_USER_TIMEOUT`, tcp(7)). A socket that
/// refuses keeps Linux's own time.
fn acknowledge_within(fd: RawFd, millis: u32) {
    const IPPROTO_TCP: u32 = 6;
    const TCP_USER_TIMEOUT: u32 = 18;
    let Ok(descriptor) = u32::try_from(fd) else { return };
    let _ = linux::setsockopt_user_timeout(descriptor, IPPROTO_TCP, TCP_USER_TIMEOUT, Some(&millis.to_le_bytes()), 4);
}

/// How long a connection is quiet before Linux probes it, and how long after a probe that isn't answered it sends the next,
/// in whole seconds, as Linux takes them.
///
/// Linux ends a probed connection by the time that `acknowledge_within` gave it, counted from when the client was last
/// heard, and looks at that only when a probe is due (tcp(7), and measured in #195). So the times shrink with it, or a
/// single lost probe would end the connection of a client that is alive.
pub(crate) fn probe_seconds(unacknowledged: Option<u32>) -> (u32, u32) {
    let Some(millis) = unacknowledged else { return (LONGEST_UNPROBED_SECONDS, LONGEST_BETWEEN_PROBES_SECONDS) };
    ((millis / 2000).clamp(1, LONGEST_UNPROBED_SECONDS), (millis / 6000).clamp(1, LONGEST_BETWEEN_PROBES_SECONDS))
}

/// Has Linux probe the connections that a listener accepts while they are quiet, and end those whose client doesn't answer
/// (`SO_KEEPALIVE`, tcp(7)). An accepted socket takes these options over from its listener, so they cost a connection no
/// system call. A client that is alive answers in its kernel, whatever its program does. A socket that refuses isn't
/// probed.
fn probe_quiet(listener: RawFd, unacknowledged: Option<u32>) {
    const SOL_SOCKET: u32 = 1;
    const SO_KEEPALIVE: u32 = 9;
    const IPPROTO_TCP: u32 = 6;
    const TCP_KEEPIDLE: u32 = 4;
    const TCP_KEEPINTVL: u32 = 5;
    const TCP_KEEPCNT: u32 = 6;
    let Ok(descriptor) = u32::try_from(listener) else { return };
    let (idle, between) = probe_seconds(unacknowledged);
    let _ = linux::setsockopt_keepidle(descriptor, IPPROTO_TCP, TCP_KEEPIDLE, Some(&idle.to_le_bytes()), 4);
    let _ = linux::setsockopt_keepintvl(descriptor, IPPROTO_TCP, TCP_KEEPINTVL, Some(&between.to_le_bytes()), 4);
    let _ = linux::setsockopt_keepcnt(descriptor, IPPROTO_TCP, TCP_KEEPCNT, Some(&PROBES.to_le_bytes()), 4);
    let _ = linux::setsockopt_keepalive(descriptor, SOL_SOCKET, SO_KEEPALIVE, Some(&1u32.to_le_bytes()), 4);
}

/// Puts a connection in the table and arms its event. A connection that can't be watched is closed.
fn park(shared: &Shared, conn: Conn) {
    park_waiting(shared, Waiting::Http1(conn));
}

/// Puts an HTTP/2 connection in the table and arms its event for what it waits for; one that has closed is let go.
pub(crate) fn park_h2(shared: &Shared, conn: Arc<H2Conn>) {
    park_waiting(shared, Waiting::Http2(conn));
}

fn park_waiting(shared: &Shared, waiting: Waiting) {
    if let Some(refused) = park_or_refuse(shared, waiting) {
        match refused {
            // Nothing may follow a part of a response, nor say that it is whole.
            Waiting::Http1(mut conn) if matches!(conn.phase, Phase::Answer(..) | Phase::Quiet(_) | Phase::Later(_)) => conn.link.cut(),
            Waiting::Http1(mut conn) => conn.link.close(),
            Waiting::Http2(conn) => conn.close(),
        }
    }
}

/// Parks a connection, or gives it back to be closed: once the server quits, any connection, since `stop` empties
/// the table, and once it stops, an HTTP/1.1 one that waits for a request, as the poller closed those it had.
fn park_or_refuse(shared: &Shared, mut waiting: Waiting) -> Option<Waiting> {
    let shard_index = match &waiting {
        Waiting::Http1(conn) => conn.shard,
        Waiting::Http2(conn) => conn.shard(),
    };
    let Some(shard) = shared.shards.get(shard_index) else { return Some(waiting) };
    let mut parked = shard.parked.lock().unwrap();
    // Under the lock, so that the poller's look at the table, which takes it too, and this can't miss each other.
    if shared.quitting.load(Ordering::SeqCst) {
        return Some(waiting);
    }
    if let Waiting::Http1(conn) = &waiting {
        if matches!(conn.phase, Phase::Head) && shared.stopping.load(Ordering::SeqCst) {
            return Some(waiting);
        }
    }
    let (fd, interest, is_watched) = match &waiting {
        Waiting::Http1(conn) => {
            let interest = match conn.phase {
                Phase::Quiet(_) | Phase::Later(_) => Interest::OnceGone,
                Phase::Upload(ref upload) if upload.is_held => Interest::OnceBroken,
                Phase::Answer(..) => Interest::OnceWriting,
                _ if conn.link.owes() => Interest::OnceWriting,
                _ => Interest::Once,
            };
            (conn.link.stream.as_raw_fd(), interest, conn.is_watched)
        }
        Waiting::Http2(conn) => match conn.interest() {
            Some((interest, is_watched)) => (conn.fd(), interest, is_watched),
            // It has closed.
            None => return None,
        },
    };
    let index = match parked.free.pop() {
        Some(index) => index,
        None if parked.slots.len() < MAX_SLOTS => {
            parked.slots.push(Slot { generation: 0, conn: None });
            parked.slots.len() - 1
        }
        None => return Some(waiting),
    };
    let generation = match parked.slots.get_mut(index) {
        Some(slot) => {
            slot.generation = slot.generation.wrapping_add(1);
            slot.generation
        }
        None => return Some(waiting),
    };
    let token = token(generation, shard_index, index);
    // The event is armed with the lock held, so no worker can take the connection before it is in its slot.
    let armed = if is_watched { shard.waiting.change(fd, interest, token) } else { shard.waiting.add(fd, interest, token) };
    if armed.is_err() {
        parked.free.push(index);
        return Some(waiting);
    }
    let deadline = match &mut waiting {
        Waiting::Http1(conn) => {
            conn.is_watched = true;
            if let (Phase::Quiet(_), Some(flow)) = (&conn.phase, &conn.flow) {
                flow.bell.parked(token);
            }
            if let Phase::Later(deferred) = &conn.phase {
                if let Some(bell) = deferred.later.bell() {
                    bell.parked(token);
                }
            }
            if let Phase::Upload(upload) = &conn.phase {
                if let Some(bell) = upload.taking.bell().filter(|_| upload.is_held) {
                    bell.parked(token);
                }
            }
            if let Phase::Answer(out, _, slow) = &mut conn.phase {
                let held = out.held();
                if held > 0 {
                    let pace = Pace { left: out.left().min(held), moved: slow.moved, since: slow.since };
                    slow.waiter.note(Wait { held, largest: held, pace, place: Place::Http1(token, conn.link.stream.clone()) });
                } else {
                    // What is left is the program's own bytes, of which a cut would free none (#159).
                    slow.waiter.clear();
                }
            }
            Some(conn.deadline)
        }
        Waiting::Http2(conn) => {
            #[cfg(test)]
            shared.window.parking.pass();
            conn.armed(shared, Some(token));
            None
        }
    };
    if let Some(slot) = parked.slots.get_mut(index) {
        slot.conn = Some(waiting);
    }
    if let Some(deadline) = deadline {
        shard.keep_earliest(deadline);
    }
    None
}

/// Takes the connection that `token` names out of its shard's table, if it is still there.
fn unpark(shared: &Shared, token: u64) -> Option<Waiting> {
    let index = index_of(token);
    let generation = (token >> 32) as u32;
    let shard = shared.shards.get(shard_of(token))?;
    let waiting = {
        let mut parked = shard.parked.lock().unwrap();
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
        conn.armed(shared, None);
    }
    Some(waiting)
}

/// The most requests of one HTTP/2 connection that workers answer at once: all but a quarter of the workers, the
/// quarter rounded up, so that one connection's streams leave workers to read the others; with one worker, that one.
pub(crate) fn per_connection(workers: usize) -> usize {
    workers.saturating_sub(workers.saturating_add(3) / 4).max(1)
}

/// The limit that `per_connection` stands for when a program sets `workers_per_connection`: what it set, held to between
/// 1 and `workers`, since a connection can hold no more workers than there are (#87).
pub(crate) fn connection_limit(set: Option<usize>, workers: usize) -> usize {
    match set {
        Some(limit) => limit.clamp(1, workers.max(1)),
        None => per_connection(workers),
    }
}

/// Splits requests that have come whole into those that may wait for a worker and those that find
/// `max_queued_requests` waiting already, which are to be answered 503 at once; refusals, such as a 408, always wait,
/// since they are few and run no handler.
pub(crate) fn admit(shared: &Shared, events: Vec<Event>) -> (Vec<Event>, Vec<Event>) {
    let limit = shared.app.server_config().max_queued_requests;
    let mut admitted = Vec::with_capacity(events.len());
    let mut refused = Vec::new();
    for event in events {
        if takes_place(&event) && !take_place(&shared.queued, limit) {
            refused.push(event);
        } else {
            admitted.push(event);
        }
    }
    (admitted, refused)
}

/// Whether an event is one of those that `max_queued_requests` counts while they wait: what a filter or a handler is to run
/// for.
fn takes_place(event: &Event) -> bool {
    matches!(event, Event::Request { .. } | Event::Head { .. } | Event::Check { .. } | Event::Body { body: Ok(_), .. })
}

/// Adds one to `count` if it is below `limit`.
fn take_place(count: &AtomicUsize, limit: usize) -> bool {
    let mut seen = count.load(Ordering::SeqCst);
    while seen < limit {
        match count.compare_exchange(seen, seen + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(found) => seen = found,
        }
    }
    false
}

/// Queues requests of `conn` for the workers, behind its earlier ones, and gives it a turn if it may have one.
pub(crate) fn queue_jobs(shared: &Shared, conn: &Arc<H2Conn>, tasks: Vec<Task>) {
    if !tasks.is_empty() && enqueue(shared, conn, tasks) {
        add_turn(shared, Turn::Http2(conn.clone()));
    }
}

/// The body of the HTTP/1.1 connection parked under `token` has more; the caller holds no lock of the server's.
pub(crate) fn queue_woken(shared: &Shared, token: u64) {
    add_turn(shared, Turn::Woken(token));
}

/// Leaves what made or took a body to a worker to drop, for the poller, since its `Drop` may wait, as one that gives back a
/// database's connection does.
pub(crate) fn let_go_later(shared: &Shared, leftover: Leftover) {
    add_turn(shared, Turn::Gone(leftover));
}

/// Puts a turn at the back of the ring.
fn add_turn(shared: &Shared, turn: Turn) {
    let arming = {
        let mut ring = shared.jobs.lock().unwrap();
        ring.turns.push_back(turn);
        arm_jobs(shared, &mut ring)
    };
    arm(shared, arming);
}

/// For the worker that read `tasks` from `conn`: queues them as `queue_jobs` does, and takes the turn that is next, which
/// is the first of `tasks` when nothing else waits, as before #60.
pub(crate) fn take_turn(shared: &Shared, conn: &Arc<H2Conn>, tasks: Vec<Task>) -> Option<Work> {
    let joins = enqueue(shared, conn, tasks);
    let (job, arming) = {
        let mut ring = shared.jobs.lock().unwrap();
        if joins {
            ring.turns.push_back(Turn::Http2(conn.clone()));
        }
        let job = next_job(shared, &mut ring);
        (job, arm_jobs(shared, &mut ring))
    };
    arm(shared, arming);
    job
}

/// Takes the request whose turn it is, after the signal woke this worker, and arms the signal again for the next if
/// there is one.
fn take_job(shared: &Shared) -> Option<Work> {
    let (job, arming) = {
        let mut ring = shared.jobs.lock().unwrap();
        ring.is_armed = false;
        let job = next_job(shared, &mut ring);
        (job, arm_jobs(shared, &mut ring))
    };
    arm(shared, arming);
    job
}

/// A request of `conn` has been answered: one fewer is in hand, so a connection that was at its limit takes its turn
/// again if a request of it waits. Only then is the ring's lock taken (#93).
pub(crate) fn job_done(shared: &Shared, conn: &Arc<H2Conn>) {
    let joins = {
        let mut queue = conn.queue.lock().unwrap();
        queue.in_hand = queue.in_hand.saturating_sub(1);
        may_join(shared, &mut queue)
    };
    if joins {
        add_turn(shared, Turn::Http2(conn.clone()));
    }
}

/// Puts `tasks` behind `conn`'s waiting requests, and gives whether `conn` is to go at the back of the ring, which
/// its caller then puts it at; until then, its queue says that it is in the ring, so no one else puts it there (#93).
fn enqueue(shared: &Shared, conn: &Arc<H2Conn>, tasks: Vec<Task>) -> bool {
    let mut queue = conn.queue.lock().unwrap();
    queue.waiting.extend(tasks);
    may_join(shared, &mut queue)
}

/// Whether a connection not in the ring may take a turn, as it may while a request of it waits and fewer than its limit
/// are in hand; if so, it is marked as in the ring, for its caller to put it there.
fn may_join(shared: &Shared, queue: &mut h2::Queue) -> bool {
    let joins = !queue.in_ring && !queue.waiting.is_empty() && queue.in_hand < shared.per_connection;
    if joins {
        queue.in_ring = true;
    }
    joins
}

/// Takes the turn at the front of the ring: of an HTTP/2 connection the first waiting request or body, after which it goes
/// to the back if it may take another.
fn next_job(shared: &Shared, ring: &mut Ring) -> Option<Work> {
    while let Some(turn) = ring.turns.pop_front() {
        let conn = match turn {
            Turn::Http2(conn) => conn,
            Turn::Woken(token) => return Some(Work::Woken(token)),
            Turn::Gone(leftover) => return Some(Work::Gone(leftover)),
            Turn::Late(conn, status) => return Some(Work::Late(conn, status)),
        };
        let (task, again) = {
            let mut queue = conn.queue.lock().unwrap();
            let task = queue.waiting.pop_front();
            if task.is_some() {
                queue.in_hand = queue.in_hand.saturating_add(1);
            }
            let again = !queue.waiting.is_empty() && queue.in_hand < shared.per_connection;
            queue.in_ring = again;
            (task, again)
        };
        if again {
            ring.turns.push_back(Turn::Http2(conn.clone()));
        }
        if let Some(task) = task {
            if matches!(&task, Task::Answer(event) if takes_place(event)) {
                shared.queued.fetch_sub(1, Ordering::SeqCst);
            }
            return Some(Work::Job(Job::new(conn, task)));
        }
    }
    None
}

/// Chooses whether to arm the signal that wakes one worker, as it is if a connection has a turn waiting and it isn't
/// armed, in each shard's set in turn, and gives that shard to `arm`, which arms it once the ring's lock is let go;
/// and says to the workers about to wait whether a turn waits, so that a turn whose shard's workers are all busy goes
/// to the first worker anywhere that is free.
fn arm_jobs(shared: &Shared, ring: &mut Ring) -> Option<usize> {
    shared.has_jobs.store(!ring.turns.is_empty(), Ordering::SeqCst);
    if ring.is_armed || ring.turns.is_empty() {
        return None;
    }
    let at = ring.next_shard % shared.shards.len().max(1);
    ring.next_shard = at + 1;
    ring.is_armed = true;
    Some(at)
}

/// Arms the signal in the set of the shard that `arm_jobs` chose, without the ring's lock (#93). Until it is armed no
/// worker can be woken for it, and none arms it elsewhere, since the ring says it is armed; if it can't be, the ring
/// says it isn't, so that the next change to the ring tries again.
fn arm(shared: &Shared, at: Option<usize>) {
    let Some(at) = at else { return };
    let is_armed = match shared.shards.get(at) {
        Some(shard) => shard.waiting.change(shared.jobs_signal.fd(), Interest::Once, JOBS).is_ok(),
        None => false,
    };
    if !is_armed {
        shared.jobs.lock().unwrap().is_armed = false;
    }
}

/// Takes the request whose turn it is, for a worker about to wait for sockets, if one waits; the signal stays as it
/// is armed.
fn take_waiting_job(shared: &Shared) -> Option<Work> {
    if !shared.has_jobs.load(Ordering::SeqCst) {
        return None;
    }
    let (job, arming) = {
        let mut ring = shared.jobs.lock().unwrap();
        let job = next_job(shared, &mut ring);
        (job, arm_jobs(shared, &mut ring))
    };
    arm(shared, arming);
    job
}

/// Arms a parked HTTP/2 connection again, under `token`, in its shard's set.
pub(crate) fn rearm(shared: &Shared, fd: RawFd, interest: Interest, token: u64) {
    if let Some(shard) = shared.shards.get(shard_of(token)) {
        let _ = shard.waiting.change(fd, interest, token);
    }
}

/// Closes the parked connections whose deadline has passed: a request that had begun gets a 408, an idle connection and
/// one that lingers are just closed, and a response whose client takes none of it is cut. One that has sent bytes which
/// no worker has read is left where it is, before the workers' set as in the table, for `body_timeout` more, and is
/// turned away after that.
fn expire(shared: &Shared, shard: &Shard, now: Instant) {
    let config = shared.app.server_config();
    let mut late = Vec::new();
    {
        let mut parked = shard.parked.lock().unwrap();
        let mut earliest: Option<Instant> = None;
        let mut freed = Vec::new();
        for (index, slot) in parked.slots.iter_mut().enumerate() {
            let Some(Waiting::Http1(conn)) = slot.conn.as_mut() else { continue };
            // The socket is asked under the lock, since a connection taken out would lose its turn among those that wait for
            // a worker; it is asked only as a time runs out.
            let may_wait = conn.deadline <= now && !conn.is_unread_late && !matches!(conn.phase, Phase::Lingering(_));
            if may_wait && conn.waits_for_worker() {
                conn.deadline = time_after(now, config.body_timeout);
                conn.is_unread_late = true;
                shared.unread.fetch_add(1, Ordering::SeqCst);
            }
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
        shard.set_earliest(earliest);
    }
    for mut conn in late {
        let is_turned_away = conn.is_unread_late && conn.waits_for_worker();
        if is_turned_away {
            shared.turned_away.fetch_add(1, Ordering::SeqCst);
        }
        match conn.phase {
            // Its filters or its handler have begun, so its error page answers, on a worker.
            Phase::Upload(_) | Phase::Body(_, _, Some(_)) => {
                let status = if is_turned_away { Status::SERVICE_UNAVAILABLE } else { Status::REQUEST_TIMEOUT };
                add_turn(shared, Turn::Late(Box::new(conn), status));
                continue;
            }
            // Closed with bytes unread, it would be reset, which may take back the refusal that it lingers for.
            Phase::Lingering(until) if conn.waits_for_worker() => {
                drop_what_comes(shared, conn, until);
                continue;
            }
            Phase::Head | Phase::Body(..) if is_turned_away => {
                turn_away(shared, conn);
                continue;
            }
            Phase::Answer(..) => {
                look_again(shared, conn);
                continue;
            }
            // Its deadline is a century off.
            Phase::Quiet(_) | Phase::Later(_) => {
                cut_on_poller(shared, conn);
                continue;
            }
            _ => {}
        }
        let has_begun = matches!(conn.phase, Phase::Body(..)) || (conn.inbox.len() > 0 && !conn.is_idle);
        if has_begun {
            let asked = match &conn.phase {
                Phase::Body(head, ..) => Some(Asked::of(head)),
                _ => None,
            };
            refuse(shared, conn, Failure::TimedOut, asked);
        } else {
            // An idle connection, or one whose handshake stalled, is closed without a word but close_notify, which one
            // that lingers has sent.
            conn.link.close();
        }
    }
}

/// Answers 503, on the poller, a client whose bytes no worker has read for `body_timeout` past its time. They are read here,
/// a turn's worth, for what was asked, whether the answer has a body, and whether it goes over HTTP/2; no handler runs.
fn turn_away(shared: &Shared, mut conn: Conn) {
    // A handshake takes milliseconds of processor time, for which the poller would keep every other connection waiting, and
    // nothing can be answered before it.
    if conn.awaits_handshake {
        return conn.link.close();
    }
    let asked = match &conn.phase {
        // Its head has been read, so only the body waits.
        Phase::Body(head, ..) => Some(Asked::of(head)),
        _ => None,
    };
    // What still comes of a refused request is dropped for as long as after any refusal.
    conn.give(shared.app.server_config().body_timeout);
    if asked.is_some() {
        return refuse(shared, conn, Failure::Answer(Status::SERVICE_UNAVAILABLE), asked);
    }
    let has_ended = match read_in(&mut conn) {
        Read::Came(has_ended) => has_ended,
        Read::Refused => return linger(shared, conn),
        Read::Failed => return,
    };
    let asked = match advance(&mut conn, &shared.app) {
        Step::Ready(head, ..) | Step::Upload(head, _) | Step::Look(head) => Asked::of(&head),
        // Of a request whose filters have run, which is none that this read the head of.
        Step::Fail(status) => return add_turn(shared, Turn::Late(Box::new(conn), status)),
        Step::Http2 => return begin_h2(shared, conn, true),
        Step::Refuse(failure, asked) => return refuse(shared, conn, failure, asked),
        // A client that has gone can't finish its request.
        Step::Wait if has_ended => return conn.link.close(),
        Step::Wait => match &conn.phase {
            Phase::Body(head, ..) => Asked::of(head),
            // A head that isn't whole after all its time, or empty lines alone.
            _ if conn.inbox.len() > 0 && !conn.is_idle => return refuse(shared, conn, Failure::TimedOut, None),
            _ => return conn.link.close(),
        },
    };
    refuse(shared, conn, Failure::Answer(Status::SERVICE_UNAVAILABLE), Some(asked));
}

/// A response's time is up. Linux says that a socket can be written only once about a third of its buffer is free, which
/// for a slow client may take longer than `write_timeout`, so the socket is asked: if it takes some, the response gets its
/// time again. The poller fills what is free, less than that third, so that the next look finds room only if the client
/// has read since; what follows the response is left to a worker.
fn look_again(shared: &Shared, mut conn: Conn) {
    let is_streamed = conn.flow.is_some();
    let is_moving = match &mut conn.phase {
        Phase::Answer(out, _, slow) => conn.link.push(out, SENT_PER_TURN).is_ok_and(|pushed| {
            slow.moved = slow.moved.saturating_add(pushed.moved);
            // One that has gone goes on to what follows it. A body with more to make has nothing here only while a worker
            // is yet to ask for it, which it is as soon as the client takes anything.
            (pushed.is_done && !is_streamed) || pushed.moved > 0
        }),
        _ => false,
    };
    if !is_moving {
        return cut_on_poller(shared, conn);
    }
    conn.deadline = time_after(Instant::now(), shared.app.server_config().write_timeout);
    park(shared, conn);
}

/// Cuts a connection in the middle of its response, and leaves what makes the rest of it to a worker.
fn cut_on_poller(shared: &Shared, mut conn: Conn) {
    if let Some(flow) = conn.flow.take() {
        let_go_later(shared, Leftover::Source(flow));
    }
    if let Phase::Later(deferred) = mem::replace(&mut conn.phase, Phase::Head) {
        let_go_later(shared, Leftover::Later(deferred.later));
    }
    conn.link.cut();
}

/// Does what a connection whose event fired waited for: sends more of its response, or reads what has come, and then
/// serves its request, parks it again, or closes it.
fn read_and_advance(shared: &Shared, config: &ServerConfig, mut conn: Conn) {
    if let Phase::Answer(..) = conn.phase {
        if let Phase::Answer(out, keep_alive, slow) = mem::replace(&mut conn.phase, Phase::Head) {
            if let Some(due) = send_on(shared, conn, out, keep_alive, Some(slow)) {
                serve(shared, due);
            }
        }
        return;
    }
    if let Phase::Upload(upload) = &conn.phase {
        if upload.is_held {
            // Its client reset it: the sink goes with it.
            return conn.link.cut();
        }
    }
    if let Phase::Quiet(_) | Phase::Later(_) = conn.phase {
        // The client has gone, or has ended its side, which is as good: what makes the body goes with the connection.
        return conn.link.cut();
    }
    if let Phase::Lingering(until) = conn.phase {
        return drop_what_comes(shared, conn, until);
    }
    // What the layer said and the socket didn't take goes first, and nothing is read until it has gone, so that a client
    // that asks for answers and reads none has a turn's worth of them waiting at most (#123).
    if conn.link.owes() {
        match conn.link.send_owed() {
            Ok(true) => {}
            Ok(false) => return park_for_more(shared, conn),
            Err(_) => return,
        }
    }
    let mut has_ended = match read_in(&mut conn) {
        Read::Came(has_ended) => has_ended,
        Read::Refused => {
            // The layer refused what came, as TLS refuses cleartext: its alert goes, and the client may still be sending.
            // Between requests the deadline is `idle_timeout`'s, which one that sends has no claim to.
            if conn.is_idle {
                conn.deadline = conn.deadline.min(time_after(Instant::now(), config.head_timeout));
            }
            return linger(shared, conn);
        }
        Read::Failed => return,
    };
    // What the layer answers, such as the server's flight of a handshake, or a KeyUpdate. What the socket doesn't take
    // waits with the connection, under the deadline that it has, and what was read waits in the inbox behind it; a peer
    // that has gone is seen again by the read after.
    match conn.link.send_owed() {
        Ok(true) => {}
        Ok(false) => return park_for_more(shared, conn),
        Err(_) => return,
    }
    if conn.link.has_peer_closed() {
        has_ended = true;
    }
    if conn.awaits_handshake {
        if conn.link.is_handshaking() {
            if !has_ended {
                park_for_more(shared, conn);
            }
            return;
        }
        // The first request gets `head_timeout` from the handshake's end, as a new connection does from its accept.
        // `h2` was offered only if the layer chose to, so its choice is served whatever `http2` says.
        conn.awaits_handshake = false;
        conn.started = Instant::now();
        conn.give(config.head_timeout);
        if conn.link.protocol().is_some_and(|protocol| protocol == &b"h2"[..]) {
            return begin_h2(shared, conn, false);
        }
    }
    if let Phase::Upload(_) = conn.phase {
        if let Some(due) = feed(shared, conn, has_ended) {
            serve(shared, due);
        }
        return;
    }
    match advance(&mut conn, &shared.app) {
        Step::Ready(head, body, halfway) => serve(shared, Due::Request(conn, head, body, halfway)),
        Step::Upload(head, limit) => serve(shared, Due::Upload(conn, head, limit)),
        Step::Look(head) => serve(shared, Due::Look(conn, head)),
        Step::Fail(status) => serve(shared, Due::Fail(conn, status)),
        Step::Http2 => begin_h2(shared, conn, false),
        // A peer that has gone can't finish its request; it is closed without a word, but close_notify over TLS.
        Step::Wait if has_ended => conn.link.close(),
        Step::Wait => park_for_more(shared, conn),
        Step::Refuse(failure, asked) => refuse(shared, conn, failure, asked),
    }
}

/// What a turn of reading a connection came to.
enum Read {
    /// What came is in the inbox; whether the client has ended its side.
    Came(bool),
    /// The secure layer refused what came, and has an alert to send.
    Refused,
    /// The connection broke.
    Failed,
}

/// Reads up to a turn's worth of what has come into the connection's inbox, without waiting.
fn read_in(conn: &mut Conn) -> Read {
    let mut chunk = [0u8; 8192];
    let mut reads = 0;
    while reads < READS_PER_TURN {
        let count = match conn.link.read_raw(&mut chunk) {
            Arrived::Bytes(count) => count,
            Arrived::Nothing => break,
            Arrived::Ended => return Read::Came(true),
            Arrived::Failed => return Read::Failed,
        };
        let Some(came) = chunk.get(..count) else { return Read::Failed };
        let Conn { link, inbox, opening, .. } = &mut *conn;
        let is_open = link.open(came, |bytes| {
            inbox.extend(bytes);
            if let Some(opening) = opening.as_mut() {
                let wanted = kera_h2::PREFACE.len().saturating_sub(opening.len()).min(bytes.len());
                if let Some(first) = bytes.get(..wanted) {
                    opening.extend_from_slice(first);
                }
            }
        });
        if !is_open {
            return Read::Refused;
        }
        if count < chunk.len() {
            break;
        }
        reads += 1;
    }
    Read::Came(false)
}

/// Parks a connection that needs more from its client. One that waited for a worker past its time has the rest of what it
/// was given for that, but no more than a client gets for such a part, since it is the client's turn now; and nothing if it
/// sent only empty lines, as between requests.
fn park_for_more(shared: &Shared, mut conn: Conn) {
    if conn.is_unread_late {
        let config = shared.app.server_config();
        let wait = match conn.phase {
            Phase::Head if conn.is_idle => Duration::ZERO,
            Phase::Head => config.head_timeout,
            _ => config.body_timeout,
        };
        conn.deadline = conn.deadline.min(time_after(Instant::now(), wait));
    }
    park(shared, conn);
}

/// Hands a connection that opened with HTTP/2's preface to `h2.rs`, with every byte it has read. The
/// requests among them are answered 503 if it `is_turned_away`, and nothing of them is done on this thread then.
fn begin_h2(shared: &Shared, mut conn: Conn, is_turned_away: bool) {
    let read = conn.inbox.take(conn.inbox.len()).unwrap_or_default();
    let room: Arc<dyn kera_h2::Room> = shared.budget.clone();
    let (h2_conn, events) = H2Conn::start(conn.tracked, conn.link, conn.peer, conn.shard, conn.is_watched, &read, shared.app.server_config(), room, shared.weak(), &shared.unsent);
    shared.h2s.lock().unwrap().push(h2_conn.clone());
    h2::begin(shared, h2_conn, events, is_turned_away);
}

// ---- The workers

/// A worker of the shard at `shard`, which waits on that shard's set alone.
fn work(shared: &Shared, shard: usize) {
    let config = shared.app.server_config();
    let Some(mine) = shared.shards.get(shard) else { return };
    let mut tokens = Vec::new();
    // While a shard is stuck: how many events of its own shard it takes before it helps, and where it looks first then.
    let mut own_left = 0;
    let mut next_stuck = shard + 1;
    // Workers go on while the server stops, for the requests in hand, until it quits.
    while !shared.quitting.load(Ordering::SeqCst) {
        // A turn of an HTTP/2 connection that waits, whatever shard was woken for it, and then the sockets: one each
        // time round, so that neither starves the other.
        if let Some(work) = take_waiting_job(shared) {
            do_work(shared, work);
        }
        // While a shard is stuck, its own shard comes first, looked at without waiting; it helps with one event once its
        // own has none, or after `OWN_PER_HELP` of them, and then looks at its own again (#235).
        let mut patience = Duration::from_secs(LONGEST_WORKER_WAIT_SECONDS);
        if shared.stuck.load(Ordering::SeqCst) > 0 {
            if own_left > 0 {
                patience = Duration::ZERO;
            } else {
                own_left = OWN_PER_HELP;
                if take_of_stuck(shared, shard, &mut next_stuck, &mut tokens) {
                    patience = Duration::ZERO;
                    for &token in &tokens {
                        if !dispatch(shared, config, token) {
                            return;
                        }
                    }
                }
            }
        }
        mine.idle.fetch_add(1, Ordering::SeqCst);
        let waited = mine.waiting.wait(&mut tokens, patience, true);
        let was_waiting = mine.idle.fetch_sub(1, Ordering::SeqCst);
        mine.woken.fetch_add(1, Ordering::SeqCst);
        // The shard's last waiting worker: the poller, if it isn't looking already, starts looking whether the shard is
        // stuck. Every other turn pays only the comparison.
        if was_waiting == 1 && shared.shards.len() > 1 && !shared.is_watching.load(Ordering::SeqCst) && !shared.is_watching.swap(true, Ordering::SeqCst) {
            shared.held.raise();
        }
        if let Err(error) = waited {
            error!(shared.app.logs().server, "keratine: epoll_wait failed: {}", error);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        own_left = if tokens.is_empty() { 0 } else { own_left.saturating_sub(1) };
        for &token in &tokens {
            if !dispatch(shared, config, token) {
                return;
            }
        }
    }
}

/// Does what a turn of the ring asks.
pub(crate) fn do_work(shared: &Shared, work: Work) {
    match work {
        Work::Job(job) => h2::serve(shared, job),
        Work::Woken(token) => {
            // One that isn't there was taken for an earlier turn, or its client has gone.
            if let Some(Waiting::Http1(mut conn)) = unpark(shared, token) {
                let due = match mem::replace(&mut conn.phase, Phase::Head) {
                    Phase::Quiet(keep_alive) => send_on(shared, conn, Outgoing::new(Vec::new(), Body::default()), keep_alive, None),
                    Phase::Upload(mut upload) => {
                        // The client's time begins again, since what went before was the sink's.
                        upload.is_held = false;
                        conn.give(shared.app.server_config().body_timeout);
                        conn.phase = Phase::Upload(upload);
                        feed(shared, conn, false)
                    }
                    Phase::Later(deferred) => poll_later(shared, conn, deferred),
                    _ => None,
                };
                if let Some(due) = due {
                    serve(shared, due);
                }
            }
        }
        Work::Gone(leftover) => drop(leftover),
        Work::Late(conn, status) => {
            serve(shared, Due::Fail(*conn, status));
        }
    }
}

/// Does what a token from a shard's set asks: `false` once the server quits.
fn dispatch(shared: &Shared, config: &ServerConfig, token: u64) -> bool {
    match token {
        QUIT => return false,
        JOBS => {
            if let Some(work) = take_job(shared) {
                do_work(shared, work);
            }
        }
        // The nudge only woke the worker, which helps when it goes round.
        NUDGE => {}
        _ => match unpark(shared, token) {
            Some(Waiting::Http1(conn)) => read_and_advance(shared, config, conn),
            Some(Waiting::Http2(conn)) => h2::ready(shared, conn),
            None => {}
        },
    }
    true
}

/// Takes an event of a stuck shard other than `own` into `tokens`, without waiting; `false` if none has one. It looks from
/// the shard at `next` on, and leaves the one after the shard that had it there, so that the stuck shards take turns.
fn take_of_stuck(shared: &Shared, own: usize, next: &mut usize, tokens: &mut Vec<u64>) -> bool {
    let count = shared.shards.len();
    let first = *next;
    for index in (first..count).chain(0..first.min(count)) {
        let Some(shard) = shared.shards.get(index) else { continue };
        if index == own || !shard.is_stuck.load(Ordering::SeqCst) {
            continue;
        }
        if shard.waiting.wait(tokens, Duration::ZERO, true).is_ok() && !tokens.is_empty() {
            *next = index + 1;
            return true;
        }
    }
    false
}

/// What a connection has for the worker that holds it.
enum Due {
    /// A whole request, with what its filters of the head alone left if they have run.
    Request(Conn, Head, Vec<u8>, Option<Box<Halfway>>),
    /// A request whose body its client holds back, and which has filters of the head alone, to run before that is asked for.
    Look(Conn, Head),
    /// A request that has begun, and whose body, which is the connection's phase, is to be answered with this status.
    Fail(Conn, Status),
    /// A request whose handler takes the body as it comes, up to so many bytes, once its head has come; or one that no
    /// route takes, which is answered without its body.
    Upload(Conn, Head, u64),
}

/// Serves a request that has arrived, and any that the client sent after it, until the connection is parked,
/// for more bytes or for its client to take the response, or closed.
fn serve(shared: &Shared, due: Due) {
    let mut next = Some(due);
    while let Some(due) = next {
        next = match due {
            Due::Request(conn, head, body, halfway) => answer(shared, conn, head, body, halfway),
            Due::Upload(conn, head, limit) => begin_upload(shared, conn, head, limit),
            Due::Look(conn, head) => look(shared, conn, head),
            Due::Fail(conn, status) => fail(shared, conn, status),
        };
    }
}

/// The request that a head and a body make.
fn request_of(conn: &Conn, head: &Head, body: Vec<u8>) -> Request {
    let mut request = Request::new(head.method, &head.target).with_body(body);
    for (name, value) in &head.headers {
        request.headers_mut().add(name, value);
    }
    request.set_remote_addr(conn.peer.to_string());
    request.set_secure(conn.link.is_secure());
    request
}

/// Runs the filters of the head alone of a request whose client waits to be told to send its body, which the route takes whole
/// (#234): sends what they answer, with nothing of the body asked for, or tells the client to send it, and parks the
/// connection until it comes.
fn look(shared: &Shared, mut conn: Conn, head: Head) -> Option<Due> {
    // Past the first request, the preface is an HTTP/1.1 request like any other.
    conn.opening = None;
    match shared.app.begin_head(request_of(&conn, &head, Vec::new())) {
        Err((response, request)) => reply(shared, conn, response, request, head.keep_alive, head.is_http10, true),
        Ok(halfway) => {
            if !send_continue(&mut conn.link) {
                conn.link.close();
                return None;
            }
            // The client's time runs from here, since what went before was the filters'.
            conn.give(shared.app.server_config().body_timeout);
            conn.phase = Phase::Body(head, Vec::new(), Some(halfway));
            park(shared, conn);
            None
        }
    }
}

/// Answers with `status` a request that has begun, whose body went past its limit, stopped coming, was framed wrong or found
/// no room, and ends the connection.
fn fail(shared: &Shared, mut conn: Conn, status: Status) -> Option<Due> {
    match mem::replace(&mut conn.phase, Phase::Head) {
        Phase::Upload(upload) => refuse_upload(shared, conn, upload, status),
        Phase::Body(head, _, Some(halfway)) => {
            let (response, request) = halfway.refuse(&shared.app, status);
            reply(shared, conn, response, request, false, head.is_http10, true)
        }
        // No other has begun.
        _ => {
            conn.link.close();
            None
        }
    }
}

/// Runs the filters and the handler of a request whose body goes to a sink, and gives the sink what has come of the body
/// already; or the filters alone of one that no route takes, whose answer has no sink.
fn begin_upload(shared: &Shared, mut conn: Conn, head: Head, limit: u64) -> Option<Due> {
    // Past the first request, the preface is an HTTP/1.1 request like any other.
    conn.opening = None;
    let mut framing = if head.is_chunked { Framing::Line } else { Framing::Length(head.content_length.unwrap_or(0) as u64) };
    let bell = Bell::new(shared.weak(), None);
    match shared.app.begin(request_of(&conn, &head, Vec::new())) {
        // A route of `App::upload` has no async handler.
        Begun::Later(_) => None,
        Begun::Answered(response, request) => {
            // A body that has come whole with its head is dropped here, and the connection goes on; the rest of a longer one
            // isn't waited for.
            if let Framing::Length(left) = framing {
                if usize::try_from(left).is_ok_and(|left| conn.inbox.take(left).is_some()) {
                    framing = Framing::Whole;
                }
            }
            let is_unread = !matches!(framing, Framing::Whole);
            reply(shared, conn, response, request, head.keep_alive, head.is_http10, is_unread)
        }
        Begun::Taking(mut taking) => {
            taking.listen(bell);
            // The client holds the body back until it hears that it is wanted (RFC 9110, 10.1.1).
            if head.expects_continue && conn.inbox.len() == 0 && !send_continue(&mut conn.link) {
                conn.link.close();
                return None;
            }
            let upload = Receiving { taking, framing, room: limit, is_held: false, keep_alive: head.keep_alive, is_http10: head.is_http10 };
            conn.give(shared.app.server_config().body_timeout);
            conn.phase = Phase::Upload(Box::new(upload));
            feed(shared, conn, false)
        }
    }
}

/// Gives a request's sink what has come of the body, a piece at a time, and parks the connection for more, or while the
/// sink isn't ready; sends the response once the body is whole or the sink has answered. `has_ended` says that the
/// client sends no more, so a body that isn't whole never will be, and the sink is dropped with the connection.
fn feed(shared: &Shared, mut conn: Conn, has_ended: bool) -> Option<Due> {
    let Phase::Upload(mut upload) = mem::replace(&mut conn.phase, Phase::Head) else { return None };
    loop {
        match upload.next_part(&mut conn.inbox) {
            Part::Piece(piece) => match upload.taking.give(&shared.app, &piece) {
                // The client's time runs from here, since what went before was the sink's.
                Given::More => conn.give(shared.app.server_config().body_timeout),
                Given::Held => {
                    let bell = upload.taking.bell().cloned();
                    upload.is_held = true;
                    conn.deadline = time_after(Instant::now(), Duration::MAX);
                    conn.phase = Phase::Upload(upload);
                    park(shared, conn);
                    // Looked at once it is parked: a wake before then found no connection to tell.
                    if let Some(bell) = bell.filter(|bell| bell.is_rung()) {
                        bell.tell(shared);
                    }
                    return None;
                }
                Given::Answered(response) => {
                    let is_unread = !upload.skip(&mut conn.inbox);
                    let Receiving { taking, keep_alive, is_http10, .. } = *upload;
                    return reply(shared, conn, response, taking.into_request(), keep_alive, is_http10, is_unread);
                }
            },
            Part::End => {
                let Receiving { taking, keep_alive, is_http10, .. } = *upload;
                return go_on(shared, conn, taking.finish(&shared.app), keep_alive, is_http10);
            }
            Part::Nothing => {
                if has_ended {
                    conn.link.close();
                } else {
                    conn.phase = Phase::Upload(upload);
                    park_for_more(shared, conn);
                }
                return None;
            }
            Part::Refused(status) => return refuse_upload(shared, conn, upload, status),
        }
    }
}

/// Answers a request whose sink has begun with `status`, for a body that went past its limit, stopped coming or was
/// framed wrong, and ends the connection.
fn refuse_upload(shared: &Shared, conn: Conn, upload: Box<Receiving>, status: Status) -> Option<Due> {
    let Receiving { taking, is_http10, .. } = *upload;
    let (response, request) = taking.refuse(&shared.app, status);
    reply(shared, conn, response, request, false, is_http10, true)
}

/// Runs the app on one request, or what is left to run of it, and sends its response, and gives the connection back with its next request if that has
/// come whole.
fn answer(shared: &Shared, mut conn: Conn, head: Head, body: Vec<u8>, halfway: Option<Box<Halfway>>) -> Option<Due> {
    // Past the first request, the preface is an HTTP/1.1 request like any other.
    conn.opening = None;
    let begun = match halfway {
        Some(halfway) => halfway.finish(&shared.app, body),
        None => shared.app.begin_whole(request_of(&conn, &head, body)),
    };
    go_on(shared, conn, begun, head.keep_alive, head.is_http10)
}

/// Sends the answer to a request that has come whole, or polls the future that makes it.
fn go_on(shared: &Shared, conn: Conn, begun: Begun, keep_alive: bool, is_http10: bool) -> Option<Due> {
    match begun {
        Begun::Answered(response, request) => reply(shared, conn, response, request, keep_alive, is_http10, false),
        Begun::Later(mut later) => {
            later.listen(Bell::new(shared.weak(), None));
            poll_later(shared, conn, Box::new(Deferred { later, keep_alive, is_http10 }))
        }
        // The body of a request that has come whole has been given to its sink.
        Begun::Taking(_) => None,
    }
}

/// Polls the future of an async handler: sends its answer, or parks the connection until it is woken, with no deadline.
fn poll_later(shared: &Shared, mut conn: Conn, mut deferred: Box<Deferred>) -> Option<Due> {
    if let Some((response, request)) = deferred.later.poll(&shared.app) {
        return reply(shared, conn, response, request, deferred.keep_alive, deferred.is_http10, false);
    }
    let bell = deferred.later.bell().cloned();
    conn.deadline = time_after(Instant::now(), Duration::MAX);
    conn.phase = Phase::Later(deferred);
    park(shared, conn);
    // Looked at once it is parked: a wake before then found no connection to tell.
    if let Some(bell) = bell.filter(|bell| bell.is_rung()) {
        bell.tell(shared);
    }
    None
}

/// Sends the response to a request, and gives the connection back with its next request as `answer` does; `is_unread` if
/// the request's body hasn't all been read, after which the connection carries no other.
fn reply(shared: &Shared, mut conn: Conn, response: Response, request: Request, keep_alive: bool, is_http10: bool, is_unread: bool) -> Option<Due> {
    // Read after the handler, so that a server that began to drain or to stop meanwhile says so in this response.
    // An HTTP/1.0 client knows no chunks, so the end of the connection ends a body of unknown length.
    let ends_with_connection = is_http10 && !conn.is_head && response.body().is_none();
    conn.is_unread = is_unread;
    let keep_alive = keep_alive && !is_unread && !ends_with_connection && !shared.draining.load(Ordering::SeqCst) && !shared.stopping.load(Ordering::SeqCst);
    let Answered { head: bytes, body, source, left_out } = response_bytes(response, conn.is_head, keep_alive, is_http10);
    shared.app.warn_left_out(&request, &left_out);
    if let Some(source) = source {
        let bell = Bell::new(shared.weak(), None);
        conn.is_chunked = !is_http10;
        conn.flow = Some(Flow::new(source, bell, App::named(&request)));
    }
    drop(request);
    send_on(shared, conn, Outgoing::new(bytes, body), keep_alive, None)
}

/// Sends what the socket takes of a response: once it has all gone, the next piece of a body that is made as it is sent, or
/// what follows the response, as `after_answer` says; until then
/// the connection is parked with the rest, and closed if the client takes nothing for `write_timeout`, or if the
/// responses that wait are past `max_unsent_bytes` and it would wait longest. `slow` is `None` the first time.
fn send_on(shared: &Shared, mut conn: Conn, mut out: Outgoing, keep_alive: bool, mut slow: Option<Slow>) -> Option<Due> {
    // The clock is read only for a body that is made as it goes.
    let began = conn.flow.as_ref().map(|_| Instant::now());
    let mut sent = 0;
    loop {
        let pushed = conn.link.push(&mut out, SENT_PER_TURN.saturating_sub(sent));
        // The request has been answered and dropped with its body, so the body's room goes back, however long the client
        // takes.
        conn.held.release();
        let Ok(pushed) = pushed else {
            conn.link.cut();
            return None;
        };
        sent += pushed.moved;
        if let Some(slow) = slow.as_mut() {
            slow.moved = slow.moved.saturating_add(pushed.moved);
        }
        if !pushed.is_done {
            wait_for_client(shared, conn, out, keep_alive, slow, sent > 0);
            return None;
        }
        if conn.flow.is_none() {
            // Its place goes back first, so that no one cuts the connection for a response that has gone.
            drop(slow);
            return after_answer(shared, conn, keep_alive);
        }
        if let Some(slow) = slow.as_mut() {
            // Nothing of it waits while the next piece is made, however long that takes.
            slow.waiter.clear();
        }
        match next_piece(shared, &mut conn) {
            Next::Piece(next) => out = next,
            Next::Quiet => {
                drop(slow);
                park_quiet(shared, conn, keep_alive);
                return None;
            }
            // Without its last chunk, and over TLS without close_notify, so that the client doesn't take it for whole.
            Next::Failed => {
                conn.link.cut();
                return None;
            }
        }
        if sent >= SENT_PER_TURN || began.is_some_and(is_turn_over) {
            wait_for_client(shared, conn, out, keep_alive, slow, sent > 0);
            return None;
        }
    }
}

/// Parks a connection whose socket is to take more of a response, and whether it has taken some just now.
fn wait_for_client(shared: &Shared, mut conn: Conn, out: Outgoing, keep_alive: bool, slow: Option<Slow>, has_moved: bool) {
    let now = Instant::now();
    if slow.is_none() || has_moved {
        conn.deadline = time_after(now, shared.app.server_config().write_timeout);
    }
    // What went before it waited filled the socket's buffer, and says nothing of the client.
    let slow = slow.unwrap_or_else(|| Slow { waiter: Waiter::new(&shared.unsent), since: now, moved: 0 });
    conn.phase = Phase::Answer(out, keep_alive, slow);
    park(shared, conn);
    make_room(shared);
}

/// What the source of a response's body gave, as it goes on the connection.
enum Next {
    Piece(Outgoing),
    Quiet,
    Failed,
}

/// Asks the source of the connection's response for its next piece, and lets go of it at the end.
fn next_piece(shared: &Shared, conn: &mut Conn) -> Next {
    let Some(flow) = conn.flow.as_mut() else { return Next::Failed };
    let is_chunked = conn.is_chunked;
    match flow.pull(shared.stopping.load(Ordering::SeqCst)) {
        // A chunk of no bytes would end the body.
        Ok(Piece::Bytes(bytes)) if bytes.is_empty() => Next::Piece(Outgoing::new(Vec::new(), Body::default())),
        Ok(Piece::Bytes(mut bytes)) if is_chunked => {
            let size = format!("{:x}\r\n", bytes.len()).into_bytes();
            bytes.extend_from_slice(b"\r\n");
            Next::Piece(Outgoing::new(size, Body::from(bytes)))
        }
        Ok(Piece::Bytes(bytes)) => Next::Piece(Outgoing::new(Vec::new(), Body::from(bytes))),
        Ok(Piece::NotYet) => Next::Quiet,
        Ok(Piece::End) => {
            conn.flow = None;
            Next::Piece(Outgoing::new(if is_chunked { b"0\r\n\r\n".to_vec() } else { Vec::new() }, Body::default()))
        }
        Err(error) => {
            shared.app.report_body_failed(&flow.what, flow.made, &error);
            conn.flow = None;
            Next::Failed
        }
    }
}

/// Parks a connection whose response's source has nothing for now, with no deadline: its source or its client ends it.
fn park_quiet(shared: &Shared, mut conn: Conn, keep_alive: bool) {
    let Some(flow) = &conn.flow else { return };
    let (bell, is_endless) = (flow.bell.clone(), flow.is_endless);
    conn.deadline = time_after(Instant::now(), Duration::MAX);
    conn.phase = Phase::Quiet(keep_alive);
    park(shared, conn);
    // Looked at once it is parked: a wake or a stop before then found no connection to tell.
    if bell.is_rung() || (is_endless && shared.stopping.load(Ordering::SeqCst)) {
        bell.tell(shared);
    }
}

/// While the responses that wait for their clients hold more than `max_unsent_bytes`, cuts the one that would wait longest,
/// and frees what it held before it looks again. The caller holds no lock.
pub(crate) fn make_room(shared: &Shared) {
    if !shared.unsent.may_be_past_limit() {
        return;
    }
    let now = Instant::now();
    while let Some((id, place)) = shared.unsent.past_limit(now) {
        match place {
            Place::Http1(token, stream) => {
                // Shut first, so that a worker that has it in hand finds it so; a parked one is dropped here. A socket
                // that can't be shut is one whose client has gone, which no cut ended.
                if stream.shutdown(std::net::Shutdown::Both).is_ok() {
                    shared.unsent.count_cut();
                }
                drop(unpark(shared, token));
            }
            Place::Http2 => {
                #[cfg(test)]
                shared.window.cut.pass();
                let conn = shared.h2s.lock().unwrap().iter().find(|conn| conn.waiter() == id).cloned();
                // One that isn't there has closed, and its line went with it.
                if conn.is_some_and(|conn| h2::cut_longest(shared, &conn, now)) {
                    shared.unsent.count_cut();
                }
            }
        }
    }
}

/// A response has gone whole: closes the connection, parks it for its next request, or gives it back with that request
/// if the client sent it ahead.
fn after_answer(shared: &Shared, mut conn: Conn, keep_alive: bool) -> Option<Due> {
    if conn.is_unread {
        // The client may still be sending the body, as after a refusal, and gets as long.
        conn.deadline = time_after(Instant::now(), shared.app.server_config().body_timeout);
        linger(shared, conn);
        return None;
    }
    if !keep_alive {
        conn.link.close();
        return None;
    }
    let config = shared.app.server_config();
    // Until the next request begins, which `advance` sees, and at once if the client sent some of it ahead.
    conn.is_idle = true;
    conn.started = Instant::now();
    conn.give(config.idle_timeout.saturating_add(config.head_timeout));
    match advance(&mut conn, &shared.app) {
        Step::Ready(head, body, halfway) => return Some(Due::Request(conn, head, body, halfway)),
        Step::Upload(head, limit) => return Some(Due::Upload(conn, head, limit)),
        Step::Look(head) => return Some(Due::Look(conn, head)),
        Step::Fail(status) => return Some(Due::Fail(conn, status)),
        Step::Wait => park(shared, conn),
        Step::Refuse(failure, asked) => refuse(shared, conn, failure, asked),
        Step::Http2 => {}
    }
    None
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
    /// A whole request, with what its filters of the head alone left if they have run.
    Ready(Head, Vec<u8>, Option<Box<Halfway>>),
    /// The head of a request whose client waits to be told to send its body, and which has filters of the head alone.
    Look(Head),
    /// A request that has begun, and whose body, which stays the connection's phase, is to be answered with this status.
    Fail(Status),
    /// The head of a request whose handler takes the body as it comes, and the most bytes that it may have; none for one that
    /// no route takes and whose client waits to be told to send its body.
    Upload(Head, u64),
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
fn advance(conn: &mut Conn, app: &App) -> Step {
    let config = app.server_config();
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
        // Read from the first bytes, since a head that never comes whole or can't be parsed is answered too.
        conn.is_head = conn.inbox.first(HEAD_REQUEST.len()) == HEAD_REQUEST;
        // The head's time starts at its first byte, once for each request: neither its later bytes nor the empty lines
        // before it, one of which may be half here, move the deadline.
        let first = conn.inbox.first(2);
        if conn.is_idle && !first.is_empty() && first != b"\r" {
            conn.is_idle = false;
            conn.give(config.head_timeout);
        }
        let Some(raw_head) = conn.inbox.take_head() else {
            if conn.inbox.len() > config.max_head_bytes {
                return Step::Refuse(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE), None);
            }
            return Step::Wait;
        };
        // From the head's end, whatever comes of it: a refusal lingers no longer than the body might have taken (#131).
        conn.give(config.body_timeout);
        // A head that came whole in one read is held to the limit too, not only one that is still arriving.
        if raw_head.len() > config.max_head_bytes {
            return Step::Refuse(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE), None);
        }
        let head = match parse_head(&raw_head) {
            Ok(head) => head,
            Err(failure) => return Step::Refuse(failure, None),
        };
        let has_body = head.is_chunked || head.content_length.unwrap_or(0) > 0;
        let raw_path = head.target.split('?').next().unwrap_or_default();
        let is_waiting = has_body && head.expects_continue && conn.inbox.len() == 0;
        // No route takes its body, so its client isn't told to send it (RFC 9110, 10.1.1), and nothing of it is held or held
        // to a limit: the filters run on the head, and the router's answer follows (#232).
        if is_waiting && !app.has_route(head.method, raw_path) {
            return Step::Upload(head, 0);
        }
        if let Some(limit) = if has_body { app.pieces_limit(head.method, raw_path) } else { None } {
            let length = if head.is_chunked { usize::MAX } else { head.content_length.unwrap_or(0) };
            if !head.is_chunked && length as u64 > limit {
                return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE), Some(Asked::of(&head)));
            }
            // No more of it than this is held at once, however long it is.
            if !conn.held.grow_to(length.min(PIECE_ROOM)) {
                return Step::Refuse(Failure::Answer(Status::SERVICE_UNAVAILABLE), Some(Asked::of(&head)));
            }
            return Step::Upload(head, limit);
        }
        if !head.is_chunked && head.content_length.unwrap_or(0) > config.max_body_bytes {
            return Step::Refuse(Failure::Answer(Status::PAYLOAD_TOO_LARGE), Some(Asked::of(&head)));
        }
        // The body's room is taken whole as its head comes, so that it is refused before a client that waits for
        // `100 Continue` sends it; a chunked body takes its room as it comes.
        if !head.is_chunked && !conn.held.grow_to(head.content_length.unwrap_or(0)) {
            return Step::Refuse(Failure::Answer(Status::SERVICE_UNAVAILABLE), Some(Asked::of(&head)));
        }
        if is_waiting {
            // The filters of the head alone answer before the client is told, and the length and the room have come first, as
            // for any body (#234).
            if app.has_head_filter(raw_path) {
                return Step::Look(head);
            }
            if !send_continue(&mut conn.link) {
                return Step::Refuse(Failure::Closed, None);
            }
        }
        conn.phase = Phase::Body(head, Vec::new(), None);
    }
    let Phase::Body(head, mut body, halfway) = mem::replace(&mut conn.phase, Phase::Head) else { return Step::Wait };
    if head.is_chunked {
        let failed = loop {
            match conn.inbox.take_chunk(&mut body, config.max_body_bytes) {
                Chunk::Data if !conn.held.grow_to(body.len()) => break Some(Status::SERVICE_UNAVAILABLE),
                Chunk::Data => {}
                Chunk::Last => return Step::Ready(head, body, halfway),
                Chunk::Bad | Chunk::TrailersTooLarge => break Some(Status::BAD_REQUEST),
                Chunk::TooLarge => break Some(Status::PAYLOAD_TOO_LARGE),
                Chunk::More => break None,
            }
        };
        // What waits in the inbox is the chunk that is still arriving, which counts as it comes too, so that a client
        // can't hold most of a large chunk for nothing (#98). Its size line is no body, so one of the largest size fits.
        let is_held = failed.is_some() || conn.held.grow_to(body.len().saturating_add(conn.inbox.len()).min(config.max_body_bytes));
        if let Some(status) = failed.or(if is_held { None } else { Some(Status::SERVICE_UNAVAILABLE) }) {
            if halfway.is_none() {
                return Step::Refuse(Failure::Answer(status), Some(Asked::of(&head)));
            }
            // The observers have seen it start, so it ends as a request that has begun.
            conn.phase = Phase::Body(head, Vec::new(), halfway);
            return Step::Fail(status);
        }
    } else if let Some(whole) = conn.inbox.take(head.content_length.unwrap_or(0)) {
        return Step::Ready(head, whole, halfway);
    }
    conn.phase = Phase::Body(head, body, halfway);
    Step::Wait
}

/// Writes `100 Continue` without waiting; `false` if the socket didn't take it all at once, which a client that
/// has read its earlier responses never causes.
fn send_continue(link: &mut Link) -> bool {
    const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    link.send(CONTINUE).is_ok()
}

/// Answers a request that can't be served, without waiting for the client, and ends the connection, which lingers while
/// the rest of the request comes. The app's observers hear of it first, so that what the client sees next is already
/// observed.
fn refuse(shared: &Shared, mut conn: Conn, failure: Failure, asked: Option<Asked>) {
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
            is_secure: conn.link.is_secure(),
            elapsed: conn.started.elapsed(),
        });
        let Answered { head: mut bytes, body, .. } = response_bytes(refusal(status), conn.is_head, false, false);
        bytes.extend_from_slice(body.as_slice());
        if conn.link.send(&bytes).is_ok() {
            return linger(shared, conn);
        }
    }
    conn.link.close();
}

/// Shuts the server's side of a connection that has had its last answer, or whose secure layer failed and has its alert
/// to send, and parks it to read and drop what its client still sends (RFC 9112, 9.6). Closed at once, Linux would
/// answer the rest of a body with a reset, which fails a client that writes it all before it reads, and may take back
/// the answer that has come. It holds a descriptor and its place under `max_connections`, and nothing of the request,
/// its body's room or the secure layer; the poller may call it, as it doesn't wait.
fn linger(shared: &Shared, mut conn: Conn) {
    if conn.link.finish().is_err() {
        return conn.link.close();
    }
    conn.inbox = Inbox::new();
    conn.opening = None;
    conn.held.release();
    conn.tracked.linger();
    conn.is_unread_late = false;
    // The request's own deadline, which for one that has run out of time has passed.
    let quiet = Instant::now() + Duration::from_millis(LINGER_MILLIS);
    conn.phase = Phase::Lingering(conn.deadline.max(quiet));
    conn.deadline = quiet;
    park(shared, conn);
}

/// Reads and drops a turn's worth of what the client of a refused connection still sends, over TLS without opening it,
/// and closes the connection once the client has, or at `until`.
fn drop_what_comes(shared: &Shared, mut conn: Conn, until: Instant) {
    let mut chunk = [0u8; 8192];
    for _ in 0..READS_PER_TURN {
        match conn.link.read_raw(&mut chunk) {
            Arrived::Bytes(count) if count == chunk.len() => {}
            Arrived::Bytes(_) | Arrived::Nothing => break,
            Arrived::Ended | Arrived::Failed => return,
        }
    }
    // Looked at here too, since the poller sees only parked connections, and one that sends all the time seldom is.
    let now = Instant::now();
    if now >= until {
        return conn.link.close();
    }
    conn.deadline = until.min(now + Duration::from_millis(LINGER_MILLIS));
    park(shared, conn);
}

/// The response to a request that the server refuses with `status`: a 503, for a limit, asks the client to come back
/// in a second.
pub(crate) fn refusal(status: Status) -> Response {
    let response = Response::text(status.reason()).with_status(status);
    if status == Status::SERVICE_UNAVAILABLE {
        return response.with_header("Retry-After", RETRY_AFTER_SECONDS);
    }
    response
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
    // RFC 9112, 3.2.2: an absolute form's authority is the host asked for, and the `Host` that came is ignored.
    let fields = match parsed.authority {
        Some(authority) => head::with_host(parsed.fields, authority),
        None => parsed.fields,
    };
    let mut headers = Vec::with_capacity(fields.len());
    for field in fields {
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

/// A response as it goes on an HTTP/1.1 connection.
struct Answered {
    head: Vec<u8>,
    /// Empty if none is to follow, as after a request whose method was HEAD, or if `source` makes it.
    body: Body,
    source: Option<Box<dyn BodySource>>,
    /// The names of the headers that can't be sent and were left out, for `App::warn_left_out`.
    left_out: Vec<String>,
}

fn response_bytes(mut response: Response, head_only: bool, keep_alive: bool, is_http10: bool) -> Answered {
    let status = response.status();
    let source = response.take_source();
    let body = response.take_body();
    let mut left_out = Vec::new();
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(response.headers().iter().count() + 4);
    lines.push(format!("HTTP/1.1 {} {}", status.code(), status.reason()).into_bytes());
    for (name, value) in response.headers().iter() {
        let is_ours = name.eq_ignore_ascii_case("Content-Length")
            || name.eq_ignore_ascii_case("Transfer-Encoding")
            || name.eq_ignore_ascii_case("Connection")
            || name.eq_ignore_ascii_case("Date");
        if is_ours {
            continue;
        }
        if !head::is_token(name.as_bytes()) {
            left_out.push(name.clone());
            continue;
        }
        let mut line = Vec::with_capacity(name.len() + 2 + value.len());
        line.extend_from_slice(name.as_bytes());
        line.extend_from_slice(b": ");
        line.extend_from_slice(value.as_bytes());
        lines.push(line);
    }
    lines.push(format!("Date: {}", http_date_now()).into_bytes());
    if source.is_none() && !status.forbids_body() {
        lines.push(format!("Content-Length: {}", body.len()).into_bytes());
    }
    // What isn't to be sent is dropped here, before anything of it is made.
    let source = source.filter(|_| !head_only && !status.forbids_body());
    if source.is_some() && !is_http10 {
        lines.push(b"Transfer-Encoding: chunked".to_vec());
    }
    if !keep_alive {
        lines.push(b"Connection: close".to_vec());
    } else if is_http10 {
        lines.push(b"Connection: keep-alive".to_vec());
    }
    // A line with a CR, an LF or a NUL in it is left out, so no value can add a header of its own.
    let out = wire::head_bytes(&lines);
    // `head_bytes` has looked at every byte, and its length tells whether it left a line out, so a response with nothing
    // wrong isn't looked at again.
    if out.len() < lines.iter().map(|line| line.len() + 2).sum::<usize>() + 2 {
        for line in lines.iter().filter(|line| !wire::is_clean(line)) {
            let name = line.split(|&byte| byte == b':').next().unwrap_or_default();
            left_out.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    let body = if head_only || status.forbids_body() { Body::default() } else { body };
    Answered { head: out, body, source, left_out }
}
