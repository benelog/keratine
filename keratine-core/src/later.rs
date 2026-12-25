//! An experiment (#193): a handler whose answer is a future. A worker polls it, and one that isn't ready gives its worker
//! back; its waker puts it among the ring's turns, as a body's does (`stream.rs`), for a worker to poll it again.
//!
//! `notes/decisions/async.md` on `main` says what came of it.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Instant;

use crate::app::HandlerResult;
use crate::stream::Bell;
use crate::{App, HttpError, Request, Response};

/// What an async handler returns: a boxed future that may borrow the request.
pub type Answering<'a> = Pin<Box<dyn Future<Output = HandlerResult> + Send + 'a>>;

/// An async handler, shared by its route and the futures that it has out.
pub(crate) type AsyncHandler = Arc<dyn for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync>;

/// `with` for an async handler: `app.get_async("/", with_async(&todos, |todos: &Todos, req: &Request| Box::pin(find(todos, req))))`.
/// The future holds a clone of the state, since the handler may be asked for another request meanwhile.
pub fn with_async<S, H>(state: &S, handler: H) -> impl for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static
where
    S: Clone + Send + Sync + 'static,
    H: for<'a> Fn(&'a S, &'a Request) -> Answering<'a> + Send + Sync + 'static,
{
    let state = state.clone();
    let handler = Arc::new(handler);
    move |req: &Request| {
        let state = state.clone();
        let handler = handler.clone();
        Box::pin(async move { (*handler)(&state, req).await })
    }
}

/// The handler's future, with the request that it borrows, which it gives back.
type Running = Pin<Box<dyn Future<Output = (Request, HandlerResult)> + Send>>;

fn running(handler: AsyncHandler, request: Request) -> Running {
    Box::pin(async move {
        let answer = (*handler)(&request).await;
        (request, answer)
    })
}

/// A request whose handler's future isn't ready.
pub(crate) struct Later {
    running: Running,
    waker: Option<Waker>,
    bell: Option<Arc<Bell>>,
    route: Option<String>,
    started: Instant,
    /// What each of the app's observers keeps for the request while it is on no thread.
    kept: Vec<Option<Box<dyn Any + Send>>>,
}

impl Later {
    pub(crate) fn new(handler: AsyncHandler, request: Request, route: Option<String>, started: Instant, kept: Vec<Option<Box<dyn Any + Send>>>) -> Later {
        Later { running: running(handler, request), waker: None, bell: None, route, started, kept }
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
        if let Some(bell) = &self.bell {
            bell.clear();
        }
        app.take_up(std::mem::take(&mut self.kept));
        let polled = match &self.waker {
            Some(waker) => self.running.as_mut().poll(&mut Context::from_waker(waker)),
            None => self.running.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        };
        let Poll::Ready((mut request, answer)) = polled else {
            self.kept = app.set_aside();
            return None;
        };
        let (response, error): (Response, Option<HttpError>) = match answer {
            Ok(response) => (response, None),
            Err(error) => (app.error_response(&request, &error), Some(error)),
        };
        let response = app.end(&request, response, self.route.as_deref(), error.as_ref(), self.started);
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
