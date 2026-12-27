//! A request over HTTP/1.1 whose body is made as it is sent (#221), by a thread or a future.
//!
//! What to do next is settled by `Upload::turn`, which never waits; the two differ in how they wait for what it says. It
//! listens for the answer all the while, since a server may refuse the request before it has all of it.

use std::future::{pending, poll_fn};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use kera_async::{Budget, Interest, Reactor};
use keratine::wire::Inbox;

use crate::body::{thread_waker, wait_for_source, woken_or, Made, RequestBody};
use crate::client::{head_came, take_message_head, MessageHead};
use crate::connection::Connection;
use crate::{ClientConfig, ClientError, Phase};

/// How many milliseconds a thread waits for the socket to take more before it looks whether the server has said something.
const SLICE_MS: u64 = 50;

/// From this status on, an answer that comes before the body has gone says that the server won't have the rest: a refusal,
/// or the address of another place to send it to.
pub(crate) const REFUSES_FROM: u16 = 300;

/// What holds a request's body back until the server says by a 100 that it wants it, over either protocol (RFC 9110,
/// 10.1.1), or until `continue_timeout` has passed since the request's head went.
pub(crate) struct Hold {
    is_on: bool,
    timeout: Duration,
    /// When it ends by itself, once the head has gone.
    until: Option<Instant>,
}

impl Hold {
    pub(crate) fn new(is_on: bool, timeout: Duration) -> Hold {
        Hold { is_on, timeout, until: None }
    }

    /// The head has gone, so the time runs from here, if it doesn't already.
    pub(crate) fn head_has_gone(&mut self) {
        if self.is_on && self.until.is_none() {
            let now = Instant::now();
            // As good as no limit, for one that no clock reaches.
            let at = now.checked_add(self.timeout).unwrap_or(now + Duration::from_secs(365 * 24 * 60 * 60));
            self.until = Some(at);
        }
    }

    /// The server wants the body, or has answered.
    pub(crate) fn end(&mut self) {
        self.is_on = false;
    }

    pub(crate) fn is_on(&self) -> bool {
        self.is_on
    }

    /// Whether it is on, and has been for as long as it may be.
    pub(crate) fn is_over(&self) -> bool {
        self.until().is_some_and(|until| Instant::now() >= until)
    }

    /// Until when it is on at most, if it is and the head has gone.
    pub(crate) fn until(&self) -> Option<Instant> {
        self.until.filter(|_| self.is_on)
    }
}

pub(crate) struct Upload<'a> {
    body: &'a mut RequestBody,
    hold: Hold,
    config: &'a ClientConfig,
    answers_head: bool,
    /// All of the request is in the outbox.
    is_whole: bool,
    /// The answer's head, if it came before the request had gone.
    early: Option<MessageHead>,
    /// How much had gone when the socket took no more, and when that was.
    stuck: Option<(u64, Instant)>,
    /// What was made without a wait, since a server may take the body as fast as it is made.
    budget: Budget,
}

/// What an upload has to wait for.
enum Turn {
    /// Nothing: the request has gone, or the server has refused it.
    Over,
    /// Nothing, but others may want the thread.
    Pause,
    /// The server, to take more or to answer.
    Server,
    /// The server, to say that it wants the body or to answer, until then.
    Continue(Instant),
    /// The source, or the server's answer.
    Source,
}

impl<'a> Upload<'a> {
    pub(crate) fn new(body: &'a mut RequestBody, hold: Hold, answers_head: bool, config: &'a ClientConfig) -> Upload<'a> {
        Upload { body, hold, config, answers_head, is_whole: false, early: None, stuck: None, budget: Budget::new() }
    }

    /// The answer that came before the request had gone. Its connection is of no more use unless the request went whole:
    /// the server would take the next one for the rest of this one's body.
    pub(crate) fn into_early(self) -> Option<MessageHead> {
        let is_whole = self.is_whole;
        self.early.map(|message| MessageHead { stays_open: message.stays_open && is_whole, ..message })
    }

    /// Sends the request, waiting as a thread does. It ends early, with `Ok`, if the server refuses.
    pub(crate) fn send(&mut self, connection: &mut Connection, inbox: &mut Inbox, head: &[u8]) -> Result<(), ClientError> {
        let waker = thread_waker();
        let mut context = Context::from_waker(&waker);
        let mut head = Some(head);
        loop {
            match self.turn(connection, inbox, &mut head, &mut context)? {
                Turn::Over => return Ok(()),
                Turn::Pause => self.budget.renew(),
                Turn::Server => {
                    let left = self.stuck_until(connection).saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(ClientError::TimedOut(Phase::Write));
                    }
                    connection.send_within(left.min(Duration::from_millis(SLICE_MS)), self.config.write_timeout)?;
                }
                Turn::Continue(until) => {
                    connection.tcp().wait_readable(until.saturating_duration_since(Instant::now()));
                }
                Turn::Source => wait_for_source(),
            }
        }
    }

    /// `send`, as a future. Dropped, it leaves a request that isn't whole, or one whose source had ended.
    pub(crate) async fn send_async(&mut self, reactor: &Reactor, connection: &mut Connection, inbox: &mut Inbox, head: &[u8]) -> Result<(), ClientError> {
        let mut head = Some(head);
        loop {
            self.budget.pause().await;
            let turn = poll_fn(|context: &mut Context<'_>| Poll::Ready(self.turn(connection, inbox, &mut head, context))).await?;
            // An answer that is there already would end a wait for it at once.
            let is_answered = self.early.is_some();
            let tcp = connection.tcp().clone();
            match turn {
                Turn::Over => return Ok(()),
                Turn::Pause => continue,
                Turn::Server => {
                    let interest = if is_answered { Interest::Write } else { Interest::Either };
                    let until = self.stuck_until(connection);
                    if !tcp.wait_until(reactor, interest, Some(until)).await.map_err(|error| cannot_wait(&error))? {
                        return Err(ClientError::TimedOut(Phase::Write));
                    }
                }
                Turn::Continue(until) => {
                    // The next turn finds that the time is over, if it is.
                    tcp.wait_until(reactor, Interest::Read, Some(until)).await.map_err(|error| cannot_wait(&error))?;
                }
                Turn::Source if is_answered => {
                    woken_or(pending::<()>()).await;
                }
                Turn::Source => {
                    let answer = tcp.wait(reactor, Interest::Read).map_err(|error| cannot_wait(&error))?;
                    if let Some(waited) = woken_or(answer).await {
                        waited.map_err(|error| cannot_wait(&error))?;
                    }
                }
            }
            self.budget.renew();
        }
    }

    /// Hears what the server says, sends what the socket has room for, and asks the source once all of that has gone, over
    /// and over until there is something to wait for. Nothing that is left to send when this fails may go any more.
    fn turn(&mut self, connection: &mut Connection, inbox: &mut Inbox, head: &mut Option<&[u8]>, context: &mut Context<'_>) -> Result<Turn, ClientError> {
        loop {
            if self.is_refused(connection, inbox)? {
                return Ok(Turn::Over);
            }
            connection.send_ready()?;
            if connection.unsent() > 0 {
                return Ok(Turn::Server);
            }
            if self.is_whole {
                return Ok(Turn::Over);
            }
            // Ahead of the source, so that the server can refuse before the source is asked, and gets the head of a body that
            // is slow to come; but a request that says it has no body is whole with its head.
            if self.body.length() != Some(0) {
                if let Some(head) = head.take() {
                    connection.queue_request(head.to_vec())?;
                    continue;
                }
            }
            self.hold.head_has_gone();
            if self.hold.is_over() {
                self.hold.end();
            }
            if let Some(until) = self.hold.until() {
                return Ok(Turn::Continue(until));
            }
            if self.budget.is_spent() {
                return Ok(Turn::Pause);
            }
            let made = match self.body.make(context) {
                Poll::Pending => return Ok(Turn::Source),
                Poll::Ready(made) => made?,
            };
            self.budget.spend(made.bytes.len());
            self.is_whole = made.is_last;
            let framed = self.framed(made);
            let start = if self.is_whole { head.take().unwrap_or(&[]) } else { &[] };
            if !start.is_empty() || !framed.is_empty() {
                connection.queue_request([start, &framed[..]].concat())?;
            }
        }
    }

    /// The bytes that carry a part of the body: as they are for a length that was said, and otherwise as a chunk, with the
    /// last chunk after the last part (RFC 9112, 7.1).
    fn framed(&self, made: Made) -> Vec<u8> {
        if self.body.length().is_some() {
            return made.bytes;
        }
        let mut chunk = Vec::with_capacity(made.bytes.len() + 32);
        // A chunk of no bytes would be the last one.
        if !made.bytes.is_empty() {
            chunk.extend_from_slice(format!("{:x}\r\n", made.bytes.len()).as_bytes());
            chunk.extend_from_slice(&made.bytes);
            chunk.extend_from_slice(b"\r\n");
        }
        if made.is_last {
            chunk.extend_from_slice(b"0\r\n\r\n");
        }
        chunk
    }

    /// Whether the server has answered that it won't have the rest. Any other answer is kept for when the request has gone.
    fn is_refused(&mut self, connection: &mut Connection, inbox: &mut Inbox) -> Result<bool, ClientError> {
        if self.early.is_some() {
            return Ok(false);
        }
        // One read a look, so that a server which never stops sending interim heads doesn't keep the request from going.
        connection.renew_budget();
        let mut has_read = false;
        loop {
            let mut continues = false;
            let taken = take_message_head(inbox, self.answers_head, self.config, &mut continues)?;
            // Any other answer than a refusal ends the hold as a 100 does: the server may read the body for the rest of it.
            if continues || taken.is_some() {
                self.hold.end();
            }
            if let Some(message) = taken {
                let refuses = message.head.status >= REFUSES_FROM;
                self.early = Some(message);
                return Ok(refuses);
            }
            if has_read && connection.buffered() == 0 {
                return Ok(false);
            }
            has_read = true;
            match connection.read_more_ready(inbox) {
                Ok(None) => return Ok(false),
                Ok(Some(count)) => head_came(Ok(count), inbox)?,
                Err(failure) => head_came(Err(failure), inbox)?,
            }
        }
    }

    /// When the server will have taken nothing for `write_timeout`.
    fn stuck_until(&mut self, connection: &Connection) -> Instant {
        let gone = connection.gone_in_all();
        let since = match self.stuck {
            Some((was_gone, since)) if was_gone == gone => since,
            _ => Instant::now(),
        };
        self.stuck = Some((gone, since));
        since + self.config.write_timeout
    }
}

fn cannot_wait(error: &std::io::Error) -> ClientError {
    ClientError::Io(format!("cannot wait for the server: {}", error))
}
