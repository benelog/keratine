//! A server's side of one HTTP/2 connection, without I/O: what came is given to `receive`, whole requests are taken
//! by `take_events`, a response goes in by `respond`, and what to send is taken from `take_output`.
//!
//! A response whose body isn't whole yet goes in by `start_response`, and its body by `send_data` a piece at a time.
//! What the client's windows don't take waits on its stream, and `data_room` says how much more is worth making; one
//! with nothing to send stays open and costs nothing. `take_stopped` names those that ended before their bodies did.
//!
//! The streams are the client's, odd and rising (5.1.1). Each is open from its HEADERS until the client ends it,
//! and closed once the response has ended too, or either side has reset it (5.1); `rules.rt` decides which frames a
//! stream's state takes, and `request.rt` reads its head, both with contracts that the build proves. A stream whose
//! request has been given out is "in hand" until the caller answers it, and it counts against
//! `SETTINGS_MAX_CONCURRENT_STREAMS` until then even if the client resets it, so a client that opens and resets
//! streams at once can't make the server run more requests at a time than that.
//!
//! Flow control runs both ways (5.2, 6.9). A response's DATA goes out as the client's windows allow, and waits for
//! WINDOW_UPDATE; the responses that wait for the connection's window take turns, a DATA frame each. A request's body
//! is given back to the connection's window as it comes, but to a stream's own window only while the bodies that the
//! connection holds come to no more than `max_body_bytes`, or for the oldest stream that is still sending one, so that
//! one connection holds about what one HTTP/1.1 connection may, and the oldest body always finishes. The window of that
//! oldest one, if its head says how long it is, grows with what has come (`grant_windows`). A client that holds its body
//! back with `expect: 100-continue` is told to send it by an interim 100, once the head is accepted, by the caller's
//! `HeadCheck` too if it set one, and the body has its room; or it isn't, where the `HeadCheck` says that the answer
//! needs no body (`wants_body`). Where it says that the caller looks at the head first (`looks_first`), the head is given
//! out as `Event::Check`, the caller answers it or says `accept_body`, and only then does the client get its 100; the body
//! follows whole, as `Event::Body`.
//!
//! A body needn't fit in memory: a request whose head the caller's `HeadCheck` says to give in pieces is given out as
//! `Event::Head` before its body, and the caller takes that with `take_body` as it comes. What it hasn't taken is held to
//! the stream's window, which opens again only as the caller comes back for more, so a slow caller holds back that stream
//! and no other: the connection's window goes back as DATA comes, as for every body. A window lets a client send no more
//! than its bytes in a round trip, so where the caller takes half of one within two round trips it grows, twofold each
//! time and up to `max_piece_window`, as far as the `Room` has some to spare (`growth`).
//!
//! There is no clock here: `receive`, `respond` and `expire` take the time, and `expire` enforces the timeouts.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kera_hpack::{Decoder, Encoder, Field, HpackError};

use crate::frame::{self, FrameError, FrameHeader};
use crate::request::{self, RequestHead};
use crate::rules::{self, Preface, StreamState};
use crate::{
    write, ErrorCode, H2Error, DEFAULT_MAX_FRAME_SIZE, DEFAULT_WINDOW, MAX_WINDOW, SETTINGS_HEADER_TABLE_SIZE,
    SETTINGS_INITIAL_WINDOW_SIZE, SETTINGS_MAX_CONCURRENT_STREAMS, SETTINGS_MAX_FRAME_SIZE,
    SETTINGS_MAX_HEADER_LIST_SIZE,
};

/// What the server asks of a client, and its limits on what the client sends.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Sent as `SETTINGS_MAX_CONCURRENT_STREAMS`: the most streams a client may have open, counting those whose
    /// requests are being handled.
    pub max_concurrent_streams: u32,
    /// Each stream's receive window, sent as `SETTINGS_INITIAL_WINDOW_SIZE`; at least 65,535.
    pub stream_window: u32,
    /// The most that the window of a stream grows to while the caller takes its body in pieces as fast as it comes; no
    /// more than `stream_window` keeps it as it is.
    pub max_piece_window: u32,
    /// The connection's receive window, for all its streams together; at least 65,535. It is given back as DATA comes,
    /// so it holds a client back only by the round trip: what a connection holds is bounded by its streams' windows.
    pub connection_window: u32,
    /// Sent as `SETTINGS_MAX_HEADER_LIST_SIZE`, and the HPACK decoder's limit on a decoded field block.
    pub max_header_list_size: u32,
    /// The most bytes that one field block may take in HEADERS and its CONTINUATION frames, before HPACK reads it.
    pub max_header_block: usize,
    /// The most bytes of one request's body, and of the bodies that one connection holds before it stops giving
    /// streams their windows back.
    pub max_body_bytes: usize,
    /// How many frames in a row may come that carry nothing of a request: SETTINGS, PING, PRIORITY, RST_STREAM,
    /// GOAWAY, empty DATA and CONTINUATION, frames on closed streams, and frames of unknown types. DATA with bytes
    /// that the server sends starts the count again, as a request does.
    pub max_idle_frames: u32,
    /// How many streams the client may reset before their responses end, or have refused for opening too many,
    /// beyond the number of responses that ended; more end the connection with `ENHANCE_YOUR_CALM`.
    pub max_resets: u32,
    /// How much of a body given by `send_data` may wait on its stream for the client's windows before `data_room` asks
    /// for no more; at least 1.
    pub max_waiting_data: usize,
    /// How long a field block may take to come whole, from its HEADERS to its last CONTINUATION.
    pub head_timeout: Duration,
    /// How long a request's body may take to come whole, from its head; of one that the caller takes in pieces, how long
    /// each wait for more of it may be.
    pub body_timeout: Duration,
    /// How long a response may wait for the client's windows: for its stream's own window, since its last DATA; for the
    /// connection's alone, which the streams share in turns, since the last DATA of any stream.
    pub write_timeout: Duration,
    /// How long a connection may stay with no stream open before the server ends it with GOAWAY.
    pub idle_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> ServerConfig {
        ServerConfig {
            max_concurrent_streams: 100,
            stream_window: DEFAULT_WINDOW,
            max_piece_window: 4 * 1024 * 1024,
            connection_window: 16 * 1024 * 1024,
            max_header_list_size: 16 * 1024,
            max_header_block: 16 * 1024,
            max_body_bytes: 10 * 1024 * 1024,
            max_idle_frames: 1000,
            max_resets: 100,
            max_waiting_data: 64 * 1024,
            head_timeout: Duration::from_secs(10),
            body_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(10),
        }
    }
}

/// What the client asked, for the caller to answer with `respond`.
pub enum Event {
    /// A request whose head and body have come whole.
    Request { stream: u32, head: RequestHead, body: Vec<u8> },
    /// A request whose head has come and whose body the `HeadCheck` said to give in pieces: the caller says that it wants
    /// the body with `accept_body` and takes it with `take_body`, or answers without it. One that has no body comes as
    /// `Request`.
    ///
    /// Or one whose client waits for a 100 and whose body the `HeadCheck` said that nobody wants: the caller answers it
    /// without the body, as `accept_body` and `take_body` find none, and what comes of it is dropped.
    Head { stream: u32, head: RequestHead },
    /// The head of a request whose client waits for a 100, whose body the caller takes whole, and which the `HeadCheck` said
    /// that the caller looks at first. Its body has its room. The caller answers it without the body, whose rest is dropped
    /// then, or says that it wants the body with `accept_body`, after which it comes as `Event::Body`. The client's time for
    /// the body runs from `accept_body` on.
    Check { stream: u32, head: RequestHead },
    /// The body of a request that came as `Check` and that the caller accepted, for it to answer with `respond`: whole, or
    /// why it never will be, in which case what more comes of it is dropped, as for `TooLarge`.
    Body { stream: u32, body: Result<Vec<u8>, Shortfall> },
    /// A request whose body is longer than `max_body_bytes`, or whose `content-length` says it will be; the rest of
    /// it is dropped, and once the response has ended the stream is reset with `NO_ERROR` (8.1).
    TooLarge { stream: u32, head: RequestHead },
    /// A request whose body didn't come whole within `body_timeout`, which goes as `TooLarge` does.
    TimedOut { stream: u32, head: RequestHead },
    /// A request whose body the connection's `Room` had no room for, when its head came with a `content-length` or as
    /// its DATA came without one; it goes as `TooLarge` does, and the caller answers that it may come again later.
    Busy { stream: u32, head: RequestHead },
    /// A request whose head the connection's `HeadCheck` refused, with the status that it gave, as the head came; it
    /// goes as `TooLarge` does.
    Refused { stream: u32, head: RequestHead, status: u16 },
}

impl Event {
    /// The stream that it came on, which `respond` or `refuse` answers.
    pub fn stream(&self) -> u32 {
        match self {
            Event::Request { stream, .. }
            | Event::Head { stream, .. }
            | Event::Check { stream, .. }
            | Event::Body { stream, .. }
            | Event::TooLarge { stream, .. }
            | Event::TimedOut { stream, .. }
            | Event::Busy { stream, .. }
            | Event::Refused { stream, .. } => *stream,
        }
    }
}

/// Why the body of a request that came as `Event::Check` never comes whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortfall {
    /// It is longer than `max_body_bytes`.
    TooLarge,
    /// It didn't come whole within `body_timeout`.
    TimedOut,
    /// The connection's `Room` had none for more of it.
    Busy,
}

/// What a program asks of a request's head beyond what HTTP/2 does (`set_head_check`), such as a `host` or a method
/// that it knows.
///
/// Each head that isn't malformed is shown to it once, as it comes: before its length is held to `max_body_bytes`,
/// before its body takes any `Room`, and before a client that waits for a 100 is told to send the body. It runs inside
/// `receive`, so it only looks at the head.
pub trait HeadCheck: Send + Sync {
    /// The status to refuse the request with, or `None` to go on with it.
    fn refusal(&self, head: &RequestHead) -> Option<u16>;

    /// The most bytes of a body that the program takes in pieces (`Event::Head`), or `None` for one that it takes whole
    /// and that `max_body_bytes` bounds. Asked of each head that isn't refused.
    fn takes_pieces(&self, _head: &RequestHead) -> Option<u64> {
        None
    }

    /// Whether the answer to a request whose client waits for a 100 needs the body (RFC 9110, 10.1.1). Asked of each such
    /// head that isn't refused and doesn't end its stream, before its length is held to a limit and before its body takes
    /// any `Room`. If not, the client gets no 100, and the request is given out at once, as `Event::Head`, for an answer by
    /// its head alone.
    fn wants_body(&self, _head: &RequestHead) -> bool {
        true
    }

    /// Whether the caller looks at the head of a request whose client waits for a 100 before that is told to send the body,
    /// which the caller takes whole. Asked of each such head whose body `wants_body` wants and `takes_pieces` leaves whole.
    /// If so, and the body's length and its `Room` allow it, the request is given out as `Event::Check`.
    fn looks_first(&self, _head: &RequestHead) -> bool {
        false
    }
}

/// What `take_body` found of a body that the caller takes in pieces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyPart {
    /// Nothing more has come yet.
    Waiting,
    /// What has come since the last piece, no longer than `stream_window`, with the rest left for the next; the body is
    /// whole if `is_last`, and only then may `bytes` be empty. A caller whose `Room` keeps buffers gives it `bytes` when
    /// it is done with them (`Room::take_back`).
    Piece { bytes: Vec<u8>, is_last: bool },
    /// The body went past the limit that `takes_pieces` gave. What comes of it is dropped, and the caller answers.
    TooLarge,
    /// Nothing came for `body_timeout` while the caller waited for more. It goes as `TooLarge` does.
    TimedOut,
}

/// Room for request bodies that many connections share, such as a server's budget of memory (`set_room`).
///
/// A stream takes room for its body when its head comes, as much as its `content-length` says, or as its DATA comes
/// if it has none, or a stream's window at most for one that is given in pieces, which holds no more, and as much again as
/// that window grows by; it gives the room back once its response has been handed in, or once it is refused or reset, so a
/// body counts from its head until it has been answered, its time in the caller's hands included. When the connection
/// fails or is abandoned, the bodies still arriving give theirs back at once, and one in the caller's hands once it is
/// answered, though the answer goes nowhere.
pub trait Room: Send + Sync {
    /// Takes `bytes` more, if there is room for them; if there isn't, nothing changes.
    fn take(&self, bytes: usize) -> bool;
    /// Takes `bytes` more for a body that goes on without them, only slower, if there is room to spare: an implementation
    /// may keep some for the bodies that would be refused.
    fn take_spare(&self, bytes: usize) -> bool {
        self.take(bytes)
    }
    /// Gives back `bytes` that `take` took.
    fn give(&self, bytes: usize);
    /// An empty buffer for a piece of a body that is given in pieces, with memory for `bytes`. An implementation that keeps
    /// those that come back spares each thread's heap the memory of the buffers that it allocated and another thread
    /// freed.
    fn buffer(&self, bytes: usize) -> Vec<u8> {
        Vec::with_capacity(bytes)
    }
    /// Takes back a buffer that nothing reads any more: one whose piece the caller never took, or one that the caller is
    /// done with and hands in itself. It may be of any size, since a body that is shorter than a piece gets none from
    /// `buffer`, and may have bytes in it.
    fn take_back(&self, _buffer: Vec<u8>) {}
}

/// A response whose body waits for the client's windows (`ServerConnection::waiting`).
#[derive(Clone, Copy, Debug)]
pub struct WaitingResponse {
    pub stream: u32,
    /// The bytes of the whole body, which stays in memory until the last of it has gone to the output; 0 for one that is
    /// `'static`, which takes none. Of a body in parts, the pieces that wait and what is in memory with them.
    pub held: usize,
    /// The bytes that have yet to go.
    pub left: usize,
    /// The bytes that have gone since it began to wait, as `respond` or `send_data` ended.
    pub moved: usize,
    pub since: Instant,
}

/// Why a request is given out before its body has come whole.
#[derive(Clone, Copy)]
enum Early {
    TooLarge,
    TimedOut,
    Busy,
    Refused(u16),
    /// Its client waits for a 100, and the answer needs no body.
    Unwanted,
}

/// Whether the caller looks at a request's head before the client is told to send the body, which it takes whole.
#[derive(Clone, Copy)]
enum Look {
    None,
    /// It is looking: the head is in its hands. With what ended the body meanwhile, if the client sent it all the same.
    Now(Option<Shortfall>),
    /// It wants the body.
    Done,
}

/// One of the client's streams.
struct Stream {
    id: u32,
    state: StreamState,
    /// The request's head, until it is given out.
    head: Option<RequestHead>,
    body: Vec<u8>,
    /// DATA's bytes so far, without padding.
    received: u64,
    content_length: Option<u64>,
    /// What the client may still send on the stream.
    receive_window: i64,
    /// What the server may still send on the stream.
    send_window: i64,
    /// Bytes that came and that no WINDOW_UPDATE has given back to the stream yet.
    taken: u32,
    /// When the body began to come, or since when the response waits for the stream's own window: when its DATA last
    /// went out. While that window is open, it waits for the connection's, and `data_since` counts too.
    since: Instant,
    /// The request has been given out, and its response hasn't come.
    in_hand: bool,
    /// The request was given out before its end, as too large or too late, and what more comes of it is dropped.
    refusing: bool,
    /// Either side has reset it, with this code; the server, if `by_server`.
    reset: bool,
    by_server: bool,
    reset_code: ErrorCode,
    /// The response has begun by `start_response`, and the caller has yet to end its body.
    in_parts: bool,
    /// The response's body that has yet to go out, from `sent`; of one in parts, what was given of it.
    out: Cow<'static, [u8]>,
    sent: usize,
    /// When the response began to wait for the client's windows, and how much of it has gone since.
    waits_since: Instant,
    moved: usize,
    /// What it took of the connection's `Room` for its body, until it is answered, refused or reset.
    room: usize,
    /// The most bytes its body may have.
    max_body: u64,
    /// Its body as the caller takes it, if it does so in pieces, and then `body` stays empty.
    pieces: Option<Pieces>,
    look: Look,
}

/// How far the caller has taken a body in pieces.
struct Pieces {
    /// What has come and the caller hasn't taken, as the pieces that it will take.
    arrived: Arrived,
    /// The stream's window now, and how much of it has been given back since when, until that is half of it: from when the
    /// caller first wanted the body.
    window: u32,
    returned: u32,
    returned_since: Instant,
    /// The client waits for a 100 before it sends the body.
    awaits_continue: bool,
    /// The caller wants the body, so the client's time runs.
    is_wanted: bool,
    /// The length of the piece in the caller's hands, which the stream's window gets back once it asks for the next.
    lent: usize,
    /// The last piece has been taken.
    is_over: bool,
    /// The body has gone on for too long, in bytes or in time, and the caller has yet to hear of it.
    failure: Option<Overrun>,
}

#[derive(Clone, Copy)]
enum Overrun {
    TooLarge,
    TimedOut,
}

/// The bytes of a body that wait for its caller, in chunks of at most a piece each, so that taking one copies nothing and
/// lets its memory go to the next.
struct Arrived {
    chunks: VecDeque<Vec<u8>>,
    length: usize,
    /// Where the chunks' memory comes from and goes back to.
    room: Option<Arc<dyn Room>>,
}

impl Arrived {
    fn new(room: Option<Arc<dyn Room>>) -> Arrived {
        Arrived { chunks: VecDeque::new(), length: 0, room }
    }

    /// Adds `data` behind the rest. No chunk takes memory for more than `most` bytes, so many small frames take no more than
    /// a few large ones. A chunk of a body that `is_long`, which has at least `most` bytes of room, takes that much at
    /// once, so that one buffer serves any of them; one of a shorter body grows as it fills.
    fn push(&mut self, data: &[u8], most: usize, is_long: bool) {
        self.length = self.length.saturating_add(data.len());
        let mut data = data;
        while !data.is_empty() {
            let is_full = self.chunks.back().is_none_or(|last| last.len() >= most);
            if is_full {
                self.chunks.push_back(match &self.room {
                    Some(room) if is_long => room.buffer(most),
                    _ => Vec::with_capacity(if is_long { most } else { 0 }),
                });
            }
            let Some(last) = self.chunks.back_mut() else { return };
            let (now, later) = data.split_at(data.len().min(most.saturating_sub(last.len()).max(1)));
            if last.capacity() - last.len() < now.len() {
                let wanted = last.capacity().saturating_mul(2).min(most).max(last.len() + now.len());
                last.reserve_exact(wanted - last.len());
            }
            last.extend_from_slice(now);
            data = later;
        }
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let chunk = self.chunks.pop_front()?;
        self.length = self.length.saturating_sub(chunk.len());
        Some(chunk)
    }

    fn clear(&mut self) {
        self.length = 0;
        for chunk in std::mem::take(&mut self.chunks) {
            if let Some(room) = &self.room {
                room.take_back(chunk);
            }
        }
    }
}

impl Drop for Arrived {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Stream {
    fn is_sending(&self) -> bool {
        self.sent < self.out.len()
    }

    /// Whether the client is still sending the request's body, and the server is still taking it.
    fn is_receiving(&self) -> bool {
        let is_ours = self.head.is_some() || matches!(self.look, Look::Done);
        !self.reset && !self.in_hand && !self.refusing && !rules::remote_ended(self.state) && is_ours
    }

    /// Whether the caller takes the request's body in pieces and more of it may come.
    fn is_giving_pieces(&self) -> bool {
        self.pieces.is_some() && self.in_hand && !self.reset && !self.refusing && !rules::remote_ended(self.state)
    }

    /// Whether the client has let the caller wait for more of the body since `since`.
    fn is_awaited(&self) -> bool {
        self.is_giving_pieces()
            && self.pieces.as_ref().is_some_and(|pieces| pieces.arrived.length == 0 && pieces.is_wanted && pieces.lent == 0)
    }

    /// The bytes to give back to the stream's window: of a body in pieces, those that the caller is done with.
    fn returnable(&self) -> u32 {
        match &self.pieces {
            Some(pieces) if !self.refusing => {
                let held = pieces.arrived.length.saturating_add(pieces.lent);
                self.taken.saturating_sub(u32::try_from(held).unwrap_or(u32::MAX))
            }
            _ => self.taken,
        }
    }

    /// How much more the window of a body that is taken whole, and whose head says how long it is, is to let the client
    /// send: in all as much as has come and `first` more, or the rest of the body if that is less, so that it at least
    /// doubles in each round trip. None before that is half of `first`, or the rest.
    fn whole_growth(&self, first: u32) -> u32 {
        let rest = self.content_length.unwrap_or(0).saturating_sub(self.received).min(u64::from(MAX_WINDOW));
        let wanted = rest.min(self.received.saturating_add(u64::from(first)));
        let more = u32::try_from((wanted as i64).saturating_sub(self.receive_window)).unwrap_or(0);
        if more >= first / 2 || wanted == rest { more } else { 0 }
    }

    /// How much larger a window of the body in pieces is worth having now that `count` bytes of it go back. Each time that
    /// half of it has: as much again, up to `most`, if that took less than two of the client's `round_trip`s, since a client
    /// that the window holds back sends one window in each. A caller that is slower than the line, or a line that is slower
    /// than the window, takes longer. None for a body whose rest fits the window as it is.
    fn growth(&mut self, count: u32, round_trip: Option<Duration>, most: u32, now: Instant) -> u32 {
        let left = self.content_length.unwrap_or(self.max_body).saturating_sub(self.received);
        let Some(pieces) = &mut self.pieces else { return 0 };
        pieces.returned = pieces.returned.saturating_add(count);
        if pieces.returned < pieces.window / 2 {
            return 0;
        }
        let took = now.saturating_duration_since(pieces.returned_since);
        pieces.returned = 0;
        pieces.returned_since = now;
        if left <= u64::from(pieces.window) || round_trip.is_none_or(|round_trip| took >= round_trip.saturating_mul(2)) {
            return 0;
        }
        pieces.window.min(most.saturating_sub(pieces.window))
    }

    /// Lets go of what came of the body, and gives what that was of the bytes that the connection counts as buffered,
    /// where a body in pieces isn't.
    fn drop_body(&mut self) -> usize {
        if let Some(pieces) = &mut self.pieces {
            pieces.arrived.clear();
        }
        std::mem::take(&mut self.body).len()
    }

    /// The response has been handed in: what more comes of a body in pieces is dropped, and of one that the caller never
    /// asked for. Gives what `drop_body` does.
    fn let_request_go(&mut self) -> usize {
        self.in_hand = false;
        self.room = 0;
        if self.pieces.is_some() || matches!(self.look, Look::Now(_)) {
            self.refusing |= !rules::remote_ended(self.state);
        }
        self.drop_body()
    }

    fn is_done(&self) -> bool {
        !self.in_hand && !self.is_sending() && (self.reset || self.state == StreamState::Ended)
    }

    /// Why the response stopped, once the stream has been reset.
    fn why_stopped(&self) -> H2Error {
        if self.by_server {
            H2Error::ResetHere(self.reset_code, UNFINISHED)
        } else {
            H2Error::Reset(self.reset_code)
        }
    }

    /// Puts a piece of the body behind what waits. What has gone is dropped once it is half of what is held, so that
    /// many small pieces cost a copy each and no more.
    fn append(&mut self, data: Cow<'static, [u8]>) {
        if !self.is_sending() {
            self.out = data;
            self.sent = 0;
            return;
        }
        let left = self.out.len() - self.sent;
        if let Cow::Owned(bytes) = &mut self.out {
            if self.sent < left {
                bytes.extend_from_slice(&data);
                return;
            }
        }
        let mut joined = Vec::with_capacity(left.saturating_add(data.len()));
        joined.extend_from_slice(&self.out[self.sent..]);
        joined.extend_from_slice(&data);
        self.out = Cow::Owned(joined);
        self.sent = 0;
    }
}

/// A field block that HEADERS started and that waits for CONTINUATION.
struct OpenBlock {
    stream: u32,
    end_stream: bool,
    /// The HEADERS frame named the stream itself as its dependency (5.3.1).
    depends_on_itself: bool,
    bytes: Vec<u8>,
    since: Instant,
}

/// Where a stream that a frame names stands.
enum Lookup {
    /// The client hasn't opened it, so it can name it only in HEADERS and PRIORITY.
    Idle,
    /// It was open and is closed; `known` if it is one of the streams closed lately, and then `by_server` if the
    /// server reset it, so that frames still on their way are dropped.
    Closed { known: bool, by_server: bool },
    Found(usize),
}

/// How many closed streams are remembered, to tell frames that were on their way from frames on a stream that the
/// client knows is closed.
const REMEMBERED: usize = 128;

/// The highest stream id there is, 2^31 - 1, which the first GOAWAY of a graceful shutdown names (RFC 9113, 6.8).
const LAST_STREAM_ID: u32 = 0x7fff_ffff;

/// A connection error: the code for GOAWAY, and why.
type Fault = (ErrorCode, &'static str);

fn frame_fault(error: FrameError) -> Fault {
    match error {
        FrameError::TooLong => (ErrorCode::FRAME_SIZE_ERROR, "a frame is longer than SETTINGS_MAX_FRAME_SIZE"),
        FrameError::BadLength => (ErrorCode::FRAME_SIZE_ERROR, "a frame's length is wrong for its type"),
        FrameError::BadPadding => (ErrorCode::PROTOCOL_ERROR, "a frame's padding is as long as its payload"),
    }
}

/// A server's side of one HTTP/2 connection.
pub struct ServerConnection {
    config: ServerConfig,
    encoder: Encoder,
    decoder: Decoder,
    output: Vec<u8>,
    inbox: Vec<u8>,
    has_preface: bool,
    has_settings: bool,
    /// When the server's SETTINGS went to the output, and how long the client took to acknowledge them.
    began: Instant,
    round_trip: Option<Duration>,
    streams: Vec<Stream>,
    /// A response may wait for the client's windows; while this is false none does, and `waiting` needn't look.
    may_wait: bool,
    /// The stream that sent the last DATA, and when: the next turn is of a stream after it. It is kept by its
    /// identifier, which says whose turn it is even once the stream has gone.
    data_last: u32,
    data_since: Instant,
    /// The highest stream the client has opened.
    highest: u32,
    /// Streams closed lately: the identifier, and whether the server reset it.
    closed: Vec<(u32, bool)>,
    peer_max_frame_size: u32,
    peer_initial_window: u32,
    /// What the server may still send on the connection.
    send_window: i64,
    /// What the client may still send on the connection.
    receive_window: i64,
    /// Bytes that came and that no WINDOW_UPDATE has given back to the connection yet.
    taken: u32,
    /// Bytes of bodies that the streams hold and haven't given out.
    buffered: usize,
    block: Option<OpenBlock>,
    idle_frames: u32,
    resets: u32,
    failure: Option<H2Error>,
    /// The last stream that the server's GOAWAY said it would answer.
    last_stream: Option<u32>,
    /// Whether the server has sent its first GOAWAY of two, which names no last stream yet (`go_away_soon`).
    is_going_away: bool,
    client_went_away: bool,
    events: Vec<Event>,
    /// Since when no stream has been open.
    quiet_since: Instant,
    /// Room for bodies that this connection shares with others; `None` bounds each connection's bodies alone.
    room: Option<Arc<dyn Room>>,
    /// What the caller asks of a request's head; `None` takes every head that HTTP/2 does.
    head_check: Option<Arc<dyn HeadCheck>>,
    /// What the streams took of `room` and the connection hasn't given back yet.
    reserved: usize,
    /// The responses in parts that ended before the caller ended them, and why, until `take_stopped` gives them. They
    /// count against `max_concurrent_streams`, which bounds them.
    stopped: Vec<(u32, H2Error)>,
}

/// Why a response in parts whose stream this side reset has stopped.
const UNFINISHED: &str = "its response had not ended";

impl Drop for ServerConnection {
    /// Gives back what its streams held of its `Room`.
    fn drop(&mut self) {
        if let Some(room) = &self.room {
            if self.reserved > 0 {
                room.give(self.reserved);
            }
        }
    }
}

impl ServerConnection {
    /// A connection whose output starts with the server's SETTINGS (3.4): its limit on streams, its windows and its
    /// limit on a header list; and a WINDOW_UPDATE that raises the connection's window to `connection_window`.
    pub fn new(config: ServerConfig, now: Instant) -> ServerConnection {
        let stream_window = config.stream_window.max(DEFAULT_WINDOW).min(MAX_WINDOW);
        let connection_window = config.connection_window.max(DEFAULT_WINDOW).min(MAX_WINDOW);
        let mut output = Vec::new();
        write::settings(
            &mut output,
            false,
            &[
                (SETTINGS_MAX_CONCURRENT_STREAMS, config.max_concurrent_streams),
                (SETTINGS_INITIAL_WINDOW_SIZE, stream_window),
                (SETTINGS_MAX_HEADER_LIST_SIZE, config.max_header_list_size),
            ],
        );
        if connection_window > DEFAULT_WINDOW {
            write::window_update(&mut output, 0, connection_window - DEFAULT_WINDOW);
        }
        let mut decoder = Decoder::new();
        decoder.set_max_header_list_size(config.max_header_list_size as usize);
        let max_piece_window = config.max_piece_window.max(stream_window).min(MAX_WINDOW);
        let config = ServerConfig { stream_window, max_piece_window, connection_window, ..config };
        ServerConnection {
            config,
            encoder: Encoder::new().with_table_size(kera_hpack::DEFAULT_TABLE_SIZE).with_huffman(true),
            decoder,
            output,
            inbox: Vec::new(),
            has_preface: false,
            has_settings: false,
            began: now,
            round_trip: None,
            streams: Vec::new(),
            may_wait: false,
            data_last: 0,
            data_since: now,
            highest: 0,
            closed: Vec::new(),
            peer_max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            peer_initial_window: DEFAULT_WINDOW,
            send_window: DEFAULT_WINDOW as i64,
            receive_window: connection_window as i64,
            taken: 0,
            buffered: 0,
            block: None,
            idle_frames: 0,
            resets: 0,
            failure: None,
            last_stream: None,
            is_going_away: false,
            client_went_away: false,
            events: Vec::new(),
            quiet_since: now,
            room: None,
            head_check: None,
            reserved: 0,
            stopped: Vec::new(),
        }
    }

    /// Takes the room for its streams' bodies from `room` from now on, which it shares with other connections: a
    /// request whose body finds none is given out as `Event::Busy`.
    pub fn set_room(&mut self, room: Arc<dyn Room>) {
        if let Some(old) = self.room.take() {
            if self.reserved > 0 {
                old.give(self.reserved);
            }
        }
        for stream in &mut self.streams {
            stream.room = 0;
        }
        self.reserved = 0;
        self.room = Some(room);
    }

    /// Asks `check` about each request's head from now on: one that it refuses is given out as `Event::Refused` at once,
    /// before its body.
    pub fn set_head_check(&mut self, check: Arc<dyn HeadCheck>) {
        self.head_check = Some(check);
    }

    /// How much of its `Room` the connection holds for bodies now.
    pub fn room_taken(&self) -> usize {
        self.reserved
    }

    /// The bytes to send, in order; the caller writes all of them before it takes more.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    /// What the client asked since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Why the connection failed, if it did: the client broke the protocol, and the server sent GOAWAY; or `Closed`, if
    /// the caller abandoned it.
    pub fn failure(&self) -> Option<&H2Error> {
        self.failure.as_ref()
    }

    /// Whether nothing is left to do but send the output and close: the connection failed, or either side went away
    /// and every stream is done.
    pub fn is_finished(&self) -> bool {
        self.failure.is_some() || ((self.last_stream.is_some() || self.client_went_away) && self.streams.is_empty())
    }

    /// How many streams the client has open, counting those in hand and those whose responses are still going out.
    pub fn open_streams(&self) -> usize {
        self.streams.len()
    }

    /// How many requests have been given out and not answered.
    pub fn in_hand(&self) -> usize {
        self.streams.iter().filter(|stream| stream.in_hand).count()
    }

    /// The highest stream the client has opened.
    pub fn highest_stream(&self) -> u32 {
        self.highest
    }

    /// Sends GOAWAY with `code`, once, naming the highest stream that the client has opened: the server answers the
    /// streams it has and takes no new one, and the connection is finished once they are done.
    pub fn go_away(&mut self, code: ErrorCode) {
        if self.last_stream.is_none() && self.failure.is_none() {
            write::goaway(&mut self.output, self.highest, code.0, &[]);
            self.last_stream = Some(self.highest);
        }
    }

    /// Sends GOAWAY with `NO_ERROR` and the highest stream id there is, once, before `go_away`: the first of RFC 9113's
    /// two GOAWAYs (6.8), which tells the client to open no new stream here while the server still takes those
    /// already on their way. Nothing else changes, so the connection goes on until `go_away` names the last stream, or
    /// the client closes it.
    pub fn go_away_soon(&mut self) {
        if !self.is_going_away && self.last_stream.is_none() && self.failure.is_none() {
            write::goaway(&mut self.output, LAST_STREAM_ID, ErrorCode::NO_ERROR.0, &[]);
            self.is_going_away = true;
        }
    }

    /// Takes bytes that came from the client, from the first byte of the connection, and acts on each whole frame in
    /// them. A connection error queues GOAWAY and is given back now and by every later call.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) -> Result<(), H2Error> {
        let result = self.receive_frames(bytes, now);
        self.settle_room();
        result
    }

    fn receive_frames(&mut self, bytes: &[u8], now: Instant) -> Result<(), H2Error> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let mut inbox = std::mem::take(&mut self.inbox);
        inbox.extend_from_slice(bytes);
        let mut used = 0;
        if !self.has_preface {
            match rules::preface(&inbox) {
                Preface::Partial => {
                    self.inbox = inbox;
                    return Ok(());
                }
                Preface::Other => return Err(self.fail(ErrorCode::PROTOCOL_ERROR, "the client's preface is wrong")),
                Preface::Whole => {
                    self.has_preface = true;
                    used = crate::PREFACE.len();
                }
            }
        }
        let mut fault = None;
        while used < inbox.len() {
            let Some(rest) = inbox.get(used..) else { break };
            match frame::split_frame(rest, DEFAULT_MAX_FRAME_SIZE) {
                Ok(None) => break,
                Err(error) => {
                    fault = Some(frame_fault(error));
                    break;
                }
                Ok(Some(raw)) => {
                    used += frame::HEADER_LENGTH + raw.header.length as usize;
                    if let Err(error) = self.on_frame(raw.header, raw.payload, now) {
                        fault = Some(error);
                        break;
                    }
                }
            }
        }
        inbox.drain(..used.min(inbox.len()));
        self.inbox = inbox;
        if let Some((code, reason)) = fault {
            return Err(self.fail(code, reason));
        }
        self.send_all(now);
        self.grant_windows(now);
        self.tidy(now);
        Ok(())
    }

    /// Answers a stream that `take_events` gave out: HEADERS with `:status` and `fields`, which are lower case and
    /// allowed in HTTP/2, then `body` as DATA as the client's windows allow; an empty body ends the stream with the
    /// HEADERS. The body is a `Vec<u8>` or a `&'static [u8]`, which is read where it is as its frames are written. A
    /// stream that the client reset meanwhile is forgotten, and gives no error. On a connection that failed or was
    /// abandoned nothing is sent, but the call still says that the request's body is no longer in memory, and gives its
    /// `Room` back.
    pub fn respond<B: Into<Cow<'static, [u8]>>>(
        &mut self,
        id: u32,
        status: u16,
        fields: &[Field],
        body: B,
        now: Instant,
    ) -> Result<(), H2Error> {
        if let Some(failure) = &self.failure {
            let failure = failure.clone();
            self.let_go(id);
            return Err(failure);
        }
        let Some(at) = self.streams.iter().position(|stream| stream.id == id && stream.in_hand) else {
            return Err(H2Error::UnknownStream);
        };
        let held = self.streams[at].let_request_go();
        self.buffered = self.buffered.saturating_sub(held);
        if self.streams[at].reset {
            self.tidy(now);
            self.settle_room();
            return Ok(());
        }
        let body: Cow<'static, [u8]> = body.into();
        let ends = body.is_empty();
        self.send_head(id, status, fields, ends);
        if ends {
            self.response_ended(at);
        } else {
            self.streams[at].out = body;
            self.streams[at].sent = 0;
            self.send_now(at, now);
        }
        self.tidy(now);
        self.settle_room();
        Ok(())
    }

    /// Answers a stream that `take_events` gave out with a head alone, as `respond` does, for a body that `send_data`
    /// gives a piece at a time and ends. Until then the stream is open, for as long as the caller likes: with nothing
    /// to send it waits for no window, so no timeout of the server's ends it and it holds no other stream back.
    ///
    /// An error says that no body is wanted, and the caller makes none: the client reset the stream meanwhile, or the
    /// connection failed. The request's body has gone from memory either way, as for `respond`.
    pub fn start_response(&mut self, id: u32, status: u16, fields: &[Field], now: Instant) -> Result<(), H2Error> {
        if let Some(failure) = &self.failure {
            let failure = failure.clone();
            self.let_go(id);
            return Err(failure);
        }
        let Some(at) = self.streams.iter().position(|stream| stream.id == id && stream.in_hand) else {
            return Err(H2Error::UnknownStream);
        };
        let stream = &mut self.streams[at];
        self.buffered = self.buffered.saturating_sub(stream.let_request_go());
        let result = if stream.reset {
            Err(stream.why_stopped())
        } else {
            stream.in_parts = true;
            self.send_head(id, status, fields, false);
            Ok(())
        };
        self.tidy(now);
        self.settle_room();
        result
    }

    /// Says that the caller wants the body of a stream that came as `Event::Head`: a client that waits for a 100 is told
    /// to send it, and from now on it may let the caller wait for no more than `body_timeout` at a time.
    ///
    /// Of one that came as `Event::Check`, it says so too, once: the client is told, has `body_timeout` for the whole of the
    /// body from now on, and `Event::Body` says what came of it, which `take_events` may have at once if the client didn't
    /// wait.
    ///
    /// An error, here and from `take_body`, says that the client reset the stream or that the connection is over. The
    /// caller then lets go of what took the body, and says so with `refuse`, which sends nothing more; until it does, the
    /// stream counts against `max_concurrent_streams`.
    pub fn accept_body(&mut self, id: u32, now: Instant) -> Result<(), H2Error> {
        let looked_at = |stream: &Stream| stream.id == id && stream.in_hand && matches!(stream.look, Look::Now(_));
        if self.failure.is_none() {
            if let Some(at) = self.streams.iter().position(looked_at) {
                return self.accept_whole(at, now);
            }
        }
        let at = self.find_in_pieces(id)?;
        let stream = &mut self.streams[at];
        stream.since = now;
        let has_begun = stream.received > 0 || rules::remote_ended(stream.state) || stream.refusing;
        let mut is_awaited = false;
        if let Some(pieces) = &mut stream.pieces {
            if !pieces.is_wanted {
                pieces.returned_since = now;
            }
            pieces.is_wanted = true;
            is_awaited = std::mem::take(&mut pieces.awaits_continue);
        }
        // Once some of the body has come, the client isn't waiting (RFC 9110, 10.1.1).
        if is_awaited && !has_begun {
            self.send_head(id, 100, &[], false);
        }
        Ok(())
    }

    /// The caller has looked at the head of the stream at `at`, and wants its body whole.
    fn accept_whole(&mut self, at: usize, now: Instant) -> Result<(), H2Error> {
        let stream = &mut self.streams[at];
        if stream.reset {
            return Err(stream.why_stopped());
        }
        let Look::Now(shortfall) = std::mem::replace(&mut stream.look, Look::Done) else { return Ok(()) };
        let id = stream.id;
        if let Some(why) = shortfall {
            self.events.push(Event::Body { stream: id, body: Err(why) });
            return Ok(());
        }
        stream.in_hand = false;
        stream.since = now;
        if rules::remote_ended(stream.state) {
            self.give_out(at);
        } else if stream.received == 0 {
            // Once some of the body has come, the client isn't waiting (RFC 9110, 10.1.1).
            self.send_head(id, 100, &[], false);
        } else {
            // Its window wasn't given back while the caller looked.
            self.grant_windows(now);
        }
        Ok(())
    }

    /// Takes what has come of the body of a stream that came as `Event::Head`, and says that the caller is done with the
    /// piece before, whose bytes the stream's window gets back. The caller asks again after each piece until it finds
    /// `Waiting`, and then whenever `has_body_part` says so.
    pub fn take_body(&mut self, id: u32, now: Instant) -> Result<BodyPart, H2Error> {
        let at = self.find_in_pieces(id)?;
        let stream = &mut self.streams[at];
        let is_whole = rules::remote_ended(stream.state);
        let Some(pieces) = &mut stream.pieces else { return Err(H2Error::UnknownStream) };
        if let Some(failure) = pieces.failure.take() {
            return Ok(match failure {
                Overrun::TooLarge => BodyPart::TooLarge,
                Overrun::TimedOut => BodyPart::TimedOut,
            });
        }
        if pieces.lent > 0 {
            // The client's time runs from here, since what came before was the caller's.
            pieces.lent = 0;
            stream.since = now;
        }
        if pieces.is_over || (pieces.arrived.length == 0 && !is_whole) {
            self.grant_windows(now);
            return Ok(BodyPart::Waiting);
        }
        let bytes = pieces.arrived.pop().unwrap_or_default();
        let is_last = is_whole && pieces.arrived.length == 0;
        pieces.lent = bytes.len();
        pieces.is_over = is_last;
        self.grant_windows(now);
        Ok(BodyPart::Piece { bytes, is_last })
    }

    /// Whether the stream is one that `take_events` gave out, that no answer has come for and that neither side has reset, so
    /// that the caller's work on it still has someone to answer.
    pub fn is_in_hand(&self, id: u32) -> bool {
        self.failure.is_none() && self.streams.iter().any(|stream| stream.id == id && stream.in_hand && !stream.reset)
    }

    /// Whether the stream is still there and neither side has reset it, so that an accepted body (`accept_body`) may still
    /// come of it, or has.
    pub fn is_alive(&self, id: u32) -> bool {
        self.failure.is_none() && self.streams.iter().any(|stream| stream.id == id && !stream.reset)
    }

    /// Whether `take_body` has something to say of the stream other than `Waiting`: a piece, a failure, or that it is
    /// gone.
    pub fn has_body_part(&self, id: u32) -> bool {
        let Ok(at) = self.find_in_pieces(id) else { return true };
        let stream = &self.streams[at];
        let is_whole = rules::remote_ended(stream.state);
        stream.pieces.as_ref().is_some_and(|pieces| {
            pieces.failure.is_some() || (!pieces.is_over && (is_whole || pieces.arrived.length > 0))
        })
    }

    /// Gives the next piece of a body that `start_response` began, and ends the body with it if `end_stream`; an empty
    /// piece may end it too, and does nothing otherwise. The piece is taken whole, whatever its length: what the
    /// client's windows allow goes to the output, and the rest waits on the stream, behind what waits there already.
    ///
    /// Gives how much more is worth making now, as `data_room` does, or 0 once the body has ended. An error says that
    /// the stream is gone and the piece with it, and that the caller makes no more.
    pub fn send_data<B: Into<Cow<'static, [u8]>>>(
        &mut self,
        id: u32,
        data: B,
        end_stream: bool,
        now: Instant,
    ) -> Result<usize, H2Error> {
        let at = self.find_in_parts(id)?;
        let data: Cow<'static, [u8]> = data.into();
        let stream = &mut self.streams[at];
        stream.in_parts = !end_stream;
        // One that waits already waits for a window that is closed, and goes on in its turn when it opens.
        let has_waited = stream.is_sending();
        if !data.is_empty() {
            stream.append(data);
            if !has_waited {
                self.send_now(at, now);
            }
        } else if end_stream && !has_waited {
            // An empty DATA frame takes nothing of a window, so it goes whatever they are (6.9.1).
            write::data(&mut self.output, id, &[], true);
            self.response_ended(at);
        }
        let room = if end_stream { 0 } else { self.room_on(at) };
        self.tidy(now);
        Ok(room)
    }

    /// How much more of a body in parts is worth making now: `max_waiting_data` less what waits on the stream for the
    /// client's windows, and 0 once as much waits. It falls only by `send_data`, and it rises from 0 only in `receive`,
    /// so a caller that found none asks again after each. What `take_output` gave is the caller's to bound: it makes no
    /// more while the socket doesn't take that.
    ///
    /// An error says that the stream is gone, or that its body has ended.
    pub fn data_room(&self, id: u32) -> Result<usize, H2Error> {
        self.find_in_parts(id).map(|at| self.room_on(at))
    }

    /// Ends a body in parts that can't be finished, as when what makes it failed: RST_STREAM with `code`, since the
    /// status has gone and END_STREAM would say that the body is whole. What waited on the stream is dropped. A stream
    /// whose body isn't in parts, or has ended, is left as it is; `take_stopped` doesn't give one that the caller reset.
    pub fn reset(&mut self, id: u32, code: ErrorCode, now: Instant) {
        if let Ok(at) = self.find_in_parts(id) {
            self.streams[at].in_parts = false;
            self.reset_stream(at, code);
            self.tidy(now);
        }
    }

    /// The bodies in parts that stopped since the last call, before the caller ended them, and why, each once: the
    /// client reset the stream (`Reset`), this side did (`ResetHere`), as for `write_timeout`, a window's overflow or
    /// `cancel`, or the connection failed or was abandoned. The caller makes no more of them and lets go of what makes
    /// them.
    ///
    /// Any of `receive`, `expire`, `cancel` and `abandon` may stop one, and nothing else says so of one that has nothing
    /// to send, so the caller asks after each. Until it does, each counts against `max_concurrent_streams`, so that a
    /// client that opens and resets streams can't have more bodies being made than that.
    pub fn take_stopped(&mut self) -> Vec<(u32, H2Error)> {
        std::mem::take(&mut self.stopped)
    }

    /// The responses whose bodies wait for the client's windows, for a caller that bounds what they hold.
    /// It costs nothing while none has waited since it last found none.
    pub fn waiting(&mut self) -> Vec<WaitingResponse> {
        let mut waiting = Vec::new();
        if !self.may_wait {
            return waiting;
        }
        for stream in self.streams.iter().filter(|stream| stream.is_sending()) {
            waiting.push(WaitingResponse {
                stream: stream.id,
                held: match &stream.out {
                    Cow::Borrowed(_) => 0,
                    Cow::Owned(bytes) => bytes.len(),
                },
                left: stream.out.len() - stream.sent,
                moved: stream.moved,
                since: stream.waits_since,
            });
        }
        self.may_wait = !waiting.is_empty();
        waiting
    }

    /// Resets a stream whose response waits for the client's windows with `CANCEL`, as `expire` does after
    /// `write_timeout`, and lets go of what it held; any other stream is left as it is. `take_stopped` gives it if its
    /// body was in parts and hadn't ended, since what cuts a response needn't be what makes it.
    pub fn cancel(&mut self, id: u32, now: Instant) {
        if let Some(at) = self.streams.iter().position(|stream| stream.id == id && stream.is_sending()) {
            self.reset_stream(at, ErrorCode::CANCEL);
            self.tidy(now);
        }
    }

    /// Resets a stream in hand with `REFUSED_STREAM`, unless it has been reset, which tells the client that the server didn't act on it, as a
    /// server that stops does for requests it hasn't begun. On a connection that failed or was abandoned it only lets
    /// go of the stream, as `respond` does.
    pub fn refuse(&mut self, id: u32, now: Instant) {
        if self.failure.is_some() {
            self.let_go(id);
            return;
        }
        if let Some(at) = self.streams.iter().position(|stream| stream.id == id && stream.in_hand) {
            let held = self.streams[at].let_request_go();
            self.buffered = self.buffered.saturating_sub(held);
            self.reset_stream(at, ErrorCode::REFUSED_STREAM);
            self.tidy(now);
        }
        self.settle_room();
    }

    /// Ends the connection with nothing more said, for a caller whose connection is over for a reason that isn't
    /// HTTP/2's, such as its TLS layer's or a socket that broke: the bodies still arriving, the responses that wait and
    /// the requests that `take_events` hasn't given out are let go, with their `Room`. A request in the caller's hands
    /// keeps its room until `respond` or `refuse` says that it is done.
    pub fn abandon(&mut self) {
        if self.failure.is_none() {
            self.failure = Some(H2Error::Closed);
        }
        for event in std::mem::take(&mut self.events) {
            let id = event.stream();
            self.streams.retain(|stream| stream.id != id);
        }
        self.let_streams_go();
    }

    /// Whether `expire` would end something at `now` for what the client didn't send in time: a field block, a body, the
    /// window that a response waits for, or a next request. A caller that finds bytes of the client's that it hasn't read
    /// yet may give it more time instead, since the time that ran out was then the caller's.
    pub fn is_overdue(&self, now: Instant) -> bool {
        self.failure.is_none()
            && (self.is_block_late(now)
                || self.is_idle_late(now)
                || self.streams.iter().any(|stream| self.is_body_late(stream, now) || self.is_window_late(stream, now)))
    }

    fn is_block_late(&self, now: Instant) -> bool {
        self.block.as_ref().is_some_and(|block| now.saturating_duration_since(block.since) >= self.config.head_timeout)
    }

    fn is_body_late(&self, stream: &Stream, now: Instant) -> bool {
        (stream.is_receiving() || stream.is_awaited()) && now.saturating_duration_since(stream.since) >= self.config.body_timeout
    }

    fn is_window_late(&self, stream: &Stream, now: Instant) -> bool {
        stream.is_sending() && now.saturating_duration_since(self.waiting_since(stream)) >= self.config.write_timeout
    }

    fn is_idle_late(&self, now: Instant) -> bool {
        self.streams.is_empty() && self.block.is_none() && now.saturating_duration_since(self.quiet_since) >= self.config.idle_timeout
    }

    /// Enforces the timeouts at `now`: a field block that hasn't come whole in `head_timeout` ends the connection; a
    /// body that hasn't in `body_timeout` is given out as `TimedOut`, and one in pieces of which nothing came for as long,
    /// while the caller waited, says so to `take_body`; a response that has waited `write_timeout` for
    /// the client's windows is reset with `CANCEL`, where one that waits for the connection's window alone has waited
    /// since the connection last sent DATA; and a connection with no stream for `idle_timeout` goes away.
    pub fn expire(&mut self, now: Instant) {
        if self.failure.is_some() {
            return;
        }
        if self.is_block_late(now) {
            self.fail(ErrorCode::ENHANCE_YOUR_CALM, "a field block didn't come whole in time");
            return;
        }
        for at in 0..self.streams.len() {
            let stream = &self.streams[at];
            if self.is_body_late(stream, now) {
                self.give_out_early(at, Early::TimedOut);
            } else if self.is_window_late(stream, now) {
                self.reset_stream(at, ErrorCode::CANCEL);
            }
        }
        self.tidy(now);
        self.settle_room();
        if self.is_idle_late(now) {
            self.go_away(ErrorCode::NO_ERROR);
        }
    }

    /// Writes a response's head, or an interim one: HEADERS with `:status` and `fields`. HPACK's table is the
    /// connection's, so each block goes to the output as it is encoded.
    fn send_head(&mut self, id: u32, status: u16, fields: &[Field], ends: bool) {
        let mut all = Vec::with_capacity(fields.len() + 1);
        all.push(Field::new(":status", &status.to_string()));
        all.extend_from_slice(fields);
        let mut block = Vec::new();
        self.encoder.encode(&all, &mut block);
        write::headers(&mut self.output, id, &block, ends, self.peer_max_frame_size as usize);
    }

    // ---- Errors and limits

    /// Ends the connection for a connection error: GOAWAY with `code`, naming the highest stream opened. Nothing more is
    /// read or answered, so what no one has in hand is let go.
    fn fail(&mut self, code: ErrorCode, reason: &'static str) -> H2Error {
        let error = H2Error::Connection(code, reason);
        if self.failure.is_none() {
            write::goaway(&mut self.output, self.highest, code.0, reason.as_bytes());
            self.failure = Some(error.clone());
            self.let_streams_go();
        }
        error
    }

    /// Once the connection has failed: lets go of every stream that isn't in the caller's hands, with its body, its
    /// response and its room, and of a field block that hasn't come whole.
    fn let_streams_go(&mut self) {
        let why = self.failure.clone().unwrap_or(H2Error::Closed);
        for stream in self.streams.iter().filter(|stream| stream.in_parts) {
            self.stopped.push((stream.id, why.clone()));
        }
        self.streams.retain(|stream| stream.in_hand);
        for stream in &mut self.streams {
            stream.drop_body();
        }
        self.may_wait = false;
        // A body in hand was given out with its request, so none is left here.
        self.buffered = 0;
        self.block = None;
        self.settle_room();
    }

    /// Once the connection has failed: the caller is done with the request of stream `id`, if it has it in hand.
    fn let_go(&mut self, id: u32) {
        self.streams.retain(|stream| stream.id != id);
        self.settle_room();
    }

    /// Counts a frame that carries nothing of a request, since the last that did or the last DATA sent with bytes.
    fn idle(&mut self) -> Result<(), Fault> {
        self.idle_frames += 1;
        if self.idle_frames > self.config.max_idle_frames {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "too many frames in a row that carry no request"));
        }
        Ok(())
    }

    /// Counts a stream that the client reset before its response ended, or that the server refused.
    fn count_reset(&mut self) -> Result<(), Fault> {
        self.resets += 1;
        if self.resets > self.config.max_resets {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "too many streams reset or refused"));
        }
        Ok(())
    }

    /// A stream error: RST_STREAM with `code`. What the stream held of a body or a response is let go.
    fn reset_stream(&mut self, at: usize, code: ErrorCode) {
        let stream = &mut self.streams[at];
        if !stream.reset {
            write::rst_stream(&mut self.output, stream.id, code.0);
            stream.reset = true;
            stream.by_server = true;
            stream.reset_code = code;
        }
        stream.state = StreamState::Ended;
        stream.out = Cow::default();
        stream.sent = 0;
        if stream.in_parts {
            stream.in_parts = false;
            self.stopped.push((stream.id, stream.why_stopped()));
        }
        // A body in the caller's hands keeps its room until it is answered.
        if !stream.in_hand {
            stream.room = 0;
        }
        let held = stream.drop_body();
        self.buffered = self.buffered.saturating_sub(held);
    }

    /// Resets a stream that is not in the table, as a malformed or a refused one.
    fn reset_new(&mut self, id: u32, code: ErrorCode) {
        write::rst_stream(&mut self.output, id, code.0);
        self.remember(id, true);
    }

    fn remember(&mut self, id: u32, by_server: bool) {
        if self.closed.len() >= REMEMBERED {
            self.closed.remove(0);
        }
        self.closed.push((id, by_server));
    }

    /// Forgets the streams that are done, and notes when the last one went.
    fn tidy(&mut self, now: Instant) {
        let mut at = 0;
        while at < self.streams.len() {
            if self.streams[at].is_done() {
                let mut stream = self.streams.remove(at);
                let held = stream.drop_body();
                self.buffered = self.buffered.saturating_sub(held);
                self.remember(stream.id, stream.by_server);
                if self.streams.is_empty() {
                    self.quiet_since = now;
                }
            } else {
                at += 1;
            }
        }
    }

    fn find(&self, id: u32) -> Lookup {
        if let Some(at) = self.streams.iter().position(|stream| stream.id == id) {
            return Lookup::Found(at);
        }
        if id % 2 == 0 || id > self.highest {
            return Lookup::Idle;
        }
        match self.closed.iter().find(|(closed, _)| *closed == id) {
            Some(&(_, by_server)) => Lookup::Closed { known: true, by_server },
            None => Lookup::Closed { known: false, by_server: false },
        }
    }

    // ---- Frames

    fn on_frame(&mut self, header: FrameHeader, payload: &[u8], now: Instant) -> Result<(), Fault> {
        if !self.has_settings && (header.kind != frame::SETTINGS || header.flags & frame::ACK != 0) {
            return Err((ErrorCode::PROTOCOL_ERROR, "the client's first frame is not SETTINGS"));
        }
        if let Some(block) = &self.block {
            if header.kind != frame::CONTINUATION || header.stream != block.stream {
                return Err((ErrorCode::PROTOCOL_ERROR, "a field block is cut by another frame"));
            }
        }
        match header.kind {
            frame::DATA => self.on_data(header, payload),
            frame::HEADERS => self.on_headers(header, payload, now),
            frame::PRIORITY => self.on_priority(header, payload),
            frame::RST_STREAM => self.on_rst_stream(header, payload),
            frame::SETTINGS => self.on_settings(header, payload, now),
            frame::PUSH_PROMISE => Err((ErrorCode::PROTOCOL_ERROR, "PUSH_PROMISE from a client")),
            frame::PING => {
                if header.stream != 0 {
                    return Err((ErrorCode::PROTOCOL_ERROR, "PING on a stream"));
                }
                let opaque = frame::ping(payload).map_err(frame_fault)?;
                if header.flags & frame::ACK == 0 {
                    write::ping(&mut self.output, true, opaque);
                }
                self.idle()
            }
            frame::GOAWAY => {
                if header.stream != 0 {
                    return Err((ErrorCode::PROTOCOL_ERROR, "GOAWAY on a stream"));
                }
                frame::goaway(payload).map_err(frame_fault)?;
                self.client_went_away = true;
                self.idle()
            }
            frame::WINDOW_UPDATE => self.on_window_update(header, payload),
            frame::CONTINUATION => self.on_continuation(header, payload, now),
            // A frame of a type that the server doesn't know is ignored (5.5).
            _ => self.idle(),
        }
    }

    fn on_settings(&mut self, header: FrameHeader, payload: &[u8], now: Instant) -> Result<(), Fault> {
        if header.stream != 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "SETTINGS on a stream"));
        }
        if header.flags & frame::ACK != 0 {
            if !payload.is_empty() {
                return Err((ErrorCode::FRAME_SIZE_ERROR, "a SETTINGS acknowledgement with a payload"));
            }
            // The one frame of the server's that every client answers at once, so no PING is needed.
            if self.round_trip.is_none() {
                self.round_trip = Some(now.saturating_duration_since(self.began));
            }
            return self.idle();
        }
        let entries = frame::settings(payload).map_err(frame_fault)?;
        for (id, value) in entries {
            if let Some(code) = rules::setting_fault(id, value) {
                return Err((ErrorCode(code), "a setting's value is out of range"));
            }
            match id {
                SETTINGS_HEADER_TABLE_SIZE => self.encoder.set_max_table_size(value as usize),
                SETTINGS_INITIAL_WINDOW_SIZE => {
                    let old = self.peer_initial_window;
                    for stream in &mut self.streams {
                        // One that waited for the connection's window may wait for its own from here on, and what it
                        // waited behind other streams doesn't count.
                        if stream.is_sending() && stream.send_window > 0 {
                            stream.since = stream.since.max(self.data_since);
                        }
                        let changed = if value >= old {
                            rules::grow_window(stream.send_window, value - old)
                        } else {
                            Some(stream.send_window - (old - value) as i64)
                        };
                        match changed {
                            Some(window) => stream.send_window = window,
                            None => {
                                return Err((ErrorCode::FLOW_CONTROL_ERROR, "SETTINGS_INITIAL_WINDOW_SIZE overflows a window"))
                            }
                        }
                    }
                    self.peer_initial_window = value;
                }
                SETTINGS_MAX_FRAME_SIZE => self.peer_max_frame_size = value,
                // SETTINGS_ENABLE_PUSH, SETTINGS_MAX_CONCURRENT_STREAMS and SETTINGS_MAX_HEADER_LIST_SIZE limit what
                // a server would push or send in a field block; this one pushes nothing, and its own fields are few.
                _ => {}
            }
        }
        write::settings(&mut self.output, true, &[]);
        self.has_settings = true;
        self.idle()
    }

    fn on_priority(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "PRIORITY on stream 0"));
        }
        if frame::priority(payload).is_err() {
            self.stream_error(header.stream, ErrorCode::FRAME_SIZE_ERROR);
            return self.idle();
        }
        if dependency(payload) == Some(header.stream) {
            self.stream_error(header.stream, ErrorCode::PROTOCOL_ERROR);
        }
        self.idle()
    }

    /// A stream error on a stream that may not be in the table: the stream is reset where it is, or as one that was
    /// never opened.
    fn stream_error(&mut self, id: u32, code: ErrorCode) {
        match self.find(id) {
            Lookup::Found(at) => self.reset_stream(at, code),
            _ => self.reset_new(id, code),
        }
    }

    fn on_rst_stream(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "RST_STREAM on stream 0"));
        }
        let code = frame::rst_stream(payload).map_err(frame_fault)?;
        self.idle()?;
        let at = match self.find(header.stream) {
            Lookup::Idle => return Err((ErrorCode::PROTOCOL_ERROR, "RST_STREAM on an idle stream")),
            Lookup::Closed { .. } => return Ok(()),
            Lookup::Found(at) => at,
        };
        let stream = &mut self.streams[at];
        if stream.reset {
            return Ok(());
        }
        // A body in parts of which nothing waits doesn't count: its client has taken all that there was, and a reset is
        // how it leaves one that has no end.
        let unanswered = stream.in_hand || stream.is_sending() || !rules::remote_ended(stream.state) || stream.refusing;
        stream.reset = true;
        stream.reset_code = ErrorCode(code);
        stream.state = StreamState::Ended;
        stream.out = Cow::default();
        stream.sent = 0;
        if stream.in_parts {
            stream.in_parts = false;
            self.stopped.push((stream.id, stream.why_stopped()));
        }
        // A body in the caller's hands keeps its room until it is answered.
        if !stream.in_hand {
            stream.room = 0;
        }
        let held = stream.drop_body();
        self.buffered = self.buffered.saturating_sub(held);
        if unanswered {
            self.count_reset()?;
        }
        Ok(())
    }

    fn on_window_update(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        let increment = frame::window_update(payload).map_err(frame_fault)?;
        if header.stream == 0 {
            if increment == 0 {
                return Err((ErrorCode::PROTOCOL_ERROR, "a WINDOW_UPDATE of 0 for the connection"));
            }
            return match rules::grow_window(self.send_window, increment) {
                Some(window) => {
                    self.send_window = window;
                    Ok(())
                }
                None => Err((ErrorCode::FLOW_CONTROL_ERROR, "WINDOW_UPDATE takes the connection's window above 2^31 - 1")),
            };
        }
        let at = match self.find(header.stream) {
            Lookup::Idle => return Err((ErrorCode::PROTOCOL_ERROR, "WINDOW_UPDATE on an idle stream")),
            Lookup::Closed { .. } => return Ok(()),
            Lookup::Found(at) => at,
        };
        if self.streams[at].reset {
            return Ok(());
        }
        if increment == 0 {
            self.reset_stream(at, ErrorCode::PROTOCOL_ERROR);
            return Ok(());
        }
        match rules::grow_window(self.streams[at].send_window, increment) {
            Some(window) => self.streams[at].send_window = window,
            None => self.reset_stream(at, ErrorCode::FLOW_CONTROL_ERROR),
        }
        Ok(())
    }

    fn on_headers(&mut self, header: FrameHeader, payload: &[u8], now: Instant) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "HEADERS on stream 0"));
        }
        let block = frame::header_block(header.flags, payload).map_err(frame_fault)?;
        if block.len() > self.config.max_header_block {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "a field block is longer than the limit"));
        }
        let depends_on_itself =
            header.flags & frame::PRIORITY_FLAG != 0 && header_dependency(header.flags, payload) == Some(header.stream);
        self.block = Some(OpenBlock {
            stream: header.stream,
            end_stream: header.flags & frame::END_STREAM != 0,
            depends_on_itself,
            bytes: block.to_vec(),
            since: now,
        });
        if header.flags & frame::END_HEADERS != 0 {
            return self.finish_block(now);
        }
        Ok(())
    }

    fn on_continuation(&mut self, header: FrameHeader, payload: &[u8], now: Instant) -> Result<(), Fault> {
        let limit = self.config.max_header_block;
        let Some(block) = self.block.as_mut() else {
            return Err((ErrorCode::PROTOCOL_ERROR, "CONTINUATION without HEADERS before it"));
        };
        if block.bytes.len() + payload.len() > limit {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "a field block is longer than the limit"));
        }
        block.bytes.extend_from_slice(payload);
        let ends = header.flags & frame::END_HEADERS != 0;
        if payload.is_empty() && !ends {
            self.idle()?;
        }
        if ends {
            return self.finish_block(now);
        }
        Ok(())
    }

    /// Decodes a whole field block, which keeps HPACK's table in step even for a stream that is refused, and reads it
    /// as a new stream's head or as an open stream's trailers.
    fn finish_block(&mut self, now: Instant) -> Result<(), Fault> {
        let Some(block) = self.block.take() else { return Ok(()) };
        let fields = match self.decoder.decode(&block.bytes) {
            Ok(fields) => fields,
            Err(HpackError::ListTooLarge) => {
                return Err((ErrorCode::ENHANCE_YOUR_CALM, "a field block decodes to more than SETTINGS_MAX_HEADER_LIST_SIZE"))
            }
            Err(_) => return Err((ErrorCode::COMPRESSION_ERROR, "a field block that HPACK refused")),
        };
        let id = block.stream;
        match self.find(id) {
            Lookup::Found(at) => self.on_trailers(at, fields, block.end_stream),
            Lookup::Idle if rules::opens_stream(id, self.highest) => self.open(id, fields, &block, now),
            Lookup::Idle => Err((ErrorCode::PROTOCOL_ERROR, "HEADERS on a stream that a server would open")),
            Lookup::Closed { known: true, by_server: true } => self.idle(),
            Lookup::Closed { known: true, by_server: false } => {
                Err((ErrorCode::STREAM_CLOSED, "HEADERS on a stream that has closed"))
            }
            Lookup::Closed { known: false, .. } => {
                Err((ErrorCode::PROTOCOL_ERROR, "HEADERS on a stream below one the client has opened"))
            }
        }
    }

    /// Opens a stream for a request's head.
    fn open(&mut self, id: u32, fields: Vec<Field>, block: &OpenBlock, now: Instant) -> Result<(), Fault> {
        self.highest = id;
        if self.last_stream.is_some() {
            // The server has gone away and takes no new stream; the client may send it again elsewhere (6.8).
            self.remember(id, true);
            return self.idle();
        }
        if block.depends_on_itself {
            self.reset_new(id, ErrorCode::PROTOCOL_ERROR);
            return self.idle();
        }
        if self.streams.len() + self.stopped.len() >= self.config.max_concurrent_streams as usize {
            self.reset_new(id, ErrorCode::REFUSED_STREAM);
            return self.count_reset();
        }
        self.idle_frames = 0;
        let head = match request::request_head(fields) {
            Ok(head) => head,
            Err(_) => {
                self.reset_new(id, ErrorCode::PROTOCOL_ERROR);
                return Ok(());
            }
        };
        if block.end_stream && head.content_length.unwrap_or(0) != 0 {
            self.reset_new(id, ErrorCode::PROTOCOL_ERROR);
            return Ok(());
        }
        let content_length = head.content_length;
        let is_awaited = expects_continue(&head.fields);
        let refusal = self.head_check.as_ref().and_then(|check| check.refusal(&head));
        let (is_wanted, in_pieces) = match (&self.head_check, &refusal) {
            (Some(check), None) if !block.end_stream => (!is_awaited || check.wants_body(&head), check.takes_pieces(&head)),
            _ => (true, None),
        };
        let looks_first = match &self.head_check {
            Some(check) if is_awaited && refusal.is_none() && !block.end_stream && is_wanted && in_pieces.is_none() => check.looks_first(&head),
            _ => false,
        };
        let max_body = in_pieces.unwrap_or(self.config.max_body_bytes as u64);
        // What is held of a body in pieces is no more than the stream's window lets the client send.
        let wanted_room = match in_pieces {
            Some(_) => content_length.unwrap_or(u64::MAX).min(self.config.stream_window as u64) as usize,
            None => content_length.unwrap_or(0) as usize,
        };
        self.streams.push(Stream {
            id,
            state: rules::opened(block.end_stream),
            head: Some(head),
            body: Vec::new(),
            received: 0,
            content_length,
            receive_window: self.config.stream_window as i64,
            send_window: self.peer_initial_window as i64,
            taken: 0,
            since: now,
            in_hand: false,
            refusing: false,
            reset: false,
            by_server: false,
            reset_code: ErrorCode::NO_ERROR,
            in_parts: false,
            out: Cow::default(),
            sent: 0,
            waits_since: now,
            moved: 0,
            room: 0,
            max_body,
            pieces: None,
            look: Look::None,
        });
        let at = self.streams.len() - 1;
        if let Some(status) = refusal {
            self.give_out_early(at, Early::Refused(status));
        } else if !is_wanted {
            self.give_out_early(at, Early::Unwanted);
        } else if content_length.is_some_and(|length| length > max_body) {
            self.give_out_early(at, Early::TooLarge);
        } else if block.end_stream {
            self.give_out(at);
        } else if !self.take_room(at, wanted_room) {
            // The body's room is taken whole as the head comes, so that it is refused before the client sends it.
            self.give_out_early(at, Early::Busy);
        } else if in_pieces.is_some() {
            self.give_out_head(at, is_awaited, now);
        } else if looks_first {
            self.give_out_check(at);
        } else if is_awaited {
            // The client holds the body back until it hears that it is wanted (RFC 9110, 10.1.1). There is one such
            // answer for a stream at most, so `max_concurrent_streams` and `max_resets` bound them as they do streams.
            self.send_head(id, 100, &[], false);
        }
        Ok(())
    }

    /// A field block on an open stream: trailers, which have to end the request, and are checked and dropped.
    fn on_trailers(&mut self, at: usize, fields: Vec<Field>, end_stream: bool) -> Result<(), Fault> {
        if self.streams[at].reset {
            return if self.streams[at].by_server {
                self.idle()
            } else {
                Err((ErrorCode::STREAM_CLOSED, "HEADERS on a stream that the client reset"))
            };
        }
        let next = match rules::receive(self.streams[at].state, end_stream) {
            Ok(next) => next,
            Err(_) => {
                self.reset_stream(at, ErrorCode::STREAM_CLOSED);
                return self.idle();
            }
        };
        if !end_stream || !request::fields_allowed(&fields) {
            self.reset_stream(at, ErrorCode::PROTOCOL_ERROR);
            return Ok(());
        }
        self.streams[at].state = next;
        self.idle_frames = 0;
        if !self.streams[at].refusing {
            self.end_of_request(at);
        }
        Ok(())
    }

    fn on_data(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "DATA on stream 0"));
        }
        // The whole payload counts against the windows, padding too (6.9.1).
        let length = header.length;
        self.receive_window = match rules::take_window(self.receive_window, length) {
            Some(window) => window,
            None => return Err((ErrorCode::FLOW_CONTROL_ERROR, "DATA beyond the connection's window")),
        };
        let data = frame::unpad(header.flags, payload).map_err(frame_fault)?;
        let ends = header.flags & frame::END_STREAM != 0;
        // The connection's window is given back as DATA comes; a stream's only as `grant_windows` allows.
        self.give_back(length);
        let at = match self.find(header.stream) {
            Lookup::Idle => return Err((ErrorCode::PROTOCOL_ERROR, "DATA on an idle stream")),
            Lookup::Closed { by_server: true, .. } => return self.idle(),
            Lookup::Closed { by_server: false, .. } => {
                self.reset_new(header.stream, ErrorCode::STREAM_CLOSED);
                return self.idle();
            }
            Lookup::Found(at) => at,
        };
        if self.streams[at].reset {
            if !self.streams[at].by_server {
                write::rst_stream(&mut self.output, header.stream, ErrorCode::STREAM_CLOSED.0);
            }
            return self.idle();
        }
        let next = match rules::receive(self.streams[at].state, ends) {
            Ok(next) => next,
            Err(_) => {
                self.reset_stream(at, ErrorCode::STREAM_CLOSED);
                return self.idle();
            }
        };
        self.streams[at].receive_window = match rules::take_window(self.streams[at].receive_window, length) {
            Some(window) => window,
            None => {
                self.reset_stream(at, ErrorCode::FLOW_CONTROL_ERROR);
                return Ok(());
            }
        };
        self.streams[at].state = next;
        if data.is_empty() && !ends {
            self.idle()?;
        } else {
            self.idle_frames = 0;
        }
        let stream = &mut self.streams[at];
        stream.taken = stream.taken.saturating_add(length);
        if stream.refusing {
            return Ok(());
        }
        stream.received += data.len() as u64;
        if stream.content_length.is_some_and(|expected| stream.received > expected) {
            self.reset_stream(at, ErrorCode::PROTOCOL_ERROR);
            return Ok(());
        }
        if stream.received > stream.max_body {
            self.give_out_early(at, Early::TooLarge);
            return Ok(());
        }
        if let Some(pieces) = &mut stream.pieces {
            // Its room was taken with its head and as its window grew, and that window bounds what is held.
            let most = self.config.stream_window as usize;
            let is_long = stream.content_length.unwrap_or(stream.max_body) >= most as u64;
            pieces.arrived.push(data, most, is_long);
            if ends {
                self.end_of_request(at);
            }
            return Ok(());
        }
        // A body with no `content-length` takes its room as it comes.
        let declared = stream.content_length.unwrap_or(0) as usize;
        let more = stream.body.len().saturating_add(data.len()).saturating_sub(declared.max(stream.body.len()));
        if !self.take_room(at, more) {
            self.give_out_early(at, Early::Busy);
            return Ok(());
        }
        let stream = &mut self.streams[at];
        stream.body.extend_from_slice(data);
        self.buffered += data.len();
        if ends {
            self.end_of_request(at);
        }
        Ok(())
    }

    /// The client ended the request: its DATA has to have given what `content-length` said (8.1.1).
    fn end_of_request(&mut self, at: usize) {
        let stream = &self.streams[at];
        if stream.content_length.is_some_and(|expected| stream.received != expected) {
            self.reset_stream(at, ErrorCode::PROTOCOL_ERROR);
            return;
        }
        self.give_out(at);
    }

    /// Gives a whole request out.
    fn give_out(&mut self, at: usize) {
        let stream = &mut self.streams[at];
        // Of one whose head the caller still looks at, `accept_body` gives the body out.
        let is_accepted = matches!(stream.look, Look::Done);
        if stream.head.is_none() && !is_accepted {
            return;
        }
        let body = std::mem::take(&mut stream.body);
        self.buffered = self.buffered.saturating_sub(body.len());
        stream.in_hand = true;
        let id = stream.id;
        self.events.push(match stream.head.take() {
            Some(head) => Event::Request { stream: id, head, body },
            None => Event::Body { stream: id, body: Ok(body) },
        });
    }

    /// Gives a request's head out, for a caller that looks at it before the client is told to send the body.
    fn give_out_check(&mut self, at: usize) {
        let stream = &mut self.streams[at];
        let Some(head) = stream.head.take() else { return };
        stream.look = Look::Now(None);
        stream.in_hand = true;
        self.events.push(Event::Check { stream: stream.id, head });
    }

    /// Gives a request's head out, for a caller that takes the body in pieces.
    fn give_out_head(&mut self, at: usize, awaits_continue: bool, now: Instant) {
        let window = self.config.stream_window;
        let stream = &mut self.streams[at];
        let Some(head) = stream.head.take() else { return };
        stream.pieces = Some(Pieces {
            arrived: Arrived::new(self.room.clone()),
            window,
            returned: 0,
            returned_since: now,
            awaits_continue,
            is_wanted: false,
            lent: 0,
            is_over: false,
            failure: None,
        });
        stream.in_hand = true;
        self.events.push(Event::Head { stream: stream.id, head });
    }

    /// Gives a request out before its end, for what `why` says; what more comes of it is dropped. Of one whose head is out,
    /// and whose body the caller takes in pieces, `take_body` says it.
    fn give_out_early(&mut self, at: usize, why: Early) {
        let stream = &mut self.streams[at];
        if let Some(pieces) = &mut stream.pieces {
            pieces.failure = Some(if matches!(why, Early::TimedOut) { Overrun::TimedOut } else { Overrun::TooLarge });
            pieces.arrived.clear();
            stream.refusing = true;
            return;
        }
        let head = stream.head.take();
        if head.is_none() && matches!(stream.look, Look::None) {
            return;
        }
        let held = std::mem::take(&mut stream.body).len();
        self.buffered = self.buffered.saturating_sub(held);
        stream.in_hand = true;
        stream.refusing = true;
        stream.room = 0;
        let id = stream.id;
        let Some(head) = head else {
            let shortfall = match why {
                Early::TimedOut => Shortfall::TimedOut,
                Early::Busy => Shortfall::Busy,
                _ => Shortfall::TooLarge,
            };
            match &mut stream.look {
                // `accept_body` says it.
                Look::Now(ended) => *ended = Some(shortfall),
                _ => self.events.push(Event::Body { stream: id, body: Err(shortfall) }),
            }
            return;
        };
        self.events.push(match why {
            Early::TooLarge => Event::TooLarge { stream: id, head },
            Early::TimedOut => Event::TimedOut { stream: id, head },
            Early::Busy => Event::Busy { stream: id, head },
            Early::Refused(status) => Event::Refused { stream: id, head, status },
            Early::Unwanted => Event::Head { stream: id, head },
        });
    }

    // ---- Room for bodies

    /// Takes `bytes` of the connection's `Room` for the body of the stream at `at`; `false` if there is none.
    fn take_room(&mut self, at: usize, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        if self.room.as_ref().is_some_and(|room| !room.take(bytes)) {
            return false;
        }
        self.note_room(at, bytes);
        true
    }

    /// As `take_room`, for a larger window, which the body can do without.
    fn take_spare(&mut self, at: usize, bytes: usize) -> bool {
        if self.room.as_ref().is_some_and(|room| !room.take_spare(bytes)) {
            return false;
        }
        self.note_room(at, bytes);
        true
    }

    /// Counts `bytes` that the `Room`, if there is one, gave the stream at `at`.
    fn note_room(&mut self, at: usize, bytes: usize) {
        if self.room.is_none() {
            return;
        }
        self.reserved = self.reserved.saturating_add(bytes);
        if let Some(stream) = self.streams.get_mut(at) {
            stream.room = stream.room.saturating_add(bytes);
        }
    }

    /// Gives back what the streams no longer hold: the room of those answered, refused, reset or gone.
    fn settle_room(&mut self) {
        let held = self.streams.iter().fold(0usize, |sum, stream| sum.saturating_add(stream.room));
        if self.reserved > held {
            if let Some(room) = &self.room {
                room.give(self.reserved - held);
            }
            self.reserved = held;
        }
    }

    // ---- Windows

    /// Notes `count` bytes to give back to the connection's window, which `grant_windows` does once half of it has
    /// been taken, after the bytes that came in one call have all been read.
    fn give_back(&mut self, count: u32) {
        self.taken = self.taken.saturating_add(count);
    }

    /// Gives the connection and the streams their windows back, by WINDOW_UPDATE once half of one has been taken: the
    /// connection always, and each stream whose request is being dropped, and each that is still sending its body while
    /// the bodies held come to no more than `max_body_bytes`, or else the oldest of them alone.
    ///
    /// The window of the oldest grows with what has come, up to the rest of its `content-length`, whose room was taken
    /// with its head (`whole_growth`, #198). No other's does: the connection then holds no more than it would with the
    /// first windows alone, and a client that announces a body and doesn't send it takes nothing from the streams beside
    /// it.
    ///
    /// A body in pieces gives back what its caller is done with, and its window grows then if that is what holds its client
    /// back and there is room to spare (`growth`). One that has grown still gives back as little as half of its first
    /// window at a time: half of the grown one would wait each time for the round trip after, and the client would send
    /// half a window in each (#196).
    fn grant_windows(&mut self, now: Instant) {
        if self.taken > 0 && self.taken >= self.config.connection_window / 2 {
            write::window_update(&mut self.output, 0, self.taken);
            self.receive_window += self.taken as i64;
            self.taken = 0;
        }
        let oldest = self.streams.iter().filter(|stream| stream.is_receiving()).map(|stream| stream.id).min();
        let roomy = self.buffered <= self.config.max_body_bytes;
        let half = self.config.stream_window / 2;
        let (round_trip, most) = (self.round_trip, self.config.max_piece_window);
        for at in 0..self.streams.len() {
            let stream = &mut self.streams[at];
            if Some(stream.id) == oldest && stream.content_length.is_some() {
                let more = stream.whole_growth(self.config.stream_window);
                if more > 0 {
                    // The window comes to the rest of the body at most, which is no more than 2^31 - 1.
                    write::window_update(&mut self.output, stream.id, more);
                    stream.receive_window += more as i64;
                    stream.taken = stream.taken.saturating_sub(more);
                }
                continue;
            }
            let wanted = stream.refusing
                || stream.is_giving_pieces()
                || (stream.is_receiving() && (roomy || Some(stream.id) == oldest));
            let count = stream.returnable();
            if count < half || !wanted || stream.reset || rules::remote_ended(stream.state) {
                continue;
            }
            let growth = if stream.refusing { 0 } else { stream.growth(count, round_trip, most, now) };
            let more = if growth > 0 && self.take_spare(at, growth as usize) { growth } else { 0 };
            let stream = &mut self.streams[at];
            if let Some(pieces) = &mut stream.pieces {
                pieces.window += more;
            }
            // The window's bytes in all are no more than `pieces.window`, which the configuration keeps below 2^31.
            write::window_update(&mut self.output, stream.id, count + more);
            stream.receive_window += (count + more) as i64;
            stream.taken -= count;
        }
    }

    /// Since when a response that isn't whole yet has waited for the client: a stream whose own window is open waits
    /// only for the connection's, which other streams may be using, so its time runs from the connection's last DATA.
    fn waiting_since(&self, stream: &Stream) -> Instant {
        if stream.send_window > 0 {
            stream.since.max(self.data_since)
        } else {
            stream.since
        }
    }

    /// How much of a stream's response its own window lets go; the connection's may hold it back still.
    fn sendable(&self, at: usize) -> usize {
        let stream = &self.streams[at];
        usize::try_from(stream.send_window).unwrap_or(0).min(stream.out.len() - stream.sent)
    }

    /// The stream whose body the caller gives in parts and has yet to end, or why there is none.
    fn find_in_parts(&self, id: u32) -> Result<usize, H2Error> {
        if let Some(at) = self.streams.iter().position(|stream| stream.id == id && stream.in_parts) {
            return Ok(at);
        }
        if let Some((_, why)) = self.stopped.iter().find(|(stopped, _)| *stopped == id) {
            return Err(why.clone());
        }
        Err(self.failure.clone().unwrap_or(H2Error::UnknownStream))
    }

    /// The stream whose body the caller takes in pieces and has yet to answer, or why there is none.
    fn find_in_pieces(&self, id: u32) -> Result<usize, H2Error> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let found = self.streams.iter().position(|stream| stream.id == id && stream.in_hand && stream.pieces.is_some());
        let at = found.ok_or(H2Error::UnknownStream)?;
        if self.streams[at].reset { Err(self.streams[at].why_stopped()) } else { Ok(at) }
    }

    /// How much more may wait on the stream at `at` before the caller is to make no more.
    fn room_on(&self, at: usize) -> usize {
        let stream = &self.streams[at];
        self.config.max_waiting_data.max(1).saturating_sub(stream.out.len() - stream.sent)
    }

    /// Sends at once what the windows allow of a body of which nothing waited, and notes since when the rest waits.
    /// While the connection's window is open no other response waits for it, so this one passes none.
    fn send_now(&mut self, at: usize, now: Instant) {
        self.streams[at].since = now;
        let whole = self.sendable(at);
        self.reserve_data(whole, 1);
        while self.send_frame(at, now) {}
        let stream = &mut self.streams[at];
        stream.waits_since = now;
        stream.moved = 0;
        self.may_wait |= stream.is_sending();
    }

    /// Sends what the windows allow of the responses that wait, which take turns, a DATA frame each. The first turn is
    /// of the stream after the one that sent last, so that a client that opens the connection's window by less than a
    /// frame at a time still feeds each of them.
    fn send_all(&mut self, now: Instant) {
        if !self.may_wait || self.send_window <= 0 {
            return;
        }
        // The indices hold until `tidy`, and the streams stand in the order of their identifiers.
        let mut turns: Vec<usize> = (0..self.streams.len()).filter(|at| self.sendable(*at) > 0).collect();
        let next = turns.iter().position(|at| self.streams[*at].id > self.data_last).unwrap_or(0);
        turns.rotate_left(next);
        let whole = turns.iter().fold(0usize, |sum, at| sum.saturating_add(self.sendable(*at)));
        self.reserve_data(whole, turns.len());
        while !turns.is_empty() && self.send_window > 0 {
            turns.retain(|at| self.send_frame(*at, now));
        }
    }

    /// Takes the output's memory once for the DATA of `count` streams that have `whole` bytes to send, as far as the
    /// connection's window lets them go, rather than let it grow to up to twice what it needs.
    fn reserve_data(&mut self, whole: usize, count: usize) {
        let whole = whole.min(usize::try_from(self.send_window).unwrap_or(0));
        let frame = (self.peer_max_frame_size as usize).max(1);
        if whole > frame {
            let frames = (whole / frame).saturating_add(count);
            self.output.reserve(whole.saturating_add(frames.saturating_mul(frame::HEADER_LENGTH)));
        }
    }

    /// Sends a stream's next DATA frame, as long as the windows and the client's frame size allow, if they allow any;
    /// the last ends the stream, unless more of its body is to come. Gives whether they allow another.
    fn send_frame(&mut self, at: usize, now: Instant) -> bool {
        let count = self.sendable(at).min(usize::try_from(self.send_window).unwrap_or(0)).min(self.peer_max_frame_size as usize);
        if count == 0 {
            return false;
        }
        let stream = &mut self.streams[at];
        let end = stream.sent + count;
        let is_last = end == stream.out.len();
        let ends = is_last && !stream.in_parts;
        write::data(&mut self.output, stream.id, &stream.out[stream.sent..end], ends);
        self.send_window -= count as i64;
        stream.send_window -= count as i64;
        stream.sent = end;
        stream.moved = stream.moved.saturating_add(count);
        stream.since = now;
        self.data_last = stream.id;
        self.data_since = now;
        // A client that takes a response isn't flooding; DATA that is empty or waits doesn't come here.
        self.idle_frames = 0;
        if is_last {
            stream.out = Cow::default();
            stream.sent = 0;
            if ends {
                self.response_ended(at);
            }
            return false;
        }
        self.send_window > 0 && self.sendable(at) > 0
    }

    /// The response has ended: the stream half-closes, or closes; a request that hasn't ended is asked to stop with
    /// RST_STREAM and `NO_ERROR` (8.1).
    fn response_ended(&mut self, at: usize) {
        let before = self.streams[at].state;
        self.streams[at].state = rules::send_end(before);
        self.resets = self.resets.saturating_sub(1);
        if !rules::remote_ended(before) {
            self.reset_stream(at, ErrorCode::NO_ERROR);
        }
    }
}

/// Whether the last `expect` field is `100-continue`, as the HTTP/1.1 parser of `keratine-core` reads it.
fn expects_continue(fields: &[Field]) -> bool {
    let last = fields.iter().rev().find(|field| field.name.as_slice() == b"expect");
    last.is_some_and(|field| field.value.as_slice().eq_ignore_ascii_case(b"100-continue"))
}

/// The stream that a PRIORITY frame's payload depends on, without the exclusive bit.
fn dependency(payload: &[u8]) -> Option<u32> {
    frame::window_update(payload.get(..4)?).ok()
}

/// The stream that a HEADERS frame with the PRIORITY flag depends on, after its padding's length.
fn header_dependency(flags: u8, payload: &[u8]) -> Option<u32> {
    let skip = if flags & frame::PADDED != 0 { 1 } else { 0 };
    dependency(payload.get(skip..)?)
}
