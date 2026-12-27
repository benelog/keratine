use std::any::Any;
use std::time::Duration;

use crate::request::scheme_of;
use crate::{HttpError, Method, Request, Response, Status};

/// What a `RequestObserver` learns of a request once its response is final.
pub struct Outcome<'a> {
    /// The response that is sent, after every `after` filter.
    pub response: &'a Response,
    /// The pattern of the route that ran, such as `/api/todos/{id}`, with the prefixes of `App::path` in it.
    /// `None` if no route ran: none matched, a filter of `before` or `before_body` answered, or the body failed once one of
    /// `before_body` had let the request through.
    pub route: Option<&'a str>,
    /// The error that a filter, the router or a handler gave, if the response is its error page.
    pub error: Option<&'a HttpError>,
    /// The time from `started` to the response being final, before it is written. For a body that is made as it is sent,
    /// for which `response.body()` is `None`, it is the time to the head: nothing of the body has been made, so no
    /// observer learns its size or how long it takes, and what its source does, such as a query, comes after `finished`
    /// and on any thread. For a request of `App::upload`, or one that waited for a filter of `before_body`, it has the time
    /// that the client took to send the body, and for an async handler the time that its future waited.
    pub elapsed: Duration,
}

/// A request that the server answered with an error before it was whole, so that `App::handle` never ran: a head it
/// couldn't parse (400), a head or a body too large (431, 413), a method it doesn't know (501), or a client too slow
/// to send it all (408); but not one that a filter of `before_body` had let through before its body came, which comes to
/// `finished`.
pub struct Refused<'a> {
    /// The status that the server answered with.
    pub status: Status,
    /// The request's method and target, as it sent them, if its head was read; `None` if the head was what failed.
    pub method: Option<Method>,
    pub target: Option<&'a str>,
    /// The peer's address, as `Request::remote_addr` gives it.
    pub peer: &'a str,
    /// Whether it came over TLS, to the server itself, as `Request::is_secure` gives it.
    pub is_secure: bool,
    /// The time from when the server began to wait for the request's head, which on a kept-alive connection
    /// includes the wait for the client to start it.
    pub elapsed: Duration,
}

impl Refused<'_> {
    /// `https` for a request that came over TLS, and `http` otherwise, as `Request::scheme` gives it.
    pub fn scheme(&self) -> &'static str {
        scheme_of(self.is_secure)
    }
}

/// Sees each request that `App::handle` runs, as a tracer or a metrics counter does, without changing it.
///
/// Both calls come on the thread that runs the request, and nothing else runs on that thread between them, so an
/// observer may keep what it needs for the request in a thread-local: the handler and the database calls it makes
/// run there too.
/// A request of `App::upload` and one of an async handler are the exceptions, since neither holds a thread while its body
/// comes or its future waits. It leaves its thread after its handler, after each piece and after each poll, and comes back
/// on any: `set_aside` is called as it leaves, and `take_up` as it comes back, so that an observer with a thread-local moves
/// what is there along, and what the sink does with a piece, or the future between two waits, belongs to the request too.
/// So does a request that a filter of `before_body` let through before its client was told to send its body: it leaves its
/// thread after those filters, and comes back once the body has come.
/// One whose client leaves before the body has ended, or while the future waits, doesn't come to `finished`: what
/// `set_aside` gave is dropped, and what the sink or the future does as it is dropped belongs to no request.
/// A request that the server refuses before it is whole comes to `refused` instead, once, before the error is sent.
/// A connection that closes between requests, or idles out, is no request, and comes to no observer.
///
/// An observer must not panic: a panic aborts the server, with every request in flight.
pub trait RequestObserver: Send + Sync {
    /// Called before the filters of `before_body` and of `before`.
    fn started(&self, _request: &Request) {}

    /// Called after the `after` filters.
    fn finished(&self, request: &Request, outcome: &Outcome<'_>);

    /// Called as a request whose body is yet to come, or whose handler is async, leaves this thread, after `started` or
    /// `take_up`: gives what the observer keeps for it on the thread, and leaves nothing there. The default keeps nothing.
    fn set_aside(&self) -> Option<Box<dyn Any + Send>> {
        None
    }

    /// Called as such a request comes to this thread, with what `set_aside` gave last, unless that was `None`.
    fn take_up(&self, _kept: Box<dyn Any + Send>) {}

    /// Called for a request that the server refused before it was whole; `started` and `finished` are not.
    fn refused(&self, _refused: &Refused<'_>) {}
}
