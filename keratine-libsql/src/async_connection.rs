//! A connection whose calls are futures, which wait for the server on a reactor.

use kera_async::Reactor;
use kera_json::Json;
use keratine_db::{AsyncConnection, DbError, Lock, Row, TransactionOptions, Value, Waiting};
use keratine_sqlite_sql::{returning_integer, returning_rowid};

use crate::options::LibsqlOptions;
use crate::session::{done, keyed, outcome, returned_key, rowid_of, Exchange, Keyed, Session, BATCH_ROWS};
use crate::wire;

/// `LibsqlConnection` with futures in place of calls that block; its documentation holds for this one.
///
/// It has no `Drop` that tells the server of a transaction left open. A call that was dropped has taken the stream's baton
/// with it, so no request can name the stream; where the baton is here, a close that goes out and isn't waited for reaches
/// the stream only sometimes ("libSQL's async half (#211)" in `notes/decisions/async-drivers.md`).
pub struct AsyncLibsqlConnection {
    session: Session,
    reactor: Reactor,
}

impl AsyncLibsqlConnection {
    pub(crate) fn new(options: LibsqlOptions, reactor: Reactor) -> AsyncLibsqlConnection {
        AsyncLibsqlConnection { session: Session::new(options), reactor }
    }

    /// Sends `exchange` and gives the server's result for each of its requests. Dropped halfway, it closes its HTTP
    /// connection, or resets its HTTP/2 stream, and leaves the session with no stream.
    async fn exchange(&mut self, exchange: &Exchange) -> Result<Vec<Json>, DbError> {
        let mut answered = self.session.client().send_async(&self.reactor, &exchange.request).await;
        if exchange.goes_again(&answered) {
            answered = self.session.client().send_async(&self.reactor, &exchange.request).await;
        }
        self.session.answered(exchange, answered)
    }

    async fn run(&mut self, sql: &str, params: &[Value], want_rows: bool) -> Result<wire::Outcome, DbError> {
        let exchange = self.session.statement(sql, params, want_rows)?;
        outcome(self.exchange(&exchange).await?)
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let ending = self.session.end(commit)?;
        let answered = match &ending.exchange {
            Some(exchange) => Some(self.exchange(exchange).await),
            None => None,
        };
        self.session.ended(ending, answered)
    }
}

impl AsyncConnection for AsyncLibsqlConnection {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        Box::pin(async move { Ok(self.run(sql, params, false).await?.affected) })
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        Box::pin(async move { Ok(self.run(sql, params, true).await?.into_rows()) })
    }

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move {
            let exchange = self.session.script(sql)?;
            done(self.exchange(&exchange).await?)
        })
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], key: &'a str) -> Waiting<'a, i64> {
        Box::pin(async move {
            if let Keyed::ByRowid = keyed(sql)? {
                if let Some(id) = rowid_of(self.run(&returning_rowid(sql), params, false).await)? {
                    return Ok(id);
                }
            }
            returned_key(self.query(&returning_integer(sql, key), params).await, key)
        })
    }

    fn execute_many<'a>(&'a mut self, sql: &'a str, batch: &'a [Vec<Value>]) -> Waiting<'a, u64> {
        Box::pin(async move {
            let mut total = 0u64;
            for rows in batch.chunks(BATCH_ROWS) {
                let exchange = self.session.batch(sql, rows)?;
                let results = self.exchange(&exchange).await?;
                total = total.saturating_add(self.session.batched(results, rows.len())?);
            }
            Ok(total)
        })
    }

    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        Box::pin(async move {
            let exchange = self.session.begin(options)?;
            let answered = self.exchange(&exchange).await;
            self.session.begun(answered)
        })
    }

    fn lock<'a>(&'a mut self, _name: &'a str) -> Waiting<'a, Lock> {
        Box::pin(async move {
            let exchange = self.session.lock()?;
            let answered = self.exchange(&exchange).await;
            self.session.locked(answered)
        })
    }

    fn commit(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.end(true))
    }

    fn rollback(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.end(false))
    }

    /// Each reply in a transaction says it, so nothing ever has to ask.
    fn in_transaction(&self) -> Option<bool> {
        Some(self.session.in_transaction())
    }
}
