//! The client: connecting over TCP or TLS, sending a request, reading its response with `keratine::wire`'s framing
//! and `parse_response_head`, and keeping the connection for the next request to the same origin. Over TLS, a
//! server that chooses `h2` by ALPN gets HTTP/2 instead, by `h2.rs`, over one connection that every request to the
//! origin shares.
//!
//! What a response's bytes mean is settled by functions that read nothing: `take_message_head` and `BodyReader` take
//! what has come and say when more is needed. The thread that waits for more (`send`) and the future that does
//! (`send_async`) call the same ones.
//!
//! This is dialect code that moves bytes between the socket and the proved functions; what it does with them is
//! checked by its tests, not proved.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use kera_async::{Reactor, Sleep};
use kera_tls::{CaFile, TrustAnchors};
use keratine::head::{is_token, lists_token, Field};
use keratine::wire::{head_bytes, is_clean, Chunk, Inbox};

use crate::body::{BodyLength, RequestBody};
use crate::connection::{connect, connect_async, read_more, Connection, Target};
pub(crate) use crate::connection::{ReadFailure, Source};
use crate::h2::{self, H2Connection};
use crate::streaming::StreamingResponse;
use crate::upload::{Hold, Upload};
use crate::response_head::{framing, parse_response_head, parse_trailers, Framing, HeadError, ResponseHead};
use crate::url::Url;
use crate::{ClientError, Phase};

/// Timeouts and limits. Each timeout bounds the whole of its part, not each read, as the server's do, but for a body
/// read by `send_streaming`, whose `body_timeout` bounds each wait for more of it.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// For connecting and the TLS handshake. Looking up the host's name has no timeout of its own, but for the futures of
    /// `send_async` and its like, for which this bounds it too.
    pub connect_timeout: Duration,
    /// How long the server may take nothing of the request, from when it last took some, so that a large body on a slow
    /// network goes on. A call that blocks looks ten times in that time, or each second if that is more often, and may so fail
    /// two of those looks later.
    pub write_timeout: Duration,
    /// For the response's head, from the end of the request.
    pub head_timeout: Duration,
    /// How long a request with `Expect: 100-continue` holds its body back for the server's 100, from when its head has gone.
    /// Then the body goes all the same, since a server may not know the field. 0 sends the field and doesn't wait.
    pub continue_timeout: Duration,
    /// For the response's body, from the end of its head, or of the request if that is later, as it may be over HTTP/2;
    /// for a body read by `send_streaming`, for each wait for more of it, since such a body may never end.
    pub body_timeout: Duration,
    /// For the response's head and its trailers together: over HTTP/1.1 the bytes of the final head and of the
    /// trailer section's field lines, and over HTTP/2 the size of both field lists, as RFC 9113 (6.5.2) counts it.
    pub max_head_bytes: usize,
    /// For a body that `send` reads whole; for a body read by `send_streaming`, for each chunk of a chunked one, which is
    /// held whole until it ends.
    pub max_body_bytes: usize,
    /// Sent as `User-Agent` unless the request has its own; empty sends none.
    pub user_agent: String,
    /// How many idle connections to one origin (scheme, host and port) are kept for later requests. 0 keeps none,
    /// and then every request sends `Connection: close` and has a connection of its own.
    pub max_idle_per_origin: usize,
    /// How long an idle connection is kept before it is closed, rather than used again.
    pub idle_timeout: Duration,
    /// Whether to offer HTTP/2 by ALPN over TLS, before HTTP/1.1. A server that chooses it gets every request to its
    /// origin over one connection, as streams.
    pub http2: bool,
}

impl Default for ClientConfig {
    fn default() -> ClientConfig {
        ClientConfig {
            connect_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            head_timeout: Duration::from_secs(30),
            // What curl and Go wait.
            continue_timeout: Duration::from_secs(1),
            body_timeout: Duration::from_secs(60),
            max_head_bytes: 64 * 1024,
            max_body_bytes: 16 * 1024 * 1024,
            user_agent: "keratine-client".to_string(),
            max_idle_per_origin: 4,
            idle_timeout: Duration::from_secs(30),
            http2: true,
        }
    }
}

/// An HTTP/1.1 request: a method, a URL, header fields and a body.
#[derive(Debug, Clone)]
pub struct Request {
    pub(crate) method: String,
    url: Url,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Request {
    pub fn new(method: &str, url: &str) -> Result<Request, ClientError> {
        Ok(Request { method: method.to_string(), url: Url::parse(url)?, headers: Vec::new(), body: Vec::new() })
    }

    pub fn get(url: &str) -> Result<Request, ClientError> {
        Request::new("GET", url)
    }

    pub fn head(url: &str) -> Result<Request, ClientError> {
        Request::new("HEAD", url)
    }

    pub fn post(url: &str) -> Result<Request, ClientError> {
        Request::new("POST", url)
    }

    pub fn put(url: &str) -> Result<Request, ClientError> {
        Request::new("PUT", url)
    }

    pub fn delete(url: &str) -> Result<Request, ClientError> {
        Request::new("DELETE", url)
    }

    /// Adds a header field. `Content-Length`, `Transfer-Encoding` and `Connection` are the client's own, and a request
    /// that sets one is refused when it is sent, as is a name that isn't a token or a value with a CR, an LF or a NUL.
    ///
    /// **`Expect: 100-continue`** has the body wait until the server says that it wants it, for `continue_timeout` at most, so
    /// that a server which refuses the request by its head gets none of it, and the source of an `upload` isn't asked. A 417
    /// has the request go again without the field, which a request with no body never carries.
    pub fn header(mut self, name: &str, value: &str) -> Request {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Request {
        self.body = body;
        self
    }

    pub fn text(self, text: &str) -> Request {
        self.body(text.as_bytes().to_vec())
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The header fields that the caller added, in order.
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// How the request says how long the body is that it holds: only if it has one, or if its method expects one.
    pub(crate) fn body_length(&self) -> BodyLength {
        if !self.body.is_empty() || self.method == "POST" || self.method == "PUT" || self.method == "PATCH" {
            BodyLength::Known(self.body.len() as u64)
        } else {
            BodyLength::Nothing
        }
    }

    /// The request's field list for HTTP/2, after the same checks as `head_bytes` makes.
    pub(crate) fn h2_fields(&self, user_agent: &str, length: BodyLength, expects: bool) -> Result<Vec<kera_h2::Field>, ClientError> {
        h2::request_fields(self, user_agent, length, expects)
    }

    /// Whether the caller asks for a 100 before the body, for a body of that length: one with no content mustn't ask
    /// (RFC 9110, 10.1.1).
    fn expects_continue(&self, length: BodyLength) -> bool {
        !matches!(length, BodyLength::Nothing | BodyLength::Known(0)) && self.headers.iter().any(|(name, value)| is_expectation(name, value))
    }

    /// Whether the method is idempotent (RFC 9110, 9.2.2): GET, HEAD, OPTIONS, TRACE, PUT or DELETE. Only such a
    /// request is sent again when a kept connection turns out to have been closed before it answered.
    pub fn is_idempotent(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE" | "PUT" | "DELETE")
    }

    /// The request line and the header fields, through the empty line. `Connection: close` is sent unless the
    /// connection is to be kept, and `Expect: 100-continue` is left out unless the request `expects` that.
    pub(crate) fn head_bytes(&self, user_agent: &str, length: BodyLength, keeps_alive: bool, expects: bool) -> Result<Vec<u8>, ClientError> {
        if !is_token(self.method.as_bytes()) {
            return Err(ClientError::Request(format!("the method {:?} is not a token", self.method)));
        }
        let mut lines: Vec<Vec<u8>> = Vec::with_capacity(self.headers.len() + 5);
        lines.push(format!("{} {} HTTP/1.1", self.method, self.url.target).into_bytes());
        let mut has_host = false;
        let mut has_agent = false;
        for (name, value) in &self.headers {
            if !is_token(name.as_bytes()) {
                return Err(ClientError::Request(format!("the header name {:?} is not a token", name)));
            }
            if !is_clean(value.as_bytes()) {
                return Err(ClientError::Request(format!("the value of {} has a CR, an LF or a NUL", name)));
            }
            let lower = name.to_ascii_lowercase();
            if lower == "content-length" || lower == "transfer-encoding" || lower == "connection" {
                return Err(ClientError::Request(format!("the client sets {} itself", name)));
            }
            has_host = has_host || lower == "host";
            has_agent = has_agent || lower == "user-agent";
        }
        if !has_host {
            lines.push(format!("Host: {}", self.url.authority()).into_bytes());
        }
        if !has_agent && !user_agent.is_empty() && is_clean(user_agent.as_bytes()) {
            lines.push(format!("User-Agent: {}", user_agent).into_bytes());
        }
        for (name, value) in &self.headers {
            if expects || !is_expectation(name, value) {
                lines.push(format!("{}: {}", name, value.trim()).into_bytes());
            }
        }
        match length {
            BodyLength::Known(length) => lines.push(format!("Content-Length: {}", length).into_bytes()),
            BodyLength::Unknown => lines.push(b"Transfer-Encoding: chunked".to_vec()),
            BodyLength::Nothing => {}
        }
        if !keeps_alive {
            lines.push(b"Connection: close".to_vec());
        }
        // `head_bytes` leaves out a line with a CR, an LF or a NUL, and its contract says that no value can end a line
        // early; every line here was checked above, so none is left out.
        Ok(head_bytes(&lines))
    }
}

/// Whether a field is `Expect: 100-continue`, as servers read it. One that expects something else, too, is sent as it is,
/// and nothing waits for it.
pub(crate) fn is_expectation(name: &str, value: &str) -> bool {
    name.eq_ignore_ascii_case("expect") && value.trim().eq_ignore_ascii_case("100-continue")
}

/// The answer that says that a server on the way doesn't do what `Expect` asks for.
const EXPECTATION_FAILED: u16 = 417;

/// A request as a call sends it, once or again: with the body that it holds, or with one that is made as it is sent.
pub(crate) struct Outgoing<'a> {
    pub(crate) request: &'a Request,
    /// The body in place of the request's. Taken by a streamed response over HTTP/2 whose head came before the body had gone.
    pub(crate) made: Option<RequestBody>,
    /// The request's head over HTTP/1.1.
    head: Vec<u8>,
    keeps_alive: bool,
    /// It asks the server to say by a 100 that it wants the body.
    pub(crate) expects: bool,
}

impl Outgoing<'_> {
    pub(crate) fn length(&self) -> BodyLength {
        match &self.made {
            Some(body) => body.length().map_or(BodyLength::Unknown, BodyLength::Known),
            None => self.request.body_length(),
        }
    }

    /// Writes its head, and checks it.
    fn write_head(&mut self, user_agent: &str) -> Result<(), ClientError> {
        self.head = self.request.head_bytes(user_agent, self.length(), self.keeps_alive, self.expects)?;
        Ok(())
    }

    /// Whether the whole of it is still here to be sent: what a source gave is gone.
    fn is_untouched(&self) -> bool {
        is_untouched(&self.made)
    }

    /// What holds its body back, if it asks for a 100.
    pub(crate) fn hold(&self, config: &ClientConfig) -> Hold {
        Hold::new(self.expects, config.continue_timeout)
    }

    /// The body that the request holds, for one that has to wait for a 100: it goes as one that is made does.
    fn whole_as_made(&self) -> Option<RequestBody> {
        if !self.expects || self.made.is_some() {
            return None;
        }
        Some(RequestBody::reader(Some(self.request.body.len() as u64), std::io::Cursor::new(self.request.body.clone())))
    }

    /// Whether an answer with this status is none to the request but to its expectation, without which it may go again.
    fn is_unmet(&self, status: u16) -> bool {
        is_unmet(self.expects, status, &self.made)
    }

    /// Whether it may go again after a connection that ended before it answered.
    fn may_repeat(&self) -> bool {
        self.request.is_idempotent() && self.is_untouched()
    }

    fn answers_head(&self) -> bool {
        self.request.method == "HEAD"
    }
}

/// Whether nothing has been taken from a request's source, if it has one.
fn is_untouched(made: &Option<RequestBody>) -> bool {
    made.as_ref().is_none_or(|body| body.is_untouched())
}

/// `Outgoing::is_unmet`, for one that has been taken apart.
pub(crate) fn is_unmet(expects: bool, status: u16, made: &Option<RequestBody>) -> bool {
    expects && status == EXPECTATION_FAILED && is_untouched(made)
}

/// A response whose body has been read whole.
#[derive(Debug, Clone)]
pub struct Response {
    status: u16,
    reason: String,
    is_http10: bool,
    headers: Vec<(String, String)>,
    framing: Framing,
    body: Vec<u8>,
    pub(crate) trailers: Vec<(String, String)>,
    pub(crate) reused: bool,
    http2: bool,
}

/// A field as a pair of strings. The parsers have checked the bytes; a value that isn't UTF-8, such as Latin-1 text,
/// is kept as near as it goes.
fn field_pair(name: &[u8], value: &[u8]) -> (String, String) {
    (String::from_utf8_lossy(name).to_string(), String::from_utf8_lossy(value).to_string())
}

/// Whether a field of this name may be a trailer. RFC 9110 (6.5.1) says that a field a recipient needs before the
/// content can't be: framing, routing, authentication, request modifiers, response controls and the content's
/// format, which RFC 7230 (4.1.2) named one by one, and the fields of HTTP/1.1's connections. Such a trailer is
/// dropped, not merged into the head.
fn may_be_trailer(name: &[u8]) -> bool {
    let lower = name.to_ascii_lowercase();
    !matches!(
        lower.as_slice(),
        b"age"
            | b"authorization"
            | b"cache-control"
            | b"connection"
            | b"content-encoding"
            | b"content-length"
            | b"content-range"
            | b"content-type"
            | b"cookie"
            | b"date"
            | b"expect"
            | b"expires"
            | b"host"
            | b"if-match"
            | b"if-modified-since"
            | b"if-none-match"
            | b"if-range"
            | b"if-unmodified-since"
            | b"keep-alive"
            | b"location"
            | b"max-forwards"
            | b"pragma"
            | b"proxy-authenticate"
            | b"proxy-authorization"
            | b"proxy-connection"
            | b"range"
            | b"retry-after"
            | b"set-cookie"
            | b"te"
            | b"trailer"
            | b"transfer-encoding"
            | b"upgrade"
            | b"vary"
            | b"warning"
            | b"www-authenticate"
    )
}

/// The trailers of an HTTP/1.1 response that may be trailers, as pairs.
pub(crate) fn kept_trailers(trailers: Vec<Field>) -> Vec<(String, String)> {
    let mut kept = Vec::with_capacity(trailers.len());
    for field in trailers {
        if may_be_trailer(&field.name) {
            kept.push(field_pair(&field.name, &field.value));
        }
    }
    kept
}

/// The trailers of an HTTP/2 response that may be trailers, as pairs.
pub(crate) fn kept_h2_trailers(trailers: Vec<kera_h2::Field>) -> Vec<(String, String)> {
    let mut kept = Vec::with_capacity(trailers.len());
    for field in trailers {
        if may_be_trailer(&field.name) {
            kept.push(field_pair(&field.name, &field.value));
        }
    }
    kept
}

impl Response {
    pub(crate) fn from_head(head: ResponseHead, framing: Framing, body: Vec<u8>, trailers: Vec<Field>) -> Response {
        let ResponseHead { is_http10, status, reason, fields, .. } = head;
        let mut headers = Vec::with_capacity(fields.len());
        for field in fields {
            headers.push(field_pair(&field.name, &field.value));
        }
        let kept = kept_trailers(trailers);
        Response {
            status,
            reason: String::from_utf8_lossy(&reason).to_string(),
            is_http10,
            headers,
            framing,
            body,
            trailers: kept,
            reused: false,
            http2: false,
        }
    }

    /// A response that came over HTTP/2, which has no reason phrase, and whose field names are in lower case.
    pub(crate) fn from_h2(status: u16, fields: Vec<kera_h2::Field>, framing: Framing, body: Vec<u8>, trailers: Vec<kera_h2::Field>) -> Response {
        let mut headers = Vec::with_capacity(fields.len());
        for field in fields {
            headers.push(field_pair(&field.name, &field.value));
        }
        let kept = kept_h2_trailers(trailers);
        Response { status, reason: String::new(), is_http10: false, headers, framing, body, trailers: kept, reused: false, http2: true }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn is_success(&self) -> bool {
        self.status >= 200 && self.status < 300
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Whether the server answered in HTTP/1.0.
    pub fn is_http10(&self) -> bool {
        self.is_http10
    }

    /// Whether the response came over HTTP/2, which the server chose by ALPN.
    pub fn is_http2(&self) -> bool {
        self.http2
    }

    /// The header fields in the order they came.
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// The first field called `name`, in any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(field, _)| field.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// The trailer fields in the order they came, after the body: those of HTTP/2's last field block, or of the
    /// trailer section of a chunked HTTP/1.1 body. Empty when there are none. A field that can't be a trailer, such
    /// as `Content-Length` or `Set-Cookie`, is dropped (RFC 9110, 6.5.1); none is merged into `headers()`.
    pub fn trailers(&self) -> &[(String, String)] {
        &self.trailers
    }

    /// The first trailer called `name`, in any case, such as gRPC's `grpc-status`.
    pub fn trailer(&self, name: &str) -> Option<&str> {
        self.trailers.iter().find(|(field, _)| field.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// How the body was framed. Over HTTP/2, the DATA frames frame it, and this is `Length` of what they carried, or
    /// `Empty` for a response that has no body.
    pub fn framing(&self) -> Framing {
        self.framing
    }

    /// Whether the response came over a connection that an earlier request had opened. Over HTTP/2, one that another
    /// request opened, which may still be using it.
    pub fn reused_connection(&self) -> bool {
        self.reused
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    pub(crate) fn take_body(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.body)
    }

    pub fn text(&self) -> Result<&str, ClientError> {
        std::str::from_utf8(&self.body).map_err(|_| ClientError::BadResponse("the body is not UTF-8"))
    }
}

/// Sends requests, and keeps each connection whose response leaves it open for the next request to the same origin.
///
/// A `Client` can be shared between threads; each request takes a connection of its own from the pool, or opens one.
/// `send`, `get` and `send_streaming` hold their thread until they are done; `send_async`, `get_async` and
/// `send_streaming_async` are futures, over the same connections.
///
/// **A client of `with_system_anchors` or `with_ca_file` follows its file.** Each new connection for `https` looks whether the
/// file has changed, and reads it again if it has, on the thread that connects: a CA that was added is trusted from then on,
/// and one that was taken out no longer is. A file that has gone or gone wrong fails each new connection with
/// `ClientError::CaFile` until there is a good one again. Connections that are open stay in use, kept ones too, since their
/// server was checked when they were made; `close_idle` closes those that no request holds.
pub struct Client {
    config: ClientConfig,
    trust: Trust,
    /// In an `Arc`, so that a body read by `send_streaming` gives its connection back after the call has returned, and a
    /// `Weak` to it finds the pool gone once the client is.
    idle: Arc<Mutex<Vec<Idle>>>,
    /// The HTTP/2 connections, each shared by every request to its origin.
    h2: Mutex<Vec<Arc<H2Connection>>>,
    /// The origins to which a connection that may speak HTTP/2 is being opened, and those that chose HTTP/1.1.
    openings: Mutex<Openings>,
    /// Signalled when an opening ends.
    opened: Condvar,
    /// HTTP/2 over plain TCP without asking, for the tests' servers; never set otherwise.
    prior_knowledge: bool,
}

/// What a server's chain has to lead to, over `https`.
enum Trust {
    /// Nothing: the client is for `http` alone.
    Nothing,
    /// The same certificates for as long as the client is there.
    Given(Arc<TrustAnchors>),
    /// Those in a file, as it is at each new connection.
    File(CaFile),
}

/// How many origins that chose HTTP/1.1 a client remembers, the latest.
const HTTP1_ORIGINS: usize = 64;

/// Which origins a thread is opening a connection to that may speak HTTP/2, so that another request to one waits for
/// it rather than opening a second; and which origins chose HTTP/1.1 when HTTP/2 was last offered, so that requests
/// to them open their connections at once, as HTTP/1.1 needs one each.
#[derive(Default)]
pub(crate) struct Openings {
    opening: Vec<Origin>,
    http1: Vec<Origin>,
    /// The futures that wait for an opening to end, by a number of their own.
    waiting: Vec<(u64, Waker)>,
    last: u64,
}

/// What a request does when it finds no connection to its origin.
pub(crate) enum Begin {
    /// Open one, as the only thread that does for this origin; others wait until `Opened::end`.
    Open,
    /// Look again: another thread's opening has ended.
    Waited,
    /// Open one without telling others: the origin chose HTTP/1.1 last time, or the wait ran out.
    Alone,
}

impl Openings {
    /// Takes the turn to open a connection to `origin`, or says that another thread has it.
    pub(crate) fn begin(&mut self, origin: &Origin) -> Option<Begin> {
        if self.http1.contains(origin) {
            return Some(Begin::Alone);
        }
        if self.opening.contains(origin) {
            return None;
        }
        self.opening.push(origin.clone());
        Some(Begin::Open)
    }

    /// Whether a thread is opening a connection to `origin`.
    pub(crate) fn is_opening(&self, origin: &Origin) -> bool {
        self.opening.contains(origin)
    }

    /// Forgets that `origin` chose HTTP/1.1.
    pub(crate) fn forget_http1(&mut self, origin: &Origin) {
        self.http1.retain(|other| other != origin);
    }

    /// Ends this thread's opening, and remembers whether the server chose HTTP/2, if it was asked.
    pub(crate) fn end(&mut self, origin: &Origin, speaks_h2: Option<bool>) {
        self.opening.retain(|other| other != origin);
        match speaks_h2 {
            Some(true) => self.forget_http1(origin),
            Some(false) if !self.http1.contains(origin) => {
                if self.http1.len() >= HTTP1_ORIGINS {
                    self.http1.remove(0);
                }
                self.http1.push(origin.clone());
            }
            _ => {}
        }
    }
}

/// A thread's turn to open a connection to an origin, which ends when it is dropped, so that a failed connect ends it
/// too.
struct Opening<'a> {
    client: &'a Client,
    origin: Origin,
    /// Whether the server chose HTTP/2, once the connection is open.
    speaks_h2: Option<bool>,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut waiting = Vec::new();
        if let Ok(mut openings) = self.client.openings.lock() {
            openings.end(&self.origin, self.speaks_h2);
            waiting = std::mem::take(&mut openings.waiting);
        }
        self.client.opened.notify_all();
        for (_, waker) in waiting {
            waker.wake();
        }
    }
}

/// A future's wait for its turn to open a connection, as `Client::begin_opening` waits with a thread.
struct Turn<'a> {
    client: &'a Client,
    origin: &'a Origin,
    until: Instant,
    /// Ends the wait at `until`.
    sleep: Sleep,
    /// Its number among those that wait, once it does.
    key: Option<u64>,
}

impl Turn<'_> {
    /// Takes its waker back, to be dropped with no lock held.
    fn leave(&mut self) -> Option<Waker> {
        let key = self.key.take()?;
        let mut openings = self.client.openings.lock().ok()?;
        let at = openings.waiting.iter().position(|(other, _)| *other == key)?;
        Some(openings.waiting.swap_remove(at).1)
    }
}

impl Future for Turn<'_> {
    type Output = Begin;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Begin> {
        let had_waited = self.key.is_some();
        drop(self.leave());
        let waker = context.waker().clone();
        {
            let client = self.client;
            let Ok(mut openings) = client.openings.lock() else { return Poll::Ready(Begin::Alone) };
            if let Some(begin) = client.look(&mut openings, self.origin, self.until, had_waited) {
                return Poll::Ready(begin);
            }
            if Instant::now() < self.until {
                openings.last = openings.last.wrapping_add(1);
                let key = openings.last;
                openings.waiting.push((key, waker));
                self.key = Some(key);
            }
        }
        if self.key.is_none() || Pin::new(&mut self.sleep).poll(context).is_ready() {
            drop(self.leave());
            return Poll::Ready(Begin::Alone);
        }
        Poll::Pending
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        drop(self.leave());
    }
}

/// A connection that waits in the pool for its origin's next request.
pub(crate) struct Idle {
    connection: Connection,
    since: Instant,
}

/// Where a connection goes: the scheme, the host in lower case, and the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    is_https: bool,
    host: String,
    port: u16,
}

impl Origin {
    pub(crate) fn of(url: &Url) -> Origin {
        Origin { is_https: url.is_https, host: url.host.to_ascii_lowercase(), port: url.port }
    }
}

/// How an exchange over one connection failed.
pub(crate) enum Failure {
    /// Nothing of a response came before the connection failed or ended, so the server may have closed it while it
    /// was idle, before it read the request.
    Unanswered(ClientError),
    /// The server didn't act on the request: HTTP/2's REFUSED_STREAM, or a GOAWAY below its stream. It may go again
    /// on another connection, whatever its method.
    Refused(ClientError),
    /// The server answered 417 to a request that asked for a 100, all of which is still here. It goes again without asking.
    Unmet,
    Other(ClientError),
}

impl Failure {
    pub(crate) fn into_error(self) -> ClientError {
        match self {
            Failure::Unanswered(error) | Failure::Refused(error) | Failure::Other(error) => error,
            // Not reached: the request goes again without what this is about.
            Failure::Unmet => ClientError::Io(String::from("the server doesn't do what `Expect` asks for")),
        }
    }
}

/// What a request gives its caller: a whole `Response`, or a `StreamingResponse` whose body is still to be read. `send`
/// and `send_streaming` share how a connection is found, opened and given a request, and differ only here.
pub(crate) trait Answer: Sized {
    /// The answer over an HTTP/1.1 connection, which it gives back to the pool or closes.
    fn over_http1(client: &Client, connection: Connection, outgoing: &mut Outgoing<'_>) -> Result<Self, Failure>;
    /// The answer on a stream of a shared HTTP/2 connection.
    fn over_http2(shared: &Arc<H2Connection>, outgoing: &mut Outgoing<'_>, config: &ClientConfig) -> Result<Self, Failure>;
    /// Says that it came over a connection that an earlier request had opened.
    fn set_reused(&mut self);
}

impl Answer for Response {
    fn over_http1(client: &Client, connection: Connection, outgoing: &mut Outgoing<'_>) -> Result<Response, Failure> {
        client.exchange(connection, outgoing)
    }

    fn over_http2(shared: &Arc<H2Connection>, outgoing: &mut Outgoing<'_>, config: &ClientConfig) -> Result<Response, Failure> {
        shared.send(outgoing, config)
    }

    fn set_reused(&mut self) {
        self.reused = true;
    }
}

impl Answer for StreamingResponse {
    fn over_http1(client: &Client, connection: Connection, outgoing: &mut Outgoing<'_>) -> Result<StreamingResponse, Failure> {
        Ok(client.streaming(client.exchange_head(connection, outgoing)?))
    }

    fn over_http2(shared: &Arc<H2Connection>, outgoing: &mut Outgoing<'_>, config: &ClientConfig) -> Result<StreamingResponse, Failure> {
        H2Connection::open(shared, outgoing, config)
    }

    fn set_reused(&mut self) {
        self.set_reused_connection();
    }
}

/// What `dispatch_async` gives: `Streaming` only if it was asked to stream.
pub(crate) enum Answered {
    Whole(Response),
    Streaming(StreamingResponse),
}

impl Answered {
    fn into_whole(self) -> Result<Response, ClientError> {
        match self {
            Answered::Whole(response) => Ok(response),
            // Not reached: only a streamed request gives its head alone.
            Answered::Streaming(_) => Err(ClientError::Io(String::from("the response wasn't read whole"))),
        }
    }

    fn into_streaming(self) -> StreamingResponse {
        match self {
            Answered::Streaming(response) => response,
            Answered::Whole(response) => StreamingResponse::whole(response),
        }
    }

    /// Says that it came over a connection that an earlier request had opened.
    fn reused(self) -> Answered {
        match self {
            Answered::Whole(mut response) => {
                response.reused = true;
                Answered::Whole(response)
            }
            Answered::Streaming(mut response) => {
                response.set_reused_connection();
                Answered::Streaming(response)
            }
        }
    }
}

/// Where a body read by `send_streaming` gives its HTTP/1.1 connection back once it is read to its end: the client's
/// pool, unless the client has gone.
pub(crate) struct Pool {
    pub(crate) idle: Weak<Mutex<Vec<Idle>>>,
    pub(crate) max_idle_per_origin: usize,
    pub(crate) idle_timeout: Duration,
}

impl Pool {
    /// Puts the connection in the pool, or closes it if the client has gone.
    pub(crate) fn put(&self, mut connection: Connection) {
        match self.idle.upgrade() {
            Some(idle) => put_idle(&idle, connection, self.max_idle_per_origin, self.idle_timeout),
            None => connection.close(),
        }
    }
}

/// What came of a request over HTTP/1.1 once the response's head has: the connection, with the body still in it.
pub(crate) struct Opened {
    pub(crate) connection: Connection,
    /// What came after the head, which starts the body.
    pub(crate) inbox: Inbox,
    pub(crate) head: ResponseHead,
    pub(crate) framing: Framing,
    /// Whether the connection may go back to the pool once the body has been read: the response leaves it open, and
    /// the client keeps connections.
    pub(crate) keeps: bool,
    /// What the trailers may take of `max_head_bytes`, after the head.
    pub(crate) max_trailers: usize,
}

impl Client {
    /// A client for `http` URLs. An `https` request needs trust anchors, from `with_system_anchors`, `with_ca_file` or
    /// `with_anchors`.
    pub fn new() -> Client {
        Client::trusting(Trust::Nothing)
    }

    fn trusting(trust: Trust) -> Client {
        Client {
            config: ClientConfig::default(),
            trust,
            idle: Arc::new(Mutex::new(Vec::new())),
            h2: Mutex::new(Vec::new()),
            openings: Mutex::new(Openings::default()),
            opened: Condvar::new(),
            prior_knowledge: false,
        }
    }

    /// A client that trusts the certificates of the system's CA bundle, as it is at each new connection. A bundle that can't
    /// be read now, or has no certificate, is an error at once.
    pub fn with_system_anchors() -> Result<Client, ClientError> {
        let bundle = CaFile::system();
        bundle.anchors().map_err(ClientError::CaFile)?;
        Ok(Client::with_ca_file(bundle))
    }

    /// A client that trusts the certificates in `ca`'s file, as it is at each new connection. The file isn't looked at here;
    /// `ca.anchors()` finds one that can't be used before the first request does.
    pub fn with_ca_file(ca: CaFile) -> Client {
        Client::trusting(Trust::File(ca))
    }

    /// A client that trusts `anchors` for as long as it is there: a file that they were read from isn't looked at again.
    pub fn with_anchors(anchors: Arc<TrustAnchors>) -> Client {
        Client::trusting(Trust::Given(anchors))
    }

    /// Speaks HTTP/2 over plain TCP without asking, as RFC 9113 (3.3) allows with prior knowledge; for the tests'
    /// servers, which have no TLS.
    #[cfg(test)]
    pub(crate) fn with_prior_knowledge(mut self) -> Client {
        self.prior_knowledge = true;
        self
    }

    pub fn with_config(mut self, config: ClientConfig) -> Client {
        self.config = config;
        self
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub fn get(&self, url: &str) -> Result<Response, ClientError> {
        self.send(&Request::get(url)?)
    }

    /// Sends `request` and reads the whole response, over an idle connection to its origin if the pool has one, and
    /// over a new one otherwise. The connection goes back to the pool if the response leaves it open.
    ///
    /// A kept connection that the server closed while it was idle is found before it is used, if the server's end
    /// has come by then. If it comes later, and nothing of a response came, an idempotent request is sent again
    /// over a new connection; any other request fails, since the server may have acted on it.
    ///
    /// Over HTTP/2, a request takes a stream of the origin's connection; one that the server refused, by
    /// REFUSED_STREAM or a GOAWAY below its stream, is sent again over a new connection, whatever its method.
    ///
    /// With `Expect: 100-continue` its body waits for the server's 100 (`Request::header`), and from then on an early
    /// answer ends it as it ends one that `upload` sends.
    pub fn send(&self, request: &Request) -> Result<Response, ClientError> {
        self.dispatch(request, None)
    }

    /// Sends `request` with `body`, which is made as it is sent, and reads the whole response, as `send` does.
    ///
    /// The body goes as the server takes it, and the source is asked for more only then. A body that its source fails, or
    /// that isn't as long as was said, is `ClientError::RequestBody`, and the server can tell that it isn't whole: over
    /// HTTP/1.1 the connection is closed, and over HTTP/2 the stream is reset, while the connection goes on.
    ///
    /// **An early answer** ends the request if its status is 300 or more, as a 413's: the rest of the body isn't sent, and
    /// the source isn't asked again. After any other, which may be made of the body, the body goes on; over HTTP/2 until the
    /// answer has ended. A server that refuses by the head alone does so before the source is asked if the request has
    /// `Expect: 100-continue` (`Request::header`).
    ///
    /// **It goes again** where `send` would send it again, but only while nothing has been taken from the source. After that
    /// it fails, and a caller that can make the body anew calls again.
    ///
    /// No limit counts while the source has nothing to give. `write_timeout` bounds each wait for the server to take more.
    /// A `request` that holds a body of its own is refused.
    pub fn upload(&self, request: &Request, body: RequestBody) -> Result<Response, ClientError> {
        self.dispatch(request, Some(body))
    }

    /// `upload` that returns once the response's head has come, as `send_streaming` does. Over HTTP/1.1 the body has gone by
    /// then, or been refused. Over HTTP/2 the head may come before that, and then the response has the source, and its reads
    /// send the rest of the body: a caller reads it to its end, by which a body and an answer made of it go at once.
    pub fn upload_streaming(&self, request: &Request, body: RequestBody) -> Result<StreamingResponse, ClientError> {
        self.dispatch(request, Some(body))
    }

    /// Sends `request` as `send` does, and returns once the response's head has come, with its body to be read from
    /// the `StreamingResponse` as an `io::Read`, as it comes; `max_body_bytes` doesn't bound it, so a body may be as
    /// large as the caller likes, or never end.
    ///
    /// Over HTTP/1.1, the connection goes back to the pool once the body has been read to its end, and is closed if the
    /// response is dropped before then. Over HTTP/2, what the caller hasn't read holds the server at the stream's
    /// window, and a response dropped before its end resets the stream with `CANCEL`, while the connection goes on.
    /// `body_timeout` bounds each wait for more of the body rather than the whole of it.
    ///
    /// A server may send its head before it has read the whole request. Over HTTP/1.1 the request has gone whole before
    /// its answer is looked at. Over HTTP/2 this returns then, and the reads of the response send the rest of the
    /// request's body, so that the two can go at once; a caller that needs the request to arrive whole reads the
    /// response to its end.
    pub fn send_streaming(&self, request: &Request) -> Result<StreamingResponse, ClientError> {
        self.dispatch(request, None)
    }

    /// The request with its head, checked.
    fn outgoing<'a>(&self, request: &'a Request, made: Option<RequestBody>) -> Result<Outgoing<'a>, ClientError> {
        if made.is_some() && !request.body.is_empty() {
            return Err(ClientError::Request(String::from("the request holds a body, and is to be sent with another")));
        }
        let keeps_alive = self.config.max_idle_per_origin > 0;
        let mut outgoing = Outgoing { request, made, head: Vec::new(), keeps_alive, expects: false };
        outgoing.expects = request.expects_continue(outgoing.length());
        outgoing.write_head(&self.config.user_agent)?;
        Ok(outgoing)
    }

    /// Sends `request` for the plain calls, and once more without its expectation if the server can't meet that.
    fn dispatch<A: Answer>(&self, request: &Request, made: Option<RequestBody>) -> Result<A, ClientError> {
        let mut outgoing = self.outgoing(request, made)?;
        let mut answered = self.dispatch_once(&mut outgoing);
        if matches!(answered, Err(Failure::Unmet)) {
            outgoing.expects = false;
            outgoing.write_head(&self.config.user_agent)?;
            answered = self.dispatch_once(&mut outgoing);
        }
        answered.map_err(Failure::into_error)
    }

    /// Finds a connection for the request, or opens one, and gives it the request.
    fn dispatch_once<A: Answer>(&self, outgoing: &mut Outgoing<'_>) -> Result<A, Failure> {
        let request = outgoing.request;
        let keeps_alive = outgoing.keeps_alive;
        let origin = Origin::of(&request.url);
        let offers_h2 = self.config.http2 || self.prior_knowledge;
        // A connection that may speak HTTP/2 is shared, so one thread opens it and the others wait for it.
        let may_share = keeps_alive && if request.url.is_https { offers_h2 } else { self.prior_knowledge };
        let mut wait_until = None;
        let mut opening = None;
        // A request that an HTTP/2 connection refused, or that failed there unanswered, opens a new connection at once
        // rather than waiting for another thread's.
        let mut refused = false;
        loop {
            if let Some(shared) = self.take_h2(&origin) {
                match A::over_http2(&shared, outgoing, &self.config) {
                    Ok(mut response) => {
                        response.set_reused();
                        return Ok(response);
                    }
                    Err(Failure::Refused(_)) if outgoing.is_untouched() => refused = true,
                    Err(Failure::Unanswered(_)) if outgoing.may_repeat() => refused = true,
                    Err(failure) => return Err(failure),
                }
            }
            if let Some(connection) = self.take_idle(&origin) {
                match A::over_http1(self, connection, outgoing) {
                    Ok(mut response) => {
                        response.set_reused();
                        return Ok(response);
                    }
                    Err(Failure::Unanswered(_)) if outgoing.may_repeat() => {}
                    Err(failure) => return Err(failure),
                }
            }
            if !may_share || refused {
                break;
            }
            let until = *wait_until.get_or_insert_with(|| Instant::now() + self.config.connect_timeout);
            match self.begin_opening(&origin, until) {
                Begin::Open => {
                    opening = Some(Opening { client: self, origin: origin.clone(), speaks_h2: None });
                    break;
                }
                Begin::Waited => continue,
                Begin::Alone => break,
            }
        }
        let mut connection = self.target(request, origin, offers_h2).and_then(connect).map_err(Failure::Other)?;
        self.has_connected(request, &mut connection, &mut opening, may_share);
        if connection.is_h2 {
            let shared = H2Connection::start(connection, &self.config).map_err(Failure::Other)?;
            if keeps_alive {
                self.put_h2(shared.clone());
            }
            // The connection is in the pool, so those that waited for it find it.
            drop(opening);
            let result = A::over_http2(&shared, outgoing, &self.config);
            // A streamed body that holds its stream holds the connection too, and closes it once the stream ends.
            if !keeps_alive && Arc::strong_count(&shared) == 1 {
                shared.close();
            }
            return result;
        }
        // HTTP/1.1 takes a connection each, so those that waited open their own.
        drop(opening);
        A::over_http1(self, connection, outgoing)
    }

    /// What a new connection for `request` needs: for `https`, with the certificates to trust as they are now, which are read
    /// before connecting, so that a file that can't be used costs no connection.
    fn target<'a>(&'a self, request: &'a Request, origin: Origin, offers_h2: bool) -> Result<Target<'a>, ClientError> {
        let anchors = match &self.trust {
            _ if !request.url.is_https => None,
            Trust::Nothing => return Err(ClientError::NoTrustAnchors),
            Trust::Given(anchors) => Some(anchors.clone()),
            Trust::File(ca) => Some(ca.anchors().map_err(ClientError::CaFile)?),
        };
        Ok(Target { url: &request.url, origin, config: &self.config, anchors, offers_h2 })
    }

    /// Notes which protocol a connection that has just been opened for `request` speaks.
    fn has_connected(&self, request: &Request, connection: &mut Connection, opening: &mut Option<Opening<'_>>, may_share: bool) {
        if self.prior_knowledge && !request.url.is_https {
            connection.is_h2 = true;
        }
        match opening {
            Some(opening) => opening.speaks_h2 = Some(connection.is_h2),
            // An origin that chose HTTP/1.1 before and HTTP/2 now has its next requests wait again.
            None if may_share && connection.is_h2 => {
                if let Ok(mut openings) = self.openings.lock() {
                    openings.forget_http1(&connection.origin);
                }
            }
            None => {}
        }
    }

    /// `get`, as a future.
    pub async fn get_async(&self, reactor: &Reactor, url: &str) -> Result<Response, ClientError> {
        let request = Request::get(url)?;
        self.send_async(reactor, &request).await
    }

    /// `send`, as a future that waits on `reactor` and holds no thread meanwhile. It shares the client's configuration
    /// and its connections with the plain calls, and may share one HTTP/2 connection with them at the same time.
    ///
    /// The limits are those of `send`, with looking up the host's name held to `connect_timeout` too.
    ///
    /// **Dropped halfway**, it closes its connection over HTTP/1.1, and over HTTP/2 it resets its stream with `CANCEL`
    /// while the connection and its other streams go on. Whether the server acts on such a request can't be known.
    pub async fn send_async(&self, reactor: &Reactor, request: &Request) -> Result<Response, ClientError> {
        self.dispatch_async(reactor, request, None, false).await?.into_whole()
    }

    /// `upload`, as a future. A source that has nothing yet holds no thread while the future waits for it, and one that has
    /// always more gives the thread back after 256 KiB, though the server takes it as fast.
    ///
    /// **Dropped halfway**, it drops the source, and the server can tell that the body isn't whole, as if the source had
    /// failed.
    pub async fn upload_async(&self, reactor: &Reactor, request: &Request, body: RequestBody) -> Result<Response, ClientError> {
        self.dispatch_async(reactor, request, Some(body), false).await?.into_whole()
    }

    /// `upload_streaming`, as a future.
    pub async fn upload_streaming_async(&self, reactor: &Reactor, request: &Request, body: RequestBody) -> Result<StreamingResponse, ClientError> {
        Ok(self.dispatch_async(reactor, request, Some(body), true).await?.into_streaming())
    }

    /// `send_streaming`, as a future, which is ready once the response's head has come. `StreamingResponse::read_body_async`
    /// then reads the body, or `read_body` on a thread that may wait.
    pub async fn send_streaming_async(&self, reactor: &Reactor, request: &Request) -> Result<StreamingResponse, ClientError> {
        Ok(self.dispatch_async(reactor, request, None, true).await?.into_streaming())
    }

    /// `dispatch`, as a future.
    async fn dispatch_async(&self, reactor: &Reactor, request: &Request, made: Option<RequestBody>, streaming: bool) -> Result<Answered, ClientError> {
        let mut outgoing = self.outgoing(request, made)?;
        let mut answered = self.dispatch_once_async(reactor, &mut outgoing, streaming).await;
        if matches!(answered, Err(Failure::Unmet)) {
            outgoing.expects = false;
            outgoing.write_head(&self.config.user_agent)?;
            answered = self.dispatch_once_async(reactor, &mut outgoing, streaming).await;
        }
        answered.map_err(Failure::into_error)
    }

    /// `dispatch_once`, as a future.
    async fn dispatch_once_async(&self, reactor: &Reactor, outgoing: &mut Outgoing<'_>, streaming: bool) -> Result<Answered, Failure> {
        let request = outgoing.request;
        let keeps_alive = outgoing.keeps_alive;
        let origin = Origin::of(&request.url);
        let offers_h2 = self.config.http2 || self.prior_knowledge;
        let may_share = keeps_alive && if request.url.is_https { offers_h2 } else { self.prior_knowledge };
        let mut wait_until = None;
        let mut opening = None;
        let mut refused = false;
        loop {
            if let Some(shared) = self.take_h2(&origin) {
                match H2Connection::send_async(&shared, reactor, outgoing, &self.config, streaming).await {
                    Ok(answered) => return Ok(answered.reused()),
                    Err(Failure::Refused(_)) if outgoing.is_untouched() => refused = true,
                    Err(Failure::Unanswered(_)) if outgoing.may_repeat() => refused = true,
                    Err(failure) => return Err(failure),
                }
            }
            if let Some(connection) = self.take_idle(&origin) {
                match self.exchange_async(reactor, connection, outgoing, streaming).await {
                    Ok(answered) => return Ok(answered.reused()),
                    Err(Failure::Unanswered(_)) if outgoing.may_repeat() => {}
                    Err(failure) => return Err(failure),
                }
            }
            if !may_share || refused {
                break;
            }
            let until = *wait_until.get_or_insert_with(|| Instant::now() + self.config.connect_timeout);
            let turn = Turn { client: self, origin: &origin, until, sleep: reactor.sleep_until(until), key: None };
            match turn.await {
                Begin::Open => {
                    // Dropped with this future, it passes the turn on.
                    opening = Some(Opening { client: self, origin: origin.clone(), speaks_h2: None });
                    break;
                }
                Begin::Waited => continue,
                Begin::Alone => break,
            }
        }
        let target = self.target(request, origin, offers_h2).map_err(Failure::Other)?;
        let mut connection = connect_async(reactor, target).await.map_err(Failure::Other)?;
        self.has_connected(request, &mut connection, &mut opening, may_share);
        if connection.is_h2 {
            let shared = H2Connection::start(connection, &self.config).map_err(Failure::Other)?;
            if keeps_alive {
                self.put_h2(shared.clone());
            }
            drop(opening);
            let result = H2Connection::send_async(&shared, reactor, outgoing, &self.config, streaming).await;
            if !keeps_alive && Arc::strong_count(&shared) == 1 {
                shared.close();
            }
            return result;
        }
        drop(opening);
        self.exchange_async(reactor, connection, outgoing, streaming).await
    }

    /// Sends the request over `connection`, and reads its response whole, or with `streaming` its head. Dropped, it closes
    /// the connection, since what it hasn't read would be taken for the next response.
    async fn exchange_async(
        &self,
        reactor: &Reactor,
        mut connection: Connection,
        outgoing: &mut Outgoing<'_>,
        streaming: bool,
    ) -> Result<Answered, Failure> {
        let answers_head = outgoing.answers_head();
        let mut inbox = Inbox::new();
        let hold = outgoing.hold(&self.config);
        let mut whole = outgoing.whole_as_made();
        let (sent, early) = match outgoing.made.as_mut().or(whole.as_mut()) {
            Some(body) => {
                let mut upload = Upload::new(body, hold, answers_head, &self.config);
                let sent = upload.send_async(reactor, &mut connection, &mut inbox, &outgoing.head).await;
                (sent, upload.into_early())
            }
            None => (connection.write_request_async(reactor, &outgoing.head, &outgoing.request.body, self.config.write_timeout).await, None),
        };
        let result = match sent {
            Ok(()) | Err(ClientError::Io(_)) => {
                let read = match early {
                    Some(message) => Ok(message),
                    None => read_message_head_async(reactor, &mut connection, &mut inbox, answers_head, &self.config).await,
                };
                told(sent, read)
            }
            Err(error) => Err(error),
        };
        let mut opened = opened(connection, inbox, result, outgoing)?;
        if streaming {
            return Ok(Answered::Streaming(self.streaming(opened)));
        }
        opened.connection.set_deadline(Instant::now() + self.config.body_timeout);
        let mut body = BodyReader::new(opened.framing, self.config.max_body_bytes, opened.max_trailers);
        let read = loop {
            match body.take(&mut opened.inbox) {
                Ok(Some(whole)) => break Ok(whole),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            let read = opened.connection.read_more_async(reactor, &mut opened.inbox).await;
            if let Err(error) = body.came(read, &opened.inbox) {
                break Err(error);
            }
        };
        self.finish(opened, read).map(Answered::Whole)
    }

    fn streaming(&self, opened: Opened) -> StreamingResponse {
        let pool = Pool {
            idle: Arc::downgrade(&self.idle),
            max_idle_per_origin: self.config.max_idle_per_origin,
            idle_timeout: self.config.idle_timeout,
        };
        StreamingResponse::over_http1(opened, pool, &self.config)
    }

    /// What a request to `origin` does now, or `None` if it has to wait for another's opening. `had_waited` says that it
    /// has waited for one.
    fn look(&self, openings: &mut Openings, origin: &Origin, until: Instant, had_waited: bool) -> Option<Begin> {
        // An opening's connection is put in the pool before the opening ends, so one that ended since this request
        // looked in the pool has left a connection there; look again rather than open a second.
        if !openings.is_opening(origin) && Instant::now() < until && (had_waited || self.has_h2(origin)) {
            return Some(Begin::Waited);
        }
        openings.begin(origin)
    }

    /// Takes the turn to open a connection to `origin`, or waits, until `until` at most, for the thread that has it.
    fn begin_opening(&self, origin: &Origin, until: Instant) -> Begin {
        let Ok(mut openings) = self.openings.lock() else { return Begin::Alone };
        if let Some(begin) = self.look(&mut openings, origin, until, false) {
            return begin;
        }
        loop {
            let now = Instant::now();
            if now >= until {
                return Begin::Alone;
            }
            openings = match self.opened.wait_timeout(openings, until - now) {
                Ok((guard, _)) => guard,
                Err(_) => return Begin::Alone,
            };
            if !openings.is_opening(origin) {
                return Begin::Waited;
            }
        }
    }

    /// The HTTP/2 connection to `origin`, if one can take a request; those that failed, went away or idled too long
    /// are dropped on the way, and closed if no request uses them.
    ///
    /// The pool's lock is held only to pick the origin's connections and to sweep others by what can be seen without
    /// waiting; each of the origin's is then asked, outside it, whether it can be used, which takes that connection's
    /// lock and reads what came while it idled, so that neither holds up a request to another origin.
    fn take_h2(&self, origin: &Origin) -> Option<Arc<H2Connection>> {
        if self.config.max_idle_per_origin == 0 {
            return None;
        }
        let idle_timeout = self.config.idle_timeout;
        let mut dropped = Vec::new();
        let mut candidates = Vec::new();
        if let Ok(mut connections) = self.h2.lock() {
            let mut i = 0;
            while i < connections.len() {
                if connections[i].origin == *origin {
                    candidates.push(connections[i].clone());
                    i += 1;
                } else if connections[i].has_ended(idle_timeout) {
                    dropped.push(connections.remove(i));
                } else {
                    i += 1;
                }
            }
        }
        let mut found = None;
        let mut unusable = Vec::new();
        for shared in candidates {
            if found.is_some() {
                break;
            }
            if shared.is_usable(idle_timeout) {
                found = Some(shared);
            } else {
                unusable.push(shared);
            }
        }
        if !unusable.is_empty() {
            if let Ok(mut connections) = self.h2.lock() {
                connections.retain(|shared| !unusable.iter().any(|other| Arc::ptr_eq(shared, other)));
            }
            dropped.append(&mut unusable);
        }
        for shared in dropped {
            if shared.is_idle() {
                shared.close();
            }
        }
        found
    }

    /// Whether the pool holds an HTTP/2 connection to `origin`, usable or not.
    fn has_h2(&self, origin: &Origin) -> bool {
        match self.h2.lock() {
            Ok(connections) => connections.iter().any(|shared| shared.origin == *origin),
            Err(_) => false,
        }
    }

    fn put_h2(&self, shared: Arc<H2Connection>) {
        match self.h2.lock() {
            Ok(mut connections) => connections.push(shared),
            Err(_) => shared.close(),
        }
    }

    /// Sends the request over `connection` and reads its response; then keeps the connection, or closes it.
    fn exchange(&self, connection: Connection, outgoing: &mut Outgoing<'_>) -> Result<Response, Failure> {
        let mut opened = self.exchange_head(connection, outgoing)?;
        opened.connection.set_deadline(Instant::now() + self.config.body_timeout);
        let read = read_body(&mut opened.connection, &mut opened.inbox, opened.framing, self.config.max_body_bytes, opened.max_trailers);
        self.finish(opened, read)
    }

    /// The response of an exchange whose body was read, or wasn't, as `read` says; its connection is kept or closed.
    fn finish(&self, opened: Opened, read: Result<(Vec<u8>, Vec<Field>), ClientError>) -> Result<Response, Failure> {
        let Opened { mut connection, inbox, head, framing, keeps, .. } = opened;
        match read {
            Ok((body, trailers)) => {
                if keeps && inbox.len() == 0 && connection.is_at_rest() {
                    self.put_idle(connection);
                } else {
                    connection.close();
                }
                Ok(Response::from_head(head, framing, body, trailers))
            }
            Err(error) => {
                connection.close();
                Err(Failure::Other(error))
            }
        }
    }

    /// Sends the request over `connection` and reads its response's head, leaving the body in the connection.
    pub(crate) fn exchange_head(&self, mut connection: Connection, outgoing: &mut Outgoing<'_>) -> Result<Opened, Failure> {
        let answers_head = outgoing.answers_head();
        let mut inbox = Inbox::new();
        let hold = outgoing.hold(&self.config);
        let mut whole = outgoing.whole_as_made();
        let (sent, early) = match outgoing.made.as_mut().or(whole.as_mut()) {
            Some(body) => {
                let mut upload = Upload::new(body, hold, answers_head, &self.config);
                let sent = upload.send(&mut connection, &mut inbox, &outgoing.head);
                (sent, upload.into_early())
            }
            None => (connection.write_request(&outgoing.head, &outgoing.request.body), None),
        };
        let result = match sent {
            Ok(()) | Err(ClientError::Io(_)) => {
                let read = match early {
                    Some(message) => Ok(message),
                    None => read_message_head(&mut connection, &mut inbox, answers_head, &self.config),
                };
                told(sent, read)
            }
            Err(error) => Err(error),
        };
        opened(connection, inbox, result, outgoing)
    }

    /// The idle connection to `origin` that was used last, if one is still open; those that expired or that the
    /// server closed are closed and dropped on the way.
    fn take_idle(&self, origin: &Origin) -> Option<Connection> {
        if self.config.max_idle_per_origin == 0 {
            return None;
        }
        let mut dropped = Vec::new();
        let mut found = None;
        if let Ok(mut idle) = self.idle.lock() {
            while let Some(at) = idle.iter().rposition(|entry| entry.connection.origin == *origin) {
                let entry = idle.remove(at);
                if entry.since.elapsed() < self.config.idle_timeout && entry.connection.is_quiet() {
                    found = Some(entry.connection);
                    break;
                }
                dropped.push(entry.connection);
            }
        }
        for mut connection in dropped {
            connection.close();
        }
        let mut connection = found?;
        connection.prepare_for_reuse();
        Some(connection)
    }

    fn put_idle(&self, connection: Connection) {
        put_idle(&self.idle, connection, self.config.max_idle_per_origin, self.config.idle_timeout);
    }

    /// How many idle connections the pool holds, for every origin: HTTP/1.1 connections that wait for a request, and
    /// HTTP/2 connections that no request is using.
    pub fn idle_connections(&self) -> usize {
        let h1 = match self.idle.lock() {
            Ok(idle) => idle.len(),
            Err(_) => 0,
        };
        let h2 = match self.h2.lock() {
            Ok(connections) => connections.iter().filter(|shared| shared.is_idle()).count(),
            Err(_) => 0,
        };
        h1 + h2
    }

    /// How many HTTP/2 connections the pool holds, in use or not.
    pub fn http2_connections(&self) -> usize {
        match self.h2.lock() {
            Ok(connections) => connections.len(),
            Err(_) => 0,
        }
    }

    /// How many futures wait for an opening or for a change on an HTTP/2 connection.
    #[cfg(test)]
    pub(crate) fn sleepers(&self) -> usize {
        self.openings.lock().unwrap().waiting.len() + self.h2.lock().unwrap().iter().map(|shared| shared.sleepers()).sum::<usize>()
    }

    /// Closes every idle connection, sending close_notify over TLS, and GOAWAY first over HTTP/2.
    pub fn close_idle(&self) {
        let dropped: Vec<Idle> = match self.idle.lock() {
            Ok(mut idle) => idle.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        for mut entry in dropped {
            entry.connection.close();
        }
        let mut idle_h2 = Vec::new();
        if let Ok(mut connections) = self.h2.lock() {
            let mut i = 0;
            while i < connections.len() {
                if connections[i].is_idle() {
                    idle_h2.push(connections.remove(i));
                } else {
                    i += 1;
                }
            }
        }
        for shared in idle_h2 {
            shared.close();
        }
    }
}

/// What a request comes to that was sent, or wasn't, as `sent` says, and whose answer was then read or not. A server may answer
/// before it has read the whole request, as with 413, and close; its answer is worth more than the failed write.
fn told(sent: Result<(), ClientError>, read: Result<MessageHead, ClientError>) -> Result<MessageHead, ClientError> {
    match (sent, read) {
        (Ok(()), read) => read,
        (Err(_), Ok(message)) => Ok(MessageHead { stays_open: false, ..message }),
        (Err(error), Err(_)) => Err(error),
    }
}

/// The connection of a request whose response's head was read, or wasn't, as `result` says.
fn opened(mut connection: Connection, inbox: Inbox, result: Result<MessageHead, ClientError>, outgoing: &Outgoing<'_>) -> Result<Opened, Failure> {
    match result {
        Ok(message) if outgoing.is_unmet(message.head.status) => {
            connection.close();
            Err(Failure::Unmet)
        }
        Ok(MessageHead { head, framing, stays_open, max_trailers }) => {
            Ok(Opened { connection, inbox, head, framing, keeps: outgoing.keeps_alive && stays_open, max_trailers })
        }
        Err(error) => {
            connection.close();
            // A timeout is no sign of a closed connection: the server may be acting on the request.
            if !connection.answered && matches!(error, ClientError::Io(_)) {
                Err(Failure::Unanswered(error))
            } else {
                Err(Failure::Other(error))
            }
        }
    }
}

/// Puts a connection in the pool, closing those that expired, and the oldest of its origin's if there are too many.
fn put_idle(pool: &Mutex<Vec<Idle>>, connection: Connection, max_idle_per_origin: usize, idle_timeout: Duration) {
    let mut dropped = Vec::new();
    match pool.lock() {
        Ok(mut idle) => {
            let mut i = 0;
            while i < idle.len() {
                if idle[i].since.elapsed() >= idle_timeout {
                    dropped.push(idle.remove(i).connection);
                } else {
                    i += 1;
                }
            }
            let same = idle.iter().filter(|entry| entry.connection.origin == connection.origin).count();
            if same >= max_idle_per_origin {
                if let Some(oldest) = idle.iter().position(|entry| entry.connection.origin == connection.origin) {
                    dropped.push(idle.remove(oldest).connection);
                }
            }
            idle.push(Idle { connection, since: Instant::now() });
        }
        Err(_) => dropped.push(connection),
    }
    for mut connection in dropped {
        connection.close();
    }
}

/// The idle connections are closed with the client.
impl Drop for Client {
    fn drop(&mut self) {
        self.close_idle();
    }
}

impl Default for Client {
    fn default() -> Client {
        Client::new()
    }
}

/// Reads a response: interim 1xx heads are skipped, then the head and the body that its framing gives.
pub(crate) fn read_response<S: Source>(source: &mut S, answers_head: bool, config: &ClientConfig) -> Result<Response, ClientError> {
    let mut inbox = Inbox::new();
    read_message(source, &mut inbox, answers_head, config).map(|(response, _)| response)
}

/// Reads a response as `read_response` does, and says whether it leaves the connection open for another request:
/// it is HTTP/1.1, its `Connection` field doesn't list `close`, and its body isn't framed by the connection's end
/// (RFC 9112, 9.3). What is left in `inbox` came after the response.
fn read_message<S: Source>(source: &mut S, inbox: &mut Inbox, answers_head: bool, config: &ClientConfig) -> Result<(Response, bool), ClientError> {
    let MessageHead { head, framing, stays_open, max_trailers } = read_message_head(source, inbox, answers_head, config)?;
    source.set_deadline(Instant::now() + config.body_timeout);
    let (body, trailers) = read_body(source, inbox, framing, config.max_body_bytes, max_trailers)?;
    Ok((Response::from_head(head, framing, body, trailers), stays_open))
}

/// A response's final head, and what it says of the body after it.
pub(crate) struct MessageHead {
    pub(crate) head: ResponseHead,
    pub(crate) framing: Framing,
    /// Whether the response leaves the connection open for another request.
    pub(crate) stays_open: bool,
    /// What the trailers may take of `max_head_bytes`, after the head.
    pub(crate) max_trailers: usize,
}

/// Reads a response's head as `read_message` does, skipping interim ones, and leaves its body in `source` and `inbox`.
fn read_message_head<S: Source>(source: &mut S, inbox: &mut Inbox, answers_head: bool, config: &ClientConfig) -> Result<MessageHead, ClientError> {
    source.set_deadline(Instant::now() + config.head_timeout);
    loop {
        if let Some(message) = take_message_head(inbox, answers_head, config, &mut false)? {
            return Ok(message);
        }
        head_came(read_more(source, inbox), inbox)?;
    }
}

/// `read_message_head`, as a future.
async fn read_message_head_async(
    reactor: &Reactor,
    connection: &mut Connection,
    inbox: &mut Inbox,
    answers_head: bool,
    config: &ClientConfig,
) -> Result<MessageHead, ClientError> {
    connection.set_deadline(Instant::now() + config.head_timeout);
    loop {
        if let Some(message) = take_message_head(inbox, answers_head, config, &mut false)? {
            return Ok(message);
        }
        head_came(connection.read_more_async(reactor, inbox).await, inbox)?;
    }
}

/// Takes the final head from what has come, and the interim ones before it; `None` if it isn't whole yet. `continues` is
/// set if a 100 was among those.
pub(crate) fn take_message_head(inbox: &mut Inbox, answers_head: bool, config: &ClientConfig, continues: &mut bool) -> Result<Option<MessageHead>, ClientError> {
    let mut head_length = 0;
    let head = loop {
        let Some(raw) = take_head(inbox, config.max_head_bytes)? else { return Ok(None) };
        head_length = raw.len();
        let head = match parse_response_head(&raw) {
            Ok(head) => head,
            Err(HeadError::Malformed) => return Err(ClientError::BadResponse("the head is malformed or ambiguous")),
            Err(HeadError::Version) => return Err(ClientError::BadResponse("the response is not HTTP/1.0 or HTTP/1.1")),
            Err(HeadError::Coding) => return Err(ClientError::BadResponse("the transfer coding is not chunked")),
        };
        if head.status == 101 {
            return Err(ClientError::BadResponse("the server switched protocols, which the client didn't ask for"));
        }
        if head.status >= 200 {
            break head;
        }
        *continues |= head.status == 100;
    };
    let framing = framing(&head, answers_head);
    let stays_open = !head.is_http10 && !lists_token(&head.fields, b"connection", b"close") && framing != Framing::UntilClose;
    // The trailers count against the same limit as the head, so that the two together stay within it.
    let max_trailers = config.max_head_bytes.saturating_sub(head_length);
    Ok(Some(MessageHead { head, framing, stays_open, max_trailers }))
}

/// The status line and the header fields, through the empty line, once they have come.
fn take_head(inbox: &mut Inbox, limit: usize) -> Result<Option<Vec<u8>>, ClientError> {
    if let Some(head) = inbox.take_head() {
        if head.len() > limit {
            return Err(ClientError::TooLarge("head"));
        }
        return Ok(Some(head));
    }
    if inbox.len() > limit {
        return Err(ClientError::TooLarge("head"));
    }
    Ok(None)
}

/// What a read for a head means: more of it, or why there will be none.
pub(crate) fn head_came(read: Result<usize, ReadFailure>, inbox: &Inbox) -> Result<(), ClientError> {
    let ended = match read {
        Ok(0) => "",
        Ok(_) => return Ok(()),
        Err(ReadFailure::Cut) => " without close_notify",
        Err(ReadFailure::TimedOut) => return Err(ClientError::TimedOut(Phase::Head)),
        Err(ReadFailure::Failed(reason)) => return Err(ClientError::Io(reason)),
    };
    Err(ClientError::Io(if inbox.len() == 0 {
        format!("the server closed the connection{} before it answered", ended)
    } else {
        format!("the server closed the connection{} inside the response's head", ended)
    }))
}

/// The body, framed as `framing` says, and the trailers of a chunked one, whose field lines may take at most
/// `max_trailers` bytes.
fn read_body<S: Source>(source: &mut S, inbox: &mut Inbox, framing: Framing, limit: usize, max_trailers: usize) -> Result<(Vec<u8>, Vec<Field>), ClientError> {
    let mut body = BodyReader::new(framing, limit, max_trailers);
    loop {
        if let Some(whole) = body.take(inbox)? {
            return Ok(whole);
        }
        body.came(read_more(source, inbox), inbox)?;
    }
}

/// Takes a whole body from what has come.
struct BodyReader {
    framing: Framing,
    limit: usize,
    max_trailers: usize,
    /// For `Chunked`, the chunks so far, and the trailer section.
    body: Vec<u8>,
    section: Vec<u8>,
    /// For `UntilClose`, whether the connection has ended.
    has_ended: bool,
}

impl BodyReader {
    fn new(framing: Framing, limit: usize, max_trailers: usize) -> BodyReader {
        BodyReader { framing, limit, max_trailers, body: Vec::new(), section: Vec::new(), has_ended: false }
    }

    /// The body and its trailers once they have come whole, or `None` if more has to be read.
    fn take(&mut self, inbox: &mut Inbox) -> Result<Option<(Vec<u8>, Vec<Field>)>, ClientError> {
        match self.framing {
            Framing::Empty => Ok(Some((Vec::new(), Vec::new()))),
            Framing::Length(count) => {
                if count > self.limit {
                    return Err(ClientError::TooLarge("body"));
                }
                Ok(inbox.take(count).map(|body| (body, Vec::new())))
            }
            Framing::Chunked => loop {
                match inbox.take_chunk_keeping(&mut self.body, self.limit, &mut self.section, self.max_trailers) {
                    Chunk::Data => {}
                    Chunk::Last => {
                        return match parse_trailers(&self.section) {
                            Ok(trailers) => Ok(Some((std::mem::take(&mut self.body), trailers))),
                            Err(_) => Err(ClientError::BadResponse("the trailers are malformed")),
                        };
                    }
                    Chunk::Bad => return Err(ClientError::BadResponse("a chunk of the body is malformed")),
                    Chunk::TooLarge => return Err(ClientError::TooLarge("body")),
                    Chunk::TrailersTooLarge => return Err(ClientError::TooLarge("trailers")),
                    Chunk::More => return Ok(None),
                }
            },
            Framing::UntilClose => {
                if inbox.len() > self.limit {
                    return Err(ClientError::TooLarge("body"));
                }
                if !self.has_ended {
                    return Ok(None);
                }
                let count = inbox.len();
                Ok(Some((inbox.take(count).unwrap_or_default(), Vec::new())))
            }
        }
    }

    /// What a read for more of the body means: more of it, its end, or why there will be none.
    fn came(&mut self, read: Result<usize, ReadFailure>, inbox: &Inbox) -> Result<(), ClientError> {
        match read {
            Ok(0) if self.framing == Framing::UntilClose => {
                self.has_ended = true;
                Ok(())
            }
            // Over TLS, an end without close_notify could be anyone's, so a body that only the end frames is not known to
            // be whole.
            Ok(0) | Err(ReadFailure::Cut) => Err(match self.framing {
                Framing::Length(count) => ClientError::BodyCut { received: inbox.len(), expected: Some(count) },
                Framing::Chunked => ClientError::BodyCut { received: self.body.len(), expected: None },
                _ => ClientError::BodyCut { received: inbox.len(), expected: None },
            }),
            Ok(_) => Ok(()),
            Err(ReadFailure::TimedOut) => Err(ClientError::TimedOut(Phase::Body)),
            Err(ReadFailure::Failed(reason)) => Err(ClientError::Io(reason)),
        }
    }
}
