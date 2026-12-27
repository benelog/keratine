//! A request whose filters of the head alone have let it through, and whose body its client holds back until it is told
//! that it is wanted (#234). The rest of what it passes comes once the body has: `App::begin` in two halves, on as many
//! workers. `server.rs` keeps it with its connection over HTTP/1.1, and `h2.rs` by its stream.
//!
//! `notes/decisions/routes.md` ("A filter of the head alone: `before_body` (#234)") says why it is so.

use std::any::Any;
use std::time::Instant;

use crate::app::Begun;
use crate::server::RETRY_AFTER_SECONDS;
use crate::{App, HttpError, Request, Response, Status};

/// Such a request. Its filters of the head alone have run, and `finish` runs none of them again.
pub(crate) struct Halfway {
    /// Its head.
    request: Request,
    started: Instant,
    /// What each of the app's observers keeps for the request while it is on no thread.
    kept: Vec<Option<Box<dyn Any + Send>>>,
}

impl Halfway {
    pub(crate) fn new(request: Request, started: Instant, kept: Vec<Option<Box<dyn Any + Send>>>) -> Halfway {
        Halfway { request, started, kept }
    }

    /// Its body has come whole: runs the `before` filters and the handler.
    pub(crate) fn finish(self: Box<Self>, app: &App, body: Vec<u8>) -> Begun {
        let Halfway { mut request, started, kept } = *self;
        app.take_up(kept);
        request.put_body(body);
        app.go_on(request, started)
    }

    /// Its body never comes whole, as one past the limit or too late: the request has begun, so its answer is an error's as a
    /// filter's would be, and the observers hear of its end.
    pub(crate) fn refuse(self: Box<Self>, app: &App, status: Status) -> (Response, Request) {
        let Halfway { request, started, kept } = *self;
        app.take_up(kept);
        let mut error = HttpError::new(status, status.reason());
        if status == Status::SERVICE_UNAVAILABLE {
            error = error.with_header("Retry-After", RETRY_AFTER_SECONDS);
        }
        let response = app.conclude(&request, Err(error), None, started);
        (response, request)
    }
}
