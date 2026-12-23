use std::borrow::Cow;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use kera_json::Json;
use kera_log::{info, warn, Level, Logger};

use crate::observe::{Outcome, Refused, RequestObserver};
use crate::router::{split_path, Lookup, PathPattern, Router};
use crate::server::{self, Listen, Server, ServerConfig};
use crate::{HttpError, Method, Request, Response, Status};

/// What a handler returns.
pub type HandlerResult = Result<Response, HttpError>;

/// What a `before` filter returns: `Ok(None)` lets the request go on, `Ok(Some(response))` answers it in place of the
/// handler, and `Err(error)` answers it with the error's page, as a handler's error does.
pub type BeforeResult = Result<Option<Response>, HttpError>;

type Before = Box<dyn Fn(&Request) -> BeforeResult + Send + Sync>;
type After = Box<dyn Fn(&Request, Response) -> Response + Send + Sync>;
type ErrorPage = Box<dyn Fn(&Request, &HttpError) -> Response + Send + Sync>;

/// What `dispatch` decided: the response before the `after` filters, the route that ran, and the error that a filter, the router or the handler gave.
struct Dispatched<'s> {
    response: Response,
    route: Option<&'s str>,
    error: Option<HttpError>,
}

impl Dispatched<'_> {
    fn answered(response: Response) -> Dispatched<'static> {
        Dispatched { response, route: None, error: None }
    }
}

/// The application: routes, filters and settings, built before it starts and fixed after.
///
/// `handle` runs one request through it without a network, which is what the server and tests both call. Between
/// the server's read of a request and a handler there is that one call and the closure it picks.
pub struct App {
    router: Router,
    befores: Vec<(Option<PathPattern>, Before)>,
    afters: Vec<After>,
    error_page: Option<ErrorPage>,
    observers: Vec<Box<dyn RequestObserver>>,
    prefix: String,
    config: ServerConfig,
    log_requests: bool,
    logs: Logs,
    draining: Draining,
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
            router: Router::default(),
            befores: Vec::new(),
            afters: Vec::new(),
            error_page: None,
            observers: Vec::new(),
            prefix: String::new(),
            config: ServerConfig::default(),
            log_requests: false,
            logs: Logs::of(&Logger::console(Level::Info)),
            draining: Draining { flag: Arc::new(AtomicBool::new(false)) },
        }
    }

    /// Registers a handler for `method` and a path pattern such as `/todos/{id}` or `/files/*`. A malformed pattern
    /// panics, and so does one that matches the same paths as another of the method, as `/todos/{name}` does then.
    pub fn route<F>(&mut self, method: Method, path: &str, handler: F) -> &mut App
    where
        F: Fn(&Request) -> HandlerResult + Send + Sync + 'static,
    {
        let full = self.full_path(path);
        self.router.add(method, &full, Box::new(handler));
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

    /// Registers the routes that `routes` adds under `prefix`, as in `app.path("/api", |api| { api.get(..); })`.
    /// A slash that ends the prefix is dropped, so `/api/` is `/api`, and `/` adds nothing.
    pub fn path<F: FnOnce(&mut App)>(&mut self, prefix: &str, routes: F) -> &mut App {
        let outer = self.prefix.clone();
        self.prefix = String::from(self.full_path(prefix).trim_end_matches('/'));
        routes(self);
        self.prefix = outer;
        self
    }

    /// `path` under the prefix, which ends with no slash, with one slash between the two (#114); `/` is the prefix itself.
    fn full_path(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            return String::from(path);
        }
        match path.strip_prefix('/').unwrap_or(path) {
            "" => self.prefix.clone(),
            rest => format!("{}/{}", self.prefix, rest),
        }
    }

    /// A filter that runs before routing, for every request. A response that it returns is sent in place of the
    /// handler's, as a login check's redirect is, and an error is answered, logged and observed as a handler's is.
    pub fn before<F>(&mut self, filter: F) -> &mut App
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        self.befores.push((None, Box::new(filter)));
        self
    }

    /// `before`, only for paths that match `path`, such as `/admin/*`.
    pub fn before_path<F>(&mut self, path: &str, filter: F) -> &mut App
    where
        F: Fn(&Request) -> BeforeResult + Send + Sync + 'static,
    {
        let full = self.full_path(path);
        self.befores.push((Some(PathPattern::parse(&full)), Box::new(filter)));
        self
    }

    /// A filter that sees every response, an error page's included, and may change it.
    pub fn after<F>(&mut self, filter: F) -> &mut App
    where
        F: Fn(&Request, Response) -> Response + Send + Sync + 'static,
    {
        self.afters.push(Box::new(filter));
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
    /// for its control characters, which stay percent-encoded, so that a request is one line.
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

    /// Runs one request through the filters and the router.
    pub fn handle(&self, request: Request) -> Response {
        self.run(request).0
    }

    /// `handle`, with the request given back for `warn_left_out`, without its body, whose memory goes as the handler is
    /// done.
    pub(crate) fn run(&self, request: Request) -> (Response, Request) {
        let started = Instant::now();
        let mut request = request;
        for observer in &self.observers {
            observer.started(&request);
        }
        let Dispatched { response, route, error } = self.dispatch(&mut request);
        let mut response = response;
        for after in &self.afters {
            response = after(&request, response);
        }
        let elapsed = started.elapsed();
        // Before the observers end the request, so a logger's context still sees it, as OpenTelemetry's trace id.
        if self.log_requests {
            let micros = elapsed.as_micros();
            info!(self.logs.requests, "{} {} {} {}.{:03}ms", request.method(), for_log(request.path(), false), response.status().code(), micros / 1000, micros % 1000);
        }
        if !self.observers.is_empty() {
            let outcome = Outcome { response: &response, route, error: error.as_ref(), elapsed };
            for observer in &self.observers {
                observer.finished(&request, &outcome);
            }
        }
        request.drop_body();
        (response, request)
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

    /// Tells the observers of a request that the server refused before it reached `handle`.
    pub(crate) fn report_refused(&self, refused: &Refused<'_>) {
        for observer in &self.observers {
            observer.refused(refused);
        }
    }

    fn dispatch(&self, request: &mut Request) -> Dispatched<'_> {
        if !self.befores.is_empty() {
            let segments = split_path(request.raw_path());
            for (pattern, filter) in &self.befores {
                let applies = match pattern {
                    Some(pattern) => pattern.matches(&segments).is_some(),
                    None => true,
                };
                if applies {
                    match filter(request) {
                        Ok(None) => {}
                        Ok(Some(response)) => return Dispatched::answered(response),
                        Err(error) => {
                            let response = self.error_response(request, &error);
                            return Dispatched { response, route: None, error: Some(error) };
                        }
                    }
                }
            }
        }
        let method = request.method();
        let found = match self.router.find(method, request.raw_path()) {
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
                return Dispatched { response, route: None, error: Some(error) };
            }
            Lookup::Missing => None,
        };
        match found {
            Some((handler, params, route)) => {
                request.set_path_params(params);
                match handler(request) {
                    Ok(response) => Dispatched { response, route: Some(route), error: None },
                    Err(error) => {
                        let response = self.error_response(request, &error);
                        Dispatched { response, route: Some(route), error: Some(error) }
                    }
                }
            }
            None => {
                let error = HttpError::not_found(&format!("no route for {}", request.path()));
                let response = self.error_response(request, &error);
                Dispatched { response, route: None, error: Some(error) }
            }
        }
    }

    /// The error's page, with the error's headers on it, which are checked with the response's as it is written.
    fn error_response(&self, request: &Request, error: &HttpError) -> Response {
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
