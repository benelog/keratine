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

use kera_h2::{Field, H2Error};

use crate::client::{Connection, Failure, Origin, ReadFailure, Request, Response};
use crate::response_head::Framing;
use crate::streaming::StreamingResponse;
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
    /// When the last stream that a caller held was released, for the pool's idle timeout. It counts only while no
    /// stream is held, so opening one doesn't touch it.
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

    /// Whether the windows let more of a body go on stream `id`.
    fn may_send(&self, id: u32) -> bool {
        self.h2.send_window(id).map(|window| window > 0).unwrap_or(true)
    }

    /// Puts as much of `unsent`, a request's body from `sent` on, on stream `id` as the windows allow, and empties it
    /// once all of it has gone.
    fn send_rest(&mut self, id: u32, unsent: &mut Vec<u8>, sent: &mut usize) {
        match self.h2.send_data(id, &unsent[*sent..], true) {
            Ok(count) => *sent += count,
            // A failed stream gives its error when it is polled.
            Err(_) => *sent = unsent.len(),
        }
        if *sent == unsent.len() {
            *unsent = Vec::new();
            *sent = 0;
        }
    }

    /// Whether stream `id` has something for its caller although the connection just failed to send: a server may
    /// answer before it has the whole body, as with 413, and close, and its answer is worth more than the failed write.
    fn came_despite(&mut self, id: u32) -> bool {
        if !self.h2.has_progress(id) {
            self.read_once();
        }
        self.h2.has_progress(id)
    }

    /// Fails the connection if part of a TLS record has waited for the rest longer than `read_timeout`.
    fn check_stall(&mut self) {
        if let Some(since) = self.mid_record_since {
            if self.failure.is_none() && since.elapsed() >= self.read_timeout {
                self.failure = Some(ClientError::Io("a TLS record of the HTTP/2 connection stopped halfway".to_string()));
            }
        }
    }

    /// Whether no caller holds a stream of the connection. A stream is held from `open_stream` until it is released,
    /// whatever its state, so one that has closed in the protocol, by its end or the server's reset, is held until its
    /// caller has taken what came; `active_streams`, which counts only open streams, is for the server's limit.
    fn holds_no_stream(&self) -> bool {
        self.h2.held_streams() == 0
    }

    /// Whether the connection has held no stream for `idle_timeout`.
    fn idled_out(&self, idle_timeout: Duration) -> bool {
        self.holds_no_stream() && self.idle_since.elapsed() >= idle_timeout
    }

    /// Releases stream `id`, and marks the time if it was the last that a caller held.
    fn release(&mut self, id: u32) {
        self.h2.release(id);
        if self.holds_no_stream() {
            self.idle_since = Instant::now();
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
    /// use it: it hasn't failed or gone away, and it hasn't held no stream for longer than `idle_timeout`.
    pub(crate) fn is_usable(&self, idle_timeout: Duration) -> bool {
        let Ok(mut shared) = self.lock() else { return false };
        // The read takes only what has come, so it doesn't wait; a thread with the reader's turn reads for itself.
        if !shared.reading && shared.failure.is_none() {
            shared.read_once();
        }
        shared.check_stall();
        shared.failure.is_none() && shared.h2.is_open() && !shared.idled_out(idle_timeout)
    }

    /// Whether the connection has failed, gone away or held no stream for `idle_timeout`, as far as can be seen without
    /// waiting: one whose lock another thread holds is in use, and hasn't ended. Reads nothing, for the pool's sweep.
    pub(crate) fn has_ended(&self, idle_timeout: Duration) -> bool {
        match self.shared.try_lock() {
            Ok(shared) => shared.failure.is_some() || !shared.h2.is_open() || (!shared.reading && shared.idled_out(idle_timeout)),
            Err(_) => false,
        }
    }

    /// Whether no request is using the connection: no caller holds a stream of it, and no thread is reading it.
    pub(crate) fn is_idle(&self) -> bool {
        match self.lock() {
            Ok(shared) => shared.holds_no_stream() && !shared.reading,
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
        match self.send_on_stream(request, config, false)? {
            Exchanged::Whole(response) => Ok(response),
            // Not reached: only a streamed exchange gives its head alone.
            Exchanged::Streamed(unattached) => {
                self.end_stream(unattached.id, unattached.data.len());
                Err(Failure::Other(ClientError::Io("the response wasn't read whole".to_string())))
            }
        }
    }

    /// Sends `request` on a new stream and returns once the response's head has come, with a body that reads the
    /// stream as it comes, sending what is left of the request's body, and holds the stream until it ends or is dropped.
    pub(crate) fn open(this: &Arc<H2Connection>, request: &Request, config: &ClientConfig) -> Result<StreamingResponse, Failure> {
        match this.send_on_stream(request, config, true)? {
            Exchanged::Whole(response) => Ok(StreamingResponse::whole(response)),
            Exchanged::Streamed(body) => {
                let (response, body) = body.attach(this.clone(), config);
                Ok(StreamingResponse::over_http2(response, body))
            }
        }
    }

    fn send_on_stream(&self, request: &Request, config: &ClientConfig, streaming: bool) -> Result<Exchanged, Failure> {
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
        let result = self.exchange(shared, id, request, config, streaming);
        // A streamed body keeps its stream until it ends; any other is done with it.
        if !matches!(result, Ok(Exchanged::Streamed(_))) {
            self.end_stream(id, 0);
        }
        result
    }

    /// Gives back `held` bytes of the stream's data that were taken and not given back, and releases the stream,
    /// resetting it with `CANCEL` if it hasn't closed; the connection goes on.
    fn end_stream(&self, id: u32, held: usize) {
        let Ok(mut shared) = self.lock() else { return };
        if held > 0 {
            shared.h2.consume(id, held);
        }
        shared.release(id);
        let _ = shared.flush();
        drop(shared);
        self.changed.notify_all();
    }

    /// Sends the request's body on stream `id` as the windows allow and takes the response as it comes, which may be
    /// before the body has gone (RFC 9113, 8.1): all of it, or with `streaming` its head, and what came of the body with
    /// it, which the windows aren't given back yet, and what is left of the request's body for the reader to send.
    ///
    /// The response's data is taken, and its windows given back, while the body is still being sent, or a server that
    /// answers as it reads would wait for the client while the client waits for it. A response that ends first ends the
    /// exchange, and the rest of the body isn't sent.
    fn exchange<'a>(&'a self, mut shared: MutexGuard<'a, Shared>, id: u32, request: &Request, config: &ClientConfig, streaming: bool) -> Result<Exchanged, Failure> {
        let body = &request.body;
        let mut sent = 0;
        let mut sending = !body.is_empty();
        // While the body is being sent, only sending more of it puts the deadline off, so a response that drips doesn't.
        let mut deadline = Instant::now() + if sending { config.write_timeout } else { config.head_timeout };
        let mut head = None;
        let mut data: Vec<u8> = Vec::new();
        let mut trailers: Vec<Field> = Vec::new();
        let mut ended = false;
        loop {
            let polled = if streaming { shared.h2.poll_held(id) } else { shared.h2.poll(id) };
            match polled {
                Ok(progress) => {
                    if let Some(new_head) = progress.head {
                        head = Some(new_head);
                        if !sending {
                            deadline = Instant::now() + config.body_timeout;
                        }
                    }
                    if !streaming && data.len() + progress.data.len() > config.max_body_bytes {
                        return Err(Failure::Other(ClientError::TooLarge("body")));
                    }
                    data.extend_from_slice(&progress.data);
                    // A stream that has ended is released here, so what it held goes back to the connection's window.
                    if streaming && progress.ended {
                        shared.h2.consume(id, data.len());
                    }
                    // The response is whole, so nothing that has become of the connection takes it back.
                    if progress.ended {
                        trailers = progress.trailers;
                        ended = true;
                        break;
                    }
                    // A streamed body is read as it comes, so its head is enough; data before a head is malformed, so
                    // `data` is all held when the stream is kept.
                    if streaming && head.is_some() {
                        break;
                    }
                }
                Err(error) => return Err(stream_failure(error, head.is_some())),
            }
            let mut moved = false;
            if sending {
                match shared.h2.send_data(id, &body[sent..], true) {
                    Ok(count) => {
                        sent += count;
                        moved = count > 0;
                        sending = sent < body.len();
                    }
                    // A failed stream gives its error when it is polled above.
                    Err(_) => sending = false,
                }
            }
            // The body that the windows took, and what the data that was taken gives back to them.
            if let Err(error) = shared.flush() {
                if shared.came_despite(id) {
                    sending = false;
                    continue;
                }
                return Err(connection_failure(error, head.is_some()));
            }
            if moved {
                deadline = Instant::now()
                    + if sending {
                        config.write_timeout
                    } else if head.is_some() {
                        config.body_timeout
                    } else {
                        config.head_timeout
                    };
            }
            let phase = if sending {
                Phase::Write
            } else if head.is_some() {
                Phase::Body
            } else {
                Phase::Head
            };
            shared = self
                .wait(shared, deadline, phase, |shared| shared.h2.has_progress(id) || sending && shared.may_send(id))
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
        if !ended {
            let unsent = if sending { body[sent..].to_vec() } else { Vec::new() };
            return Ok(Exchanged::Streamed(Unattached { id, head, bodiless, data, unsent }));
        }
        let framing = if bodiless { Framing::Empty } else { Framing::Length(data.len()) };
        Ok(Exchanged::Whole(Response::from_h2(head.status, head.fields, framing, data, trailers)))
    }
}

/// What `exchange` read.
enum Exchanged {
    /// A whole response, whose stream is done with.
    Whole(Response),
    /// A head, with the stream still open for the rest of the body.
    Streamed(Unattached),
}

/// A streamed response's stream before it has a handle on its connection: its head, the data that came with it, which
/// the windows haven't been given back, and what is left to send of the request's body.
struct Unattached {
    id: u32,
    head: kera_h2::Head,
    bodiless: bool,
    data: Vec<u8>,
    unsent: Vec<u8>,
}

impl Unattached {
    /// The response's head, and its body as a reader of the stream.
    fn attach(self, connection: Arc<H2Connection>, config: &ClientConfig) -> (Response, H2Body) {
        let Unattached { id, head, bodiless, data, unsent } = self;
        let head_size = list_size(&head.fields);
        // The stream frames the body; a `content-length` that it carries says how long the body is to be, which
        // `kera_h2` holds the DATA to.
        let framing = if bodiless {
            Framing::Empty
        } else {
            match content_length(&head.fields) {
                Some(length) => Framing::Length(length),
                None => Framing::UntilClose,
            }
        };
        let held = data.len();
        let response = Response::from_h2(head.status, head.fields, framing, Vec::new(), Vec::new());
        let body = H2Body {
            connection,
            id,
            data,
            at: 0,
            held,
            unsent,
            sent: 0,
            open: true,
            ended: false,
            trailers: Vec::new(),
            head_size,
            max_head_bytes: config.max_head_bytes,
            body_timeout: config.body_timeout,
            failure: None,
        };
        (response, body)
    }
}

/// The value of `content-length`, which `kera_h2` has checked is a number if it is there.
fn content_length(fields: &[Field]) -> Option<usize> {
    let field = fields.iter().find(|field| field.name == b"content-length")?;
    std::str::from_utf8(&field.value).ok()?.parse::<usize>().ok()
}

/// How many bytes the caller reads of a streamed body before they are given back to the windows, rather than at each
/// read, which would take the connection's lock each time. `kera_h2` sends WINDOW_UPDATE once half a window has come
/// back.
const GIVE_BACK_AT: usize = 32 * 1024;

/// The body of a response over HTTP/2, read from its stream as it comes. What came and the caller hasn't read holds
/// the stream's window, so a caller that reads slowly holds the server there. If the head came before the request's body
/// had gone, the reads send the rest of it. The stream is released once the body ends, and reset with `CANCEL` if the
/// body is dropped before then.
pub(crate) struct H2Body {
    connection: Arc<H2Connection>,
    id: u32,
    /// What came of the body and the caller hasn't read, from `at`.
    data: Vec<u8>,
    at: usize,
    /// Bytes taken from the stream and not given back to the windows: what the caller has read since the last give
    /// back, and what it hasn't read.
    held: usize,
    /// What was left of the request's body when the response's head came, sent from `sent` as the caller reads; empty
    /// once it has gone.
    unsent: Vec<u8>,
    sent: usize,
    /// The stream hasn't been released.
    open: bool,
    /// The stream has ended; what is left is in `data`.
    ended: bool,
    trailers: Vec<Field>,
    head_size: usize,
    max_head_bytes: usize,
    body_timeout: Duration,
    failure: Option<ClientError>,
}

impl H2Body {
    /// Reads what came of the body into `buffer`, or waits, at most `body_timeout`, for more; 0 once it has ended.
    pub(crate) fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ClientError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let left = self.data.len() - self.at;
            if left > 0 {
                let count = left.min(buffer.len());
                buffer[..count].copy_from_slice(&self.data[self.at..self.at + count]);
                self.at += count;
                if self.open && self.held - (self.data.len() - self.at) >= GIVE_BACK_AT {
                    self.give_back();
                }
                return Ok(count);
            }
            if self.ended {
                return Ok(0);
            }
            self.fetch()?;
        }
    }

    /// Whether the body has ended and the caller has read all of it.
    pub(crate) fn is_ended(&self) -> bool {
        self.ended && self.at == self.data.len()
    }

    /// The trailers, once the body has ended; empty before then, and once taken.
    pub(crate) fn take_trailers(&mut self) -> Vec<Field> {
        std::mem::take(&mut self.trailers)
    }

    /// Gives back to the windows what the caller has read, so that the server may send as much more.
    fn give_back(&mut self) {
        let used = self.held - (self.data.len() - self.at);
        let Ok(mut shared) = self.connection.lock() else { return };
        shared.h2.consume(self.id, used);
        self.held -= used;
        let _ = shared.flush();
    }

    /// Waits for more of the body, with what the caller has read given back first, and takes it, sending what is left
    /// of the request's body meanwhile, as the windows allow.
    fn fetch(&mut self) -> Result<(), ClientError> {
        let id = self.id;
        let mut shared = match self.connection.lock() {
            Ok(shared) => shared,
            Err(error) => return Err(self.fail(error)),
        };
        shared.h2.consume(id, self.held);
        self.held = 0;
        let _ = shared.flush();
        loop {
            let sending = !self.unsent.is_empty();
            let waited = self.connection.wait(shared, Instant::now() + self.body_timeout, Phase::Body, |shared| {
                shared.h2.has_progress(id) || sending && shared.may_send(id)
            });
            shared = match waited {
                Ok(shared) => shared,
                Err(error) => return Err(self.fail(error)),
            };
            let progress = match shared.h2.poll_held(id) {
                Ok(progress) => progress,
                Err(error) => {
                    drop(shared);
                    return Err(self.fail(stream_failure(error, true).into_error()));
                }
            };
            self.data = progress.data;
            self.at = 0;
            self.held = self.data.len();
            if progress.ended {
                self.ended = true;
                self.trailers = progress.trailers;
                // What is left is the caller's, so the stream gives back what it held and goes.
                shared.h2.consume(id, self.held);
                self.held = 0;
                shared.release(id);
                self.open = false;
                self.unsent = Vec::new();
            } else if sending {
                // Sent also when data came, or a server that never stops sending would keep the body from going.
                shared.send_rest(id, &mut self.unsent, &mut self.sent);
            }
            // A failure is kept in the connection, and the next wait gives it once the stream has nothing more.
            let _ = shared.flush();
            if self.ended || !self.data.is_empty() {
                break;
            }
        }
        drop(shared);
        self.connection.changed.notify_all();
        if self.ended {
            self.close_if_alone();
            if self.head_size.saturating_add(list_size(&self.trailers)) > self.max_head_bytes {
                return Err(self.fail(ClientError::TooLarge("trailers")));
            }
        }
        Ok(())
    }

    /// Ends the body with `error`, releasing the stream if it is held, and gives the error.
    fn fail(&mut self, error: ClientError) -> ClientError {
        self.failure = Some(error.clone());
        self.data = Vec::new();
        self.at = 0;
        self.unsent = Vec::new();
        if self.open {
            self.open = false;
            self.connection.end_stream(self.id, self.held);
            self.held = 0;
            self.close_if_alone();
        }
        error
    }

    /// Closes the connection if no pool and no other request holds it: the client kept no connections, or has gone.
    fn close_if_alone(&self) {
        if Arc::strong_count(&self.connection) == 1 {
            self.connection.close();
        }
    }
}

/// A body dropped before its end resets its stream with `CANCEL`.
impl Drop for H2Body {
    fn drop(&mut self) {
        if self.open {
            self.open = false;
            self.connection.end_stream(self.id, self.held);
            self.close_if_alone();
        }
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
