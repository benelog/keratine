//! The HTTP/1.1 server: a fixed set of worker threads, each accepting a connection and serving its requests in turn.
//!
//! The parser refuses what two servers could read two ways, since that is how requests are smuggled past a proxy:
//! a `Content-Length` with `Transfer-Encoding`, conflicting lengths, a header name with spaces, and folded lines.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::date::http_date_now;
use crate::wire::{self, Chunk, Inbox};
use crate::{App, Method, Request, Response, Status};

/// Limits and sizes for the server.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Threads that accept and serve connections. A connection holds its thread while it is open.
    pub workers: usize,
    /// The request line and header fields together.
    pub max_head_bytes: usize,
    pub max_body_bytes: usize,
    /// How long the request line and header fields may take to arrive, in all.
    /// A connection holds a worker while they arrive, so this bounds how long a client that stalls or sends a byte at a time can keep one.
    pub head_timeout: Duration,
    /// How long the body may take to arrive, in all.
    pub body_timeout: Duration,
    /// How long a write of the response may wait for the client.
    pub write_timeout: Duration,
    /// How long a kept-alive connection may wait for its next request, before its head_timeout starts.
    pub idle_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> ServerConfig {
        ServerConfig {
            workers: 32,
            max_head_bytes: 16 * 1024,
            max_body_bytes: 10 * 1024 * 1024,
            head_timeout: Duration::from_secs(10),
            body_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(10),
        }
    }
}

struct Shared {
    app: App,
    listener: TcpListener,
    stopping: AtomicBool,
}

/// A running server. `join` waits for it, and `stop` ends it.
pub struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

pub(crate) fn start(app: App, address: &str) -> io::Result<Server> {
    let listener = TcpListener::bind(address)?;
    let local = listener.local_addr()?;
    let count = app.server_config().workers.max(1);
    let shared = Arc::new(Shared { app, listener, stopping: AtomicBool::new(false) });
    let mut workers = Vec::with_capacity(count);
    for _ in 0..count {
        let mine = shared.clone();
        workers.push(thread::spawn(move || accept_loop(&mine)));
    }
    Ok(Server { address: local, shared, workers })
}

impl Server {
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits until the server stops, which for most programs is forever.
    pub fn join(self) {
        for worker in self.workers {
            let _ = worker.join();
        }
    }

    /// Stops accepting, lets each open connection finish its request, and waits for the workers.
    pub fn stop(self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        // A worker blocked in accept wakes only for a connection, so make one apiece.
        let mut wake = self.address;
        if wake.ip().is_unspecified() {
            wake = SocketAddr::from(([127, 0, 0, 1], wake.port()));
        }
        for _ in 0..self.workers.len() {
            let _ = TcpStream::connect(wake);
        }
        self.join();
    }
}

fn accept_loop(shared: &Shared) {
    while !shared.stopping.load(Ordering::SeqCst) {
        match shared.listener.accept() {
            Ok((stream, peer)) => {
                if shared.stopping.load(Ordering::SeqCst) {
                    return;
                }
                serve_connection(shared, stream, peer);
            }
            Err(error) => {
                eprintln!("keratine: accept failed: {}", error);
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

enum Failure {
    /// Answer with this status, then close.
    Answer(Status),
    /// The connection broke; close it without a word.
    Closed,
    /// The request's deadline passed. A request that had begun gets a 408; an idle connection is just closed.
    TimedOut,
}

struct Head {
    method: Method,
    target: String,
    is_http10: bool,
    headers: Vec<(String, String)>,
    keep_alive: bool,
    content_length: Option<usize>,
    is_chunked: bool,
    expects_continue: bool,
}

fn serve_connection(shared: &Shared, mut stream: TcpStream, peer: SocketAddr) {
    let config = shared.app.server_config();
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(config.write_timeout));
    let mut inbox = Inbox::new();
    let mut is_first = true;
    loop {
        let is_idle = !is_first && inbox.len() == 0;
        let wait = if is_idle { config.idle_timeout + config.head_timeout } else { config.head_timeout };
        is_first = false;

        let raw_head = match read_head(&mut stream, &mut inbox, config.max_head_bytes, Instant::now() + wait) {
            Ok(Some(raw_head)) => raw_head,
            Ok(None) => return,
            Err(failure) => return refuse(&mut stream, failure),
        };
        let head = match parse_head(&raw_head) {
            Ok(head) => head,
            Err(failure) => return refuse(&mut stream, failure),
        };
        let deadline = Instant::now() + config.body_timeout;
        let body = match read_body(&mut stream, &mut inbox, &head, config.max_body_bytes, deadline) {
            Ok(body) => body,
            Err(failure) => return refuse(&mut stream, failure),
        };

        let keep_alive = head.keep_alive && !shared.stopping.load(Ordering::SeqCst);
        let mut request = Request::new(head.method, &head.target).with_body(body);
        for (name, value) in &head.headers {
            request.headers_mut().add(name, value);
        }
        request.set_remote_addr(peer.to_string());
        let response = shared.app.handle(request);
        let head_only = head.method == Method::Head;
        if write_response(&mut stream, response, head_only, keep_alive, head.is_http10).is_err() || !keep_alive {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    }
}

fn refuse(stream: &mut TcpStream, failure: Failure) {
    let status = match failure {
        Failure::Answer(status) => Some(status),
        Failure::TimedOut => Some(Status::REQUEST_TIMEOUT),
        Failure::Closed => None,
    };
    if let Some(status) = status {
        let response = Response::text(status.reason()).with_status(status);
        let _ = write_response(stream, response, false, false, false);
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// Reads more bytes into `inbox`, waiting no later than `deadline`; `Closed` if the peer has gone.
fn read_more(stream: &mut TcpStream, inbox: &mut Inbox, deadline: Instant) -> Result<usize, Failure> {
    let mut chunk = [0u8; 8192];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(Failure::TimedOut);
        }
        // A zero timeout would mean no timeout at all.
        let left = (deadline - now).max(Duration::from_millis(1));
        if stream.set_read_timeout(Some(left)).is_err() {
            return Err(Failure::Closed);
        }
        match stream.read(&mut chunk) {
            Ok(count) => {
                inbox.extend(&chunk[..count]);
                return Ok(count);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::TimedOut => continue,
            Err(_) => return Err(Failure::Closed),
        }
    }
}

/// The request line and the header fields, through the blank line. `None` if the peer closed between requests.
fn read_head(stream: &mut TcpStream, inbox: &mut Inbox, limit: usize, deadline: Instant) -> Result<Option<Vec<u8>>, Failure> {
    loop {
        inbox.skip_blank_lines();
        if let Some(head) = inbox.take_head() {
            return Ok(Some(head));
        }
        if inbox.len() > limit {
            return Err(Failure::Answer(Status::REQUEST_HEADER_FIELDS_TOO_LARGE));
        }
        match read_more(stream, inbox, deadline) {
            Ok(0) | Err(Failure::TimedOut) if inbox.len() == 0 => return Ok(None),
            Ok(0) => return Err(Failure::Closed),
            Ok(_) => {}
            Err(failure) => return Err(failure),
        }
    }
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn has_token(value: &str, token: &str) -> bool {
    value.split(',').any(|part| part.trim().eq_ignore_ascii_case(token))
}

fn parse_head(raw: &[u8]) -> Result<Head, Failure> {
    let bad = Failure::Answer(Status::BAD_REQUEST);
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text,
        Err(_) => return Err(bad),
    };
    let mut lines = text.split("\r\n");
    let request_line = match lines.next() {
        Some(line) => line,
        None => return Err(bad),
    };
    let parts: Vec<&str> = request_line.split(' ').collect();
    if parts.len() != 3 {
        return Err(bad);
    }
    let is_http10 = match parts[2] {
        "HTTP/1.1" => false,
        "HTTP/1.0" => true,
        other if other.starts_with("HTTP/") => return Err(Failure::Answer(Status::HTTP_VERSION_NOT_SUPPORTED)),
        _ => return Err(bad),
    };
    let method = match Method::parse(parts[0]) {
        Some(method) => method,
        None => return Err(Failure::Answer(Status::NOT_IMPLEMENTED)),
    };
    let target = origin_form(parts[1]).ok_or(Failure::Answer(Status::BAD_REQUEST))?;

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(Failure::Answer(Status::BAD_REQUEST));
        }
        let colon = match line.find(':') {
            Some(colon) => colon,
            None => return Err(Failure::Answer(Status::BAD_REQUEST)),
        };
        let name = &line[..colon];
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(Failure::Answer(Status::BAD_REQUEST));
        }
        let value = line[colon + 1..].trim_matches(|c| c == ' ' || c == '\t');
        headers.push((name.to_string(), value.to_string()));
    }

    let mut content_length: Option<usize> = None;
    let mut transfer_encoding: Option<String> = None;
    let mut connection = String::new();
    let mut has_host = false;
    let mut expects_continue = false;
    for (name, value) in &headers {
        if name.eq_ignore_ascii_case("Content-Length") {
            if value.is_empty() || value.len() > 18 || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Failure::Answer(Status::BAD_REQUEST));
            }
            let length = match value.parse::<usize>() {
                Ok(length) => length,
                Err(_) => return Err(Failure::Answer(Status::BAD_REQUEST)),
            };
            if content_length.is_some() && content_length != Some(length) {
                return Err(Failure::Answer(Status::BAD_REQUEST));
            }
            content_length = Some(length);
        } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
            if transfer_encoding.is_some() {
                return Err(Failure::Answer(Status::BAD_REQUEST));
            }
            transfer_encoding = Some(value.clone());
        } else if name.eq_ignore_ascii_case("Connection") {
            connection.push_str(value);
            connection.push(',');
        } else if name.eq_ignore_ascii_case("Host") {
            has_host = true;
        } else if name.eq_ignore_ascii_case("Expect") {
            expects_continue = value.eq_ignore_ascii_case("100-continue");
        }
    }
    if !is_http10 && !has_host {
        return Err(Failure::Answer(Status::BAD_REQUEST));
    }
    let is_chunked = match &transfer_encoding {
        None => false,
        Some(_) if content_length.is_some() || is_http10 => return Err(Failure::Answer(Status::BAD_REQUEST)),
        Some(coding) if coding.eq_ignore_ascii_case("chunked") => true,
        Some(_) => return Err(Failure::Answer(Status::NOT_IMPLEMENTED)),
    };
    let keep_alive = if is_http10 { has_token(&connection, "keep-alive") } else { !has_token(&connection, "close") };
    Ok(Head { method, target, is_http10, headers, keep_alive, content_length, is_chunked, expects_continue })
}

/// The path and query of a request target: an origin form as it is, and an absolute form without its scheme and host.
fn origin_form(target: &str) -> Option<String> {
    if target.starts_with('/') {
        return Some(target.to_string());
    }
    for scheme in ["http://", "https://"] {
        if target.len() > scheme.len() && target[..scheme.len()].eq_ignore_ascii_case(scheme) {
            let rest = &target[scheme.len()..];
            return match rest.find('/') {
                Some(at) => Some(rest[at..].to_string()),
                None => Some("/".to_string()),
            };
        }
    }
    None
}

fn read_body(stream: &mut TcpStream, inbox: &mut Inbox, head: &Head, limit: usize, deadline: Instant) -> Result<Vec<u8>, Failure> {
    let has_body = head.is_chunked || head.content_length.unwrap_or(0) > 0;
    if has_body && head.expects_continue && inbox.len() == 0 {
        if stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return Err(Failure::Closed);
        }
    }
    if head.is_chunked {
        return read_chunked(stream, inbox, limit, deadline);
    }
    let length = head.content_length.unwrap_or(0);
    if length > limit {
        return Err(Failure::Answer(Status::PAYLOAD_TOO_LARGE));
    }
    loop {
        if let Some(body) = inbox.take(length) {
            return Ok(body);
        }
        if read_more(stream, inbox, deadline)? == 0 {
            return Err(Failure::Closed);
        }
    }
}

/// A chunked body (RFC 9112, 7.1). Chunk extensions and trailer fields are read and dropped.
fn read_chunked(stream: &mut TcpStream, inbox: &mut Inbox, limit: usize, deadline: Instant) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    loop {
        match inbox.take_chunk(&mut body, limit) {
            Chunk::Data => {}
            Chunk::Last => return Ok(body),
            Chunk::Bad => return Err(Failure::Answer(Status::BAD_REQUEST)),
            Chunk::TooLarge => return Err(Failure::Answer(Status::PAYLOAD_TOO_LARGE)),
            Chunk::More => {
                if read_more(stream, inbox, deadline)? == 0 {
                    return Err(Failure::Closed);
                }
            }
        }
    }
}

fn write_response(stream: &mut TcpStream, mut response: Response, head_only: bool, keep_alive: bool, is_http10: bool) -> io::Result<()> {
    let status = response.status();
    let body = response.take_body();
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(response.headers().iter().count() + 4);
    lines.push(format!("HTTP/1.1 {} {}", status.code(), status.reason()).into_bytes());
    for (name, value) in response.headers().iter() {
        let is_ours = name.eq_ignore_ascii_case("Content-Length")
            || name.eq_ignore_ascii_case("Transfer-Encoding")
            || name.eq_ignore_ascii_case("Connection")
            || name.eq_ignore_ascii_case("Date");
        if is_ours || name.is_empty() || !name.bytes().all(is_token_byte) {
            continue;
        }
        let mut line = Vec::with_capacity(name.len() + 2 + value.len());
        line.extend_from_slice(name.as_bytes());
        line.extend_from_slice(b": ");
        line.extend_from_slice(value.as_bytes());
        lines.push(line);
    }
    lines.push(format!("Date: {}", http_date_now()).into_bytes());
    if !status.forbids_body() {
        lines.push(format!("Content-Length: {}", body.len()).into_bytes());
    }
    if !keep_alive {
        lines.push(b"Connection: close".to_vec());
    } else if is_http10 {
        lines.push(b"Connection: keep-alive".to_vec());
    }
    // A line with a CR, an LF or a NUL in it is left out, so no value can add a header of its own.
    let mut out = wire::head_bytes(&lines);
    if !head_only && !status.forbids_body() {
        out.extend_from_slice(&body);
    }
    stream.write_all(&out)?;
    stream.flush()
}
