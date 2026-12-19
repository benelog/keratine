use std::time::Duration;

use crate::{HttpError, Request, Response};

/// What a `RequestObserver` learns of a request once its response is final.
pub struct Outcome<'a> {
    /// The response that is sent, after every `after` filter.
    pub response: &'a Response,
    /// The pattern of the route that ran, such as `/api/todos/{id}`, with the prefixes of `App::path` in it.
    /// `None` if no route ran: none matched, or a `before` filter answered.
    pub route: Option<&'a str>,
    /// The error that the router or a handler returned, if the response is its error page.
    pub error: Option<&'a HttpError>,
    /// The time from `started` to the response being final, before it is written.
    pub elapsed: Duration,
}

/// Sees each request that `App::handle` runs, as a tracer or a metrics counter does, without changing it.
///
/// Both calls come on the thread that runs the request, and nothing else runs on that thread between them, so an
/// observer may keep what it needs for the request in a thread-local: the handler and the database calls it makes
/// run there too.
/// A request that the server refuses before it is whole, with a 400 or a 408, reaches no observer.
///
/// An observer must not panic: a panic aborts the server, with every request in flight.
pub trait RequestObserver: Send + Sync {
    /// Called before the `before` filters.
    fn started(&self, _request: &Request) {}

    /// Called after the `after` filters.
    fn finished(&self, request: &Request, outcome: &Outcome<'_>);
}
