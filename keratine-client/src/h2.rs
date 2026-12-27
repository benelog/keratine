//! HTTP/2 over one connection that the threads and the futures of a client share, with `kera_h2` for the protocol.
//!
//! `kera_h2::Connection` takes bytes and gives bytes, so the connection's state and its socket sit together behind
//! one `Mutex`, and everyone who sends a request puts its frames into the connection's outbox under that lock, in the
//! order HPACK encoded them. The lock is never held while anyone waits for the server: what the socket has no room for
//! stays in the outbox, and a read takes what has come and stops, with part of a TLS record kept until the rest comes.
//! So a future may take the lock where it is polled.
//!
//! **Threads take turns.** One that waits for its stream takes the reader's turn if no other thread has it, waits for
//! bytes without the lock, and then reads them under it, which hands each stream its frames. One that left bytes in the
//! outbox takes the writer's turn, and writes them, waiting, without the lock.
//!
//! **Futures take none.** One that waits is in `Shared::sleepers`, with its waker and what it waits for, and also waits
//! for the socket by itself, unless a thread has the turn for that. The first to be polled after bytes came reads them
//! for all, and wakes those whose streams they concern. So a future that is dropped, or that its owner doesn't poll,
//! holds nobody up, and there is no turn to pass on. A turn ends after `READS_AT_ONCE`, and the future then waits for the
//! socket again, which gives its thread back; one that finds its data read by others never waits, and has a `Budget`.
//!
//! Everyone leaves the lock by `H2Connection::leave`, which wakes the sleepers whom the changes concern, those among
//! them who now have to wait for the socket themselves since a thread gave its turn up.
//!
//! This is dialect code, checked by its tests; what the server's bytes mean is `kera_h2`'s, whose frame parser is
//! proved.

use std::borrow::Cow;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use kera_async::{Budget, Interest, Reactor, Sleep, Stall, Wait};
use kera_h2::{Field, H2Error};

use crate::body::{thread_waker, wait_for_source, woken_or, BodyLength, RequestBody};
use crate::client::{is_expectation, is_unmet, Answered, Failure, Origin, Outgoing, Request, Response};
use crate::connection::{Connection, ReadFailure, Tcp};
use crate::response_head::Framing;
use crate::streaming::StreamingResponse;
use crate::upload::{Hold, REFUSES_FROM};
use crate::{ClientConfig, ClientError, Phase};

/// How many milliseconds a waiting thread sleeps at most before it looks again, for what changes without a read,
/// such as a stream that another thread released. A number, since a `Duration` constant would need `const_eval`.
const LOOK_AGAIN_MS: u64 = 50;

/// How many reads of 16 KiB one turn under the lock takes at most, so that a fast server doesn't keep the writers out.
/// Fewer in this crate's tests, so that they come to a turn's end with bytes left.
const READS_AT_ONCE: usize = if cfg!(test) { 2 } else { 16 };

/// One HTTP/2 connection, which the requests of several threads and futures share.
pub(crate) struct H2Connection {
    pub(crate) origin: Origin,
    shared: Mutex<Shared>,
    /// For the threads that wait without a turn.
    changed: Condvar,
    /// The socket, on which the reader and the writer wait without holding the lock, and each future for itself.
    tcp: Arc<Tcp>,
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
    /// How long the server may take nothing of the outbox.
    write_timeout: Duration,
    /// How long it has taken nothing, if something waits there.
    stuck: Option<Stall>,
    /// The futures that wait.
    sleepers: Vec<Sleeper>,
    /// The last sleeper's number.
    last: u64,
    /// How many threads wait for `changed`.
    waiting_threads: usize,
    /// Something changed that they may wait for.
    has_news: bool,
}

/// What a caller waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitsFor {
    /// A stream that may be opened, or a connection on which none ever may.
    Room,
    /// Something new on the stream, or with `sends` room in the windows for more of its request's body.
    Stream { id: u32, sends: bool },
    /// That the outbox's first `count` bytes have gone, or something new on the stream.
    Sent { id: u32, count: u64 },
}

/// A future that waits.
struct Sleeper {
    key: u64,
    waits_for: WaitsFor,
    /// What of the socket it waits for by itself.
    interest: Option<Interest>,
    waker: Waker,
}

fn covers(interest: Option<Interest>, wanted: Option<Interest>) -> bool {
    wanted.is_none() || interest == wanted || interest == Some(Interest::Either)
}

impl Shared {
    /// Puts what the protocol has to send into the outbox, and sends what the socket has room for. A failure ends the
    /// connection, after a read of what came before it: a server may answer before it has the whole body, as with 413, and
    /// close, and its answer is worth more than the failed write.
    fn flush(&mut self) -> Result<(), ClientError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let queued = if self.h2.has_output() {
            let output = self.h2.take_output();
            self.connection.queue(output)
        } else {
            Ok(())
        };
        let sent = match queued {
            Ok(()) => self.connection.try_send(),
            Err(error) => Err(error),
        };
        match sent {
            Ok(count) => {
                if self.connection.unsent() == 0 {
                    self.stuck = None;
                } else if count > 0 || self.stuck.is_none() {
                    self.stuck = Some(Stall::new(self.write_timeout));
                }
                Ok(())
            }
            Err(error) => {
                let failure = ClientError::Io(format!("cannot send on the HTTP/2 connection: {}", error));
                self.fail_sending(failure.clone());
                Err(failure)
            }
        }
    }

    fn fail_sending(&mut self, failure: ClientError) {
        self.fail(failure);
        self.read_once();
    }

    /// Ends the connection for its callers, unless it had failed already.
    fn fail(&mut self, failure: ClientError) {
        self.has_news = true;
        if self.failure.is_none() {
            self.failure = Some(failure);
        }
    }

    /// Reads what has come, without waiting for more, and hands it to the protocol, which hands each stream its
    /// frames. What TLS has decrypted is all taken, since the socket doesn't tell of that.
    fn read_once(&mut self) {
        self.has_news = true;
        // For TLS records that hold no data; those that do are held to `READS_AT_ONCE`.
        self.connection.renew_budget();
        let mut buffer = [0u8; 16384];
        let mut failure = None;
        let mut reads = 0;
        while reads < READS_AT_ONCE || self.connection.buffered() > 0 {
            reads += 1;
            match self.connection.read_ready(&mut buffer) {
                Ok(None) => break,
                Ok(Some(0)) => {
                    failure = Some(ClientError::Io(String::from("the server closed the HTTP/2 connection")));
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
                    failure = Some(ClientError::Io(String::from("the HTTP/2 connection ended without close_notify")));
                    break;
                }
                Err(ReadFailure::TimedOut) => {
                    failure = Some(ClientError::Io(String::from("a read of the HTTP/2 connection timed out")));
                    break;
                }
                Err(ReadFailure::Failed(reason)) => {
                    failure = Some(ClientError::Io(reason));
                    break;
                }
            }
        }
        // What the protocol answers, and the GOAWAY that a connection error queued, go out if they can; a socket that
        // ended or failed is not written to.
        if self.failure.is_none() && (failure.is_none() || matches!(failure, Some(ClientError::Http2(_)))) {
            let _ = self.flush();
        }
        if let Some(failure) = failure {
            self.fail(failure);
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

    /// Reads what has come, unless a thread does, for a caller that has something else to wait for than the connection.
    fn listen(&mut self) {
        if !self.reading && self.failure.is_none() {
            self.read_once();
        }
        self.check_stall();
    }

    /// Whether what `waits_for` says has come.
    fn has_come(&self, waits_for: WaitsFor) -> bool {
        match waits_for {
            WaitsFor::Room => self.h2.can_open_stream() || !self.h2.is_open(),
            // A connection that has failed takes nothing more, whatever its windows say.
            WaitsFor::Stream { id, sends } => self.h2.has_progress(id) || sends && self.failure.is_none() && self.may_send(id),
            WaitsFor::Sent { id, count } => self.connection.has_sent(count) || self.h2.has_progress(id),
        }
    }

    /// How long the server has taken nothing of the outbox. A thread that writes it counts that by itself.
    fn stalled(&self) -> Option<Stall> {
        self.stuck.filter(|_| !self.connection.is_lent())
    }

    /// When a future that waits looks again though nothing has come: to try whether the server has taken some of the outbox,
    /// which Linux doesn't tell at once, and at the end of `read_timeout` for the rest of a TLS record.
    fn looks_again_at(&self) -> Option<Instant> {
        let read = self.mid_record_since.and_then(|since| since.checked_add(self.read_timeout));
        let write = self.stalled().map(|stall| stall.next_try());
        match (read, write) {
            (Some(read), Some(write)) => Some(read.min(write)),
            (read, write) => read.or(write),
        }
    }

    /// Fails the connection if it has stalled: part of a TLS record has waited for the rest for `read_timeout`, or the
    /// outbox for the server for `write_timeout`, and there is no room for any of it now either.
    fn check_stall(&mut self) {
        if self.failure.is_some() {
            return;
        }
        if self.mid_record_since.is_some_and(|since| since.elapsed() >= self.read_timeout) {
            self.fail(ClientError::Io(String::from("a TLS record of the HTTP/2 connection stopped halfway")));
            return;
        }
        let tried = Instant::now();
        if self.stalled().is_some_and(|stall| stall.is_over(tried)) && self.flush().is_ok() && self.stuck.is_some_and(|stall| stall.is_over(tried)) {
            self.fail(ClientError::TimedOut(Phase::Write));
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
        self.has_news = true;
        self.h2.release(id);
        if self.holds_no_stream() {
            self.idle_since = Instant::now();
        }
    }

    // The futures that wait.

    /// What a future that waits has to wait for at the socket, since no thread does.
    fn interest(&self) -> Option<Interest> {
        let writes = self.connection.unsent() > 0 && !self.connection.is_lent();
        match (!self.reading, writes) {
            (true, true) => Some(Interest::Either),
            (true, false) => Some(Interest::Read),
            (false, true) => Some(Interest::Write),
            (false, false) => None,
        }
    }

    fn add_sleeper(&mut self, waits_for: WaitsFor, interest: Option<Interest>, waker: Waker) -> u64 {
        // 2^64 of them are never reached.
        self.last = self.last.wrapping_add(1);
        self.sleepers.push(Sleeper { key: self.last, waits_for, interest, waker });
        self.last
    }

    /// Gives the sleeper back, to be dropped with no lock held; `None` if it has been woken.
    fn remove_sleeper(&mut self, key: u64) -> Option<Sleeper> {
        let at = self.sleepers.iter().position(|sleeper| sleeper.key == key)?;
        Some(self.sleepers.swap_remove(at))
    }

    /// Takes out the sleepers that have something to do: what they wait for has come, the connection has failed, or they
    /// have to wait for the socket and don't.
    fn take_woken(&mut self) -> Vec<Sleeper> {
        let interest = self.interest();
        let mut woken = Vec::new();
        let mut at = 0;
        while at < self.sleepers.len() {
            let sleeper = &self.sleepers[at];
            if self.failure.is_some() || self.has_come(sleeper.waits_for) || !covers(sleeper.interest, interest) {
                woken.push(self.sleepers.swap_remove(at));
            } else {
                at += 1;
            }
        }
        woken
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

fn poisoned() -> ClientError {
    ClientError::Io(String::from("the HTTP/2 connection's lock was poisoned"))
}

impl H2Connection {
    /// Starts HTTP/2 over a connection whose TLS handshake chose `h2`: sends the preface and this side's SETTINGS.
    pub(crate) fn start(mut connection: Connection, config: &ClientConfig) -> Result<Arc<H2Connection>, ClientError> {
        connection.prepare_for_reuse();
        let h2_config = kera_h2::Config {
            max_header_list_size: config.max_head_bytes.min(u32::MAX as usize) as u32,
            ..kera_h2::Config::default()
        };
        let origin = connection.origin.clone();
        let tcp = connection.tcp().clone();
        let mut shared = Shared {
            h2: kera_h2::Connection::new(h2_config),
            connection,
            reading: false,
            failure: None,
            idle_since: Instant::now(),
            read_timeout: config.head_timeout,
            mid_record_since: None,
            write_timeout: config.write_timeout,
            stuck: None,
            sleepers: Vec::new(),
            last: 0,
            waiting_threads: 0,
            has_news: false,
        };
        shared.flush()?;
        Ok(Arc::new(H2Connection {
            origin,
            shared: Mutex::new(shared),
            changed: Condvar::new(),
            tcp,
        }))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Shared>, ClientError> {
        self.shared.lock().map_err(|_| poisoned())
    }

    /// Lets the lock go, and then wakes those whom what was done under it concerns.
    fn leave(&self, mut shared: MutexGuard<'_, Shared>) {
        let woken = shared.take_woken();
        let notifies = std::mem::take(&mut shared.has_news) && shared.waiting_threads > 0;
        drop(shared);
        if notifies {
            self.changed.notify_all();
        }
        for sleeper in woken {
            sleeper.waker.wake();
        }
    }

    /// Has the thread sleep until something changes, for `pause` at most, while another has the turn.
    fn sleep<'a>(&'a self, mut shared: MutexGuard<'a, Shared>, pause: Duration) -> Result<MutexGuard<'a, Shared>, ClientError> {
        let woken = shared.take_woken();
        if std::mem::take(&mut shared.has_news) || !woken.is_empty() {
            let notifies = shared.waiting_threads > 0;
            drop(shared);
            if notifies {
                self.changed.notify_all();
            }
            for sleeper in woken {
                sleeper.waker.wake();
            }
            return self.lock();
        }
        shared.waiting_threads += 1;
        match self.changed.wait_timeout(shared, pause) {
            Ok((mut shared, _)) => {
                shared.waiting_threads -= 1;
                Ok(shared)
            }
            Err(_) => Err(poisoned()),
        }
    }

    /// Has the thread write what the socket had no room for, waiting without the lock, or wait for the thread that does.
    /// It returns once the outbox is empty or the connection has failed.
    fn write_rest<'a>(&'a self, mut shared: MutexGuard<'a, Shared>) -> Result<MutexGuard<'a, Shared>, ClientError> {
        loop {
            if shared.failure.is_some() {
                return Ok(shared);
            }
            if shared.connection.is_lent() {
                shared = self.sleep(shared, Duration::from_millis(LOOK_AGAIN_MS))?;
                continue;
            }
            if shared.connection.unsent() == 0 {
                return Ok(shared);
            }
            let lent = shared.connection.lend();
            self.leave(shared);
            let written = self.tcp.write_waiting(&lent, &mut 0);
            shared = self.lock()?;
            shared.connection.take_back();
            shared.stuck = None;
            shared.has_news = true;
            match written {
                // What others have put there meanwhile.
                Ok(()) => drop(shared.flush()),
                Err(error) => {
                    let timed_out = matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
                    shared.fail_sending(if timed_out {
                        ClientError::TimedOut(Phase::Write)
                    } else {
                        ClientError::Io(format!("cannot send on the HTTP/2 connection: {}", error))
                    });
                }
            }
        }
    }

    /// Has the thread wait until what `waits_for` says has come, reading for everyone while it waits if no other thread
    /// is, until `deadline`.
    fn wait<'a>(&'a self, mut shared: MutexGuard<'a, Shared>, deadline: Instant, phase: Phase, waits_for: WaitsFor) -> Result<MutexGuard<'a, Shared>, ClientError> {
        loop {
            if shared.has_come(waits_for) {
                return Ok(shared);
            }
            shared.check_stall();
            let failure = match &shared.failure {
                Some(failure) => Some(failure.clone()),
                None if Instant::now() >= deadline => Some(ClientError::TimedOut(phase)),
                None => None,
            };
            if let Some(failure) = failure {
                self.leave(shared);
                return Err(failure);
            }
            if shared.connection.unsent() > 0 && !shared.connection.is_lent() {
                shared = self.write_rest(shared)?;
                continue;
            }
            let pause = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(LOOK_AGAIN_MS));
            if shared.reading {
                shared = self.sleep(shared, pause)?;
                continue;
            }
            shared.reading = true;
            let buffered = shared.connection.buffered() > 0;
            self.leave(shared);
            let readable = buffered || self.tcp.wait_readable(pause);
            shared = self.lock()?;
            if readable {
                shared.read_once();
            }
            // Given up only once the lock goes, so the futures that count on this thread hear nothing of it if it goes on.
            shared.reading = false;
            shared.has_news = true;
        }
    }

    /// Has a future wait as `wait` has a thread, and gives whether it did: what others have read is there without a wait.
    fn changes<'a>(&'a self, reactor: &'a Reactor, deadline: Option<Instant>, phase: Phase, waits_for: WaitsFor) -> Changes<'a> {
        Changes { connection: self, reactor, deadline, phase, waits_for, key: None, socket: None, sleep: None, has_waited: false, has_paused: false }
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
        let is_usable = shared.failure.is_none() && shared.h2.is_open() && !shared.idled_out(idle_timeout);
        self.leave(shared);
        is_usable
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

    #[cfg(test)]
    pub(crate) fn sleepers(&self) -> usize {
        self.lock().unwrap().sleepers.len()
    }

    /// Sends GOAWAY and close_notify, as far as the socket has room, and ends the TCP stream.
    pub(crate) fn close(&self) {
        if let Ok(mut shared) = self.lock() {
            shared.h2.close();
            let _ = shared.flush();
            shared.connection.close();
            shared.fail(ClientError::Io(String::from("the client closed the HTTP/2 connection")));
            self.leave(shared);
        }
    }

    /// Sends `request` on a new stream and reads its whole response.
    pub(crate) fn send(&self, outgoing: &mut Outgoing<'_>, config: &ClientConfig) -> Result<Response, Failure> {
        match self.send_on_stream(outgoing, config, false)? {
            Exchanged::Whole(response) => Ok(response),
            // Not reached: only a streamed exchange gives its head alone.
            Exchanged::Streamed(unattached) => {
                self.end_stream(unattached.id, unattached.data.len());
                Err(Failure::Other(ClientError::Io(String::from("the response wasn't read whole"))))
            }
        }
    }

    /// Sends `request` on a new stream and returns once the response's head has come, with a body that reads the
    /// stream as it comes, sending what is left of the request's body, and holds the stream until it ends or is dropped.
    pub(crate) fn open(this: &Arc<H2Connection>, outgoing: &mut Outgoing<'_>, config: &ClientConfig) -> Result<StreamingResponse, Failure> {
        match this.send_on_stream(outgoing, config, true)? {
            Exchanged::Whole(response) => Ok(StreamingResponse::whole(response)),
            Exchanged::Streamed(body) => {
                let (response, body) = body.attach(this.clone(), config);
                Ok(StreamingResponse::over_http2(response, body))
            }
        }
    }

    fn send_on_stream(&self, outgoing: &mut Outgoing<'_>, config: &ClientConfig, streaming: bool) -> Result<Exchanged, Failure> {
        let fields = outgoing.request.h2_fields(&config.user_agent, outgoing.length(), outgoing.expects).map_err(Failure::Other)?;
        let waker = thread_waker();
        let shared = self.lock().map_err(Failure::Other)?;
        let mut shared = self
            .wait(shared, Instant::now() + config.head_timeout, Phase::Head, WaitsFor::Room)
            .map_err(|error| connection_failure(error, false))?;
        let opened = open_stream(&mut shared, &fields, outgoing);
        self.leave(shared);
        let stream = OpenStream { connection: self, id: opened? };
        let mut exchange = Exchange::new(stream.id, outgoing, config, streaming);
        loop {
            let mut shared = self.lock().map_err(Failure::Other)?;
            let turn = exchange.turn(&mut shared);
            if !matches!(turn, Ok(false)) {
                self.leave(shared);
                turn?;
                return exchange.finish(stream);
            }
            // The deadline that comes with what was sent counts from when it has gone.
            shared = self.write_rest(shared).map_err(Failure::Other)?;
            exchange.has_gone();
            if exchange.is_hungry(&shared) {
                self.leave(shared);
                if !exchange.feed(&mut Context::from_waker(&waker))? {
                    wait_for_source();
                }
                continue;
            }
            match self.wait(shared, exchange.waits_until(), exchange.phase(), exchange.waits_for()) {
                Ok(shared) => self.leave(shared),
                // The body goes now; if the connection has failed too, the next turn says so.
                Err(_) if exchange.ends_hold() => {}
                Err(error) => return Err(connection_failure(error, exchange.head.is_some())),
            }
        }
    }

    /// Sends `request` on a new stream as a future, and reads its response whole, or with `streaming` its head. Dropped, it
    /// resets the stream with `CANCEL`, and the connection goes on.
    pub(crate) async fn send_async(
        this: &Arc<H2Connection>,
        reactor: &Reactor,
        outgoing: &mut Outgoing<'_>,
        config: &ClientConfig,
        streaming: bool,
    ) -> Result<Answered, Failure> {
        let fields = outgoing.request.h2_fields(&config.user_agent, outgoing.length(), outgoing.expects).map_err(Failure::Other)?;
        let deadline = Instant::now() + config.head_timeout;
        let id = loop {
            // Another may take the room between the wait's end and here, and then this waits again.
            if let Some(opened) = this.try_open(&fields, outgoing).map_err(Failure::Other)? {
                break opened?;
            }
            this.changes(reactor, Some(deadline), Phase::Head, WaitsFor::Room).await.map_err(|error| connection_failure(error, false))?;
        };
        let stream = OpenStream { connection: &**this, id };
        let mut exchange = Exchange::new(id, outgoing, config, streaming);
        loop {
            exchange.body.budget.pause().await;
            let step = this.turn_of(&mut exchange)?;
            let answered = exchange.head.is_some();
            let has_waited = match step {
                Step::Over => break,
                Step::Feed => {
                    if poll_fn(|context: &mut Context<'_>| Poll::Ready(exchange.feed(context))).await? {
                        continue;
                    }
                    // The source has this future's waker, and so has the connection, for an answer that comes meanwhile.
                    let changes = this.changes(reactor, None, exchange.phase(), WaitsFor::Stream { id, sends: false });
                    if let Some(changed) = woken_or(changes).await {
                        changed.map_err(|error| connection_failure(error, answered))?;
                    }
                    true
                }
                Step::Wait => {
                    // Until what was sent has gone, only the outbox's own limit counts.
                    let deadline = if exchange.sent_mark.is_some() { None } else { Some(exchange.waits_until()) };
                    let changes = this.changes(reactor, deadline, exchange.phase(), exchange.waits_for());
                    match changes.await {
                        Ok(has_waited) => has_waited,
                        Err(_) if exchange.ends_hold() => true,
                        Err(error) => return Err(connection_failure(error, answered)),
                    }
                }
            };
            if has_waited {
                exchange.body.budget.renew();
            }
        }
        Ok(match exchange.finish(stream)? {
            Exchanged::Whole(response) => Answered::Whole(response),
            Exchanged::Streamed(body) => {
                let (response, body) = body.attach(this.clone(), config);
                Answered::Streaming(StreamingResponse::over_http2(response, body))
            }
        })
    }

    /// Opens a stream for a request if there is room for one, or if none can be any more, which fails.
    fn try_open(&self, fields: &[Field], outgoing: &Outgoing<'_>) -> Result<Option<Result<u32, Failure>>, ClientError> {
        let mut shared = self.lock()?;
        let opened = if shared.has_come(WaitsFor::Room) { Some(open_stream(&mut shared, fields, outgoing)) } else { None };
        self.leave(shared);
        Ok(opened)
    }

    /// One turn of an exchange that a future makes, and what comes next.
    fn turn_of(&self, exchange: &mut Exchange<'_>) -> Result<Step, Failure> {
        let mut shared = self.lock().map_err(Failure::Other)?;
        let turn = exchange.turn(&mut shared);
        if matches!(turn, Ok(false)) && exchange.sent_mark.is_some_and(|mark| shared.connection.has_sent(mark)) {
            exchange.has_gone();
        }
        let is_hungry = exchange.is_hungry(&shared);
        self.leave(shared);
        Ok(match turn? {
            true => Step::Over,
            false if is_hungry => Step::Feed,
            false => Step::Wait,
        })
    }

    /// Gives back `held` bytes of the stream's data that were taken and not given back, and releases the stream,
    /// resetting it with `CANCEL` if it hasn't closed; the connection goes on. It never waits, since a future may be
    /// dropped by it: a reset that the socket has no room for goes with what is sent next.
    fn end_stream(&self, id: u32, held: usize) {
        let Ok(mut shared) = self.lock() else { return };
        if held > 0 {
            shared.h2.consume(id, held);
        }
        shared.release(id);
        let _ = shared.flush();
        self.leave(shared);
    }
}

/// What a future's exchange does next.
enum Step {
    Over,
    /// The source is asked for more of the body.
    Feed,
    Wait,
}

fn open_stream(shared: &mut Shared, fields: &[Field], outgoing: &Outgoing<'_>) -> Result<u32, Failure> {
    // A body that is made ends its stream itself, one of no bytes too.
    match shared.h2.open_stream(fields, outgoing.made.is_none() && outgoing.request.body.is_empty()) {
        Ok(id) => Ok(id),
        Err(H2Error::Request(reason)) => Err(Failure::Other(ClientError::Request(reason.to_string()))),
        Err(error) => Err(stream_failure(error, false)),
    }
}

/// A stream that is released, and reset with `CANCEL` if it hasn't closed, once this is dropped, whether its exchange is
/// over, has failed or was given up.
struct OpenStream<'a> {
    connection: &'a H2Connection,
    id: u32,
}

impl Drop for OpenStream<'_> {
    fn drop(&mut self) {
        self.connection.end_stream(self.id, 0);
    }
}

/// A future's wait for something to change on the connection, as `H2Connection::wait` is a thread's.
struct Changes<'a> {
    connection: &'a H2Connection,
    reactor: &'a Reactor,
    /// `None` leaves only the connection's own limits.
    deadline: Option<Instant>,
    phase: Phase,
    waits_for: WaitsFor,
    /// Its number among the sleepers.
    key: Option<u64>,
    /// Its own wait for the socket.
    socket: Option<(Interest, Wait<'a>)>,
    /// Ends the wait at the time that it holds.
    sleep: Option<(Instant, Sleep)>,
    /// It has begun to wait, so what wakes it may be the socket.
    has_waited: bool,
    /// It has given its thread back.
    has_paused: bool,
}

/// What a look at the connection gives to a future that waits.
enum Look {
    Done(Result<(), ClientError>),
    /// It is among the sleepers now, and waits for the socket too as `interest` says, until `until`.
    Sleeps { interest: Option<Interest>, until: Option<Instant> },
}

impl Changes<'_> {
    /// Reads and sends what can be, unless a thread does, and goes among the sleepers if that brought nothing.
    fn look(&mut self, waker: Waker) -> Look {
        let mut shared = match self.connection.lock() {
            Ok(shared) => shared,
            Err(error) => return Look::Done(Err(error)),
        };
        let was = self.key.take().and_then(|key| shared.remove_sleeper(key));
        if self.has_waited {
            let _ = shared.flush();
        }
        if !shared.reading && shared.failure.is_none() && (self.has_waited || shared.connection.buffered() > 0) {
            shared.read_once();
        }
        let look = if shared.has_come(self.waits_for) {
            Look::Done(Ok(()))
        } else {
            shared.check_stall();
            match (&shared.failure, self.deadline) {
                (Some(failure), _) => Look::Done(Err(failure.clone())),
                (None, Some(deadline)) if Instant::now() >= deadline => Look::Done(Err(ClientError::TimedOut(self.phase))),
                (None, deadline) => {
                    let interest = shared.interest();
                    self.key = Some(shared.add_sleeper(self.waits_for, interest, waker));
                    let until = match (deadline, shared.looks_again_at()) {
                        (Some(deadline), Some(again)) => Some(deadline.min(again)),
                        (deadline, again) => deadline.or(again),
                    };
                    Look::Sleeps { interest, until }
                }
            }
        };
        self.connection.leave(shared);
        self.has_waited = true;
        // With the lock gone, since the last of a waker may be the last of the task that it wakes.
        drop(was);
        look
    }

    fn leave(&mut self) {
        let Some(key) = self.key.take() else { return };
        let Ok(mut shared) = self.connection.lock() else { return };
        let was = shared.remove_sleeper(key);
        self.connection.leave(shared);
        drop(was);
    }
}

impl Changes<'_> {
    /// Polls its wait for the socket, if there is one: whether that is over, and with it gone then.
    fn has_heard(&mut self, context: &mut Context<'_>) -> Result<bool, ClientError> {
        let Some((_, wait)) = &mut self.socket else { return Ok(false) };
        match Pin::new(wait).poll(context) {
            Poll::Pending => Ok(false),
            Poll::Ready(waited) => {
                self.socket = None;
                waited.map(|_| true).map_err(|error| cannot_wait(&error))
            }
        }
    }
}

impl Future for Changes<'_> {
    type Output = Result<bool, ClientError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<bool, ClientError>> {
        // The wait that woke it is over before the look, or it would be found over after that, for a second look.
        self.has_heard(context)?;
        loop {
            let (interest, until) = match self.look(context.waker().clone()) {
                Look::Done(result) => return Poll::Ready(result.map(|()| self.has_paused)),
                Look::Sleeps { interest, until } => (interest, until),
            };
            // The socket tells of what came or went since the look, as it does of what comes later, and whoever takes that
            // first wakes this one, which is among the sleepers.
            if self.socket.as_ref().map(|(interest, _)| *interest) != interest {
                self.socket = None;
                if let Some(interest) = interest {
                    match self.connection.tcp.wait(self.reactor, interest) {
                        Ok(wait) => self.socket = Some((interest, wait)),
                        Err(error) => return Poll::Ready(Err(cannot_wait(&error))),
                    }
                }
            }
            if self.has_heard(context)? {
                continue;
            }
            if self.sleep.as_ref().map(|(at, _)| *at) != until {
                self.sleep = until.map(|at| (at, self.reactor.sleep_until(at)));
            }
            if let Some((_, sleep)) = &mut self.sleep {
                if Pin::new(sleep).poll(context).is_ready() {
                    self.sleep = None;
                    continue;
                }
            }
            self.has_paused = true;
            return Poll::Pending;
        }
    }
}

fn cannot_wait(error: &std::io::Error) -> ClientError {
    ClientError::Io(format!("cannot wait for the HTTP/2 connection: {}", error))
}

impl Drop for Changes<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}

/// A request's body on its stream: what is here of it and hasn't gone, and whether there is more to come from its source,
/// which whoever has this has beside it.
struct Sending<'a> {
    /// What is here, from `at`: all of a body that was in memory, or the piece that a source gave last.
    bytes: Cow<'a, [u8]>,
    at: usize,
    /// The body ends with `bytes`.
    is_last: bool,
    /// Nothing more goes: the body has gone whole, or the rest of it isn't wanted.
    is_done: bool,
    /// What a source gave a future without a wait.
    budget: Budget,
}

impl<'a> Sending<'a> {
    fn new(outgoing: &Outgoing<'a>) -> Sending<'a> {
        let is_made = outgoing.made.is_some();
        // The stream was opened with its end if there is no body.
        let is_done = !is_made && outgoing.request.body.is_empty();
        let bytes: &'a [u8] = if is_made { &[] } else { &outgoing.request.body };
        Sending { bytes: Cow::Borrowed(bytes), at: 0, is_last: !is_made, is_done, budget: Budget::new() }
    }

    /// What is left of it, for a body that outlives the request.
    fn into_rest(self) -> Sending<'static> {
        let Sending { bytes, at, is_last, is_done, budget } = self;
        let rest = if is_done { Vec::new() } else { bytes[at..].to_vec() };
        Sending { bytes: Cow::Owned(rest), at: 0, is_last, is_done, budget }
    }

    /// Whether all that is here has gone, and there is more to come.
    fn is_empty_handed(&self) -> bool {
        !self.is_done && !self.is_last && self.at == self.bytes.len()
    }

    /// Whether the source is to be asked now: what it gave has gone to the socket, which `sent_mark` says, the windows have room
    /// for more, and the server has said nothing that is to be looked at first.
    fn is_hungry(&self, shared: &Shared, id: u32, sent_mark: Option<u64>) -> bool {
        self.is_empty_handed() && sent_mark.is_none() && shared.failure.is_none() && shared.may_send(id) && !shared.h2.has_progress(id)
    }

    /// Asks the source for more, with no lock held, since that is the program's code. It gives whether there is any.
    fn feed(&mut self, source: &mut Option<RequestBody>, context: &mut Context<'_>) -> Result<bool, ClientError> {
        // Not reached: a body that has more to come has its source.
        let Some(source) = source else { return Err(ClientError::RequestBody(String::from("its source has gone"))) };
        let made = match source.make(context) {
            Poll::Pending => return Ok(false),
            Poll::Ready(made) => made?,
        };
        self.budget.spend(made.bytes.len());
        (self.bytes, self.at, self.is_last) = (Cow::Owned(made.bytes), 0, made.is_last);
        Ok(true)
    }

    /// Puts what is here on stream `id`, as far as the windows allow, and says whether any of it went.
    fn give(&mut self, shared: &mut Shared, id: u32) -> bool {
        if self.is_done || self.is_empty_handed() {
            return false;
        }
        match shared.h2.send_data(id, &self.bytes[self.at..], self.is_last) {
            Ok(count) => {
                self.at += count;
                let is_gone = self.at == self.bytes.len();
                if is_gone {
                    self.bytes = Cow::Borrowed(&[]);
                    self.at = 0;
                    self.is_done = self.is_last;
                }
                count > 0 || is_gone
            }
            // A failed stream gives its error when it is polled.
            Err(_) => {
                self.is_done = true;
                false
            }
        }
    }
}

/// A request on its stream, from when it is opened until its response has come, or its head if it is streamed: what a thread
/// and a future do between two waits.
///
/// The request's body goes as the windows allow, and the response is taken as it comes, which may be before the body has gone
/// (RFC 9113, 8.1). The response's data is taken, and its windows given back, while the body is still being sent, or a
/// server that answers as it reads would wait for the client while the client waits for it. A response that ends first ends
/// the exchange, and the rest of the body isn't sent.
struct Exchange<'a> {
    id: u32,
    request: &'a Request,
    config: &'a ClientConfig,
    streaming: bool,
    body: Sending<'a>,
    /// The request asks for a 100, and until that comes, or another answer, or its time is over, the body is held back.
    expects: bool,
    hold: Hold,
    /// What makes the body, if it is made as it is sent.
    source: &'a mut Option<RequestBody>,
    /// How much the outbox has to have sent before the deadline of what comes next begins.
    sent_mark: Option<u64>,
    /// While the body is being sent, only sending more of it puts the deadline off, so a response that drips doesn't.
    deadline: Instant,
    head: Option<kera_h2::Head>,
    data: Vec<u8>,
    trailers: Vec<Field>,
    ended: bool,
}

impl<'a> Exchange<'a> {
    fn new(id: u32, outgoing: &'a mut Outgoing<'_>, config: &'a ClientConfig, streaming: bool) -> Exchange<'a> {
        let body = Sending::new(outgoing);
        let deadline = Instant::now() + if body.is_done { config.head_timeout } else { config.write_timeout };
        Exchange {
            id,
            request: outgoing.request,
            config,
            streaming,
            body,
            expects: outgoing.expects,
            hold: outgoing.hold(config),
            source: &mut outgoing.made,
            sent_mark: None,
            deadline,
            head: None,
            data: Vec::new(),
            trailers: Vec::new(),
            ended: false,
        }
    }

    /// Takes what has come and sends what may go: whether the exchange is over.
    fn turn(&mut self, shared: &mut Shared) -> Result<bool, Failure> {
        loop {
            if self.take(shared)? {
                return Ok(true);
            }
            self.ends_hold();
            let is_held = self.hold.is_on();
            let moved = !is_held && self.body.give(shared, self.id);
            // The body that the windows took, and what the data that was taken gives back to them.
            if let Err(error) = shared.flush() {
                // The answer to a request whose rest couldn't be sent, if one came.
                if shared.h2.has_progress(self.id) {
                    self.body.is_done = true;
                    continue;
                }
                return Err(connection_failure(error, self.head.is_some()));
            }
            // The head that a held body waits behind is in the outbox now, and its time runs from when that has gone.
            if moved || is_held && self.hold.until().is_none() && self.sent_mark.is_none() {
                self.sent_mark = Some(shared.connection.queued());
            }
            if !is_held && self.body.is_empty_handed() {
                // Before the source is asked, since the windows may let a body be made for long, with no wait in which the
                // server would be heard that refuses it.
                shared.listen();
            }
            return Ok(false);
        }
    }

    /// Takes what has come of the response: whether that is all that the exchange is for.
    fn take(&mut self, shared: &mut Shared) -> Result<bool, Failure> {
        let polled = if self.streaming { shared.h2.poll_held(self.id) } else { shared.h2.poll(self.id) };
        let progress = polled.map_err(|error| stream_failure(error, self.head.is_some()))?;
        if progress.continues || progress.head.is_some() {
            self.release_body();
        }
        if let Some(head) = progress.head {
            if is_unmet(self.expects, head.status, self.source) {
                return Err(Failure::Unmet);
            }
            // The server won't have the rest, as over HTTP/1.1.
            if (self.expects || self.source.is_some()) && head.status >= REFUSES_FROM {
                self.body.is_done = true;
            }
            self.head = Some(head);
            if self.body.is_done {
                self.deadline = Instant::now() + self.config.body_timeout;
            }
        }
        if !self.streaming && self.data.len() + progress.data.len() > self.config.max_body_bytes {
            return Err(Failure::Other(ClientError::TooLarge("body")));
        }
        self.data.extend_from_slice(&progress.data);
        // A stream that has ended is released with the exchange, so what it held goes back to the connection's window.
        if self.streaming && progress.ended {
            shared.h2.consume(self.id, self.data.len());
        }
        // The response is whole, so nothing that has become of the connection takes it back.
        if progress.ended {
            self.trailers = progress.trailers;
            self.ended = true;
            return Ok(true);
        }
        // A streamed body is read as it comes, so its head is enough; data before a head is malformed, so `data` is all held
        // when the stream is kept.
        Ok(self.streaming && self.head.is_some())
    }

    /// The body may go, so the time for sending it begins, if it was held back.
    fn release_body(&mut self) {
        if self.hold.is_on() {
            self.hold.end();
            self.deadline = Instant::now() + self.config.write_timeout;
        }
    }

    /// Lets the body go if it was held back for as long as it may be, and says whether that was so.
    fn ends_hold(&mut self) -> bool {
        let is_over = self.hold.is_over();
        if is_over {
            self.release_body();
        }
        is_over
    }

    /// When the wait for what `waits_for` says is over.
    fn waits_until(&self) -> Instant {
        self.hold.until().unwrap_or(self.deadline)
    }

    fn is_hungry(&self, shared: &Shared) -> bool {
        !self.hold.is_on() && self.body.is_hungry(shared, self.id, self.sent_mark)
    }

    /// Asks the source for more of the body, and gives whether there is any. The source's own time isn't the server's.
    fn feed(&mut self, context: &mut Context<'_>) -> Result<bool, Failure> {
        let is_fed = self.body.feed(self.source, context).map_err(Failure::Other)?;
        self.deadline = Instant::now() + self.config.write_timeout;
        Ok(is_fed)
    }

    /// What was put on the stream has gone, so the time for what comes next begins.
    fn has_gone(&mut self) {
        if self.sent_mark.take().is_some() {
            self.hold.head_has_gone();
            self.deadline = Instant::now()
                + if !self.body.is_done {
                    self.config.write_timeout
                } else if self.head.is_some() {
                    self.config.body_timeout
                } else {
                    self.config.head_timeout
                };
        }
    }

    fn phase(&self) -> Phase {
        if !self.body.is_done || self.sent_mark.is_some() {
            Phase::Write
        } else if self.head.is_some() {
            Phase::Body
        } else {
            Phase::Head
        }
    }

    fn waits_for(&self) -> WaitsFor {
        match self.sent_mark {
            Some(count) => WaitsFor::Sent { id: self.id, count },
            None => WaitsFor::Stream { id: self.id, sends: !self.body.is_done && !self.hold.is_on() },
        }
    }

    /// What the exchange gives, once `turn` has said that it is over. A streamed body keeps `stream` until it ends; any other
    /// is done with it.
    fn finish(self, stream: OpenStream<'_>) -> Result<Exchanged, Failure> {
        let Exchange { id, request, config, body, source, head, data, trailers, ended, .. } = self;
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
            let source = if body.is_done { None } else { source.take() };
            // The body that this becomes ends the stream from now on.
            std::mem::forget(stream);
            return Ok(Exchanged::Streamed(Unattached { id, head, bodiless, data, sending: body.into_rest(), source }));
        }
        let framing = if bodiless { Framing::Empty } else { Framing::Length(data.len()) };
        Ok(Exchanged::Whole(Response::from_h2(head.status, head.fields, framing, data, trailers)))
    }
}

/// What an exchange read.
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
    sending: Sending<'static>,
    source: Option<RequestBody>,
}

impl Unattached {
    /// The response's head, and its body as a reader of the stream.
    fn attach(self, connection: Arc<H2Connection>, config: &ClientConfig) -> (Response, H2Body) {
        let Unattached { id, head, bodiless, data, sending, source } = self;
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
            sending,
            source,
            sent_mark: None,
            open: true,
            ended: false,
            trailers: Vec::new(),
            head_size,
            max_head_bytes: config.max_head_bytes,
            body_timeout: config.body_timeout,
            failure: None,
            budget: Budget::new(),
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
    /// What was left of the request's body when the response's head came, which goes as the caller reads, and what makes the
    /// rest of it, if something does.
    sending: Sending<'static>,
    source: Option<RequestBody>,
    /// How much the outbox has to have sent before the source is asked again.
    sent_mark: Option<u64>,
    /// The stream hasn't been released.
    open: bool,
    /// The stream has ended; what is left is in `data`.
    ended: bool,
    trailers: Vec<Field>,
    head_size: usize,
    max_head_bytes: usize,
    body_timeout: Duration,
    failure: Option<ClientError>,
    /// What a future has fetched without a wait, since others read the connection too.
    budget: Budget,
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
            if let Some(count) = self.read_held(buffer) {
                return Ok(count);
            }
            self.fetch()?;
        }
    }

    /// `read`, as a future. Dropped while it waits, it has read nothing, and the body stays as it was.
    pub(crate) async fn read_async(&mut self, reactor: &Reactor, buffer: &mut [u8]) -> Result<usize, ClientError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some(count) = self.read_held(buffer) {
                return Ok(count);
            }
            self.fetch_async(reactor).await?;
        }
    }

    /// Reads what is here already: `None` if that is nothing and the body hasn't ended.
    fn read_held(&mut self, buffer: &mut [u8]) -> Option<usize> {
        let left = self.data.len() - self.at;
        if left == 0 {
            return if self.ended { Some(0) } else { None };
        }
        let count = left.min(buffer.len());
        buffer[..count].copy_from_slice(&self.data[self.at..self.at + count]);
        self.at += count;
        if self.open && self.held - (self.data.len() - self.at) >= GIVE_BACK_AT {
            self.give_back();
        }
        Some(count)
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
        self.connection.leave(shared);
    }

    /// Waits for more of the body, with what the caller has read given back first, and takes it, sending what is left
    /// of the request's body meanwhile, as the windows allow.
    fn fetch(&mut self) -> Result<(), ClientError> {
        let fetched = self.fetch_waiting();
        self.fetched(fetched)
    }

    /// `fetch`, as a future. What it changes, it changes between two waits.
    async fn fetch_async(&mut self, reactor: &Reactor) -> Result<(), ClientError> {
        let fetched = self.fetch_waking(reactor).await;
        self.fetched(fetched)
    }

    fn fetch_waiting(&mut self) -> Result<(), ClientError> {
        let connection = self.connection.clone();
        let mut shared = connection.lock()?;
        self.give_back_all(&mut shared);
        let waker = thread_waker();
        while !self.has_fetched() {
            shared = connection.write_rest(shared)?;
            if self.sending.is_hungry(&shared, self.id, self.sent_mark) {
                connection.leave(shared);
                if !self.sending.feed(&mut self.source, &mut Context::from_waker(&waker))? {
                    wait_for_source();
                }
                self.take_from(&connection)?;
                shared = connection.lock()?;
                continue;
            }
            shared = connection.wait(shared, Instant::now() + self.body_timeout, Phase::Body, self.waits_for())?;
            let taken = self.take(&mut shared);
            if taken.is_err() {
                connection.leave(shared);
                return taken;
            }
        }
        connection.leave(shared);
        Ok(())
    }

    async fn fetch_waking(&mut self, reactor: &Reactor) -> Result<(), ClientError> {
        let connection = self.connection.clone();
        {
            let mut shared = connection.lock()?;
            self.give_back_all(&mut shared);
            connection.leave(shared);
        }
        while !self.has_fetched() {
            self.budget.pause().await;
            self.sending.budget.pause().await;
            if self.is_hungry(&connection)? {
                if !poll_fn(|context: &mut Context<'_>| Poll::Ready(self.sending.feed(&mut self.source, context))).await? {
                    let changes = connection.changes(reactor, None, Phase::Body, WaitsFor::Stream { id: self.id, sends: false });
                    if let Some(changed) = woken_or(changes).await {
                        changed?;
                    }
                    self.sending.budget.renew();
                }
                self.take_from(&connection)?;
                continue;
            }
            let deadline = Instant::now() + self.body_timeout;
            if connection.changes(reactor, Some(deadline), Phase::Body, self.waits_for()).await? {
                self.budget.renew();
                self.sending.budget.renew();
            }
            self.take_from(&connection)?;
            self.budget.spend(self.data.len());
        }
        Ok(())
    }

    fn is_hungry(&self, connection: &H2Connection) -> Result<bool, ClientError> {
        let shared = connection.lock()?;
        let is_hungry = self.sending.is_hungry(&shared, self.id, self.sent_mark);
        connection.leave(shared);
        Ok(is_hungry)
    }

    fn take_from(&mut self, connection: &H2Connection) -> Result<(), ClientError> {
        let mut shared = connection.lock()?;
        let taken = self.take(&mut shared);
        connection.leave(shared);
        taken
    }

    /// Whether the last `take` gave something to read, or the end.
    fn has_fetched(&self) -> bool {
        self.ended || self.at < self.data.len()
    }

    fn waits_for(&self) -> WaitsFor {
        match self.sent_mark {
            Some(count) if self.sending.is_empty_handed() => WaitsFor::Sent { id: self.id, count },
            _ => WaitsFor::Stream { id: self.id, sends: !self.sending.is_done },
        }
    }

    fn give_back_all(&mut self, shared: &mut Shared) {
        shared.h2.consume(self.id, self.held);
        self.held = 0;
        let _ = shared.flush();
    }

    /// Takes what has come of the body, and sends what may go of the request's.
    fn take(&mut self, shared: &mut Shared) -> Result<(), ClientError> {
        let id = self.id;
        let progress = shared.h2.poll_held(id).map_err(|error| stream_failure(error, true).into_error())?;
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
            self.sending.is_done = true;
        }
        // Sent also when data came, or a server that never stops sending would keep the body from going.
        let moved = self.sending.give(shared, id);
        // A failure is kept in the connection, and the next wait gives it once the stream has nothing more.
        let _ = shared.flush();
        if moved {
            self.sent_mark = Some(shared.connection.queued());
        }
        if self.sent_mark.is_some_and(|mark| shared.connection.has_sent(mark)) {
            self.sent_mark = None;
        }
        if self.sending.is_empty_handed() {
            // As before each question to the source of an `Exchange`.
            shared.listen();
        }
        Ok(())
    }

    /// What follows a fetch: the stream is let go if the body has ended, or has failed.
    fn fetched(&mut self, fetched: Result<(), ClientError>) -> Result<(), ClientError> {
        if let Err(error) = fetched {
            return Err(self.fail(error));
        }
        if self.sending.is_done {
            // With no lock held, since that may run the program's code.
            self.source = None;
        }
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
        self.sending.is_done = true;
        self.source = None;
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
pub(crate) fn request_fields(request: &Request, user_agent: &str, length: BodyLength, expects: bool) -> Result<Vec<Field>, ClientError> {
    // The same checks as for HTTP/1.1, so a request is refused or sent alike over both.
    request.head_bytes(user_agent, length, true, expects)?;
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
        if !expects && is_expectation(name, value) {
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
    if let BodyLength::Known(length) = length {
        fields.push(Field::new("content-length", &length.to_string()));
    }
    Ok(fields)
}
