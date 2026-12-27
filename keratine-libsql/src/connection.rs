//! A connection whose calls block until the server has answered.

use std::time::Duration;

use kera_json::Json;
use keratine_db::{Connection, DbError, Lock, Row, TransactionOptions, Value};
use keratine_sqlite_sql::{returning_integer, returning_rowid};

use crate::options::LibsqlOptions;
use crate::session::{done, keyed, outcome, returned_key, rowid_of, Exchange, Keyed, Session};
use crate::wire;

/// One connection, which is a stream on the server while a transaction is open and nothing in between.
pub struct LibsqlConnection {
    pub(crate) session: Session,
}

impl LibsqlConnection {
    pub(crate) fn new(options: LibsqlOptions) -> LibsqlConnection {
        LibsqlConnection { session: Session::new(options) }
    }

    /// Sends `exchange` and returns the server's result for each of its requests.
    fn exchange(&mut self, exchange: &Exchange) -> Result<Vec<Json>, DbError> {
        let mut answered = self.session.client().send(&exchange.request);
        if exchange.goes_again(&answered) {
            answered = self.session.client().send(&exchange.request);
        }
        self.session.answered(exchange, answered)
    }

    /// Runs one statement and reads its result.
    fn run(&mut self, sql: &str, params: &[Value], want_rows: bool) -> Result<wire::Outcome, DbError> {
        let exchange = self.session.statement(sql, params, want_rows)?;
        outcome(self.exchange(&exchange)?)
    }

    fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let ending = self.session.end(commit)?;
        let answered = match &ending.exchange {
            Some(exchange) => Some(self.exchange(exchange)),
            None => None,
        };
        self.session.ended(ending, answered)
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
        let exchange = self.session.script(sql)?;
        done(self.exchange(&exchange)?)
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
        if let Keyed::ByRowid = keyed(sql)? {
            if let Some(id) = rowid_of(self.run(&returning_rowid(sql), params, false))? {
                return Ok(id);
            }
        }
        returned_key(self.query(&returning_integer(sql, key), params), key)
    }

    /// The rows go as `batch` requests, whose steps run one after another, each only if the one before it succeeded.
    /// Outside a transaction each step commits by itself, so the rows before an error stay, as they do on SQLite, and
    /// the error says how many those are, or which of them it isn't known of.
    ///
    /// The server answers a request once all its rows are done, for which this waits `read_timeout`. In a transaction, a
    /// request has a thousand rows. Outside one the first has a hundred, and each after it as many as take the server two
    /// seconds, or a tenth of a `read_timeout` below 20, at the speed of the one before, up to a thousand (#225, #228).
    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        let mut batch = self.session.batch(sql, batch);
        while let Some(exchange) = self.session.next_part(&mut batch)? {
            let answered = self.exchange(&exchange);
            self.session.part_answered(&mut batch, answered)?;
        }
        Ok(batch.affected)
    }

    /// SQLite runs every transaction as serializable, so each isolation level is already met. A read-only one is
    /// refused: the server takes `BEGIN TRANSACTION READONLY` but still runs the changes inside it, and it has no
    /// `PRAGMA query_only`, so nothing here could hold a transaction to what was asked.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        let exchange = self.session.begin(options)?;
        let answered = self.exchange(&exchange);
        self.session.begun(answered)
    }

    /// The server has no lock by name, so the lock is its write transaction, which shuts out every writer, whatever the
    /// name, and which goes with its stream.
    ///
    /// The server decides how long this waits, and not `limit`: it lets a holder be for five seconds, and then ends its
    /// transaction and gives the lock to whoever waits. The holder has lost all that it ran under the lock by then, and
    /// is told so, so two never run the same work, but work of more than five seconds may be undone.
    fn lock(&mut self, _name: &str, _limit: Duration) -> Result<Lock, DbError> {
        let exchange = self.session.lock()?;
        let answered = self.exchange(&exchange);
        self.session.locked(answered)
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.end(true)
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.end(false)
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(Some(self.session.in_transaction()))
    }
}
