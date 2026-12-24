//! Server-sent events (WHATWG HTML, "Server-sent events"): an event that writes itself, and a response that any thread
//! sends events into, over `body_channel`.
//!
//! `notes/decisions/responses.md` ("Server-sent events (#181)") says why it is so.

use std::fmt::{self, Display, Write};
use std::time::{Duration, Instant};

use crate::{body_channel, BodyReceiver, BodySender, BodySource, BodyWaker, HttpError, Piece, Response, SendError};

/// What a listener may be behind by, in bytes, before its stream is ended.
const MAX_WAITING_BYTES: usize = 64 * 1024;
/// How long a stream says nothing before it says a comment: the 15 seconds that the standard names (9.2.7, "Authoring
/// notes"), below the 30 to 60 after which a proxy closes a quiet connection.
const QUIET_SECONDS: u64 = 15;
/// A line that starts with a colon, which a client passes over.
const COMMENT: &[u8] = b":\n";

/// One server-sent event, which a browser's `EventSource` gives to the page as a `message`, or under its name.
///
/// `Display` writes it as it goes to the client, so `BodySender::send(event.to_string())` sends one too, for a body that
/// `event_stream` doesn't fit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    name: Option<String>,
    id: Option<String>,
    retry: Option<Duration>,
    data: String,
}

impl Event {
    /// An event whose `data` is any text, such as JSON's. It arrives as it is, but for its line breaks: each of them, a CR,
    /// an LF or both, arrives as an LF.
    pub fn new<S: Into<String>>(data: S) -> Event {
        Event { name: None, id: None, retry: None, data: data.into() }
    }

    /// Names the event, its `event` field: the page listens with `addEventListener(name, ..)` in place of `onmessage`.
    ///
    /// Fails if `name` has a control character, as a line break is, which could add a field.
    pub fn with_name(mut self, name: &str) -> Result<Event, HttpError> {
        if name.chars().any(|c| c.is_control()) {
            return Err(HttpError::internal("an event's name has a control character"));
        }
        self.name = Some(String::from(name));
        Ok(self)
    }

    /// Gives the event an id, which a client that comes back sends as `Last-Event-ID` (`Request::last_event_id`).
    ///
    /// Fails if `id` has a control character, as a line break is, which could add a field, or begins or ends with a space,
    /// which a header field can't bring back.
    pub fn with_id<T: Display>(mut self, id: T) -> Result<Event, HttpError> {
        let id = id.to_string();
        if id.chars().any(|c| c.is_control()) || id.starts_with(' ') || id.ends_with(' ') {
            return Err(HttpError::internal("an event's id has a control character, or a space at an end"));
        }
        self.id = Some(id);
        Ok(self)
    }

    /// Tells the client how long to wait before it comes back, from now on. A browser waits a few seconds by itself.
    pub fn with_retry(mut self, wait: Duration) -> Event {
        self.retry = Some(wait);
        self
    }
}

impl Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = &self.name {
            write!(f, "event: {}\n", name)?;
        }
        if let Some(id) = &self.id {
            write!(f, "id: {}\n", id)?;
        }
        if let Some(wait) = self.retry {
            write!(f, "retry: {}\n", wait.as_millis())?;
        }
        // A client drops one space after the colon, so the space here keeps one that the data starts with. Data of no
        // bytes still takes its line, since a client drops an event with none.
        let mut rest = self.data.as_str();
        loop {
            let Some(at) = rest.find(|c: char| c == '\r' || c == '\n') else {
                return write!(f, "data: {}\n\n", rest);
            };
            let (line, after) = rest.split_at(at);
            write!(f, "data: {}\n", line)?;
            rest = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\r')).or_else(|| after.strip_prefix('\n')).unwrap_or("");
        }
    }
}

/// Makes a stream of events: the sender, which any thread sends with and a program keeps with those of its other listeners,
/// and the response, which the handler returns.
///
/// A client that listens holds no worker, and the stream says a comment after 15 quiet seconds, so that no proxy
/// takes it for dead and one whose client has vanished is found out. It ends when its last sender is dropped, or as
/// the server stops; a browser then comes back by itself, with the last id that it saw.
///
/// ```ignore
/// app.get("/events", with(&listeners, |listeners: &Arc<Mutex<Vec<EventSender>>>, _: &Request| {
///     let (sender, response) = event_stream();
///     listeners.lock().unwrap().push(sender);
///     Ok(response)
/// }));
/// // Anywhere else, to every listener, forgetting those that have gone:
/// listeners.lock().unwrap().retain(|listener| listener.send(&event).is_ok());
/// ```
pub fn event_stream() -> (EventSender, Response) {
    event_stream_after(Duration::from_secs(QUIET_SECONDS))
}

/// The same with a comment after another quiet time, for a test.
pub(crate) fn event_stream_after(quiet: Duration) -> (EventSender, Response) {
    let (sender, receiver) = body_channel(MAX_WAITING_BYTES);
    let source = Events { receiver: receiver.endless(), quiet, last: Instant::now() };
    let response = Response::from_source("text/event-stream", source).with_header("Cache-Control", "no-cache");
    (EventSender { sender }, response)
}

/// Sends events to one client; `event_stream` makes one. Each clone sends to the same client.
#[derive(Clone)]
pub struct EventSender {
    sender: BodySender,
}

impl EventSender {
    /// Queues `event`, and never waits, so a handler may call it before it returns the response, and a thread that tells
    /// many clients isn't held up by one.
    ///
    /// After an error the client gets no more from this sender, so the program drops it. `SendError::Closed` says that the
    /// client has gone. `SendError::Full` says that it is 64 KiB behind: its stream ends after what is queued, rather than
    /// go on with a gap that nobody sees, and a browser then comes back with the last id that it got, for the program to
    /// send what came after.
    pub fn send(&self, event: &Event) -> Result<(), SendError> {
        let sent = self.sender.try_send(event.to_string());
        if sent == Err(SendError::Full) {
            self.sender.end(Ok(()));
        }
        sent
    }

    /// Whether the client has gone or the stream has ended.
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// The source of a stream of events: what is sent, and a comment where nothing was for `quiet`.
struct Events {
    receiver: BodyReceiver,
    quiet: Duration,
    /// When it last gave something.
    last: Instant,
}

impl BodySource for Events {
    fn next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError> {
        let piece = match self.receiver.next(waker)? {
            Piece::NotYet if self.last.elapsed() >= self.quiet => Piece::Bytes(COMMENT.to_vec()),
            piece => piece,
        };
        if matches!(piece, Piece::Bytes(_)) {
            self.last = Instant::now();
        }
        Ok(piece)
    }

    fn is_endless(&self) -> bool {
        self.receiver.is_endless()
    }

    fn longest_quiet(&self) -> Option<Duration> {
        Some(self.quiet)
    }
}
