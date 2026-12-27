//! What a connection of either kind knows of its stream on the server: its baton, whether its transaction is still open,
//! what goes into each request and what each answer means. It sends nothing itself: `connection.rs` does that with calls
//! that block, and `async_connection.rs` with futures.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kera_async::Limit;
use kera_json::Json;
use keratine_client::{Client, ClientError, Phase, Request, Response};
use keratine_db::{DbError, ErrorKind, Lock, Row, TransactionOptions, Value};
use keratine_sqlite_sql::{may_update, refused_key, starts_with_keyword};

use crate::endings::Endings;
use crate::options::LibsqlOptions;
use crate::wire;

/// How many rows of `execute_many` go in one exchange at most, as the steps of one `batch` request.
pub const BATCH_ROWS: usize = 1000;

/// How many go in the first exchange outside a transaction at most, where the server commits each row by itself and nothing
/// says yet how long it takes for one; and how many milliseconds of the wait for an answer each of them has at least.
const FIRST_ROWS: usize = 100;
const FIRST_ROW_MS: u128 = 200;

/// How many rows the first exchange outside a transaction has, if its answer is waited for that long: a hundred by default,
/// and one at least.
pub fn first_rows(wait: Duration) -> usize {
    ((wait.as_millis() / FIRST_ROW_MS).min(FIRST_ROWS as u128) as usize).max(1)
}

/// How long the server should take for the next rows, whose answer is waited for that long at most: a tenth of the wait,
/// and two seconds at most, since more rows in a request only save a round trip, and leave more in doubt if its answer is
/// lost.
pub fn rows_time(wait: Duration) -> Duration {
    (wait / 10).min(Duration::from_secs(2))
}

/// How many rows to send next, once `sent` of them `took` that long: as many as take the server `aim` at that speed, but
/// no more than ten times as many as before, since a few rows say little about many.
pub fn next_rows(sent: usize, took: Duration, aim: Duration) -> usize {
    let most = BATCH_ROWS.min(sent.saturating_mul(10));
    let in_time = (sent as u128).saturating_mul(aim.as_micros()) / took.as_micros().max(1);
    (in_time.min(most as u128) as usize).max(1)
}

/// A failure before anything of a response came: the kept connection was closed, or none could be made.
fn is_unanswered(error: &ClientError) -> bool {
    matches!(error, ClientError::Io(_) | ClientError::Connect(_))
}

/// A failure before the request could go: no connection was made, or a server refused an HTTP/2 stream before it acted on
/// it. The server has run nothing. After any other failure it may have run all of the request, and may still be at it.
pub fn is_unsent(error: &ClientError) -> bool {
    match error {
        ClientError::Connect(_) | ClientError::TimedOut(Phase::Connect) | ClientError::Tls(_) => true,
        ClientError::NoTrustAnchors | ClientError::CaFile(_) => true,
        ClientError::Url(_) | ClientError::Request(_) => true,
        ClientError::Http2(error) => error.is_retryable(),
        _ => false,
    }
}

/// The start of a server's text, one line, for an error's message.
fn shorten(text: &str) -> String {
    let mut short = String::new();
    for c in text.chars().take(200) {
        short.push(if c.is_control() { ' ' } else { c });
    }
    short
}

/// How a transaction ended without a `commit` or `rollback`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// The server ended it, since it held the write lock while another waited (`TRANSACTION_TIMEOUT`), and rolled it back.
    TimedOut,
    /// SQLite rolled it back over an error, as for `INSERT OR ROLLBACK`, or a statement in it ended it, as COMMIT does.
    RolledBack,
    /// The server refused a statement in it for want of a right, and closed its stream over that.
    Refused,
    /// Its stream is gone: an exchange failed, or a reply came with no baton.
    StreamLost,
}

impl Ended {
    fn error(self) -> DbError {
        match self {
            Ended::TimedOut => DbError::new(
                ErrorKind::Concurrency,
                "the libSQL server ended this transaction, since it held the write lock while another waited (TRANSACTION_TIMEOUT); run it again",
            ),
            Ended::RolledBack => {
                DbError::statement("the transaction had ended before this: the libSQL server rolled it back over an error, or a statement in it ended it")
            }
            Ended::Refused => {
                DbError::statement("the transaction had ended before this: the libSQL server refused a statement in it for want of a right, and rolled it back")
            }
            Ended::StreamLost => DbError::connection("the transaction's stream on the libSQL server is lost, and the server rolls back what wasn't committed"),
        }
    }
}

/// What an exchange asks of the server, by which the error for an answer that is lost says what may have become of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Statement {
        /// Whether it is a COMMIT, and so the end of the transaction that it is in.
        ends_it: bool,
    },
    /// Several statements, any of which may end the transaction that they are in.
    Script,
    /// Rows of an `execute_many` outside a transaction, for which `Batch::ended_by` says it.
    Rows,
    Begin,
    Commit,
    Rollback,
}

impl Work {
    fn of_statement(sql: &str) -> Work {
        Work::Statement { ends_it: starts_with_keyword(sql, "COMMIT") || starts_with_keyword(sql, "END") }
    }

    /// What is known of it once it was sent and no answer came, to stand behind a sentence about the server. The stream of a
    /// transaction is lost with the answer, which has its next baton, so the server rolls the transaction back.
    fn once_unanswered(self, is_in_transaction: bool) -> &'static str {
        match self {
            Work::Rows => "",
            Work::Begin => ", and has run nothing in the transaction that was to begin",
            Work::Commit => ", and may have committed the transaction or may still do so, or else rolls it back",
            Work::Rollback => ", and rolls the transaction back in any case",
            Work::Statement { ends_it: false } if is_in_transaction => ", and rolls back the transaction that this was in",
            Work::Statement { .. } | Work::Script if is_in_transaction => ", and rolls back the transaction that this was in, unless this has ended it itself",
            Work::Statement { .. } => ", and may have run the statement or may still finish it",
            Work::Script => ", and may have run the script or a part of it, or may still finish it",
        }
    }
}

/// One HTTP exchange to make: `request` is sent, sent again if `goes_again` says so, and what came of it is given to
/// `Session::answered`.
pub struct Exchange {
    pub request: Request,
    /// How many results are the caller's; one more follows them.
    asked: usize,
    may_go_again: bool,
    work: Work,
    /// Whether it belongs to a transaction, whose stream stays on the server if nobody reads the answer.
    pub is_in_transaction: bool,
}

impl Exchange {
    /// Whether the request is to be sent once more, over a new connection: it may be, and nothing of an answer came.
    pub fn goes_again(&self, answered: &Result<Response, ClientError>) -> bool {
        self.may_go_again && matches!(answered, Err(error) if is_unanswered(error))
    }
}

/// The end of a transaction: an exchange to make, if the server has something to end, for `Session::ended`.
pub struct Ending {
    pub exchange: Option<Exchange>,
    /// What the transaction's end comes to, if that is known before the exchange, whose answer then doesn't matter.
    known: Option<Result<(), DbError>>,
}

/// An `execute_many` under way, whose rows go in one exchange after another: `Session::next_part` makes each, and
/// `Session::part_answered` takes what came of it.
///
/// The server answers once it has done all the rows of a request, and the client waits for that for its `head_timeout`.
/// So outside a transaction, where each row takes a commit of its own, a request has as many rows as take `rows_time` at the
/// speed of the request before, and the first has `first_rows`.
pub struct Batch<'a> {
    sql: &'a str,
    rows: &'a [Vec<Value>],
    /// How many rows are done.
    done: usize,
    /// How many are in the exchange under way, and since when.
    sent: usize,
    sent_at: Instant,
    /// How many may go in the next one.
    next: usize,
    /// How many rows of the database the statements changed.
    pub affected: u64,
    is_in_transaction: bool,
}

/// What is known of the rows after those that are done.
enum Rest {
    /// The first of them failed, which ended the batch.
    OneFailed,
    /// The server ran none of them.
    NoneRan,
    /// It may have run some or all, or be about to: it goes on with a batch whose client is gone.
    Unknown,
}

impl Batch<'_> {
    /// `error`, which ended the batch, with what is known of its rows. In a transaction it stays as it is, since what was
    /// done goes or stays with the transaction.
    fn ended_by(&self, error: DbError, rest: Rest) -> DbError {
        if self.is_in_transaction {
            return error;
        }
        let all = self.rows.len();
        let told = match rest {
            Rest::OneFailed => format!("{} of the {} rows of this execute_many are done and kept; the one after them failed, and no other was run", self.done, all),
            Rest::NoneRan => format!("{} of the {} rows of this execute_many are done and kept, and none after them was run", self.done, all),
            Rest::Unknown => format!(
                "{} of the {} rows of this execute_many are done and kept; of the {} after them the server may have run any number, and may go on",
                self.done, all, self.sent
            ),
        };
        DbError::new(error.kind(), &format!("{} ({})", error.message(), told))
    }
}

/// How an INSERT's key is asked for.
pub enum Keyed {
    /// By a query of `RETURNING key`.
    ByReturning,
    /// By the row id that the server reports.
    ByRowid,
}

/// How `insert` asks for the key of the row that `sql` adds; an error if it is no INSERT.
pub fn keyed(sql: &str) -> Result<Keyed, DbError> {
    if !starts_with_keyword(sql, "INSERT") && !starts_with_keyword(sql, "REPLACE") {
        return Err(DbError::usage("insert takes an INSERT or a REPLACE, whose new row has the key"));
    }
    Ok(if may_update(sql) { Keyed::ByReturning } else { Keyed::ByRowid })
}

/// The key from the row id that came with an INSERT's result, or `None` if its table has no row id and the INSERT, which
/// added nothing, has to be sent again with `RETURNING key`.
pub fn rowid_of(ran: Result<wire::Outcome, DbError>) -> Result<Option<i64>, DbError> {
    let outcome = match ran {
        Err(error) if error.message().contains("no such column: rowid") => return Ok(None),
        ran => ran?,
    };
    if outcome.affected == 0 {
        return Err(DbError::statement("the INSERT added no row"));
    }
    match outcome.last_insert_rowid {
        Some(id) => Ok(Some(id)),
        None => Err(DbError::statement("the INSERT generated no key")),
    }
}

/// The key that an INSERT with `RETURNING key` gave with its last row; of its rows, none is an error. If the key is no
/// integer or no column, SQLite has undone the statement.
pub fn returned_key(ran: Result<Vec<Row>, DbError>, key: &str) -> Result<i64, DbError> {
    match ran {
        Ok(rows) => match rows.last() {
            Some(row) => row.get_at::<i64>(row.len().saturating_sub(1)),
            None => Err(DbError::statement("the INSERT added no row")),
        },
        Err(error) => Err(match refused_key(error.message(), key) {
            Some(message) => DbError::new(error.kind(), &message),
            None => error,
        }),
    }
}

/// The one result of an exchange that asked for one.
fn only(results: Vec<Json>) -> Result<Json, DbError> {
    results.into_iter().next().ok_or_else(|| DbError::connection("the libSQL server answered nothing"))
}

/// What a statement gave.
pub fn outcome(results: Vec<Json>) -> Result<wire::Outcome, DbError> {
    wire::outcome(wire::response_of(&only(results)?)?)
}

/// Whether a request that gives nothing back was carried out.
pub fn done(results: Vec<Json>) -> Result<(), DbError> {
    wire::response_of(&only(results)?).map(|_| ())
}

/// A stream on the server while a transaction is open, and nothing in between.
pub struct Session {
    options: LibsqlOptions,
    in_transaction: bool,
    /// Why the open transaction ended without a `commit` or `rollback`, if it did. Every statement until one of them
    /// is refused, since it would run outside a transaction, and `commit` fails.
    ended: Option<Ended>,
    /// The open stream's baton, which the server changes with each reply. It goes with the request, so none is here while
    /// an exchange is under way.
    baton: Option<String>,
    /// Where the open stream's next request goes, if the server named another base URL for it.
    stream_base: Option<String>,
    /// Whether the last exchange failed and the server ran none of it: it wasn't reached, or let nobody in.
    ran_nothing: bool,
}

impl Session {
    pub fn new(options: LibsqlOptions) -> Session {
        Session { options, in_transaction: false, ended: None, baton: None, stream_base: None, ran_nothing: false }
    }

    pub fn client(&self) -> &Client {
        &self.options.client
    }

    pub fn shared_client(&self) -> Arc<Client> {
        self.options.client.clone()
    }

    pub fn endings(&self) -> &Arc<Endings> {
        &self.options.endings
    }

    /// Whether a stream is open that the next exchange could name.
    pub fn has_stream(&self) -> bool {
        self.baton.is_some()
    }

    /// The session as it is, for whoever ends its transaction. The one that stays here has lost it.
    pub fn hand_over(&mut self) -> Session {
        let mut left = Session::new(self.options.clone());
        left.in_transaction = self.in_transaction;
        left.lose_stream(Ended::StreamLost);
        std::mem::replace(self, left)
    }

    fn forget_stream(&mut self) {
        self.in_transaction = false;
        self.ended = None;
        self.baton = None;
        self.stream_base = None;
    }

    /// The stream is gone. In a transaction, that ends the transaction, which stays open here until `commit` or
    /// `rollback`, so that the statements in between are refused rather than run outside it.
    fn lose_stream(&mut self, how: Ended) {
        self.baton = None;
        self.stream_base = None;
        if self.in_transaction {
            self.ended = Some(how);
        }
    }

    pub fn request(&self, body: &str) -> Result<Request, ClientError> {
        let base = self.stream_base.as_deref().unwrap_or(&self.options.base);
        let mut request = Request::post(&format!("{}/v3/pipeline", base))?.header("Content-Type", "application/json");
        if let Some(token) = &self.options.token {
            request = request.header("Authorization", &format!("Bearer {}", token));
        }
        Ok(request.text(body))
    }

    /// The base URL that the server named for the stream's next request, if it may have it: over `https://` only
    /// `https://`, so that the token never leaves TLS.
    pub fn checked_base(&self, named: &str) -> Result<String, DbError> {
        let base = named.trim_end_matches('/');
        let https = base.get(..8).map(|start| start.eq_ignore_ascii_case("https://")).unwrap_or(false);
        let http = base.get(..7).map(|start| start.eq_ignore_ascii_case("http://")).unwrap_or(false);
        if https || (http && self.options.base.starts_with("http://")) {
            Ok(String::from(base))
        } else {
            Err(DbError::connection(&format!("the libSQL server named a base URL that this driver won't follow: {}", shorten(named))))
        }
    }

    fn unreached(&self, error: &ClientError) -> DbError {
        DbError::connection(&format!("cannot reach the libSQL server at {}: {}", self.options.base, error))
    }

    /// The error for `exchange`, which got no answer because of `error`: that the server wasn't reached, or, if it may have
    /// been, for how long its answer was waited for or what came in its place, and what that leaves of the work.
    fn unanswered(&self, exchange: &Exchange, error: &ClientError) -> DbError {
        if is_unsent(error) {
            return self.unreached(error);
        }
        let config = self.client().config();
        let limit = |length: Duration| Limit::new("read_timeout", length);
        let happened = match error {
            ClientError::TimedOut(Phase::Write) => format!("took nothing more for {}", limit(config.write_timeout)),
            ClientError::TimedOut(Phase::Body) => format!("didn't finish its answer within {}", limit(config.body_timeout)),
            ClientError::TimedOut(_) => format!("gave no answer within {}", limit(config.head_timeout)),
            error => format!("gave no answer that could be read ({})", error),
        };
        let left = exchange.work.once_unanswered(exchange.is_in_transaction);
        DbError::connection(&format!("the libSQL server at {} {}{}", self.options.base, happened, left))
    }

    /// The exchange that sends `requests` as one pipeline. After them it closes the stream, or, if a transaction is open,
    /// asks in the same exchange whether it still is. `work` is what they are, and `again` says that they may be sent a second time.
    ///
    /// The baton goes with it, and until `answered` the transaction counts as lost: an exchange that is dropped halfway
    /// leaves nothing that a later statement could run in, or run outside of.
    fn ask(&mut self, mut requests: Vec<Json>, work: Work, again: bool) -> Result<Exchange, DbError> {
        if let (true, Some(ended)) = (self.in_transaction, self.ended) {
            return Err(ended.error());
        }
        let asked = requests.len();
        requests.push(if self.in_transaction { wire::get_autocommit() } else { wire::close() });
        let baton = self.baton.take();
        let is_in_transaction = self.in_transaction || baton.is_some();
        if self.in_transaction {
            self.ended = Some(Ended::StreamLost);
        }
        let body = wire::pipeline(baton.as_deref(), requests).to_compact();
        let request = self.request(&body).map_err(|error| self.unreached(&error))?;
        Ok(Exchange { request, asked, may_go_again: again && baton.is_none(), work, is_in_transaction })
    }

    /// The server's result for each request of `exchange`, from what came of sending it.
    pub fn answered(&mut self, exchange: &Exchange, answered: Result<Response, ClientError>) -> Result<Vec<Json>, DbError> {
        let asked = exchange.asked;
        self.ran_nothing = match &answered {
            Ok(response) => response.status() == 401,
            Err(error) => is_unsent(error),
        };
        let reply = match self.text_of(exchange, answered).and_then(|text| wire::reply(&text)) {
            Ok(reply) => reply,
            Err(error) => {
                // Every other failure of an exchange is a `Connection` error.
                self.ran_nothing |= error.kind() == ErrorKind::Statement;
                self.lose_stream(if error.kind() == ErrorKind::Statement { Ended::Refused } else { Ended::StreamLost });
                return Err(error);
            }
        };
        if self.in_transaction {
            if reply.baton.is_none() {
                self.lose_stream(Ended::StreamLost);
                return Err(Ended::StreamLost.error());
            }
            if let Some(named) = reply.base_url {
                match self.checked_base(&named) {
                    Ok(base) => self.stream_base = Some(base),
                    Err(error) => {
                        self.lose_stream(Ended::StreamLost);
                        return Err(error);
                    }
                }
            }
            self.baton = reply.baton;
            self.ended = None;
        } else {
            self.stream_base = None;
        }
        let mut results = reply.results;
        if results.len() < asked {
            self.lose_stream(Ended::StreamLost);
            return Err(DbError::connection("the libSQL server answered fewer requests than were sent"));
        }
        let told = results.get(asked).map(wire::is_autocommit);
        results.truncate(asked);
        if self.in_transaction {
            if results.iter().any(|result| wire::ends_transaction(wire::error_code(result))) {
                self.ended = Some(Ended::TimedOut);
            } else {
                match told {
                    Some(Ok(false)) => {}
                    Some(Ok(true)) => self.ended = Some(Ended::RolledBack),
                    // Nothing says that the next statement would run in the transaction, so none does. A statement's own
                    // error is the one to report.
                    unknown => {
                        self.lose_stream(Ended::StreamLost);
                        if results.iter().all(|result| wire::response_of(result).is_ok()) {
                            return Err(match unknown {
                                Some(Err(error)) => error,
                                _ => DbError::connection("the libSQL server didn't say whether the transaction is still open"),
                            });
                        }
                    }
                }
            }
        }
        Ok(results)
    }

    /// The text of a 200. A 403 of the server's own is a `Statement` error: the token hasn't the right to what was sent,
    /// and the server ran none of it. Every other failure is a `Connection` error, since the connection isn't there to be
    /// used, or nothing says what was done.
    fn text_of(&self, exchange: &Exchange, answered: Result<Response, ClientError>) -> Result<String, DbError> {
        let response = answered.map_err(|error| self.unanswered(exchange, &error))?;
        let text = match response.text() {
            Ok(text) => text,
            Err(_) => return Err(DbError::connection("the libSQL server's reply is not UTF-8")),
        };
        if response.status() != 200 {
            if let (403, Some(why)) = (response.status(), wire::refusal(text)) {
                return Err(DbError::statement(&format!("the libSQL server refused this with 403: {}", shorten(&why))));
            }
            let hint = if response.status() == 404 { " (this driver needs a server that speaks Hrana 3, at /v3/pipeline)" } else { "" };
            return Err(DbError::connection(&format!("the libSQL server answered {} {}: {}{}", response.status(), response.reason(), shorten(text), hint)));
        }
        Ok(String::from(text))
    }

    /// One statement, whose answer `outcome` reads.
    pub fn statement(&mut self, sql: &str, params: &[Value], want_rows: bool) -> Result<Exchange, DbError> {
        // A SELECT changes nothing, so it can be sent again over a new connection.
        let again = starts_with_keyword(sql, "SELECT");
        self.ask(vec![wire::execute(sql, params, want_rows)?], Work::of_statement(sql), again)
    }

    /// A script, whose answer `done` reads.
    pub fn script(&mut self, sql: &str) -> Result<Exchange, DbError> {
        self.ask(vec![wire::sequence(sql)], Work::Script, false)
    }

    /// `sql` once for each of `rows`.
    pub fn batch<'a>(&self, sql: &'a str, rows: &'a [Vec<Value>]) -> Batch<'a> {
        let next = if self.in_transaction { BATCH_ROWS } else { first_rows(self.client().config().head_timeout) };
        Batch { sql, rows, done: 0, sent: 0, sent_at: Instant::now(), next, affected: 0, is_in_transaction: self.in_transaction }
    }

    /// The exchange for the next rows of `batch`, or `None` if all are done.
    pub fn next_part(&mut self, batch: &mut Batch<'_>) -> Result<Option<Exchange>, DbError> {
        let rest = batch.rows.get(batch.done..).unwrap_or(&[]);
        if rest.is_empty() {
            return Ok(None);
        }
        let work = if batch.is_in_transaction { Work::of_statement(batch.sql) } else { Work::Rows };
        let made = wire::batch(batch.sql, rest.get(..batch.next).unwrap_or(rest)).and_then(|(request, count)| Ok((self.ask(vec![request], work, false)?, count)));
        let (exchange, count) = made.map_err(|error| batch.ended_by(error, Rest::NoneRan))?;
        batch.sent = count;
        batch.sent_at = Instant::now();
        Ok(Some(exchange))
    }

    /// Takes the answer to the last `next_part`: the rows that it changed, or the error that ended the batch.
    pub fn part_answered(&mut self, batch: &mut Batch<'_>, answered: Result<Vec<Json>, DbError>) -> Result<(), DbError> {
        let results = match answered {
            Ok(results) => results,
            Err(error) => return Err(batch.ended_by(error, if self.ran_nothing { Rest::NoneRan } else { Rest::Unknown })),
        };
        let outcome = only(results).and_then(|result| wire::batch_outcome(wire::response_of(&result)?, batch.sent));
        let outcome = outcome.map_err(|error| batch.ended_by(error, Rest::Unknown))?;
        batch.done = batch.done.saturating_add(outcome.ran);
        batch.affected = batch.affected.saturating_add(outcome.affected);
        if let Some(error) = outcome.failed {
            if outcome.ends_transaction && self.in_transaction {
                self.ended = Some(Ended::TimedOut);
            }
            return Err(batch.ended_by(error, Rest::OneFailed));
        }
        if !batch.is_in_transaction {
            batch.next = next_rows(batch.sent, batch.sent_at.elapsed(), rows_time(self.client().config().head_timeout));
        }
        Ok(())
    }

    /// Opens a transaction as `options` ask, on a stream that stays open until it ends; `begun` reads the answer.
    pub fn begin(&mut self, options: &TransactionOptions) -> Result<Exchange, DbError> {
        if self.in_transaction {
            return Err(DbError::usage("this connection already has a transaction open"));
        }
        if options.read_only {
            return Err(DbError::usage("a libSQL server over HTTP has no read-only transaction that it enforces"));
        }
        self.begin_with("BEGIN")
    }

    /// Opens the transaction that is the server's lock; `begun` reads the answer.
    pub fn lock(&mut self) -> Result<Exchange, DbError> {
        self.begin_with("BEGIN IMMEDIATE")
    }

    fn begin_with(&mut self, sql: &str) -> Result<Exchange, DbError> {
        let request = wire::execute(sql, &[], false)?;
        self.in_transaction = true;
        let exchange = self.ask(vec![request], Work::Begin, false);
        if exchange.is_err() {
            self.forget_stream();
        }
        exchange
    }

    pub fn begun(&mut self, answered: Result<Vec<Json>, DbError>) -> Result<(), DbError> {
        // A stream that BEGIN failed on is left for the server to drop.
        match answered.and_then(done) {
            Ok(()) if self.baton.is_some() => Ok(()),
            Ok(()) => {
                self.forget_stream();
                Err(DbError::connection("the libSQL server kept no stream open for the transaction"))
            }
            Err(error) => {
                self.forget_stream();
                Err(error)
            }
        }
    }

    /// Whether the lock was given, from the answer to `lock`.
    pub fn locked(&mut self, answered: Result<Vec<Json>, DbError>) -> Result<Lock, DbError> {
        match self.begun(answered) {
            Ok(()) => Ok(Lock::HeldByTransaction),
            Err(error) if error.is_concurrency_failure() => Ok(Lock::Busy),
            Err(error) => Err(error),
        }
    }

    /// Ends the transaction by a COMMIT if `commit`, and by a ROLLBACK otherwise, and its stream with it; `ended` says what
    /// came of it.
    pub fn end(&mut self, commit: bool) -> Result<Ending, DbError> {
        if !self.in_transaction {
            return if commit { Err(DbError::usage("this connection has no transaction open")) } else { Ok(Ending { exchange: None, known: Some(Ok(())) }) };
        }
        self.in_transaction = false;
        if let Some(ended) = self.ended.or(if self.baton.is_none() { Some(Ended::StreamLost) } else { None }) {
            // The server rolled back what the transaction held, so there is nothing to end but its stream, if that is
            // still open.
            let exchange = if self.baton.is_some() { self.ask(Vec::new(), Work::Rollback, false).ok() } else { None };
            return Ok(Ending { exchange, known: Some(if commit { Err(ended.error()) } else { Ok(()) }) });
        }
        let (sql, work) = if commit { ("COMMIT", Work::Commit) } else { ("ROLLBACK", Work::Rollback) };
        let request = wire::execute(sql, &[], false)?;
        Ok(Ending { exchange: Some(self.ask(vec![request], work, false)?), known: None })
    }

    /// What the end of the transaction came to, with the answer to `Ending::exchange` if there was one.
    pub fn ended(&mut self, ending: Ending, answered: Option<Result<Vec<Json>, DbError>>) -> Result<(), DbError> {
        self.forget_stream();
        match (ending.known, answered) {
            (Some(known), _) => known,
            (None, Some(answered)) => answered.and_then(done),
            (None, None) => Err(DbError::connection("the transaction's end was not sent")),
        }
    }

    /// Whether a transaction is open, from what the server said behind its last statement. Outside `begin`, each exchange
    /// closes its stream, and the server rolls back what a script left open with it, so nothing is ever open.
    pub fn in_transaction(&self) -> bool {
        self.in_transaction && self.ended.is_none()
    }
}
