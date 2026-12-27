//! A request's body that is made as it is sent (#221): what makes it, and what holds that to the length that was said.
//!
//! `upload.rs` asks for its pieces over HTTP/1.1 and `h2.rs` over HTTP/2, once what came before has gone to the socket and,
//! over HTTP/2, the windows have room. A thread and a future ask in the same way, with a waker for the time when there is
//! nothing yet, and differ in how they wait.
//!
//! `notes/decisions/client.md` ("A request's body as it is made (#221)") says why it is so.

use std::future::{poll_fn, Future};
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use crate::ClientError;

/// How much of a reader goes at a time.
const READ_BYTES: usize = 64 * 1024;

/// How many milliseconds a thread waits for a source at most before it looks whether the server has said something. A
/// number, since a `Duration` constant would need `const_eval`.
const LOOK_AGAIN_MS: u64 = 50;

/// What a source gives when it can't go on: any error, by `?`, or a text by `.into()`. Its text becomes a
/// `ClientError::RequestBody`.
pub type SourceError = Box<dyn std::error::Error + Send + Sync>;

/// What makes a request's body as it is sent, for `RequestBody::from_source`. A closure or a reader is one already, by
/// `RequestBody::stream` and `RequestBody::reader`; this is for one that may have nothing yet.
///
/// It is asked for the next piece once the last has gone to the server, so a body of any length takes the memory of a
/// piece. It is dropped once its body has gone or failed, or its request is over.
///
/// As everywhere, a panic in it ends the process, so it returns what can fail as an error.
pub trait BodySource: Send {
    /// The next bytes, or `None` once the body is whole. Some 64 KiB at a time cost less than a few bytes; no bytes at all
    /// are no end, and it is asked again.
    ///
    /// `Poll::Pending` says that it has nothing yet, and then it has the waker of `context` woken once it does, as a future
    /// has: one that waits for a future of its own polls that with `context`. What blocks here holds the thread, which a
    /// future's caller has other work for.
    ///
    /// An error ends the request, so that the server sees that it isn't whole.
    fn poll_piece(&mut self, context: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, SourceError>>;
}

/// The source that `RequestBody::stream` makes of a closure.
struct Pulled<F> {
    next: F,
}

impl<F: FnMut() -> Result<Option<Vec<u8>>, SourceError> + Send> BodySource for Pulled<F> {
    fn poll_piece(&mut self, _: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, SourceError>> {
        Poll::Ready((self.next)())
    }
}

/// The source that `RequestBody::reader` makes of a reader.
struct Reading<R> {
    reader: R,
}

impl<R: Read + Send> BodySource for Reading<R> {
    fn poll_piece(&mut self, _: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, SourceError>> {
        let mut piece = vec![0u8; READ_BYTES];
        loop {
            match self.reader.read(&mut piece) {
                Ok(0) => return Poll::Ready(Ok(None)),
                Ok(count) => {
                    piece.truncate(count);
                    return Poll::Ready(Ok(Some(piece)));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Poll::Ready(Err(error.into())),
            }
        }
    }
}

/// A request's body that is made as it is sent, for `Client::upload` and its like, so that it needn't fit in memory.
///
/// Each constructor takes the body's length first, if it is known. With one, the request has a `Content-Length`; without,
/// the body goes in chunks over HTTP/1.1, and over HTTP/2 until the end of its stream.
///
/// A source is held to the length that was said. The bytes that make it up go only once the source has said that there are
/// no more, so a body that turns out longer or shorter, or whose source fails, never looks whole to the server.
///
/// ```ignore
/// let file = File::open("backup.tar")?;
/// let body = RequestBody::reader(Some(file.metadata()?.len()), file);
/// let response = client.upload(&Request::put("https://files.example.com/backup.tar")?, body)?;
/// ```
pub struct RequestBody {
    /// In a `Mutex` that is never locked, for what holds the body to be shared between threads, as a `StreamingResponse`
    /// is: whoever asks the source has the body to itself.
    source: Mutex<Box<dyn BodySource>>,
    length: Option<u64>,
    /// How many bytes the source has given.
    given: u64,
    /// The piece that made up the length, until the source says that it was the last.
    kept: Vec<u8>,
    has_ended: bool,
}

/// A part of a body that may be sent.
pub(crate) struct Made {
    /// Possibly none.
    pub(crate) bytes: Vec<u8>,
    /// The body is whole with it.
    pub(crate) is_last: bool,
}

impl RequestBody {
    /// The body that `source` makes.
    pub fn from_source<S: BodySource + 'static>(length: Option<u64>, source: S) -> RequestBody {
        RequestBody { source: Mutex::new(Box::new(source)), length, given: 0, kept: Vec::new(), has_ended: false }
    }

    /// The body that `next` makes: the next bytes at each call, and `None` once it is whole.
    pub fn stream<F>(length: Option<u64>, next: F) -> RequestBody
    where
        F: FnMut() -> Result<Option<Vec<u8>>, SourceError> + Send + 'static,
    {
        RequestBody::from_source(length, Pulled { next })
    }

    /// What `reader` gives until its end, such as a file. A file that may grow meanwhile is read with `Read::take` at the
    /// length that is said.
    ///
    /// Its reads hold the thread, also under a future: a file's are short, and a socket's need a `BodySource`.
    pub fn reader<R: Read + Send + 'static>(length: Option<u64>, reader: R) -> RequestBody {
        RequestBody::from_source(length, Reading { reader })
    }

    pub(crate) fn length(&self) -> Option<u64> {
        self.length
    }

    /// Whether nothing has been taken from the source, so that the request may still go again.
    pub(crate) fn is_untouched(&self) -> bool {
        self.given == 0
    }

    /// Asks the source for more. An empty part that isn't the last is a turn of the source that gave nothing.
    pub(crate) fn make(&mut self, context: &mut Context<'_>) -> Poll<Result<Made, ClientError>> {
        if self.has_ended {
            return Poll::Ready(Ok(Made { bytes: Vec::new(), is_last: true }));
        }
        loop {
            let Ok(source) = self.source.get_mut() else { return Poll::Ready(Err(failed("its source is poisoned"))) };
            let piece = match source.poll_piece(context) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(piece)) => piece,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(failed(&format!("{}", error)))),
            };
            let Some(bytes) = piece else {
                if let Some(length) = self.length.filter(|length| self.given < *length) {
                    return Poll::Ready(Err(failed(&format!("it ended after {} of the {} bytes that were said", self.given, length))));
                }
                self.has_ended = true;
                return Poll::Ready(Ok(Made { bytes: std::mem::take(&mut self.kept), is_last: true }));
            };
            if bytes.is_empty() {
                return Poll::Ready(Ok(Made { bytes, is_last: false }));
            }
            self.given = self.given.saturating_add(bytes.len() as u64);
            match self.length {
                Some(length) if self.given > length => {
                    return Poll::Ready(Err(failed(&format!("it is longer than the {} bytes that were said", length))));
                }
                // The server would take the body for whole with these, so they wait for the source to say so.
                Some(length) if self.given == length => self.kept = bytes,
                _ => return Poll::Ready(Ok(Made { bytes, is_last: false })),
            }
        }
    }
}

fn failed(reason: &str) -> ClientError {
    ClientError::RequestBody(String::from(reason))
}

/// How a request says how long its body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BodyLength {
    /// It has none, and says nothing.
    Nothing,
    Known(u64),
    /// Its end is told by the body's own framing: chunks, or the end of its HTTP/2 stream.
    Unknown,
}

// ---- Waiting for a source

/// Wakes a thread that waits for a source.
struct Parked(Thread);

impl Wake for Parked {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// The waker of the calling thread, for a source that it asks.
pub(crate) fn thread_waker() -> Waker {
    Waker::from(Arc::new(Parked(thread::current())))
}

/// Has the thread wait until the source wakes it, or until it is time to look what the server says.
pub(crate) fn wait_for_source() {
    thread::park_timeout(Duration::from_millis(LOOK_AGAIN_MS));
}

/// Waits until the future's task is woken, by a source that has its waker or by `other`, and gives what `other` gives if that
/// is there at once.
pub(crate) async fn woken_or<F: Future + Unpin>(other: F) -> Option<F::Output> {
    let mut other = other;
    let mut has_waited = false;
    poll_fn(|context: &mut Context<'_>| {
        if has_waited {
            // Whoever waited looks for itself what it was woken for.
            return Poll::Ready(None);
        }
        has_waited = true;
        Pin::new(&mut other).poll(context).map(Some)
    })
    .await
}
