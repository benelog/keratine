//! One connection: nothing between statements, and a stream on the server while a transaction is open.

use std::time::Duration;

use kera_json::Json;
use keratine_client::{ClientError, Request};
use keratine_db::{Connection, DbError, ErrorKind, Fetch, Lock, Row, TransactionOptions, Value};
use keratine_sqlite_sql::{may_update, refused_key, returning_integer, returning_rowid, starts_with_keyword};

use crate::options::LibsqlOptions;
use crate::wire;

/// How many rows of `execute_many` go in one exchange, as the steps of one `batch` request.
const BATCH_ROWS: usize = 1000;

/// One connection, which is a stream on the server while a transaction is open and nothing in between.
pub struct LibsqlConnection {
    options: LibsqlOptions,
    in_transaction: bool,
    /// Why the open transaction ended without a `commit` or `rollback`, if it did. Every statement until one of them
    /// is refused, since it would run outside a transaction, and `commit` fails.
    ended: Option<Ended>,
    /// The open stream's baton, which the server changes with each reply.
    baton: Option<String>,
    /// Where the open stream's next request goes, if the server named another base URL for it.
    stream_base: Option<String>,
}

/// A failure before anything of a response came: the kept connection was closed, or none could be made.
fn is_unanswered(error: &ClientError) -> bool {
    matches!(error, ClientError::Io(_) | ClientError::Connect(_))
}

/// The start of a server's text, one line, for an error's message.
fn shorten(text: &str) -> String {
    let mut short = String::new();
    for c in text.chars().take(200) {
        short.push(if c.is_control() { ' ' } else { c });
    }
    short
}

fn answered_nothing() -> DbError {
    DbError::connection("the libSQL server answered nothing")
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
            Ended::StreamLost => DbError::connection("the transaction's stream on the libSQL server is lost, and the server rolled it back"),
        }
    }
}

impl LibsqlConnection {
    pub(crate) fn new(options: LibsqlOptions) -> LibsqlConnection {
        LibsqlConnection { options, in_transaction: false, ended: None, baton: None, stream_base: None }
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
            self.ended = Some(self.ended.unwrap_or(how));
        } else {
            self.forget_stream();
        }
    }

    pub(crate) fn request(&self, body: &str) -> Result<Request, ClientError> {
        let base = self.stream_base.as_deref().unwrap_or(&self.options.base);
        let mut request = Request::post(&format!("{}/v3/pipeline", base))?.header("Content-Type", "application/json");
        if let Some(token) = &self.options.token {
            request = request.header("Authorization", &format!("Bearer {}", token));
        }
        Ok(request.text(body))
    }

    /// The base URL that the server named for the stream's next request, if it may have it: over `https://` only
    /// `https://`, so that the token never leaves TLS.
    pub(crate) fn checked_base(&self, named: &str) -> Result<String, DbError> {
        let base = named.trim_end_matches('/');
        let https = base.get(..8).map(|start| start.eq_ignore_ascii_case("https://")).unwrap_or(false);
        let http = base.get(..7).map(|start| start.eq_ignore_ascii_case("http://")).unwrap_or(false);
        if https || (http && self.options.base.starts_with("http://")) {
            Ok(String::from(base))
        } else {
            Err(DbError::connection(&format!("the libSQL server named a base URL that this driver won't follow: {}", shorten(named))))
        }
    }

    /// Sends `requests` as one pipeline and returns the server's result for each. After them it closes the stream, or, if
    /// a transaction is open, asks in the same exchange whether it still is. `again` says that the requests may be sent a second time.
    fn send(&mut self, mut requests: Vec<Json>, again: bool) -> Result<Vec<Json>, DbError> {
        if let (true, Some(ended)) = (self.in_transaction, self.ended) {
            return Err(ended.error());
        }
        let asked = requests.len();
        requests.push(if self.in_transaction { wire::get_autocommit() } else { wire::close() });
        let body = wire::pipeline(self.baton.as_deref(), requests).to_compact();
        let answered = self.exchange(&body, again && self.baton.is_none()).and_then(|text| wire::reply(&text));
        let reply = match answered {
            Ok(reply) => reply,
            Err(error) => {
                // Every other failure of an exchange is a `Connection` error.
                self.lose_stream(if error.kind() == ErrorKind::Statement { Ended::Refused } else { Ended::StreamLost });
                return Err(error);
            }
        };
        if self.in_transaction {
            if reply.baton.is_none() {
                self.lose_stream(Ended::StreamLost);
                return Err(Ended::StreamLost.error());
            }
            self.baton = reply.baton;
            if let Some(named) = reply.base_url {
                match self.checked_base(&named) {
                    Ok(base) => self.stream_base = Some(base),
                    Err(error) => {
                        self.lose_stream(Ended::StreamLost);
                        return Err(error);
                    }
                }
            }
        } else {
            self.baton = None;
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

    /// Sends `body` and returns the text of a 200. A 403 of the server's own is a `Statement` error: the token hasn't the
    /// right to what was sent, and the server ran none of it. Every other failure is a `Connection` error, since the
    /// connection isn't there to be used, or nothing says what was done.
    fn exchange(&self, body: &str, again: bool) -> Result<String, DbError> {
        let failed = |error: ClientError| DbError::connection(&format!("cannot reach the libSQL server at {}: {}", self.options.base, error));
        let request = self.request(body).map_err(failed)?;
        let response = match self.options.client.send(&request) {
            Ok(response) => response,
            Err(error) if again && is_unanswered(&error) => self.options.client.send(&request).map_err(failed)?,
            Err(error) => return Err(failed(error)),
        };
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

    /// Sends one request and returns the server's result for it.
    fn send_one(&mut self, request: Json, again: bool) -> Result<Json, DbError> {
        let results = self.send(vec![request], again)?;
        results.into_iter().next().ok_or_else(answered_nothing)
    }

    /// Runs one statement and reads its result.
    fn run(&mut self, sql: &str, params: &[Value], want_rows: bool) -> Result<wire::Outcome, DbError> {
        // A SELECT changes nothing, so it can be sent again over a new connection.
        let again = starts_with_keyword(sql, "SELECT");
        let result = self.send_one(wire::execute(sql, params, want_rows)?, again)?;
        wire::outcome(wire::response_of(&result)?)
    }

    /// Runs the INSERT `sql` with its key returned, and gives the last row's; of its rows, none is an error. If the key is
    /// no integer or no column, SQLite undoes the statement.
    fn insert_returning(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let mut last = None;
        let ran = self.query_each(&returning_integer(sql, key), params, Fetch::Configured, &mut |row| {
            last = Some(row.get_at::<i64>(row.len().saturating_sub(1)));
            Ok(())
        });
        if let Err(error) = ran {
            return Err(match refused_key(error.message(), key) {
                Some(message) => DbError::new(error.kind(), &message),
                None => error,
            });
        }
        match last {
            Some(id) => id,
            None => Err(DbError::statement("the INSERT added no row")),
        }
    }

    /// Opens a transaction with `sql`, on a stream that stays open until it ends.
    fn begin_with(&mut self, sql: &str) -> Result<(), DbError> {
        self.in_transaction = true;
        let begun = match wire::execute(sql, &[], false) {
            Ok(request) => self.send_one(request, false).and_then(|result| wire::response_of(&result).map(|_| ())),
            Err(error) => Err(error),
        };
        // A stream that BEGIN failed on is left for the server to drop.
        match begun {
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

    /// Ends the transaction with `sql`, and the stream with it.
    fn end(&mut self, sql: &str) -> Result<(), DbError> {
        if !self.in_transaction {
            return if sql == "COMMIT" { Err(DbError::usage("this connection has no transaction open")) } else { Ok(()) };
        }
        if let Some(ended) = self.ended.or(if self.baton.is_none() { Some(Ended::StreamLost) } else { None }) {
            // The server rolled back what the transaction held, so there is nothing to end but its stream, if that is
            // still open.
            if self.baton.is_some() {
                self.in_transaction = false;
                let _ = self.send(Vec::new(), false);
            }
            self.forget_stream();
            return if sql == "COMMIT" { Err(ended.error()) } else { Ok(()) };
        }
        self.in_transaction = false;
        let sent = self.send_one(wire::execute(sql, &[], false)?, false);
        self.forget_stream();
        wire::response_of(&sent?).map(|_| ())
    }
}

impl Connection for LibsqlConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        Ok(self.run(sql, params, false)?.affected)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        Ok(self.run(sql, params, true)?.into_rows())
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let result = self.send_one(wire::sequence(sql), false)?;
        wire::response_of(&result).map(|_| ())
    }

    /// The key is the row id that the server reports with the INSERT's result, whatever `key` names, as SQLite's is.
    /// Comments may stand before the INSERT.
    ///
    /// Two kinds of INSERT ask for the column `key` with `RETURNING` instead, since the last insert id then stays at an
    /// earlier insert's: one that may update a row in place of adding one, `ON CONFLICT … DO UPDATE` (#110), and one
    /// into a `WITHOUT ROWID` table (#120). Neither writes a row if the key is no integer or no column (#128).
    /// Of several rows, each way gives the last one's.
    ///
    /// Every other INSERT returns its rowid, whose rows the server is asked to leave out, so that it refuses to prepare
    /// one into a table that has none; only that one takes a second exchange.
    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        if !starts_with_keyword(sql, "INSERT") && !starts_with_keyword(sql, "REPLACE") {
            return Err(DbError::usage("insert takes an INSERT or a REPLACE, whose new row has the key"));
        }
        if may_update(sql) {
            return self.insert_returning(sql, params, key);
        }
        let outcome = match self.run(&returning_rowid(sql), params, false) {
            Err(error) if error.message().contains("no such column: rowid") => {
                return self.insert_returning(sql, params, key);
            }
            ran => ran?,
        };
        if outcome.affected == 0 {
            return Err(DbError::statement("the INSERT added no row"));
        }
        outcome.last_insert_rowid.ok_or_else(|| DbError::statement("the INSERT generated no key"))
    }

    /// Each thousand rows go as one `batch` request, whose steps run one after another, each only if the one before
    /// it succeeded. Outside a transaction each step commits by itself, so the rows before an error stay, as they do
    /// on SQLite.
    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        let mut total = 0u64;
        for rows in batch.chunks(BATCH_ROWS) {
            let result = self.send_one(wire::batch(sql, rows)?, false)?;
            let outcome = wire::batch_outcome(wire::response_of(&result)?, rows.len())?;
            total = total.saturating_add(outcome.affected);
            if let Some(error) = outcome.failed {
                if outcome.ends_transaction && self.in_transaction {
                    self.ended = Some(Ended::TimedOut);
                }
                return Err(error);
            }
        }
        Ok(total)
    }

    /// SQLite runs every transaction as serializable, so each isolation level is already met. A read-only one is
    /// refused: the server takes `BEGIN TRANSACTION READONLY` but still runs the changes inside it, and it has no
    /// `PRAGMA query_only`, so nothing here could hold a transaction to what was asked.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        if self.in_transaction {
            return Err(DbError::usage("this connection already has a transaction open"));
        }
        if options.read_only {
            return Err(DbError::usage("a libSQL server over HTTP has no read-only transaction that it enforces"));
        }
        self.begin_with("BEGIN")
    }

    /// The server has no lock by name, so the lock is its write transaction, which shuts out every writer, whatever the
    /// name, and which goes with its stream.
    ///
    /// The server decides how long this waits, and not `limit`: it lets a holder be for five seconds, and then ends its
    /// transaction and gives the lock to whoever waits. The holder has lost all that it ran under the lock by then, and
    /// is told so, so two never run the same work, but work of more than five seconds may be undone.
    fn lock(&mut self, _name: &str, _limit: Duration) -> Result<Lock, DbError> {
        match self.begin_with("BEGIN IMMEDIATE") {
            Ok(()) => Ok(Lock::HeldByTransaction),
            Err(error) if error.is_concurrency_failure() => Ok(Lock::Busy),
            Err(error) => Err(error),
        }
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.end("COMMIT")
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.end("ROLLBACK")
    }

    /// From what the server said behind the transaction's last statement. Outside `begin`, each exchange closes its
    /// stream, and the server rolls back what a script left open with it, so nothing is ever open.
    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(Some(self.in_transaction && self.ended.is_none()))
    }
}
