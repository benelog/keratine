//! A client's side of one HTTP/2 connection, without I/O: what came is given to `receive`, and what to send is taken
//! from `take_output`.
//!
//! The streams are the client's own, odd and rising (5.1.1). Each goes from open to half-closed when either side
//! ends it, and to closed when both have, or either resets it (5.1); a frame that its state doesn't allow is a stream
//! or a connection error, as 5.1 says. Flow control (5.2, 6.9) runs both ways: what this side sends waits for the
//! peer's windows, and what the peer sends is given back by WINDOW_UPDATE only as the caller takes it by `poll`, so a
//! caller that reads slowly stops the server instead of filling memory.
//!
//! Which frame moves a stream from which state, and the windows' arithmetic, are `streams.rt`, whose contracts the
//! build proves; this module acts on what it gives, and is dialect code that the tests check.

use kera_hpack::{Decoder, Encoder, Field};

use crate::frame::{self, FrameError, FrameHeader};
use crate::message::{self, Block};
use crate::streams::{self, Inbound, ReceiveWindow, SendWindow, State, Verdict};
use crate::{
    write, ErrorCode, H2Error, DEFAULT_MAX_FRAME_SIZE, DEFAULT_WINDOW, MAX_WINDOW, PREFACE, SETTINGS_ENABLE_PUSH,
    SETTINGS_HEADER_TABLE_SIZE, SETTINGS_INITIAL_WINDOW_SIZE, SETTINGS_MAX_CONCURRENT_STREAMS, SETTINGS_MAX_FRAME_SIZE,
    SETTINGS_MAX_HEADER_LIST_SIZE,
};

/// What this side asks of the peer, and its limits on what the peer sends.
#[derive(Clone, Debug)]
pub struct Config {
    /// Each stream's receive window, sent as `SETTINGS_INITIAL_WINDOW_SIZE`: how much of a response may come before
    /// the caller takes it.
    pub stream_window: u32,
    /// The connection's receive window, for all its streams together.
    pub connection_window: u32,
    /// Sent as `SETTINGS_MAX_HEADER_LIST_SIZE`, and the HPACK decoder's limit on a decoded field block.
    pub max_header_list_size: u32,
    /// The most bytes that one field block may take in HEADERS and its CONTINUATION frames, before HPACK reads it.
    pub max_header_block: usize,
    /// The most streams this side opens at once, if the peer's `SETTINGS_MAX_CONCURRENT_STREAMS` allows as many.
    pub max_concurrent_streams: u32,
    /// How many frames in a row may come that carry nothing of a response: SETTINGS, PING, RST_STREAM, PRIORITY,
    /// empty DATA and CONTINUATION, interim heads, and frames of unknown types. More end the connection with
    /// `ENHANCE_YOUR_CALM`; DATA with bytes that this side sends starts the count again, as a response does.
    pub max_idle_frames: u32,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            stream_window: 256 * 1024,
            connection_window: 1024 * 1024,
            max_header_list_size: 64 * 1024,
            max_header_block: 64 * 1024,
            max_concurrent_streams: 100,
            max_idle_frames: 1000,
        }
    }
}

/// A response's head: the status and the fields, in the order they came, without `:status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    pub fields: Vec<Field>,
}

/// What `poll` found new on a stream.
#[derive(Debug, Default)]
pub struct Progress {
    /// The final head, the first time it is polled.
    pub head: Option<Head>,
    /// The body's bytes that came since the last poll.
    pub data: Vec<u8>,
    /// Whether the response has ended.
    pub ended: bool,
    /// The trailers, in the order they came, in the poll that first gives `ended`; empty when there are none, and in
    /// every other poll. They have no pseudo-field and only the fields that HTTP/2 allows (8.1).
    pub trailers: Vec<Field>,
    /// An interim 100 (Continue) came before the head, by which the peer says that it wants the content of a request with
    /// `expect: 100-continue` (RFC 9110, 10.1.1). Other interim heads are skipped.
    pub continues: bool,
}

/// One of this side's streams.
struct Stream {
    id: u32,
    /// Where the stream stands (5.1), which changes only as `streams.rt` says.
    state: State,
    /// What this side may still send on the stream.
    send_window: SendWindow,
    /// What the peer may still send on the stream.
    receive_window: ReceiveWindow,
    is_head_request: bool,
    /// The final head has come.
    has_head: bool,
    head: Option<Head>,
    /// A 100 has come that `poll` hasn't given.
    has_continued: bool,
    /// The response has no content whatever its fields say: it answers HEAD, or its status is 204 or 304.
    bodiless: bool,
    content_length: Option<u64>,
    /// DATA's bytes so far, without padding.
    received: u64,
    data: Vec<u8>,
    /// The trailers, kept until `poll` takes them.
    trailers: Vec<Field>,
    /// Why the stream failed, for the caller; a stream that fails is closed.
    failure: Option<H2Error>,
}

impl Stream {
    /// Why the stream failed, once the caller has taken what comes before the failure: the head and the data that came
    /// before the peer reset the stream or the connection failed, which the caller would have had if it had polled
    /// between the two. A refused stream gives its error at once, since its request may go again, and so does one that
    /// this side reset, since a malformed response isn't to be taken (8.1.1).
    fn failure_now(&self) -> Option<&H2Error> {
        let failure = self.failure.as_ref()?;
        let after_the_rest = matches!(failure, H2Error::Reset(_) | H2Error::GoAway { .. } | H2Error::Connection(..));
        if after_the_rest && (self.head.is_some() || !self.data.is_empty()) {
            return None;
        }
        Some(failure)
    }
}

/// A field block that HEADERS started and that waits for CONTINUATION.
struct OpenBlock {
    stream: u32,
    end_stream: bool,
    bytes: Vec<u8>,
}

/// Where a stream that a frame names stands.
enum Lookup {
    /// This side hasn't opened it, so the peer can't name it but in PRIORITY.
    Unopened,
    /// It was opened and has been released or reset; frames that were on the way may still come.
    Gone,
    Found(usize),
}

/// A connection error: the code for GOAWAY, and why.
type Fault = (ErrorCode, &'static str);

fn frame_fault(error: FrameError) -> Fault {
    match error {
        FrameError::TooLong => (ErrorCode::FRAME_SIZE_ERROR, "a frame is longer than SETTINGS_MAX_FRAME_SIZE"),
        FrameError::BadLength => (ErrorCode::FRAME_SIZE_ERROR, "a frame's length is wrong for its type"),
        FrameError::BadPadding => (ErrorCode::PROTOCOL_ERROR, "a frame's padding is as long as its payload"),
    }
}

/// A client's side of one HTTP/2 connection.
pub struct Connection {
    config: Config,
    encoder: Encoder,
    decoder: Decoder,
    output: Vec<u8>,
    inbox: Vec<u8>,
    streams: Vec<Stream>,
    next_id: u32,
    peer_max_frame_size: u32,
    peer_initial_window: u32,
    peer_max_streams: u32,
    peer_max_header_list: Option<u32>,
    /// What this side may still send on the connection.
    send_window: SendWindow,
    /// What the peer may still send on the connection.
    receive_window: ReceiveWindow,
    has_settings: bool,
    block: Option<OpenBlock>,
    idle_frames: u32,
    failure: Option<H2Error>,
    /// The last stream that the peer's GOAWAY said it may act on.
    went_away: Option<u32>,
    closing: bool,
}

impl Connection {
    /// A connection whose output starts with the preface, SETTINGS (push off, this side's windows and header list
    /// limit) and a WINDOW_UPDATE that raises the connection's window to `config.connection_window`.
    pub fn new(config: Config) -> Connection {
        let mut output = PREFACE.to_vec();
        let stream_window = config.stream_window.max(DEFAULT_WINDOW).min(MAX_WINDOW);
        let connection_window = config.connection_window.max(DEFAULT_WINDOW).min(MAX_WINDOW);
        write::settings(
            &mut output,
            false,
            &[
                (SETTINGS_ENABLE_PUSH, 0),
                (SETTINGS_INITIAL_WINDOW_SIZE, stream_window),
                (SETTINGS_MAX_HEADER_LIST_SIZE, config.max_header_list_size),
            ],
        );
        if connection_window > DEFAULT_WINDOW {
            write::window_update(&mut output, 0, connection_window - DEFAULT_WINDOW);
        }
        let mut decoder = Decoder::new();
        decoder.set_max_header_list_size(config.max_header_list_size as usize);
        let config = Config { stream_window, connection_window, ..config };
        Connection {
            config,
            encoder: Encoder::new().with_table_size(kera_hpack::DEFAULT_TABLE_SIZE).with_huffman(true),
            decoder,
            output,
            inbox: Vec::new(),
            streams: Vec::new(),
            next_id: 1,
            peer_max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            peer_initial_window: DEFAULT_WINDOW,
            peer_max_streams: u32::MAX,
            peer_max_header_list: None,
            send_window: SendWindow::new(DEFAULT_WINDOW),
            receive_window: ReceiveWindow::new(connection_window),
            has_settings: false,
            block: None,
            idle_frames: 0,
            failure: None,
            went_away: None,
            closing: false,
        }
    }

    /// The bytes to send, in order; the caller writes all of them before it takes more.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    /// Why the connection failed, if it did: this side's GOAWAY after the peer broke the protocol, or the peer's
    /// GOAWAY with an error.
    pub fn failure(&self) -> Option<&H2Error> {
        self.failure.as_ref()
    }

    /// Whether the connection may take new streams some time: it hasn't failed, and neither side has gone away.
    pub fn is_open(&self) -> bool {
        self.failure.is_none() && self.went_away.is_none() && !self.closing && self.next_id <= MAX_WINDOW
    }

    /// How many of this side's streams are open or half-closed, which the peer's limit counts.
    pub fn active_streams(&self) -> usize {
        self.streams.iter().filter(|stream| !stream.state.is_closed()).count()
    }

    /// How many streams this side still keeps, from `open_stream` until `release` or `reset`, whatever their state: a
    /// stream that has closed is kept until the caller has taken its response, which `active_streams` doesn't count.
    pub fn held_streams(&self) -> usize {
        self.streams.len()
    }

    /// Whether `open_stream` would take a stream now.
    pub fn can_open_stream(&self) -> bool {
        let limit = self.peer_max_streams.min(self.config.max_concurrent_streams) as usize;
        self.is_open() && self.active_streams() < limit
    }

    /// Whether the peer's SETTINGS have come, which is the first thing it sends.
    pub fn has_settings(&self) -> bool {
        self.has_settings
    }

    /// The peer's `SETTINGS_MAX_CONCURRENT_STREAMS`, if it sent one.
    pub fn peer_max_streams(&self) -> Option<u32> {
        if self.peer_max_streams == u32::MAX {
            None
        } else {
            Some(self.peer_max_streams)
        }
    }

    /// Opens a stream with a request's field block, which starts with `:method`, `:scheme`, `:authority` and
    /// `:path`; with `end_stream`, the request has no body. Gives the stream's identifier.
    pub fn open_stream(&mut self, fields: &[Field], end_stream: bool) -> Result<u32, H2Error> {
        if !self.can_open_stream() {
            return Err(H2Error::Closed);
        }
        let method = message::request_fields(fields).map_err(H2Error::Request)?;
        if let Some(limit) = self.peer_max_header_list {
            let size: usize = fields.iter().map(|field| field.size()).sum();
            if size > limit as usize {
                return Err(H2Error::Request("the header list is longer than the server's limit"));
            }
        }
        let id = self.next_id;
        self.next_id += 2;
        let mut block = Vec::new();
        self.encoder.encode(fields, &mut block);
        write::headers(&mut self.output, id, &block, end_stream, self.peer_max_frame_size as usize);
        self.streams.push(Stream {
            id,
            state: streams::opened(end_stream),
            send_window: SendWindow::new(self.peer_initial_window),
            receive_window: ReceiveWindow::new(self.config.stream_window),
            is_head_request: method == b"HEAD",
            has_head: false,
            head: None,
            has_continued: false,
            bodiless: false,
            content_length: None,
            received: 0,
            data: Vec::new(),
            trailers: Vec::new(),
            failure: None,
        });
        Ok(id)
    }

    fn find(&self, id: u32) -> Lookup {
        if id % 2 == 0 || id >= self.next_id {
            return Lookup::Unopened;
        }
        match self.streams.iter().position(|stream| stream.id == id) {
            Some(at) => Lookup::Found(at),
            None => Lookup::Gone,
        }
    }

    /// The state of the stream that a frame names, and where it is if this side still has it. A stream that is gone
    /// was released or reset by the caller, which resets every stream that hasn't closed, so it is taken as reset here.
    fn state_of(&self, id: u32) -> (State, Option<usize>) {
        match self.find(id) {
            Lookup::Unopened => (State::Idle, None),
            Lookup::Gone => (State::Cancelled, None),
            Lookup::Found(at) => (self.streams[at].state, Some(at)),
        }
    }

    fn index(&self, id: u32) -> Result<usize, H2Error> {
        match self.find(id) {
            Lookup::Found(at) => Ok(at),
            _ => Err(H2Error::UnknownStream),
        }
    }

    /// How much of a body the windows let this side send on the stream now.
    pub fn send_window(&self, id: u32) -> Result<usize, H2Error> {
        let at = self.index(id)?;
        Ok(self.send_window.room().min(self.streams[at].send_window.room()))
    }

    /// Sends as much of `data` on the stream as the windows allow, in frames that fit the peer's frame size, and
    /// gives how much that was; with `end_stream`, the last of it ends the request, and an empty `data` ends it at
    /// once. The caller sends the rest once `send_window` grows.
    pub fn send_data(&mut self, id: u32, data: &[u8], end_stream: bool) -> Result<usize, H2Error> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let at = self.index(id)?;
        if let Some(failure) = &self.streams[at].failure {
            return Err(failure.clone());
        }
        let Some(ended) = streams::send(self.streams[at].state, true) else {
            return Err(H2Error::Request("the request's body has ended"));
        };
        if data.is_empty() {
            if end_stream {
                write::data(&mut self.output, id, &[], true);
                self.streams[at].state = ended;
            }
            return Ok(0);
        }
        let mut sent = 0;
        while sent < data.len() {
            let stream = &mut self.streams[at];
            let count =
                streams::spend(&mut self.send_window, &mut stream.send_window, self.peer_max_frame_size, data.len() - sent);
            if count == 0 {
                break;
            }
            let ends = end_stream && sent + count == data.len();
            write::data(&mut self.output, id, &data[sent..sent + count], ends);
            // A server that takes a request's body isn't flooding.
            self.idle_frames = 0;
            sent += count;
            if ends {
                stream.state = ended;
            }
        }
        Ok(sent)
    }

    /// Whether `poll` would give something new on the stream: a 100, its head, data, its end, or an error. A stream that
    /// isn't open gives its error.
    pub fn has_progress(&self, id: u32) -> bool {
        match self.find(id) {
            Lookup::Found(at) => {
                let stream = &self.streams[at];
                stream.failure.is_some() || stream.head.is_some() || stream.has_continued || !stream.data.is_empty() || stream.state.peer_ended()
            }
            _ => true,
        }
    }

    /// Takes what came on the stream since the last poll, and gives back to the peer's windows what the caller took.
    /// A stream that the peer reset, or whose connection failed, gives the head and the data that came before that first,
    /// with `ended` false, and then its error, every time it is polled; one that the peer refused or that this side reset
    /// gives its error at once.
    pub fn poll(&mut self, id: u32) -> Result<Progress, H2Error> {
        let progress = self.poll_held(id)?;
        self.consume(id, progress.data.len());
        Ok(progress)
    }

    /// Takes what came on the stream as `poll` does, but gives none of its data back to the windows: the caller gives
    /// it back by `consume` as it uses it, so that data it holds unread holds the peer at the stream's window.
    pub fn poll_held(&mut self, id: u32) -> Result<Progress, H2Error> {
        let at = self.index(id)?;
        if let Some(failure) = self.streams[at].failure_now() {
            return Err(failure.clone());
        }
        let stream = &mut self.streams[at];
        let head = stream.head.take();
        let continues = std::mem::take(&mut stream.has_continued);
        let data = std::mem::take(&mut stream.data);
        if stream.failure.is_some() {
            return Ok(Progress { head, data, ended: false, trailers: Vec::new(), continues });
        }
        let ended = stream.state.peer_ended();
        let trailers = std::mem::take(&mut stream.trailers);
        Ok(Progress { head, data, ended, trailers, continues })
    }

    /// Gives back `count` bytes of data that `poll_held` took on the stream and that the caller has used, at most what
    /// it took: to the stream's window while the response goes on, and to the connection's, also once the stream has
    /// been released or reset.
    pub fn consume(&mut self, id: u32, count: usize) {
        let at = match self.find(id) {
            Lookup::Found(at) => Some(at),
            _ => None,
        };
        self.give_back(at, count);
    }

    /// Resets the stream with `code`, unless it has closed, and forgets it, as a caller does when it gives up on a
    /// response.
    pub fn reset(&mut self, id: u32, code: ErrorCode) {
        if let Lookup::Found(at) = self.find(id) {
            let (_, sends) = streams::cancel(self.streams[at].state);
            if sends && self.failure.is_none() {
                write::rst_stream(&mut self.output, id, code.0);
            }
            self.forget(at);
        }
    }

    /// Forgets a stream whose response the caller has: one that hasn't closed is reset with `CANCEL`.
    pub fn release(&mut self, id: u32) {
        self.reset(id, ErrorCode::CANCEL);
    }

    fn forget(&mut self, at: usize) {
        let stream = self.streams.remove(at);
        // Data that the caller never took still holds the connection's window.
        self.give_back(None, stream.data.len());
    }

    /// Sends GOAWAY with `NO_ERROR`, once: the connection takes no new stream, and the caller closes it when the
    /// streams it has are done.
    pub fn close(&mut self) {
        if !self.closing && self.failure.is_none() {
            write::goaway(&mut self.output, 0, ErrorCode::NO_ERROR.0, &[]);
        }
        self.closing = true;
    }

    /// Gives back `count` bytes to the connection's window and, with `at`, to the stream's while the peer may still
    /// send on it, by WINDOW_UPDATE once half a window has been given back; a window takes back no more than came.
    fn give_back(&mut self, at: Option<usize>, count: usize) {
        if count == 0 || self.failure.is_some() {
            return;
        }
        let increment = self.receive_window.give_back(count);
        if increment > 0 {
            write::window_update(&mut self.output, 0, increment);
        }
        if let Some(at) = at {
            let stream = &mut self.streams[at];
            if !stream.state.peer_may_send() {
                return;
            }
            let increment = stream.receive_window.give_back(count);
            if increment > 0 {
                write::window_update(&mut self.output, stream.id, increment);
            }
        }
    }

    /// Takes bytes that came from the peer and acts on each whole frame in them. A connection error queues GOAWAY,
    /// fails every stream that hasn't ended, and is given back now and by every later call.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), H2Error> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let mut inbox = std::mem::take(&mut self.inbox);
        inbox.extend_from_slice(bytes);
        let mut used = 0;
        let mut fault = None;
        while used < inbox.len() {
            match frame::split_frame(&inbox[used..], DEFAULT_MAX_FRAME_SIZE) {
                Ok(None) => break,
                Err(error) => {
                    fault = Some(frame_fault(error));
                    break;
                }
                Ok(Some(raw)) => {
                    used += frame::HEADER_LENGTH + raw.header.length as usize;
                    if let Err(error) = self.on_frame(raw.header, raw.payload) {
                        fault = Some(error);
                        break;
                    }
                }
            }
        }
        inbox.drain(..used);
        self.inbox = inbox;
        match fault {
            Some((code, reason)) => Err(self.fail(code, reason)),
            None => Ok(()),
        }
    }

    /// Ends the connection for a connection error: GOAWAY with `code`, and every stream that hasn't ended fails.
    fn fail(&mut self, code: ErrorCode, reason: &'static str) -> H2Error {
        let error = H2Error::Connection(code, reason);
        if self.failure.is_none() {
            write::goaway(&mut self.output, 0, code.0, reason.as_bytes());
            self.fail_streams(&error);
            self.failure = Some(error.clone());
        }
        error
    }

    /// Fails every stream whose response hasn't ended, without RST_STREAM, since the connection is ending.
    fn fail_streams(&mut self, error: &H2Error) {
        for stream in &mut self.streams {
            if stream.failure.is_none() && !stream.state.peer_ended() {
                stream.failure = Some(error.clone());
                stream.state = State::Cancelled;
            }
        }
    }

    /// A stream error: RST_STREAM with `code`, unless this side has reset the stream already, and the stream fails
    /// with `error` if it hadn't failed. What it held of the body then gives the connection's window back; a stream that
    /// had failed keeps what the caller is still to take.
    fn reset_stream(&mut self, at: usize, code: ErrorCode, error: H2Error) {
        let stream = &mut self.streams[at];
        let (state, sends) = streams::reset_here(stream.state);
        if sends {
            write::rst_stream(&mut self.output, stream.id, code.0);
        }
        stream.state = state;
        if stream.failure.is_some() {
            return;
        }
        stream.failure = Some(error);
        let held = std::mem::take(&mut stream.data).len();
        self.give_back(None, held);
    }

    fn malformed(&mut self, at: usize, reason: &'static str) {
        self.reset_stream(at, ErrorCode::PROTOCOL_ERROR, H2Error::Malformed(reason));
    }

    /// Counts a frame that carries nothing of a response, since the last that did or the last DATA sent with bytes.
    fn idle(&mut self) -> Result<(), Fault> {
        self.idle_frames += 1;
        if self.idle_frames > self.config.max_idle_frames {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "too many frames in a row that carry no response"));
        }
        Ok(())
    }

    fn on_frame(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if !self.has_settings && (header.kind != frame::SETTINGS || header.flags & frame::ACK != 0) {
            return Err((ErrorCode::PROTOCOL_ERROR, "the server's first frame is not SETTINGS"));
        }
        if let Some(block) = &self.block {
            if header.kind != frame::CONTINUATION || header.stream != block.stream {
                return Err((ErrorCode::PROTOCOL_ERROR, "a field block is cut by another frame"));
            }
        }
        match header.kind {
            frame::DATA => self.on_data(header, payload),
            frame::HEADERS => self.on_headers(header, payload),
            frame::PRIORITY => {
                if header.stream == 0 {
                    return Err((ErrorCode::PROTOCOL_ERROR, "PRIORITY on stream 0"));
                }
                frame::priority(payload).map_err(frame_fault)?;
                self.idle()
            }
            frame::RST_STREAM => self.on_rst_stream(header, payload),
            frame::SETTINGS => self.on_settings(header, payload),
            frame::PUSH_PROMISE => Err((ErrorCode::PROTOCOL_ERROR, "PUSH_PROMISE, though the client turned push off")),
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
            frame::GOAWAY => self.on_goaway(header, payload),
            frame::WINDOW_UPDATE => self.on_window_update(header, payload),
            frame::CONTINUATION => self.on_continuation(header, payload),
            // A frame of a type that this side doesn't know is ignored (5.5).
            _ => self.idle(),
        }
    }

    fn on_data(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "DATA on stream 0"));
        }
        // The whole payload counts against the windows, padding too (6.9.1).
        let length = header.length as usize;
        if let Err(code) = self.receive_window.take(header.length) {
            return Err((ErrorCode(code), "DATA beyond the connection's window"));
        }
        let data = frame::unpad(header.flags, payload).map_err(frame_fault)?;
        let ends = header.flags & frame::END_STREAM != 0;
        let (state, at) = self.state_of(header.stream);
        let (next, at) = match (streams::receive(state, Inbound::Data(ends)), at) {
            (Verdict::ConnectionError(code), _) => {
                return Err((ErrorCode(code), "DATA on a stream that the client didn't open"));
            }
            (Verdict::StreamError(code), Some(at)) => {
                self.give_back(None, length);
                let code = ErrorCode(code);
                self.reset_stream(at, code, H2Error::ResetHere(code, "DATA after the end of the response"));
                return Ok(());
            }
            (Verdict::Accept(next), Some(at)) => (next, at),
            // Ignored, on a stream that this side reset or has forgotten.
            _ => {
                self.give_back(None, length);
                return Ok(());
            }
        };
        if let Err(code) = self.streams[at].receive_window.take(header.length) {
            self.give_back(None, length);
            let code = ErrorCode(code);
            self.reset_stream(at, code, H2Error::ResetHere(code, "DATA beyond the stream's window"));
            return Ok(());
        }
        if !self.streams[at].has_head {
            self.give_back(None, length);
            self.malformed(at, "DATA before the response's head");
            return Ok(());
        }
        if self.streams[at].bodiless && !data.is_empty() {
            self.give_back(None, length);
            self.malformed(at, "content in a response that has none");
            return Ok(());
        }
        let stream = &mut self.streams[at];
        stream.received += data.len() as u64;
        if let Some(expected) = stream.content_length {
            if !stream.bodiless && stream.received > expected {
                self.give_back(None, length);
                self.malformed(at, "more DATA than content-length");
                return Ok(());
            }
        }
        stream.data.extend_from_slice(data);
        let padding = length - data.len();
        if data.is_empty() && !ends {
            self.idle()?;
        } else if !data.is_empty() {
            self.idle_frames = 0;
        }
        self.give_back(Some(at), padding);
        if ends {
            self.end_of_response(at, next);
        }
        Ok(())
    }

    /// The peer ended the stream, which moves to `next`: its DATA has to have given what `content-length` said.
    fn end_of_response(&mut self, at: usize, next: State) {
        let stream = &mut self.streams[at];
        stream.state = next;
        if let Some(expected) = stream.content_length {
            if !stream.bodiless && stream.received != expected {
                self.malformed(at, "the DATA is shorter than content-length");
            }
        }
    }

    fn on_headers(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "HEADERS on stream 0"));
        }
        // A stream that the client didn't open ends the connection before its block is kept.
        let (state, _) = self.state_of(header.stream);
        if let Verdict::ConnectionError(code) = streams::receive(state, Inbound::Headers(false)) {
            return Err((ErrorCode(code), "HEADERS on a stream that the client didn't open"));
        }
        let block = frame::header_block(header.flags, payload).map_err(frame_fault)?;
        if block.len() > self.config.max_header_block {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, "a field block is longer than the limit"));
        }
        self.block = Some(OpenBlock {
            stream: header.stream,
            end_stream: header.flags & frame::END_STREAM != 0,
            bytes: block.to_vec(),
        });
        if header.flags & frame::END_HEADERS != 0 {
            return self.finish_block();
        }
        Ok(())
    }

    fn on_continuation(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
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
            return self.finish_block();
        }
        Ok(())
    }

    /// Decodes a whole field block, which keeps HPACK's table in step even for a stream that is gone, and reads it as
    /// the stream's head, an interim head, or its trailers.

    /// Decodes a whole field block, which keeps HPACK's table in step even for a stream that is gone, and reads it as
    /// the stream's head, an interim head, or its trailers.
    fn finish_block(&mut self) -> Result<(), Fault> {
        let Some(block) = self.block.take() else { return Ok(()) };
        let fields = match self.decoder.decode(&block.bytes) {
            Ok(fields) => fields,
            Err(_) => return Err((ErrorCode::COMPRESSION_ERROR, "a field block that HPACK refused")),
        };
        let (state, at) = self.state_of(block.stream);
        let (next, at) = match (streams::receive(state, Inbound::Headers(block.end_stream)), at) {
            (Verdict::ConnectionError(code), _) => {
                return Err((ErrorCode(code), "HEADERS on a stream that the client didn't open"));
            }
            (Verdict::StreamError(code), Some(at)) => {
                let code = ErrorCode(code);
                self.reset_stream(at, code, H2Error::ResetHere(code, "HEADERS after the end of the response"));
                return Ok(());
            }
            (Verdict::Accept(next), Some(at)) => (next, at),
            // Ignored, on a stream that this side reset or has forgotten.
            _ => return self.idle(),
        };
        if self.streams[at].has_head {
            if !block.end_stream {
                self.malformed(at, "a field block after the head that doesn't end the stream");
                return Ok(());
            }
            if let Err(reason) = message::trailers(&fields) {
                self.malformed(at, reason);
                return Ok(());
            }
            self.idle_frames = 0;
            self.streams[at].trailers = fields;
            self.end_of_response(at, next);
            return Ok(());
        }
        match message::response_block(fields) {
            Err(reason) => {
                self.malformed(at, reason);
                Ok(())
            }
            Ok(Block::Interim(status)) => {
                if block.end_stream {
                    self.malformed(at, "an interim response ends the stream");
                    return Ok(());
                }
                self.streams[at].has_continued |= status == 100;
                self.idle()
            }
            Ok(Block::Final(head)) => {
                let stream = &mut self.streams[at];
                stream.has_head = true;
                stream.bodiless = stream.is_head_request || head.status == 204 || head.status == 304;
                stream.content_length = head.content_length;
                stream.head = Some(Head { status: head.status, fields: head.fields });
                self.idle_frames = 0;
                if block.end_stream {
                    self.end_of_response(at, next);
                }
                Ok(())
            }
        }
    }

    fn on_rst_stream(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream == 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "RST_STREAM on stream 0"));
        }
        let code = ErrorCode(frame::rst_stream(payload).map_err(frame_fault)?);
        self.idle()?;
        let (state, at) = self.state_of(header.stream);
        let (next, at) = match (streams::receive(state, Inbound::RstStream(code == ErrorCode::NO_ERROR)), at) {
            (Verdict::ConnectionError(code), _) => {
                return Err((ErrorCode(code), "RST_STREAM on a stream that the client didn't open"));
            }
            (Verdict::Accept(next), Some(at)) => (next, at),
            // Ignored: a stream that is gone, or closed already; RST_STREAM is never answered with one (5.4.2).
            _ => return Ok(()),
        };
        let stream = &mut self.streams[at];
        stream.state = next;
        if next != State::ResetByPeer {
            // A server that answered whole may stop the request's body this way (8.1).
            return Ok(());
        }
        if code != ErrorCode::REFUSED_STREAM {
            // What came before is the caller's, and gives the connection's window back once it is taken or let go.
            stream.failure = Some(H2Error::Reset(code));
            return Ok(());
        }
        stream.failure = Some(H2Error::Refused);
        let held = std::mem::take(&mut stream.data).len();
        self.give_back(None, held);
        Ok(())
    }

    fn on_settings(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream != 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "SETTINGS on a stream"));
        }
        if header.flags & frame::ACK != 0 {
            if !payload.is_empty() {
                return Err((ErrorCode::FRAME_SIZE_ERROR, "a SETTINGS acknowledgement with a payload"));
            }
            return self.idle();
        }
        let entries = frame::settings(payload).map_err(frame_fault)?;
        for (id, value) in entries {
            match id {
                SETTINGS_HEADER_TABLE_SIZE => self.encoder.set_max_table_size(value as usize),
                SETTINGS_ENABLE_PUSH => {
                    if value != 0 {
                        return Err((ErrorCode::PROTOCOL_ERROR, "a server's SETTINGS_ENABLE_PUSH is not 0"));
                    }
                }
                SETTINGS_MAX_CONCURRENT_STREAMS => self.peer_max_streams = value,
                SETTINGS_INITIAL_WINDOW_SIZE => {
                    if value > MAX_WINDOW {
                        return Err((ErrorCode::FLOW_CONTROL_ERROR, "SETTINGS_INITIAL_WINDOW_SIZE above 2^31 - 1"));
                    }
                    for stream in &mut self.streams {
                        if let Err(code) = stream.send_window.resize(value) {
                            return Err((ErrorCode(code), "SETTINGS_INITIAL_WINDOW_SIZE overflows a window"));
                        }
                    }
                    self.peer_initial_window = value;
                }
                SETTINGS_MAX_FRAME_SIZE => {
                    if !(DEFAULT_MAX_FRAME_SIZE..=0xff_ffff).contains(&value) {
                        return Err((ErrorCode::PROTOCOL_ERROR, "SETTINGS_MAX_FRAME_SIZE out of range"));
                    }
                    self.peer_max_frame_size = value;
                }
                SETTINGS_MAX_HEADER_LIST_SIZE => self.peer_max_header_list = Some(value),
                // Settings that this side doesn't know are ignored (6.5.2).
                _ => {}
            }
        }
        write::settings(&mut self.output, true, &[]);
        self.has_settings = true;
        self.idle()
    }


    fn on_goaway(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        if header.stream != 0 {
            return Err((ErrorCode::PROTOCOL_ERROR, "GOAWAY on a stream"));
        }
        let fields = frame::goaway(payload).map_err(frame_fault)?;
        let last = match self.went_away {
            // A later GOAWAY can only lower the last stream (6.8).
            Some(earlier) => earlier.min(fields.last_stream),
            None => fields.last_stream,
        };
        self.went_away = Some(last);
        // The peer didn't act on the streams above `last`, which are as if they never were (6.8).
        for stream in &mut self.streams {
            if stream.id > last && stream.failure.is_none() {
                stream.failure = Some(H2Error::Refused);
                stream.state = State::Cancelled;
            }
        }
        if fields.code != ErrorCode::NO_ERROR.0 {
            let error = H2Error::GoAway { code: ErrorCode(fields.code), last_stream: last };
            self.fail_streams(&error);
            if self.failure.is_none() {
                self.failure = Some(error);
            }
        }
        Ok(())
    }

    fn on_window_update(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Fault> {
        let increment = frame::window_update(payload).map_err(frame_fault)?;
        if header.stream == 0 {
            return match self.send_window.grant(increment) {
                Ok(()) => Ok(()),
                Err(code) if increment == 0 => Err((ErrorCode(code), "a WINDOW_UPDATE of 0 for the connection")),
                Err(code) => Err((ErrorCode(code), "WINDOW_UPDATE takes the connection's window above 2^31 - 1")),
            };
        }
        let (state, at) = self.state_of(header.stream);
        let at = match (streams::receive(state, Inbound::WindowUpdate), at) {
            (Verdict::ConnectionError(code), _) => {
                return Err((ErrorCode(code), "WINDOW_UPDATE on a stream that the client didn't open"));
            }
            (Verdict::StreamError(code), Some(at)) => {
                let code = ErrorCode(code);
                self.reset_stream(at, code, H2Error::ResetHere(code, "WINDOW_UPDATE after the peer reset the stream"));
                return Ok(());
            }
            (Verdict::Accept(_), Some(at)) => at,
            // Ignored, on a stream that is gone or closed.
            _ => return Ok(()),
        };
        if let Err(code) = self.streams[at].send_window.grant(increment) {
            let reason = if increment == 0 {
                "a WINDOW_UPDATE of 0"
            } else {
                "WINDOW_UPDATE takes the stream's window above 2^31 - 1"
            };
            let code = ErrorCode(code);
            self.reset_stream(at, code, H2Error::ResetHere(code, reason));
        }
        Ok(())
    }
}
