//! HTTP/2 over one connection that the threads of a client share, with `kera_h2` for the protocol.
//!
//! `kera_h2::Connection` takes bytes and gives bytes, so the connection's state and its socket sit together behind
//! one `Mutex`, and every thread that sends a request writes its frames under that lock, in the order HPACK encoded
//! them. Reading needs no thread of its own: a thread that waits for its stream takes the reader's turn if no other
//! thread has it, waits for bytes on a second handle of the socket without holding the lock, so that other threads
//! can send meanwhile, and then reads them under the lock, which hands each stream its frames. That read never waits:
//! the socket is non-blocking while it runs, so it takes what has come and stops, and over TLS part of a record stays
//! in `kera_tls` until the rest has come, rather than being waited for under the lock. Every waiting thread
//! is woken after each read and looks at its own stream; when the reader's own response is whole, it gives the turn
//! to another. This needs no `Arc<dyn T>`: the shared value is one concrete type.
//!
//! This is dialect code, checked by its tests; what the server's bytes mean is `kera_h2`'s, whose frame parser is
//! proved.

use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use kera_h2::{ErrorCode, Field, H2Error};

use crate::client::{Connection, Failure, Origin, ReadFailure, Request, Response};
use crate::response_head::Framing;
use crate::{ClientConfig, ClientError, Phase};

/// How many milliseconds a waiting thread sleeps at most before it looks again, for what changes without a read,
/// such as a stream that another thread released. A number, since a `Duration` constant would need `const_eval`.
const LOOK_AGAIN_MS: u64 = 50;

/// How many reads of 16 KiB one turn under the lock takes at most, so that a fast server doesn't keep the writers out.
const READS_AT_ONCE: usize = 16;

/// One HTTP/2 connection, which the requests of several threads share.
pub(crate) struct H2Connection {
    pub(crate) origin: Origin,
    shared: Mutex<Shared>,
    changed: Condvar,
    /// A second handle on the socket, on which the reader waits for bytes without holding the lock.
    peeker: TcpStream,
}

struct Shared {
    h2: kera_h2::Connection,
    connection: Connection,
    /// A thread has the reader's turn.
    reading: bool,
    /// Why the connection can't be used any more: its end, an error of the socket, or a connection error.
    failure: Option<ClientError>,
    /// When the last stream was released, for the pool's idle timeout.
    idle_since: Instant,
    /// How long the rest of a TLS record may take, once part of it has come.
    read_timeout: Duration,
    /// Since when part of a TLS record has waited for the rest.
    mid_record_since: Option<Instant>,
}

impl Shared {
    /// Writes what the protocol has to send. A failure ends the connection.
    fn flush(&mut self) -> Result<(), ClientError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if !self.h2.has_output() {
            return Ok(());
        }
        let output = self.h2.take_output();
        if let Err(error) = self.connection.write_all(&output) {
            let failure = if self.connection.socket().timed_out {
                ClientError::TimedOut(Phase::Write)
            } else {
                ClientError::Io(format!("cannot send on the HTTP/2 connection: {}", error))
            };
            self.failure = Some(failure.clone());
            return Err(failure);
        }
        Ok(())
    }

    /// Reads what has come, without waiting for more, and hands it to the protocol, which hands each stream its
    /// frames. The socket is non-blocking meanwhile, so the lock is held only while bytes that have come are taken.
    fn read_once(&mut self) {
        if let Err(error) = self.connection.set_nonblocking(true) {
            self.failure = Some(ClientError::Io(format!("cannot read the HTTP/2 connection: {}", error)));
            return;
        }
        let mut buffer = [0u8; 16384];
        let mut failure = None;
        for _ in 0..READS_AT_ONCE {
            match self.connection.read_ready(&mut buffer) {
                Ok(None) => break,
                Ok(Some(0)) => {
                    failure = Some(ClientError::Io("the server closed the HTTP/2 connection".to_string()));
                    break;
                }
                Ok(Some(count)) => {
                    let count = count.min(buffer.len());
                    if let Err(error) = self.h2.receive(&buffer[..count]) {
                        failure = Some(ClientError::Http2(error));
                        break;
                    }
                }
                Err(ReadFailure::Cut) => {
                    failure = Some(ClientError::Io("the HTTP/2 connection ended without close_notify".to_string()));
                    break;
                }
                Err(ReadFailure::TimedOut) => {
                    failure = Some(ClientError::Io("a read of the HTTP/2 connection timed out".to_string()));
                    break;
                }
                Err(ReadFailure::Failed(reason)) => {
                    failure = Some(ClientError::Io(reason));
                    break;
                }
            }
        }
        if let Err(error) = self.connection.set_nonblocking(false) {
            failure = failure.or(Some(ClientError::Io(format!("cannot write the HTTP/2 connection: {}", error))));
        }
        // What the protocol answers, and the GOAWAY that a connection error queued, go out if they can; a socket that
        // ended or failed is not written to.
        if failure.is_none() || matches!(failure, Some(ClientError::Http2(_))) {
            let _ = self.flush();
        }
        if failure.is_some() {
            self.failure = failure;
        }
        self.mid_record_since = match (self.connection.is_mid_record(), self.mid_record_since) {
            (false, _) => None,
            (true, Some(since)) => Some(since),
            (true, None) => Some(Instant::now()),
        };
    }

    /// Fails the connection if part of a TLS record has waited for the rest longer than `read_timeout`.
    fn check_stall(&mut self) {
        if let Some(since) = self.mid_record_since {
            if self.failure.is_none() && since.elapsed() >= self.read_timeout {
                self.failure = Some(ClientError::Io("a TLS record of the HTTP/2 connection stopped halfway".to_string()));
            }
        }
    }
}

/// What a stream's failure means for the request: `Refused` may go again on another connection; `Unanswered` may if
/// the request is idempotent; any other may not.
fn stream_failure(error: H2Error, answered: bool) -> Failure {
    match error {
        H2Error::Refused => Failure::Refused(ClientError::Http2(H2Error::Refused)),
        H2Error::Closed => Failure::Refused(ClientError::Http2(H2Error::Closed)),
        H2Error::Malformed(reason) => Failure::Other(ClientError::BadResponse(reason)),
        error if !answered => Failure::Unanswered(ClientError::Http2(error)),
        error => Failure::Other(ClientError::Http2(error)),
    }
}

fn connection_failure(error: ClientError, answered: bool) -> Failure {
    match error {
        ClientError::Io(_) | ClientError::Http2(_) if !answered => Failure::Unanswered(error),
        error => Failure::Other(error),
    }
}

impl H2Connection {
    /// Starts HTTP/2 over a connection whose TLS handshake chose `h2`: sends the preface and this side's SETTINGS.
    pub(crate) fn start(mut connection: Connection, config: &ClientConfig) -> Result<Arc<H2Connection>, ClientError> {
        let peeker = connection
            .socket()
            .tcp
            .try_clone()
            .map_err(|error| ClientError::Io(format!("cannot share the socket: {}", error)))?;
        connection.prepare_for_reuse();
        let h2_config = kera_h2::Config {
            max_header_list_size: config.max_head_bytes.min(u32::MAX as usize) as u32,
            ..kera_h2::Config::default()
        };
        let origin = connection.origin.clone();
        let mut shared = Shared {
            h2: kera_h2::Connection::new(h2_config),
            connection,
            reading: false,
            failure: None,
            idle_since: Instant::now(),
            read_timeout: config.head_timeout,
            mid_record_since: None,
        };
        shared.flush()?;
        Ok(Arc::new(H2Connection { origin, shared: Mutex::new(shared), changed: Condvar::new(), peeker }))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Shared>, ClientError> {
        self.shared.lock().map_err(|_| ClientError::Io("the HTTP/2 connection's lock was poisoned".to_string()))
    }

    /// Whether bytes, or the socket's end, have come within `timeout`.
    fn wait_readable(&self, timeout: Duration) -> bool {
        if self.peeker.set_read_timeout(Some(timeout.max(Duration::from_millis(1)))).is_err() {
            return true;
        }
        let mut byte = [0u8; 1];
        match self.peeker.peek(&mut byte) {
            Ok(_) => true,
            Err(error) => !matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted),
        }
    }

    /// Waits until `ready` holds, reading for every thread while it waits if no other thread is, until `deadline`.
    fn wait<'a, F>(&'a self, mut shared: MutexGuard<'a, Shared>, deadline: Instant, phase: Phase, mut ready: F) -> Result<MutexGuard<'a, Shared>, ClientError>
    where
        F: FnMut(&mut Shared) -> bool,
    {
        loop {
            if ready(&mut shared) {
                return Ok(shared);
            }
            shared.check_stall();
            if let Some(failure) = &shared.failure {
                return Err(failure.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(ClientError::TimedOut(phase));
            }
            let pause = (deadline - now).min(Duration::from_millis(LOOK_AGAIN_MS));
            if shared.reading {
                shared = match self.changed.wait_timeout(shared, pause) {
                    Ok((guard, _)) => guard,
                    Err(_) => return Err(ClientError::Io("the HTTP/2 connection's lock was poisoned".to_string())),
                };
                continue;
            }
            shared.reading = true;
            let buffered = shared.connection.buffered() > 0;
            drop(shared);
            let readable = buffered || self.wait_readable(pause);
            shared = self.lock()?;
            if readable {
                shared.read_once();
            }
            shared.reading = false;
            self.changed.notify_all();
        }
    }

    /// Reads whatever has come while the connection was idle, such as a GOAWAY, and says whether a new request may
    /// use it: it hasn't failed or gone away, and it hasn't been idle longer than `idle_timeout`.
    pub(crate) fn is_usable(&self, idle_timeout: Duration) -> bool {
        let Ok(mut shared) = self.lock() else { return false };
        // The read takes only what has come, so it doesn't wait; a thread with the reader's turn reads for itself.
        if !shared.reading && shared.failure.is_none() {
            shared.read_once();
        }
        shared.check_stall();
        let idle = shared.h2.active_streams() == 0;
        shared.failure.is_none() && shared.h2.is_open() && !(idle && shared.idle_since.elapsed() >= idle_timeout)
    }

    /// Whether the connection has failed, gone away or idled past `idle_timeout`, as far as can be seen without
    /// waiting: one whose lock another thread holds is in use, and hasn't ended. Reads nothing, for the pool's sweep.
    pub(crate) fn has_ended(&self, idle_timeout: Duration) -> bool {
        match self.shared.try_lock() {
            Ok(shared) => {
                let idle = shared.h2.active_streams() == 0 && !shared.reading;
                shared.failure.is_some() || !shared.h2.is_open() || (idle && shared.idle_since.elapsed() >= idle_timeout)
            }
            Err(_) => false,
        }
    }

    /// Whether no request is using the connection.
    pub(crate) fn is_idle(&self) -> bool {
        match self.lock() {
            Ok(shared) => shared.h2.active_streams() == 0 && !shared.reading,
            Err(_) => true,
        }
    }

    /// Sends GOAWAY and close_notify, and ends the TCP stream.
    pub(crate) fn close(&self) {
        if let Ok(mut shared) = self.lock() {
            shared.h2.close();
            let _ = shared.flush();
            shared.connection.close();
            if shared.failure.is_none() {
                shared.failure = Some(ClientError::Io("the client closed the HTTP/2 connection".to_string()));
            }
        }
        let _ = self.peeker.shutdown(Shutdown::Both);
        self.changed.notify_all();
    }

    /// Sends `request` on a new stream and reads its whole response.
    pub(crate) fn send(&self, request: &Request, config: &ClientConfig) -> Result<Response, Failure> {
        let fields = request.h2_fields(&config.user_agent).map_err(Failure::Other)?;
        let shared = self.lock().map_err(Failure::Other)?;
        let shared = self
            .wait(shared, Instant::now() + config.head_timeout, Phase::Head, |shared| shared.h2.can_open_stream() || !shared.h2.is_open())
            .map_err(|error| connection_failure(error, false))?;
        let mut shared = shared;
        let id = match shared.h2.open_stream(&fields, request.body.is_empty()) {
            Ok(id) => id,
            Err(H2Error::Request(reason)) => return Err(Failure::Other(ClientError::Request(reason.to_string()))),
            Err(error) => return Err(stream_failure(error, false)),
        };
        let result = self.exchange(shared, id, request, config);
        let mut shared = match self.lock() {
            Ok(shared) => shared,
            Err(error) => return Err(Failure::Other(error)),
        };
        match &result {
            Ok(_) => shared.h2.release(id),
            Err(_) => shared.h2.reset(id, ErrorCode::CANCEL),
        }
        let _ = shared.flush();
        if shared.h2.active_streams() == 0 {
            shared.idle_since = Instant::now();
        }
        drop(shared);
        self.changed.notify_all();
        result
    }

    /// Sends the request's body on stream `id` as the windows allow, then reads the response.
    fn exchange<'a>(&'a self, mut shared: MutexGuard<'a, Shared>, id: u32, request: &Request, config: &ClientConfig) -> Result<Response, Failure> {
        shared.flush().map_err(|error| connection_failure(error, false))?;
        let body = &request.body;
        let mut sent = 0;
        while sent < body.len() {
            match shared.h2.send_data(id, &body[sent..], true) {
                Ok(count) => sent += count,
                // A failed stream gives its error when it is polled below.
                Err(_) => break,
            }
            shared.flush().map_err(|error| connection_failure(error, false))?;
            if sent == body.len() {
                break;
            }
            shared = self
                .wait(shared, Instant::now() + config.write_timeout, Phase::Write, |shared| {
                    shared.h2.send_window(id).map(|window| window > 0).unwrap_or(true) || shared.h2.has_progress(id)
                })
                .map_err(|error| connection_failure(error, false))?;
            // A server may answer before it has the whole body, as with 413; its answer is read then.
            if shared.h2.send_window(id).map(|window| window == 0).unwrap_or(true) {
                break;
            }
        }
        let mut deadline = Instant::now() + config.head_timeout;
        let mut phase = Phase::Head;
        let mut head = None;
        let mut data: Vec<u8> = Vec::new();
        let mut trailers: Vec<Field> = Vec::new();
        loop {
            match shared.h2.poll(id) {
                Ok(progress) => {
                    if let Some(new_head) = progress.head {
                        head = Some(new_head);
                        deadline = Instant::now() + config.body_timeout;
                        phase = Phase::Body;
                    }
                    if data.len() + progress.data.len() > config.max_body_bytes {
                        return Err(Failure::Other(ClientError::TooLarge("body")));
                    }
                    data.extend_from_slice(&progress.data);
                    // The data that was taken gives the windows back.
                    shared.flush().map_err(|error| connection_failure(error, head.is_some()))?;
                    if progress.ended {
                        trailers = progress.trailers;
                        break;
                    }
                }
                Err(error) => return Err(stream_failure(error, head.is_some())),
            }
            shared = self
                .wait(shared, deadline, phase, |shared| shared.h2.has_progress(id))
                .map_err(|error| connection_failure(error, head.is_some()))?;
        }
        let Some(head) = head else {
            return Err(Failure::Other(ClientError::BadResponse("the stream ended without a response")));
        };
        // HPACK has held each field list to `max_head_bytes`; the head and the trailers together are held to it too, as
        // over HTTP/1.1.
        if list_size(&head.fields).saturating_add(list_size(&trailers)) > config.max_head_bytes {
            return Err(Failure::Other(ClientError::TooLarge("trailers")));
        }
        let bodiless = request.method == "HEAD" || head.status == 204 || head.status == 304;
        let framing = if bodiless { Framing::Empty } else { Framing::Length(data.len()) };
        Ok(Response::from_h2(head.status, head.fields, framing, data, trailers))
    }
}

/// The size of a field list as RFC 9113 (6.5.2) counts it for `SETTINGS_MAX_HEADER_LIST_SIZE`: each field's name and
/// value, and 32 more.
fn list_size(fields: &[Field]) -> usize {
    let mut size: usize = 0;
    for field in fields {
        size = size.saturating_add(field.name.len()).saturating_add(field.value.len()).saturating_add(32);
    }
    size
}

/// The field list of `request` for HTTP/2: the pseudo-fields, then the request's own fields in lower case, without
/// those of HTTP/1.1's connections.
pub(crate) fn request_fields(request: &Request, user_agent: &str) -> Result<Vec<Field>, ClientError> {
    // The same checks as for HTTP/1.1, so a request is refused or sent alike over both.
    request.head_bytes(user_agent, true)?;
    let url = request.url();
    let mut authority = url.authority();
    for (name, value) in request.headers() {
        if name.eq_ignore_ascii_case("host") {
            authority = value.trim().to_string();
        }
    }
    let mut fields = vec![
        Field::new(":method", request.method()),
        Field::new(":scheme", if url.is_https { "https" } else { "http" }),
        Field::new(":authority", &authority),
        Field::new(":path", &url.target),
    ];
    let mut has_agent = false;
    for (name, value) in request.headers() {
        let lower = name.to_ascii_lowercase();
        let value = value.trim();
        if lower == "host" || kera_h2::is_connection_specific(lower.as_bytes()) {
            continue;
        }
        if lower == "te" && !value.eq_ignore_ascii_case("trailers") {
            continue;
        }
        has_agent = has_agent || lower == "user-agent";
        fields.push(Field::new(&lower, value));
    }
    if !has_agent && !user_agent.is_empty() {
        fields.push(Field::new("user-agent", user_agent));
    }
    if request.sends_length() {
        fields.push(Field::new("content-length", &request.body.len().to_string()));
    }
    Ok(fields)
}
