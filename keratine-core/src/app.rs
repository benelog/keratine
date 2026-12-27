use std::any::Any;
use std::borrow::Cow;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use kera_json::Json;
use kera_log::{info, warn, Level, Logger};

use crate::halfway::Halfway;
use crate::later::{Answering, Later};
use crate::observe::{Outcome, Refused, RequestObserver};
use crate::router::{Handler, Lookup};
use crate::routes::Routes;
use crate::server::{self, Listen, Server, ServerConfig};
use crate::upload::{Counted, Destination, Taking, Upload};
use crate::{HttpError, Method, Request, Response, Status};

/// What a handler returns.
pub type HandlerResult = Result<Response, HttpError>;

/// What a filter of `before` or `before_body` returns: `Ok(None)` lets the request go on, `Ok(Some(response))` answers it in
/// place of the handler, and `Err(error)` answers it with the error's page, as a handler's error does.
pub type BeforeResult = Result<Option<Response>, HttpError>;

type ErrorPage = Box<dyn Fn(&Request, &HttpError) -> Response + Send + Sync>;

/// What `dispatch` decided: the response before the `after` filters, the route that ran, and the error that a filter, the router or the handler gave.
struct Dispatched<'s> {
    to: Destination,
    route: Option<&'s str>,
    error: Option<HttpError>,
}

/// The response that a filter gave in the handler's place, or the page of its error, and that error.
type Filtered = (Response, Option<HttpError>);

impl Dispatched<'_> {
    fn answered(response: Response) -> Dispatched<'static> {
        Dispatched { to: Destination::Answer(response), route: None, error: None }
    }

    /// The response to `error`, which is its page.
    fn failed(response: Response, route: Option<&str>, error: HttpError) -> Dispatched<'_> {
        Dispatched { to: Destination::Answer(response), route, error: Some(error) }
    }
}

/// What a request came to once its handler has run.
pub(crate) enum Begun {
    /// Its response, and the request without its body.
    Answered(Response, Request),
    /// Its body goes to a sink, which makes the response.
    Taking(Box<Taking>),
    /// Its handler's future makes the response; it hasn't been polled yet.
    Later(Box<Later>),
}

/// The application: routes, filters and settings, built before it starts and fixed after.
///
/// `handle` runs one request through it without a network, which is what the server and tests both call. Between
/// the server's read of a request and a handler there is that one call and the closure it picks.
pub struct App {
    routes: Routes,
    error_page: Option<ErrorPage>,
    observers: Vec<Box<dyn RequestObserver>>,
    config: ServerConfig,
    log_requests: bool,
    logs: Logs,
    draining: Draining,
    /// `App::unfinished`.
    unfinished: Arc<AtomicUsize>,
}

/// Whether the server that an `App` starts has begun to drain or to stop, for a readiness route that answers 503
/// meanwhile (#75). `App::draining` gives it before the app starts, so a handler holds a clone of its own, as it holds
/// a repository, and finds the server by no name.
#[derive(Clone, Debug)]
pub struct Draining {
    flag: Arc<AtomicBool>,
}

impl Draining {
    /// False until the server begins to drain, by `Server::stop_after` or by `stop_on` with `drain_after_signal`, or to
    /// stop, by `stop` or `stop_on`; true from then on.
    pub fn is_on(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub(crate) fn begin(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }
}

/// The loggers that Keratine's own messages go to, all named from the application's logger.
pub(crate) struct Logs {
    /// `keratine.app`: a 5xx's message, and the headers of a response that can't be sent.
    pub(crate) app: Logger,
    /// `keratine.requests`: each request, with `log_requests`.
    pub(crate) requests: Logger,
    /// `keratine.server`: what the server can't do, such as accept a connection.
    pub(crate) server: Logger,
}

impl Logs {
    fn of(logger: &Logger) -> Logs {
        Logs {
            app: logger.named("keratine.app"),
            requests: logger.named("keratine.requests"),
            server: logger.named("keratine.server"),
        }
    }
}

/// `text` for one line of a log: what would end the line or drive a terminal, percent-encoded (#102). A path is logged
/// decoded, so `%0A` in it would otherwise start a line of the client's own choosing, and `%1B` send an escape
/// sequence. With `keeps_lines`, as for an error's message, whose cause may take several lines, LF and TAB stay.
fn for_log(text: &str, keeps_lines: bool) -> Cow<'_, str> {
    // C0's and C1's controls and DEL, and Unicode's own line and paragraph separators.
    let is_escaped = |c: char| (c.is_control() && !(keeps_lines && (c == '\n' || c == '\t'))) || c == '\u{2028}' || c == '\u{2029}';
    if !text.chars().any(is_escaped) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        if !is_escaped(c) {
            out.push(c);
            continue;
        }
        let mut bytes = [0u8; 4];
        for byte in c.encode_utf8(&mut bytes).bytes() {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    Cow::Owned(out)
}

impl App {
    pub fn new() -> App {
        App {
            routes: Routes::new(),
            error_page: None,
            observers: Vec::new(),
            config: ServerConfig::default(),
            log_requests: false,
            logs: Logs::of(&Logger::console(Level::Info)),
            draining: Draining { flag: Arc::new(AtomicBool::new(false)) },
            unfinished: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Registers a handler for `method` and a path pattern such as `/todos/{id}` or `/files/*`. A malformed pattern
    /// panics, and so does one that matches the same paths as another of the method, as `/todos/{name}` does then.
    pub fn route<F>(&mut self, method: Method, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.routes.route(method, path, handler);
        self
    }

    /// Registers a handler that takes its request's body as it comes, for one too large to hold in memory, such as a file
    /// that goes on to a disk or an object store: `app.upload(Method::Put, "/files/{name}", 1 << 30, |req: &Request| ..)`.
    ///
    /// The handler runs once the head has come, before the body, whose bytes `Request::body` lacks. It gives the `Upload`
    /// that the body goes to, or refuses, and only then is a client that waits for `100 Continue` told to send. The `before`
    /// filters run on the head too, before the handler, and the `after` filters on the response, as for any route.
    ///
    /// A body of more than `max_bytes` is answered 413, by its `Content-Length` before any filter or handler runs, or else
    /// once it passes them; `max_body_bytes` doesn't bound it. `body_timeout` bounds each wait for more of it, and not the
    /// whole.
    pub fn upload<F>(&mut self, method: Method, path: &str, max_bytes: u64, handler: F) -> &mut App
    where
        F: Fn(&Request) -> Result<Upload, HttpError> + Send + Sync + 'static,
    {
        self.routes.upload(method, path, max_bytes, handler);
        self
    }

    /// Registers a handler that is an `async fn`, whose worker is free while its future waits, as `get_async` does.
    pub fn route_async<F>(&mut self, method: Method, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.routes.route_async(method, path, handler);
        self
    }

    pub fn get<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Get, path, handler)
    }

    pub fn post<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Post, path, handler)
    }

    pub fn put<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Put, path, handler)
    }

    pub fn patch<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Patch, path, handler)
    }

    pub fn delete<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        self.route(Method::Delete, path, handler)
    }

    /// Registers a handler that is an `async fn`, which boxes its future itself, since that borrows the request:
    /// `app.get_async("/quote", |req: &Request| Box::pin(quote(req)))`, with
    /// `async fn quote(req: &Request) -> HandlerResult`. One that needs the application's state takes it from `with_async`.
    ///
    /// A worker polls the future, and one that isn't ready holds none until its waker asks for one, so as many requests may
    /// wait at once as there are connections, and over HTTP/2 streams on each. What it waits for wakes it: the server
    /// brings nothing to wait for, and `kera_async::Reactor` has timers, sockets and names. **A call that blocks holds the
    /// worker, as in a plain handler.**
    ///
    /// The future is dropped where it waits if its client leaves first, which over HTTP/1.1 is once that has ended its side,
    /// or if the server's `stop_timeout` runs out; so what has to happen after a wait belongs in a `Drop`. The `before`
    /// filters run first, and the `after` filters, the request log and the observers once it is ready.
    pub fn get_async<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Get, path, handler)
    }

    pub fn post_async<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Post, path, handler)
    }

    pub fn put_async<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Put, path, handler)
    }

    pub fn patch_async<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Patch, path, handler)
    }

    pub fn delete_async<F>(&mut self, path: &str, handler: F) -> &mut App
    where
        F: for<'a> Fn(&'a Request) -> Answering<'a> + Send + Sync + 'static,
    {
        self.route_async(Method::Delete, path, handler)
    }

    /// A group: the routes and filters that `routes` adds under `prefix`, as in
    /// `app.path("/api", |api| { api.get(..); })`. A `before` or an `after` of the group is for the paths under its
    /// prefix and the prefix itself. A slash that ends the prefix is dropped, so `/api/` is `/api`, and `/` adds nothing.
    pub fn path<F: FnOnce(&mut Routes)>(&mut self, prefix: &str, routes: F) -> &mut App {
        self.routes.path(prefix, routes);
        self
    }

    /// A filter that needs a request's head alone, as a login check does: `app.before_body(signed_in)`. It is a filter as
    /// `before`'s is, for every request, or in a group for the paths under its prefix, and answers or fails as one, but for
    /// two things.
    ///
    /// **`body()` is always empty in it**, whether or not the request has a body and whether or not that has come, and so is a
    /// form's `param`. One that reads the body, as a check of a signature over it, belongs in `before`.
    ///
    /// **It runs before every filter of `before`**, an inner group's before the application's own too, once for each request.
    /// A client that sends its head with `Expect: 100-continue` and waits gets what it answers before it has sent any of the
    /// body, and is told to send that only once each of these filters has let the request through. Any other client's body is
    /// on its way already, and is read whole first, as for `before`, unless the route is one of `App::upload`.
    ///
    /// For a client that waits, what follows may run on another thread, so what it leaves in a thread-local doesn't reach the
    /// handler.
    pub fn before_body<F>(&mut self, filter: F) -> &mut App
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        self.routes.before_body(filter);
        self
    }

    /// A filter that runs before routing, for every request, and before those of any group. A response that it returns
    /// is sent in place of the handler's, as a login check's redirect is, and an error is answered, logged and observed
    /// as a handler's is. One for some paths alone goes in a group: `app.path("/admin", |admin| { admin.before(..); })`.
    ///
    /// It finds the request's body whole, but for two kinds of request, whose `body()` is empty: one for a route of
    /// `App::upload`, whose body comes later, and one with `Expect: 100-continue` that no route takes, whose client waits
    /// to be told whether to send the body, and gets the answer without sending it. With a route such a client sends its body
    /// before this filter runs; one that needs none of it, and is to refuse before then, goes in `before_body`.
    pub fn before<F>(&mut self, filter: F) -> &mut App
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        self.routes.before(filter);
        self
    }

    /// A filter that sees every response, an error page's included, after those of any group, and may change it.
    pub fn after<F>(&mut self, filter: F) -> &mut App
    where
        F: Fn(&Request, Response) -> Response + Send + Sync + 'static,
    {
        self.routes.after(filter);
        self
    }

    /// Writes the response for an `HttpError`, in place of the default: JSON for a client that accepts it, and text
    /// otherwise. A 5xx's message is logged either way, and the error's headers go on the page either way, but for those
    /// that the page sets itself.
    pub fn on_error<F>(&mut self, page: F) -> &mut App
    where
        F: Fn(&Request, &HttpError) -> Response + Send + Sync + 'static,
    {
        self.error_page = Some(Box::new(page));
        self
    }

    /// Adds an observer that sees each request start and finish, as a tracer does. Observers see a request in the
    /// order they were added.
    pub fn observe<O: RequestObserver + 'static>(&mut self, observer: O) -> &mut App {
        self.observers.push(Box::new(observer));
        self
    }

    /// Logs each request's method, path, status and time, at `INFO` to `keratine.requests`. The path is decoded, but
    /// for its control characters, which stay percent-encoded, so that a request is one line. The time is until the
    /// response is ready to send; for a body made as it is sent that is its head alone, and the line says `streamed`.
    pub fn log_requests(&mut self) -> &mut App {
        self.log_requests = true;
        self
    }

    /// The logger that Keratine's own messages go to, under `keratine.app`, `keratine.requests` and
    /// `keratine.server`. Without one, they go to standard error at `INFO` and above, as `%msg%n`.
    pub fn logger(&mut self, logger: Logger) -> &mut App {
        self.logs = Logs::of(&logger);
        self
    }

    pub(crate) fn logs(&self) -> &Logs {
        &self.logs
    }

    pub fn config(&mut self, config: ServerConfig) -> &mut App {
        self.config = config;
        self
    }

    pub fn server_config(&self) -> &ServerConfig {
        &self.config
    }

    /// Reads whether the server that this app starts has begun to drain or to stop, as a readiness route does:
    /// `let draining = app.draining();`, then `app.get("/ready", move |_| ...)` that answers 503 while
    /// `draining.is_on()`. Every clone reads the same server.
    pub fn draining(&self) -> Draining {
        self.draining.clone()
    }

    /// Runs one request through the filters and the router. The body of one for a route of `App::upload` is given to its
    /// sink in pieces, and this waits while the sink says `NotYet`; the route's limit is the server's to hold. For an async
    /// handler, this waits on its thread until the future is ready, however long that takes.
    pub fn handle(&self, request: Request) -> Response {
        self.run(request).0
    }

    /// `handle`, with the request given back for `warn_left_out`, without its body, whose memory goes as the handler is
    /// done.
    pub(crate) fn run(&self, request: Request) -> (Response, Request) {
        match self.begin_whole(request) {
            Begun::Answered(response, request) => (response, request),
            Begun::Later(later) => later.run(self),
            // `begin_whole` has given the body to its sink.
            Begun::Taking(taking) => taking.refuse(self, Status::INTERNAL_SERVER_ERROR),
        }
    }

    /// Runs a request that has come whole, up to its answer or, for an async handler, its future.
    pub(crate) fn begin_whole(&self, request: Request) -> Begun {
        let mut request = request;
        let body = match self.pieces_limit(request.method(), request.raw_path()) {
            Some(_) => request.take_body(),
            None => Vec::new(),
        };
        match self.begin(request) {
            Begun::Taking(taking) => taking.run(self, &body),
            begun => begun,
        }
    }

    /// How many requests have a sink, or an async handler's future, that hasn't been let go of: each may undo something as
    /// it is dropped.
    pub(crate) fn unfinished(&self) -> usize {
        self.unfinished.load(Ordering::SeqCst)
    }

    /// Whether a route takes such a request. Without one the router's answer is a 404, a 405 or an OPTIONS' 204, which no
    /// body changes, so the server asks no client that waits for a 100 to send it, and runs `begin` on the head (#232).
    pub(crate) fn has_route(&self, method: Method, raw_path: &str) -> bool {
        self.routes.has_route(method, raw_path)
    }

    /// Whether a filter of `before_body` is for a request of this path, so that a client that waits for a 100 gets it from
    /// `begin_head` alone.
    pub(crate) fn has_head_filter(&self, raw_path: &str) -> bool {
        self.routes.has_head_filter(raw_path)
    }

    /// Whether any route takes its body in pieces.
    pub(crate) fn has_pieces(&self) -> bool {
        self.routes.has_pieces()
    }

    /// The most bytes of the body of such a request, if its route takes the body in pieces.
    pub(crate) fn pieces_limit(&self, method: Method, raw_path: &str) -> Option<u64> {
        self.routes.pieces_limit(method, raw_path)
    }

    /// Runs the filters and the handler on a request, and what follows them if that makes its response.
    pub(crate) fn begin(&self, request: Request) -> Begun {
        let started = self.tell_started(&request);
        let mut request = request;
        // Empty for these filters whatever the client did, so that one that reads it is found by its first test.
        let body = request.take_body();
        let refused = self.check_head(&request);
        request.put_body(body);
        match refused {
            Some(refused) => {
                let (response, request) = self.answer_filtered(request, refused, started);
                Begun::Answered(response, request)
            }
            None => self.go_on(request, started),
        }
    }

    /// The first half of `begin`, for a request whose body its client holds back: the filters of the head alone. If they let
    /// it through, `Halfway::finish` has the second, once the body has come; if not, this gives the response, as `run` does.
    pub(crate) fn begin_head(&self, request: Request) -> Result<Box<Halfway>, (Response, Request)> {
        let started = self.tell_started(&request);
        match self.check_head(&request) {
            Some(refused) => Err(self.answer_filtered(request, refused, started)),
            None => Ok(Box::new(Halfway::new(request, started, self.set_aside()))),
        }
    }

    /// The second half of `begin`: the `before` filters and the handler.
    pub(crate) fn go_on(&self, request: Request, started: Instant) -> Begun {
        let mut request = request;
        let Dispatched { to, route, error } = self.dispatch(&mut request);
        match to {
            Destination::Answer(response) => {
                let response = self.end(&request, response, route, error.as_ref(), started);
                request.drop_body();
                Begun::Answered(response, request)
            }
            Destination::Sink(sink) => {
                let route = route.map(String::from);
                let kept = self.set_aside();
                Begun::Taking(Box::new(Taking::new(sink, request, route, started, kept, Counted::new(&self.unfinished))))
            }
            Destination::Later(handler) => {
                let route = route.map(String::from);
                let kept = self.set_aside();
                Begun::Later(Box::new(Later::new(handler, request, route, started, kept, Counted::new(&self.unfinished))))
            }
        }
    }

    fn tell_started(&self, request: &Request) -> Instant {
        let started = Instant::now();
        for observer in &self.observers {
            observer.started(request);
        }
        started
    }

    /// What follows a filter of the head alone that answered or failed: the response, and the request without its body.
    fn answer_filtered(&self, request: Request, (response, error): Filtered, started: Instant) -> (Response, Request) {
        let mut request = request;
        let response = self.end(&request, response, None, error.as_ref(), started);
        request.drop_body();
        (response, request)
    }

    /// Takes what each observer keeps on this thread for the request that leaves it.
    pub(crate) fn set_aside(&self) -> Vec<Option<Box<dyn Any + Send>>> {
        self.observers.iter().map(|observer| observer.set_aside()).collect()
    }

    /// Gives each observer back what it kept for the request that comes to this thread.
    pub(crate) fn take_up(&self, kept: Vec<Option<Box<dyn Any + Send>>>) {
        for (observer, kept) in self.observers.iter().zip(kept) {
            if let Some(kept) = kept {
                observer.take_up(kept);
            }
        }
    }

    /// The response to `request`, of whose handler or sink `answer` came after it had left its thread; `end` follows it.
    pub(crate) fn conclude(&self, request: &Request, answer: HandlerResult, route: Option<&str>, started: Instant) -> Response {
        let (response, error) = match answer {
            Ok(response) => (response, None),
            Err(error) => (self.error_response(request, &error), Some(error)),
        };
        self.end(request, response, route, error.as_ref(), started)
    }

    /// What follows a request's handler, or the sink of its body: the `after` filters, the request log and the observers.
    pub(crate) fn end(&self, request: &Request, response: Response, route: Option<&str>, error: Option<&HttpError>, started: Instant) -> Response {
        let response = self.routes.run_afters(request, response);
        let elapsed = started.elapsed();
        // Before the observers end the request, so a logger's context still sees it, as OpenTelemetry's trace id.
        if self.log_requests {
            let micros = elapsed.as_micros();
            let streamed = if response.body().is_none() { " streamed" } else { "" };
            info!(self.logs.requests, "{} {} {} {}.{:03}ms{}", request.method(), for_log(request.path(), false), response.status().code(), micros / 1000, micros % 1000, streamed);
        }
        if !self.observers.is_empty() {
            let outcome = Outcome { response: &response, route, error, elapsed };
            for observer in &self.observers {
                observer.finished(request, &outcome);
            }
        }
        response
    }

    /// Logs the names of the headers that the server left out of the response to `request`, if there are any, in one
    /// line: those whose name isn't a token, or whose value has a CR, an LF or a NUL (#152). The values stay out of the
    /// log, since one may be a secret, as a cookie's is.
    pub(crate) fn warn_left_out(&self, request: &Request, names: &[String]) {
        if names.is_empty() || !self.logs.app.enabled(Level::Warn) {
            return;
        }
        let names = names.join(", ");
        warn!(
            self.logs.app,
            "keratine: {} {} was answered without {}: a header's name has to be a token, and its value can't have a CR, an LF or a NUL",
            request.method(),
            for_log(request.path(), false),
            for_log(&names, false)
        );
    }

    /// A request as the log names it.
    pub(crate) fn named(request: &Request) -> String {
        format!("{} {}", request.method(), for_log(request.path(), false))
    }

    /// Logs that the body of the response to `what` failed after `made` bytes, as a 5xx is logged; its status has gone.
    pub(crate) fn report_body_failed(&self, what: &str, made: u64, error: &HttpError) {
        let message = format!("keratine: {}: its body failed after {} bytes, and was cut: {}", what, made, for_log(error.message(), true));
        let kind = error.cause_type().unwrap_or("HttpError");
        self.logs.app.log_with(Level::Error, &message, &[("exception.type", kind), ("exception.message", error.message())]);
    }

    /// Tells the observers of a request that the server refused before it reached `handle`.
    pub(crate) fn report_refused(&self, refused: &Refused<'_>) {
        for observer in &self.observers {
            observer.refused(refused);
        }
    }

    /// Runs the filters of the head alone; `None` if they let the request through.
    fn check_head(&self, request: &Request) -> Option<Filtered> {
        self.filtered(request, self.routes.run_head_filters(request))
    }

    /// The response if a filter gave one or failed.
    fn filtered(&self, request: &Request, result: BeforeResult) -> Option<Filtered> {
        match result {
            Ok(None) => None,
            Ok(Some(response)) => Some((response, None)),
            Err(error) => Some((self.error_response(request, &error), Some(error))),
        }
    }

    /// Runs the `before` filters, and the handler if they let the request through.
    fn dispatch(&self, request: &mut Request) -> Dispatched<'_> {
        if let Some((response, error)) = self.filtered(request, self.routes.run_befores(request)) {
            return Dispatched { to: Destination::Answer(response), route: None, error };
        }
        let method = request.method();
        let found = match self.routes.find(method, request.raw_path()) {
            Lookup::Found(handler, params, route) => Some((handler, params, route)),
            Lookup::WrongMethod(allowed) => {
                let mut names = String::new();
                for (i, allowed_method) in allowed.iter().enumerate() {
                    if i > 0 {
                        names.push_str(", ");
                    }
                    names.push_str(allowed_method.as_str());
                }
                if method == Method::Options {
                    return Dispatched::answered(Response::no_content().with_header("Allow", &names));
                }
                let error = HttpError::new(Status::METHOD_NOT_ALLOWED, &format!("{} is not allowed here", method));
                let response = self.error_response(request, &error).with_header("Allow", &names);
                return Dispatched::failed(response, None, error);
            }
            Lookup::Missing => None,
        };
        match found {
            Some((handler, params, route)) => {
                request.set_path_params(params);
                let to = match handler {
                    Handler::Whole(handler) => handler(request).map(Destination::Answer),
                    Handler::Later(handler) => Ok(Destination::Later(handler.clone())),
                    Handler::Pieces(_, handler) => handler(request).map(|upload: Upload| upload.to),
                };
                match to {
                    Ok(to) => Dispatched { to, route: Some(route), error: None },
                    Err(error) => {
                        let response = self.error_response(request, &error);
                        Dispatched::failed(response, Some(route), error)
                    }
                }
            }
            None => {
                let error = HttpError::not_found(&format!("no route for {}", request.path()));
                let response = self.error_response(request, &error);
                Dispatched::failed(response, None, error)
            }
        }
    }

    /// The error's page, with the error's headers on it, which are checked with the response's as it is written.
    pub(crate) fn error_response(&self, request: &Request, error: &HttpError) -> Response {
        let mut response = self.error_page(request, error);
        for (name, value) in error.headers().iter() {
            if response.header(name).is_none() {
                response = response.with_header(name, value);
            }
        }
        response
    }

    fn error_page(&self, request: &Request, error: &HttpError) -> Response {
        let status = error.status();
        if status.is_server_error() && self.logs.app.enabled(Level::Error) {
            // The error's type and message go with the record, as an appender such as OpenTelemetry's sends them; there
            // the message is a value of its own, which starts no line, so it goes as it is.
            let path = for_log(request.path(), false);
            let message = format!("keratine: {} {} failed with {}: {}", request.method(), path, status.code(), for_log(error.message(), true));
            let kind = error.cause_type().unwrap_or("HttpError");
            self.logs.app.log_with(Level::Error, &message, &[("exception.type", kind), ("exception.message", error.message())]);
        }
        if let Some(page) = &self.error_page {
            return page(request, error);
        }
        // A 5xx's message is for the log, and may hold details that the client shouldn't see.
        let shown = if status.is_server_error() { String::from(status.reason()) } else { String::from(error.message()) };
        let response = if request.accepts_json() {
            let json = Json::object().with("status", status.code() as i64).with("error", shown);
            Response::json_value(&match error.code() {
                Some(code) => json.with("code", code),
                None => json,
            })
        } else {
            Response::text(shown)
        };
        response.with_status(status)
    }

    /// Serves the app on every interface at `port`; port 0 picks a free one, which `Server::port` tells.
    /// The server logs the address of each listener at `INFO`, and the error for one that can't be opened names it and
    /// keeps its kind, such as `AddrInUse`.
    pub fn start(self, port: u16) -> io::Result<Server> {
        server::start(self, vec![Listen::plain(&format!("0.0.0.0:{}", port))])
    }

    /// Serves the app at `address`, such as `127.0.0.1:8080`.
    pub fn start_at(self, address: &str) -> io::Result<Server> {
        server::start(self, vec![Listen::plain(address)])
    }

    /// Serves the app at each of `listens`, such as cleartext on one port and TLS on another:
    /// `app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", tls)])`. Each secure layer starts
    /// before any port is opened, so a mistake in one fails here, with nothing listening.
    pub fn serve(self, listens: Vec<Listen>) -> io::Result<Server> {
        server::start(self, listens)
    }
}

impl Default for App {
    fn default() -> App {
        App::new()
    }
}
