//! A request's body that a handler takes as it comes (#188), the mirror of `stream.rs`: a sink that the server gives each
//! piece to. `server.rs` feeds it over HTTP/1.1 and `h2.rs` over HTTP/2, both on the workers and with no lock held, and
//! neither reads more of the body before the sink has returned.
//!
//! `notes/decisions/requests.md` ("A request's body as it comes (#188)") says why it is so.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use kera_multipart::{FormPiece, FormReader};

use crate::app::HandlerResult;
use crate::later::AsyncHandler;
use crate::request::not_a_form;
use crate::stream::{Bell, BodyWaker};
use crate::{App, HttpError, Request, Response, Status};

/// The most bytes in a piece that `App::handle` gives, about what the server gives at most.
const PIECE_BYTES: usize = 64 * 1024;

/// What a `BodySink` says once it has taken a piece. It has taken the whole of it whichever it says.
#[derive(Debug, Clone)]
pub enum Taken {
    /// It is ready for the next.
    More,
    /// It is to be given nothing, and not to be finished, until its waker is woken: what it passes the body on to is
    /// slower than the client. It keeps a clone of the waker, and holds no worker meanwhile.
    NotYet,
    /// The answer, before the body has ended. What is left of the body is dropped, and the sink with it.
    Answer(Response),
}

/// What takes a request's body as it comes, for a route of `App::upload`.
///
/// The server calls `take` on one of its workers with each piece, in the order that they came, and reads no more of the
/// body until it returns, which holds the client back; so an upload of any length takes the memory of a piece or two, and
/// holds a worker only while a piece is handled. What the sink needs from one piece to the next is in the sink.
///
/// It is dropped, without `finish`, once its client leaves before the body has ended, once the body is past the route's
/// limit or stops coming for `body_timeout`, and after an error or an `Answer`, so its `Drop` undoes what a whole body
/// alone should leave, such as a file that is half written.
///
/// As everywhere, a panic in it ends the process, so it returns what can fail as an error.
pub trait BodySink: Send {
    /// Takes the next piece, which is never empty, some 64 KiB at most, and cut wherever the network cut it. An error is
    /// answered as a handler's is, and what is left of the body is dropped.
    fn take(&mut self, piece: &[u8], waker: &BodyWaker) -> Result<Taken, HttpError>;

    /// Gives the answer once the body has come whole, a body of no bytes included.
    fn finish(self: Box<Self>) -> HandlerResult;
}

/// What a handler of `App::upload` decides from a request's head: where its body goes, or the answer without it.
pub struct Upload {
    pub(crate) to: Destination,
}

pub(crate) enum Destination {
    Sink(Box<dyn BodySink>),
    /// No upload: an async handler's future is to make the response (#193).
    Later(AsyncHandler),
    Answer(Response),
}

impl Upload {
    /// Has the server give the body to `sink`, whose `finish` makes the response.
    pub fn to<S: BodySink + 'static>(sink: S) -> Upload {
        Upload { to: Destination::Sink(Box::new(sink)) }
    }

    /// Answers with `response` before the body has come, and drops the body. An error does it too, as a handler's.
    pub fn answer(response: Response) -> Upload {
        Upload { to: Destination::Answer(response) }
    }

    /// Has the server give each piece to `piece`, with `state` to keep between them, and then `state` to `end`, which
    /// makes the response, as for a hash or a count. What says `NotYet`, or answers early, is a `BodySink` of its own.
    pub fn fold<S, P, E>(state: S, piece: P, end: E) -> Upload
    where
        S: Send + 'static,
        P: FnMut(&mut S, &[u8]) -> Result<(), HttpError> + Send + 'static,
        E: FnOnce(S) -> HandlerResult + Send + 'static,
    {
        Upload::to(Folded { state, piece, end })
    }

    /// Has the server read the body as a form with files (`multipart/form-data`) as it comes, for files that may not fit
    /// in memory: `found` is given each text whole and each file's head, the pieces of its content and its end, with
    /// `state` to keep between them, and `end` makes the response once the whole form has come. A file that it doesn't
    /// want is passed over by ignoring its pieces.
    ///
    /// It answers 400 with what was wrong for a request that isn't such a form, before its body comes, and for a body
    /// that isn't one, at the first thing that is wrong, which may be after `found` has had some of it. A text has at most
    /// 64 KiB, and there are at most 1,000 parts with 8,192 bytes of header fields each; a sink with a `FormReader` of its
    /// own takes other limits.
    pub fn form<S, P, E>(req: &Request, state: S, found: P, end: E) -> Result<Upload, HttpError>
    where
        S: Send + 'static,
        P: FnMut(&mut S, FormPiece<'_>) -> Result<(), HttpError> + Send + 'static,
        E: FnOnce(S) -> HandlerResult + Send + 'static,
    {
        match FormReader::new(req.content_type().unwrap_or("")) {
            Ok(form) => Ok(Upload::to(FormSink { form, state, found, end })),
            Err(error) => Err(not_a_form(&error)),
        }
    }
}

/// The sink that `Upload::fold` makes.
struct Folded<S, P, E> {
    state: S,
    piece: P,
    end: E,
}

impl<S, P, E> BodySink for Folded<S, P, E>
where
    S: Send,
    P: FnMut(&mut S, &[u8]) -> Result<(), HttpError> + Send,
    E: FnOnce(S) -> HandlerResult + Send,
{
    fn take(&mut self, piece: &[u8], _: &BodyWaker) -> Result<Taken, HttpError> {
        (self.piece)(&mut self.state, piece)?;
        Ok(Taken::More)
    }

    fn finish(self: Box<Self>) -> HandlerResult {
        let Folded { state, end, .. } = *self;
        end(state)
    }
}

/// The sink that `Upload::form` makes.
struct FormSink<S, P, E> {
    form: FormReader,
    state: S,
    found: P,
    end: E,
}

impl<S, P, E> BodySink for FormSink<S, P, E>
where
    S: Send,
    P: FnMut(&mut S, FormPiece<'_>) -> Result<(), HttpError> + Send,
    E: FnOnce(S) -> HandlerResult + Send,
{
    fn take(&mut self, piece: &[u8], _: &BodyWaker) -> Result<Taken, HttpError> {
        self.form.push(piece);
        loop {
            match self.form.next() {
                Ok(Some(found)) => (self.found)(&mut self.state, found)?,
                Ok(None) => return Ok(Taken::More),
                Err(error) => return Err(not_a_form(&error)),
            }
        }
    }

    fn finish(self: Box<Self>) -> HandlerResult {
        let FormSink { form, state, end, .. } = *self;
        match form.finish() {
            Ok(()) => end(state),
            Err(error) => Err(not_a_form(&error)),
        }
    }
}

/// A request whose body goes to a sink, from its handler's return to its answer.
pub(crate) struct Taking {
    /// `None` once it has answered.
    sink: Option<Box<dyn BodySink>>,
    waker: BodyWaker,
    bell: Option<Arc<Bell>>,
    /// Its head, for the error's page, the `after` filters and the observers.
    request: Request,
    /// The pattern of its route.
    route: Option<String>,
    started: Instant,
    /// What each of the app's observers keeps for the request while it is on no thread.
    kept: Vec<Option<Box<dyn Any + Send>>>,
    /// Last, so that it goes once the sink has.
    _counted: Counted,
}

/// Counts a sink among those that the app's requests have, until it is dropped, for `stop` to wait for.
struct Counted {
    sinks: Arc<AtomicUsize>,
}

impl Counted {
    fn new(sinks: Arc<AtomicUsize>) -> Counted {
        sinks.fetch_add(1, Ordering::SeqCst);
        Counted { sinks }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.sinks.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What came of giving a sink a piece.
pub(crate) enum Given {
    More,
    /// Nothing more goes to it until its bell has rung.
    Held,
    Answered(Response),
}

impl Taking {
    pub(crate) fn new(
        sink: Box<dyn BodySink>,
        request: Request,
        route: Option<String>,
        started: Instant,
        kept: Vec<Option<Box<dyn Any + Send>>>,
        sinks: Arc<AtomicUsize>,
    ) -> Taking {
        Taking { sink: Some(sink), waker: BodyWaker::new(|| {}), bell: None, request, route, started, kept, _counted: Counted::new(sinks) }
    }

    /// Has the sink's waker ring `bell`, which finds the request's connection.
    pub(crate) fn listen(&mut self, bell: Bell) {
        let bell = Arc::new(bell);
        let rung = bell.clone();
        self.waker = BodyWaker::new(move || rung.ring());
        self.bell = Some(bell);
    }

    pub(crate) fn bell(&self) -> Option<&Arc<Bell>> {
        self.bell.as_ref()
    }

    pub(crate) fn is_rung(&self) -> bool {
        self.bell.as_ref().is_some_and(|bell| bell.is_rung())
    }

    /// Gives the sink a piece, with no lock held. One that has answered is let go of before the answer is final.
    pub(crate) fn give(&mut self, app: &App, piece: &[u8]) -> Given {
        if piece.is_empty() {
            return Given::More;
        }
        if let Some(bell) = &self.bell {
            bell.clear();
        }
        self.take_up(app);
        let taken = match self.sink.as_mut() {
            Some(sink) => sink.take(piece, &self.waker),
            None => Err(HttpError::internal("its sink has answered already")),
        };
        let answer = match taken {
            Ok(Taken::More) => {
                self.kept = app.set_aside();
                return Given::More;
            }
            Ok(Taken::NotYet) => {
                self.kept = app.set_aside();
                return Given::Held;
            }
            Ok(Taken::Answer(response)) => Ok(response),
            Err(error) => Err(error),
        };
        self.sink = None;
        Given::Answered(self.end(app, answer))
    }

    /// The body has come whole.
    pub(crate) fn finish(mut self: Box<Self>, app: &App) -> (Response, Request) {
        self.take_up(app);
        let answer = match self.sink.take() {
            Some(sink) => sink.finish(),
            None => Err(HttpError::internal("its sink has answered already")),
        };
        let response = self.end(app, answer);
        (response, self.request)
    }

    /// The server ends the upload with `status`, for a body past its limit or one that stopped coming: the request has
    /// begun, so its answer is an error's as a handler's would be, and the observers hear of its end.
    pub(crate) fn refuse(mut self: Box<Self>, app: &App, status: Status) -> (Response, Request) {
        self.take_up(app);
        self.sink = None;
        let response = self.end(app, Err(HttpError::new(status, status.reason())));
        (response, self.request)
    }

    pub(crate) fn into_request(self: Box<Self>) -> Request {
        self.request
    }

    /// Gives the sink a body that is in memory whole, and waits on this thread while it isn't ready, as `App::handle`
    /// does, where there is no connection to leave it with.
    pub(crate) fn run(mut self: Box<Self>, app: &App, body: &[u8]) -> (Response, Request) {
        let woken = Arc::new((Mutex::new(false), Condvar::new()));
        let wakes = woken.clone();
        self.waker = BodyWaker::new(move || {
            *wakes.0.lock().unwrap() = true;
            wakes.1.notify_all();
        });
        for piece in body.chunks(PIECE_BYTES) {
            *woken.0.lock().unwrap() = false;
            match self.give(app, piece) {
                Given::More => {}
                Given::Held => {
                    let mut is_woken = woken.0.lock().unwrap();
                    while !*is_woken {
                        is_woken = woken.1.wait(is_woken).unwrap();
                    }
                }
                Given::Answered(response) => return (response, self.into_request()),
            }
        }
        self.finish(app)
    }

    fn take_up(&mut self, app: &App) {
        app.take_up(std::mem::take(&mut self.kept));
    }

    fn end(&self, app: &App, answer: HandlerResult) -> Response {
        let (response, error) = match answer {
            Ok(response) => (response, None),
            Err(error) => (app.error_response(&self.request, &error), Some(error)),
        };
        app.end(&self.request, response, self.route.as_deref(), error.as_ref(), self.started)
    }
}
