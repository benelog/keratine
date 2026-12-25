//! A handler whose answer is a future (#205). A worker polls it, and one that isn't ready gives its worker back; its waker
//! puts it among the ring's turns, as a body's does (`stream.rs`), for any worker to poll it again. `server.rs` keeps it with
//! its connection over HTTP/1.1, and `h2.rs` by its stream.
//!
//! Nothing here wakes a future: that is for what it waits for, such as `kera_async::Reactor`.
//!
//! `notes/decisions/async.md` ("`async fn` handlers beside the plain ones (#205)") says why it is so.

use std::any::Any;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Instant;

use crate::app::HandlerResult;
use crate::stream::Bell;
use crate::upload::Counted;
use crate::{App, HttpError, Request, Response};

/// What an async handler returns: a boxed future that may borrow the request, `Box::pin(quote(req))`. The future of a guard
/// for `guarded_async` gives a `T` in place of the response.
pub type Answering<'a, T = Response> = Pin<Box<dyn Future<Output = Result<T, HttpError>> + Send + 'a>>;

/// An async handler, shared by its route and the futures that it has out.
pub(crate) type AsyncHandler = Arc<dyn for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync>;

/// `with` for an async handler: `app.get_async("/todos/{id}", with_async(&todos, |todos, req| Box::pin(find(todos, req))))`,
/// where `find` is `async fn find(todos: &Todos, req: &Request) -> HandlerResult`.
///
/// It clones `state` once, as the route is registered, and the future borrows that clone. For two, `state` is a tuple or a
/// struct.
pub fn with_async<S, H>(state: &S, handler: H) -> WithAsync<S, H>
where
    S: Clone + Send + Sync + 'static,
    H: for<'a> Fn(&'a S, &'a Request) -> Answering<'a> + Send + Sync + 'static,
{
    WithAsync { kept: Arc::new((state.clone(), handler)) }
}

/// What `with_async` makes: a handler for `App::get_async` and its like.
pub struct WithAsync<S, H> {
    /// Held by the futures too, which may outlast the call that made them.
    kept: Arc<(S, H)>,
}

impl<'a, S, H> Fn<(&'a Request,)> for WithAsync<S, H>
where
    S: Send + Sync + 'static,
    H: for<'b> Fn(&'b S, &'b Request) -> Answering<'b> + Send + Sync + 'static,
{
    type Output = Answering<'a>;

    fn call(&self, (req,): (&'a Request,)) -> Answering<'a> {
        let kept = self.kept.clone();
        Box::pin(async move { (kept.1)(&kept.0, req).await })
    }
}

/// `guarded` and `with` together for an async handler: `guard` runs first, and `handler` gets what it found, such as the user
/// behind a session's cookie, and both get `state` first:
/// `app.get_async("/me", guarded_async(&state, |state, req| Box::pin(current_user(state, req)), |state, req, user: User|
/// Box::pin(me(state, req, user))))`.
///
/// The handler's future is made once the guard's has given a value, and the guard's error is answered as the handler's own
/// would be. A plain guard is ready at once: `|state, req| Box::pin(std::future::ready(current_user(state, req)))`. One guard
/// for many routes is a function: `fn signed_in<'a>(state: &'a State, req: &'a Request) -> Answering<'a, User>`.
pub fn guarded_async<S, T, G, H>(state: &S, guard: G, handler: H) -> GuardedAsync<S, T, G, H>
where
    S: Clone + Send + Sync + 'static,
    T: Send + 'static,
    G: for<'a> Fn(&'a S, &'a Request) -> Answering<'a, T> + Send + Sync + 'static,
    H: for<'a> Fn(&'a S, &'a Request, T) -> Answering<'a> + Send + Sync + 'static,
{
    GuardedAsync { kept: Arc::new((state.clone(), guard, handler)), found: PhantomData }
}

/// What `guarded_async` makes: a handler for `App::get_async` and its like, whose guard finds a `T`.
pub struct GuardedAsync<S, T, G, H> {
    kept: Arc<(S, G, H)>,
    found: PhantomData<fn() -> T>,
}

impl<'a, S, T, G, H> Fn<(&'a Request,)> for GuardedAsync<S, T, G, H>
where
    S: Send + Sync + 'static,
    T: Send + 'static,
    G: for<'b> Fn(&'b S, &'b Request) -> Answering<'b, T> + Send + Sync + 'static,
    H: for<'b> Fn(&'b S, &'b Request, T) -> Answering<'b> + Send + Sync + 'static,
{
    type Output = Answering<'a>;

    fn call(&self, (req,): (&'a Request,)) -> Answering<'a> {
        let kept = self.kept.clone();
        Box::pin(async move {
            let found = (kept.1)(&kept.0, req).await?;
            (kept.2)(&kept.0, req, found).await
        })
    }
}

/// The future that makes the answer, with the request, which it gives back.
type Running = Pin<Box<dyn Future<Output = (Request, HandlerResult)> + Send>>;

/// The request lives in the future that polls the handler's, so that the handler's may borrow it.
fn running(handler: AsyncHandler, request: Request) -> Running {
    Box::pin(async move {
        let answer = (*handler)(&request).await;
        (request, answer)
    })
}

/// A request whose answer is a future.
pub(crate) struct Later {
    running: Running,
    waker: Option<Waker>,
    bell: Option<Arc<Bell>>,
    route: Option<String>,
    started: Instant,
    /// What each of the app's observers keeps for the request while it is on no thread.
    kept: Vec<Option<Box<dyn Any + Send>>>,
    /// Last, so that it goes once the future has.
    _counted: Counted,
}

impl Later {
    pub(crate) fn new(handler: AsyncHandler, request: Request, route: Option<String>, started: Instant, kept: Vec<Option<Box<dyn Any + Send>>>, counted: Counted) -> Later {
        Later { running: running(handler, request), waker: None, bell: None, route, started, kept, _counted: counted }
    }

    /// One whose body's sink has given `answer`, which borrows nothing of the request.
    pub(crate) fn ending(answer: Answering<'static>, request: Request, route: Option<String>, started: Instant, kept: Vec<Option<Box<dyn Any + Send>>>, counted: Counted) -> Later {
        let running: Running = Box::pin(async move { (request, answer.await) });
        Later { running, waker: None, bell: None, route, started, kept, _counted: counted }
    }

    /// Has the future's waker ring `bell`, which finds the request's connection.
    pub(crate) fn listen(&mut self, bell: Bell) {
        let bell = Arc::new(bell);
        self.waker = Some(Waker::from(bell.clone()));
        self.bell = Some(bell);
    }

    pub(crate) fn bell(&self) -> Option<&Arc<Bell>> {
        self.bell.as_ref()
    }

    pub(crate) fn is_rung(&self) -> bool {
        self.bell.as_ref().is_some_and(|bell| bell.is_rung())
    }

    /// Polls the future, with no lock held; once it is ready, gives the response as `App::begin` does, and the request
    /// without its body. It isn't polled again after that.
    pub(crate) fn poll(&mut self, app: &App) -> Option<(Response, Request)> {
        // Before the future is asked, so that a wake from here on has it asked again.
        if let Some(bell) = &self.bell {
            bell.clear();
        }
        app.take_up(std::mem::take(&mut self.kept));
        let waker = self.waker.as_ref().unwrap_or(Waker::noop());
        let Poll::Ready((mut request, answer)) = self.running.as_mut().poll(&mut Context::from_waker(waker)) else {
            self.kept = app.set_aside();
            return None;
        };
        let response = app.conclude(&request, answer, self.route.as_deref(), self.started);
        request.drop_body();
        Some((response, request))
    }

    /// Waits on this thread for the answer, as `App::handle` does, where there is no connection to leave it with.
    pub(crate) fn run(mut self: Box<Self>, app: &App) -> (Response, Request) {
        let woken = Arc::new(Woken { is_woken: Mutex::new(false), changed: Condvar::new() });
        self.waker = Some(Waker::from(woken.clone()));
        loop {
            if let Some(answered) = self.poll(app) {
                return answered;
            }
            let mut is_woken = woken.is_woken.lock().unwrap();
            while !*is_woken {
                is_woken = woken.changed.wait(is_woken).unwrap();
            }
            *is_woken = false;
        }
    }
}

/// Wakes the thread of `Later::run`.
struct Woken {
    is_woken: Mutex<bool>,
    changed: Condvar,
}

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        *self.is_woken.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        self.ring();
    }
}
