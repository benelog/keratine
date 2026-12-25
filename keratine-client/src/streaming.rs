//! A response whose body is read as it comes, by `Client::send_streaming` and `send_streaming_async`, as an `io::Read` or
//! by a future.
//!
//! Over HTTP/1.1 the body is framed as `read_body` frames it, by `keratine::wire`'s `Inbox` for its chunks, but a piece
//! at a time into the caller's buffer, and the connection goes back to the pool only once the body has been read to its
//! end. Over HTTP/2 the body is `h2::H2Body`, which reads its stream as it comes.
//!
//! This is dialect code, checked by its tests; the framing under it is proved.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use kera_async::Reactor;
use keratine::head::Field;
use keratine::wire::{Chunk, Inbox};

use crate::client::{kept_h2_trailers, kept_trailers, Opened, Pool, Response};
use crate::connection::{read_more, Connection, ReadFailure, Source};
use crate::h2::H2Body;
use crate::response_head::{parse_trailers, Framing};
use crate::{ClientConfig, ClientError, Phase};

/// A response whose head has come and whose body is read from it, as an `io::Read`, as it comes.
///
/// The head's methods are those of `Response`. `trailers()` is empty until the body has been read to its end.
/// `read_body` gives a failure as a `ClientError`, and `Read::read` as an `io::Error` of the same text, of kind
/// `UnexpectedEof` for `BodyCut`, `TimedOut` for a timeout and `InvalidData` for a refused body or trailers.
/// A body that the server cuts gives what came of it first, and then the failure: `BodyCut` over HTTP/1.1, and `Http2`
/// over HTTP/2, where the server resets the stream. After a failure, every read gives it again.
pub struct StreamingResponse {
    /// The head, with no body, and the trailers once the body has ended.
    head: Response,
    body: Body,
}

enum Body {
    /// The body came whole with the head, as when the stream ended at once.
    Whole { bytes: Vec<u8>, at: usize },
    Http1(H1Body),
    Http2(H2Body),
}

impl StreamingResponse {
    pub(crate) fn whole(mut response: Response) -> StreamingResponse {
        let bytes = response.take_body();
        StreamingResponse { head: response, body: Body::Whole { bytes, at: 0 } }
    }

    pub(crate) fn over_http1(opened: Opened, pool: Pool, config: &ClientConfig) -> StreamingResponse {
        let Opened { connection, inbox, head, framing, keeps, max_trailers } = opened;
        let response = Response::from_head(head, framing, Vec::new(), Vec::new());
        let unframer = Unframer::new(framing, config.max_body_bytes, max_trailers, config.body_timeout);
        let mut body = H1Body { connection: Some(connection), inbox, unframer, keeps, pool };
        // A body that is known to be empty is done with its connection at once.
        if body.unframer.is_done() {
            body.finish();
        }
        StreamingResponse { head: response, body: Body::Http1(body) }
    }

    pub(crate) fn over_http2(response: Response, body: H2Body) -> StreamingResponse {
        StreamingResponse { head: response, body: Body::Http2(body) }
    }

    pub(crate) fn set_reused_connection(&mut self) {
        self.head.reused = true;
    }

    /// Reads what has come of the body into `buffer`, waiting at most `body_timeout` for more if nothing has; 0 once the
    /// body has ended, or if `buffer` is empty.
    pub fn read_body(&mut self, buffer: &mut [u8]) -> Result<usize, ClientError> {
        match &mut self.body {
            Body::Whole { bytes, at } => {
                let count = (bytes.len() - *at).min(buffer.len());
                buffer[..count].copy_from_slice(&bytes[*at..*at + count]);
                *at += count;
                Ok(count)
            }
            Body::Http1(body) => {
                let result = body.read(buffer);
                let trailers = body.unframer.take_trailers();
                if !trailers.is_empty() {
                    self.head.trailers = kept_trailers(trailers);
                }
                result
            }
            Body::Http2(body) => {
                let result = body.read(buffer);
                let trailers = body.take_trailers();
                if !trailers.is_empty() {
                    self.head.trailers = kept_h2_trailers(trailers);
                }
                result
            }
        }
    }

    /// `read_body`, as a future that waits on `reactor`, whichever way the response was asked for.
    ///
    /// Dropped while it waits, it has read nothing: the response stays as it was, and may be read again, or dropped.
    pub async fn read_body_async(&mut self, reactor: &Reactor, buffer: &mut [u8]) -> Result<usize, ClientError> {
        match &mut self.body {
            Body::Whole { .. } => self.read_body(buffer),
            Body::Http1(body) => {
                let result = body.read_async(reactor, buffer).await;
                let trailers = body.unframer.take_trailers();
                if !trailers.is_empty() {
                    self.head.trailers = kept_trailers(trailers);
                }
                result
            }
            Body::Http2(body) => {
                let result = body.read_async(reactor, buffer).await;
                let trailers = body.take_trailers();
                if !trailers.is_empty() {
                    self.head.trailers = kept_h2_trailers(trailers);
                }
                result
            }
        }
    }

    /// Whether the body has been read to its end.
    pub fn is_ended(&self) -> bool {
        match &self.body {
            Body::Whole { bytes, at } => *at == bytes.len(),
            Body::Http1(body) => body.unframer.is_done(),
            Body::Http2(body) => body.is_ended(),
        }
    }

    pub fn status(&self) -> u16 {
        self.head.status()
    }

    pub fn is_success(&self) -> bool {
        self.head.is_success()
    }

    pub fn reason(&self) -> &str {
        self.head.reason()
    }

    pub fn is_http10(&self) -> bool {
        self.head.is_http10()
    }

    pub fn is_http2(&self) -> bool {
        self.head.is_http2()
    }

    pub fn headers(&self) -> &[(String, String)] {
        self.head.headers()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.header(name)
    }

    /// The trailers, once the body has been read to its end; empty before then. Over HTTP/2 they may come before the
    /// caller has read the last of the body.
    pub fn trailers(&self) -> &[(String, String)] {
        self.head.trailers()
    }

    pub fn trailer(&self, name: &str) -> Option<&str> {
        self.head.trailer(name)
    }

    /// How the body is framed. Over HTTP/2 the stream frames it, and this is `Length` of its `content-length` if it has
    /// one, `UntilClose` if not, or `Empty` for a response that has no body.
    pub fn framing(&self) -> Framing {
        self.head.framing()
    }

    pub fn reused_connection(&self) -> bool {
        self.head.reused_connection()
    }
}

impl Read for StreamingResponse {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read_body(buffer).map_err(io_error)
    }
}

/// A `ClientError` as an `io::Error` of the same text.
fn io_error(error: ClientError) -> io::Error {
    let kind = match &error {
        ClientError::BodyCut { .. } => io::ErrorKind::UnexpectedEof,
        ClientError::TimedOut(_) => io::ErrorKind::TimedOut,
        ClientError::BadResponse(_) | ClientError::TooLarge(_) => io::ErrorKind::InvalidData,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

/// The body of a response over HTTP/1.1, on its connection, which goes back to the pool once the body has been read to
/// its end and is closed if the body fails or is dropped before then.
struct H1Body {
    /// `None` once the body has ended or failed.
    connection: Option<Connection>,
    /// What came after the head and hasn't been read.
    inbox: Inbox,
    unframer: Unframer,
    /// Whether the response leaves the connection open, and the client keeps connections.
    keeps: bool,
    pool: Pool,
}

impl H1Body {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ClientError> {
        let Some(connection) = self.connection.as_mut() else { return self.unframer.after_end() };
        let read = self.unframer.read(connection, &mut self.inbox, buffer);
        self.settle(read)
    }

    async fn read_async(&mut self, reactor: &Reactor, buffer: &mut [u8]) -> Result<usize, ClientError> {
        let Some(connection) = self.connection.as_mut() else { return self.unframer.after_end() };
        let read = self.unframer.read_async(reactor, connection, &mut self.inbox, buffer).await;
        self.settle(read)
    }

    /// Parts with the connection if the body has ended or failed by a read.
    fn settle(&mut self, read: Result<usize, ClientError>) -> Result<usize, ClientError> {
        match read {
            Ok(count) => {
                if self.unframer.is_done() {
                    self.finish();
                }
                Ok(count)
            }
            Err(error) => {
                if let Some(mut connection) = self.connection.take() {
                    connection.close();
                }
                Err(error)
            }
        }
    }

    /// Gives the connection back to the pool if nothing came after the body, or closes it.
    fn finish(&mut self) {
        let Some(mut connection) = self.connection.take() else { return };
        if self.keeps && self.inbox.len() == 0 && connection.is_at_rest() {
            self.pool.put(connection);
        } else {
            connection.close();
        }
    }
}

/// A body dropped before its end closes its connection, since the rest of it would be read as the next response.
impl Drop for H1Body {
    fn drop(&mut self) {
        if let Some(mut connection) = self.connection.take() {
            connection.close();
        }
    }
}

/// Reads an HTTP/1.1 body a piece at a time, framed as `read_body` frames it, with the same refusals; each wait for
/// bytes has a deadline of its own.
pub(crate) struct Unframer {
    framing: Framing,
    /// For `Length`, the bytes of the body still to come.
    remaining: usize,
    /// For `Chunked`, the data of the last chunk taken, from `at`.
    chunk: Vec<u8>,
    at: usize,
    /// For `Chunked`, the trailer section once it has come.
    section: Vec<u8>,
    /// The most bytes that one chunk may have, since a chunk is held whole until it ends.
    max_chunk: usize,
    max_trailers: usize,
    timeout: Duration,
    /// The bytes of the body given so far.
    received: usize,
    done: bool,
    trailers: Vec<Field>,
    failure: Option<ClientError>,
}

impl Unframer {
    pub(crate) fn new(framing: Framing, max_chunk: usize, max_trailers: usize, timeout: Duration) -> Unframer {
        let remaining = match framing {
            Framing::Length(count) => count,
            _ => 0,
        };
        Unframer {
            framing,
            remaining,
            chunk: Vec::new(),
            at: 0,
            section: Vec::new(),
            max_chunk,
            max_trailers,
            timeout,
            received: 0,
            done: matches!(framing, Framing::Empty | Framing::Length(0)),
            trailers: Vec::new(),
            failure: None,
        }
    }

    /// Whether the body has ended, and every byte of it has been given.
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// The trailers of a chunked body once it has ended; empty before then, and once taken.
    pub(crate) fn take_trailers(&mut self) -> Vec<Field> {
        std::mem::take(&mut self.trailers)
    }

    /// What a read gives once the source is gone: the failure, or the end.
    fn after_end(&self) -> Result<usize, ClientError> {
        match &self.failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(0),
        }
    }

    /// Reads the next piece of the body into `buffer`, from `inbox` first and then from `source`; 0 once it has ended.
    pub(crate) fn read<S: Source>(&mut self, source: &mut S, inbox: &mut Inbox, buffer: &mut [u8]) -> Result<usize, ClientError> {
        loop {
            if let Some(count) = self.take(inbox, buffer)? {
                return Ok(count);
            }
            source.set_deadline(Instant::now() + self.timeout);
            let read = match self.wanted(buffer.len()) {
                Some(want) => source.read_some(&mut buffer[..want]),
                None => read_more(source, inbox),
            };
            if let Some(count) = self.came(read)? {
                return Ok(count);
            }
        }
    }

    /// `read`, as a future. What it changes, it changes between two waits, so nothing is lost if it is dropped in one.
    async fn read_async(&mut self, reactor: &Reactor, connection: &mut Connection, inbox: &mut Inbox, buffer: &mut [u8]) -> Result<usize, ClientError> {
        loop {
            if let Some(count) = self.take(inbox, buffer)? {
                return Ok(count);
            }
            connection.set_deadline(Instant::now() + self.timeout);
            let read = match self.wanted(buffer.len()) {
                Some(want) => connection.read_some_async(reactor, &mut buffer[..want]).await,
                None => connection.read_more_async(reactor, inbox).await,
            };
            if let Some(count) = self.came(read)? {
                return Ok(count);
            }
        }
    }

    /// Remembers a failure, which every later read gives again, and counts what is given.
    fn keep(&mut self, given: Result<Option<usize>, ClientError>) -> Result<Option<usize>, ClientError> {
        match &given {
            Ok(Some(count)) => self.received = self.received.saturating_add(*count),
            Ok(None) => {}
            Err(error) => self.failure = Some(error.clone()),
        }
        given
    }

    /// Gives what has come already, or `None` if more has to be read first.
    fn take(&mut self, inbox: &mut Inbox, buffer: &mut [u8]) -> Result<Option<usize>, ClientError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if self.done || buffer.is_empty() {
            return Ok(Some(0));
        }
        let taken = self.take_framed(inbox, buffer);
        self.keep(taken)
    }

    fn take_framed(&mut self, inbox: &mut Inbox, buffer: &mut [u8]) -> Result<Option<usize>, ClientError> {
        match self.framing {
            Framing::Empty => {
                self.done = true;
                Ok(Some(0))
            }
            Framing::Length(_) => {
                if inbox.len() == 0 {
                    return Ok(None);
                }
                // Never past the body, so that what follows it stays where the pool's check sees it.
                let want = buffer.len().min(self.remaining);
                let got = take_from(inbox, &mut buffer[..want]);
                self.count_down(got);
                Ok(Some(got))
            }
            Framing::UntilClose => {
                if inbox.len() == 0 {
                    return Ok(None);
                }
                Ok(Some(take_from(inbox, buffer)))
            }
            Framing::Chunked => loop {
                if self.at < self.chunk.len() {
                    let count = (self.chunk.len() - self.at).min(buffer.len());
                    buffer[..count].copy_from_slice(&self.chunk[self.at..self.at + count]);
                    self.at += count;
                    return Ok(Some(count));
                }
                self.chunk.clear();
                self.at = 0;
                match inbox.take_chunk_keeping(&mut self.chunk, self.max_chunk, &mut self.section, self.max_trailers) {
                    Chunk::Data => {}
                    Chunk::Last => {
                        return match parse_trailers(&self.section) {
                            Ok(trailers) => {
                                self.trailers = trailers;
                                self.done = true;
                                Ok(Some(0))
                            }
                            Err(_) => Err(ClientError::BadResponse("the trailers are malformed")),
                        };
                    }
                    Chunk::Bad => return Err(ClientError::BadResponse("a chunk of the body is malformed")),
                    Chunk::TooLarge => return Err(ClientError::TooLarge("body")),
                    Chunk::TrailersTooLarge => return Err(ClientError::TooLarge("trailers")),
                    Chunk::More => return Ok(None),
                }
            },
        }
    }

    fn count_down(&mut self, got: usize) {
        self.remaining -= got.min(self.remaining);
        if self.remaining == 0 {
            self.done = true;
        }
    }

    /// How much of the caller's buffer, of `length` bytes, the next read fills by itself, or `None` if it goes to the
    /// inbox, as chunks do.
    fn wanted(&self, length: usize) -> Option<usize> {
        match self.framing {
            Framing::Length(_) => Some(length.min(self.remaining)),
            Framing::Empty | Framing::UntilClose => Some(length),
            Framing::Chunked => None,
        }
    }

    /// What a read that `wanted` described means: what it gave the caller, or `None` if it went to the inbox.
    fn came(&mut self, read: Result<usize, ReadFailure>) -> Result<Option<usize>, ClientError> {
        let given = self.came_framed(read);
        self.keep(given)
    }

    fn came_framed(&mut self, read: Result<usize, ReadFailure>) -> Result<Option<usize>, ClientError> {
        let expected = match self.framing {
            Framing::Length(count) => Some(count),
            _ => None,
        };
        match read {
            Ok(0) if self.framing == Framing::UntilClose => {
                self.done = true;
                Ok(Some(0))
            }
            // Over TLS, an end without close_notify could be anyone's, so a body that only the end frames is not known to
            // be whole.
            Ok(0) | Err(ReadFailure::Cut) => Err(ClientError::BodyCut { received: self.received, expected }),
            Ok(_) if self.framing == Framing::Chunked => Ok(None),
            Ok(got) => {
                if expected.is_some() {
                    self.count_down(got);
                }
                Ok(Some(got))
            }
            Err(ReadFailure::TimedOut) => Err(ClientError::TimedOut(Phase::Body)),
            Err(ReadFailure::Failed(reason)) => Err(ClientError::Io(reason)),
        }
    }
}

/// Moves as much of `inbox` as fits into `buffer`.
fn take_from(inbox: &mut Inbox, buffer: &mut [u8]) -> usize {
    let count = inbox.len().min(buffer.len());
    match inbox.take(count) {
        Some(bytes) => {
            let count = bytes.len().min(count);
            buffer[..count].copy_from_slice(&bytes[..count]);
            count
        }
        None => 0,
    }
}
