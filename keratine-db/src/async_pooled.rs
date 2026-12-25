//! One connection of an `AsyncDatabase`: `PooledConnection` with futures in place of calls that block.
//!
//! What a future adds is that it may be dropped at any wait. A call that was dropped leaves a reply that nobody read, and
//! a transaction or a lock that was dropped leaves it open, so either breaks the connection: nothing more runs on it, and
//! it is closed.

use std::sync::Arc;
use std::time::Instant;

use crate::async_pool::Place;
use crate::pooled::{no_rows, that_many};
use crate::{AsyncConnection, BatchParams, DbError, ErrorKind, Fetch, Params, Row, StatementEvent, StatementKind, StatementObserver, TransactionOptions, Value};

/// A connection borrowed from an `AsyncDatabase`'s pool, for one future, which goes back to the pool when dropped.
///
/// It has `PooledConnection`'s methods, and each statement is timed, shown to the observer and refused on a broken
/// connection as there. **A statement whose future is dropped before it is ready breaks the connection**, since its reply
/// may still come: every later call is a connection error, and the connection is closed instead of returned. The database
/// may have run the statement all the same.
pub struct AsyncPooledConnection {
    place: Place,
    observer: Option<Arc<dyn StatementObserver>>,
    fetch: Fetch,
    /// Set before each call and cleared when its reply has been read, so that a call that never ends leaves it set.
    is_broken: bool,
    /// How many transactions are open on it, each inside the one before.
    depth: usize,
    /// A savepoint couldn't be rolled back to or released, so the transaction around it must not commit what the
    /// savepoint's closure did: its caller was told that it failed.
    must_roll_back: bool,
    /// The kind of the last call's error, if it failed.
    failed: Option<ErrorKind>,
    /// What every statement is told once the database has ended the transaction by itself, until `transaction` returns.
    lost: Option<DbError>,
    /// `with_lock` holds a lock on it.
    pub(crate) holds_lock: bool,
}

/// One call of the driver that has begun. `finish` ends it; dropped before that, it tells the observer that nobody waited
/// for the reply, and leaves the connection broken.
pub(crate) struct Call<'a> {
    connection: &'a mut AsyncPooledConnection,
    written: &'a str,
    kind: StatementKind,
    started: Instant,
    is_finished: bool,
}

impl Call<'_> {
    pub(crate) fn driver(&mut self) -> &mut Box<dyn AsyncConnection> {
        self.connection.driver()
    }

    /// Shows the call to the observer, and leaves the connection broken only if it failed with a connection error.
    pub(crate) fn finish<T, R: FnOnce(&T) -> Option<u64>>(mut self, result: Result<T, DbError>, rows: R) -> Result<T, DbError> {
        self.is_finished = true;
        match &result {
            Ok(value) => self.tell(rows(value), None),
            Err(error) => self.tell(None, Some(error)),
        }
        self.connection.failed = result.as_ref().err().map(|error| error.kind());
        self.connection.is_broken = self.connection.failed == Some(ErrorKind::Connection);
        result
    }

    fn tell(&self, rows: Option<u64>, error: Option<&DbError>) {
        if let Some(observer) = &self.connection.observer {
            let elapsed = self.started.elapsed();
            observer.statement(&StatementEvent { target: &self.connection.place.pool.target, sql: self.written, kind: self.kind, rows, error, elapsed });
        }
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        if !self.is_finished {
            self.tell(None, Some(&DbError::connection("the call was dropped before its reply came, so the database may still have run it")));
        }
    }
}

impl AsyncPooledConnection {
    pub(crate) fn new(place: Place, observer: Option<Arc<dyn StatementObserver>>, fetch: Fetch) -> AsyncPooledConnection {
        AsyncPooledConnection { place, observer, fetch, is_broken: false, depth: 0, must_roll_back: false, failed: None, lost: None, holds_lock: false }
    }

    fn driver(&mut self) -> &mut Box<dyn AsyncConnection> {
        match &mut self.place.connection {
            Some(connection) => connection,
            None => unreachable!("a pooled connection is present until it is dropped"),
        }
    }

    /// Whether the driver knows of a transaction that is open, or `None` if it would have to ask.
    fn known(&self) -> Option<bool> {
        self.place.connection.as_ref().and_then(|connection| connection.in_transaction())
    }

    /// Begins one call of the driver, which everything that reaches it does, and which is shown to the observer as the
    /// statement `written`. The connection counts as broken until `Call::finish`.
    ///
    /// It refuses on a broken connection, COMMIT and ROLLBACK included, and inside a transaction that the database has
    /// ended, as `PooledConnection::observed` does.
    pub(crate) async fn call<'a>(&'a mut self, written: &'a str, kind: StatementKind) -> Result<Call<'a>, DbError> {
        if self.is_broken {
            return Err(DbError::connection("an earlier call broke this database connection, or was dropped before its reply came, so nothing more runs on it"));
        }
        if self.depth > 0 {
            self.check_transaction().await?;
        }
        self.is_broken = true;
        Ok(Call { connection: self, written, kind, started: Instant::now(), is_finished: false })
    }

    /// Has the driver ask whether a transaction is open, if the last reply didn't say. The connection is broken if it can't
    /// learn it.
    async fn learn(&mut self) -> Result<(), DbError> {
        if self.known().is_some() {
            return Ok(());
        }
        self.is_broken = true;
        self.driver().ask_in_transaction().await?;
        self.is_broken = self.known().is_none();
        Ok(())
    }

    /// `result`, once it is known whether a transaction is open. Inside `transaction` that waits for the next call, since the
    /// ROLLBACK that mostly comes next needs no answer; outside, the connection may be dropped next, which can't ask.
    pub(crate) async fn settled<T>(&mut self, result: Result<T, DbError>) -> Result<T, DbError> {
        if self.depth == 0 && result.is_err() && !self.is_broken {
            let _ = self.learn().await;
        }
        result
    }

    /// An error if the transaction that `enter` started is no longer open, as in `PooledConnection`.
    async fn check_transaction(&mut self) -> Result<(), DbError> {
        self.learn().await?;
        if self.lost.is_none() && self.known() == Some(false) {
            let kind = if self.failed == Some(ErrorKind::Concurrency) { ErrorKind::Concurrency } else { ErrorKind::Statement };
            self.lost = Some(DbError::new(kind, "the transaction had ended before this: the database rolled it back over an error, or a statement in it ended it"));
        }
        match &self.lost {
            Some(lost) => Err(lost.clone()),
            None => Ok(()),
        }
    }

    /// Runs one statement that returns no rows, binding `params` to its placeholders; returns how many rows it
    /// changed, as `JdbcTemplate::update` does.
    pub async fn execute<P: Params>(&mut self, sql: &str, params: P) -> Result<u64, DbError> {
        let (positional, values) = params.into_bound(sql)?;
        let mut call = self.call(sql, StatementKind::Execute).await?;
        let result = call.driver().execute(&positional, &values).await;
        let result = call.finish(result, that_many);
        self.settled(result).await
    }

    /// Runs one statement and returns all its rows.
    pub async fn query<P: Params>(&mut self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        let (positional, values) = params.into_bound(sql)?;
        let mut call = self.call(sql, StatementKind::Query).await?;
        let result = call.driver().query(&positional, &values).await;
        let result = call.finish(result, |rows: &Vec<Row>| Some(rows.len() as u64));
        self.settled(result).await
    }

    /// The first row, or `None` if there is none.
    pub async fn query_one<P: Params>(&mut self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        let mut rows = self.query(sql, params).await?;
        Ok(if rows.is_empty() { None } else { Some(rows.swap_remove(0)) })
    }

    /// Each row turned into a `T` by `map`, as a `RowMapper` does.
    pub async fn query_map<T, P, F>(&mut self, sql: &str, params: P, mut map: F) -> Result<Vec<T>, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        let rows = self.query(sql, params).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(map(row)?);
        }
        Ok(out)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`, on every database.
    ///
    /// It is for an INSERT of one row. Of several, each database gives the id that it has: PostgreSQL and MySQL the
    /// first row's, SQLite and libSQL the last one's, and the others can't be worked out from it.
    pub async fn insert<P: Params>(&mut self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        let (positional, values) = params.into_bound(sql)?;
        let mut call = self.call(sql, StatementKind::Execute).await?;
        let result = call.driver().insert(&positional, &values, key).await;
        let result = call.finish(result, |_: &i64| Some(1));
        self.settled(result).await
    }

    /// Hands each row to `each` as it arrives, keeping none, fetched as `set_fetch` or the connection's options say;
    /// returns the count. `each` runs between two waits and is no future, so it may not block.
    pub async fn query_each<P, F>(&mut self, sql: &str, params: P, mut each: F) -> Result<u64, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<(), DbError> + Send,
    {
        let (positional, values) = params.into_bound(sql)?;
        let fetch = self.fetch;
        let mut call = self.call(sql, StatementKind::Query).await?;
        let result = call.driver().query_each(&positional, &values, fetch, &mut each).await;
        let result = call.finish(result, that_many);
        self.settled(result).await
    }

    /// Runs one statement for each element of `batch`, a list of values or a `NamedParams` each; returns the rows
    /// changed in all. With names, every element has to make the same SQL, so a list bound in one has the same
    /// length in all.
    pub async fn execute_many<B: BatchParams>(&mut self, sql: &str, batch: B) -> Result<u64, DbError> {
        let (positional, rows) = batch.into_bound(sql)?;
        let mut call = self.call(sql, StatementKind::Execute).await?;
        let result = call.driver().execute_many(&positional, &rows).await;
        let result = call.finish(result, that_many);
        self.settled(result).await
    }

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    pub async fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut call = self.call(sql, StatementKind::Batch).await?;
        let result = call.driver().execute_batch(sql).await;
        let result = call.finish(result, no_rows);
        self.settled(result).await
    }

    /// How `query_each` fetches rows on this connection from now on, as `JdbcTemplate::setFetchSize` sets it.
    /// A connection starts with the setting of the `AsyncDatabase` it came from.
    pub fn set_fetch(&mut self, fetch: Fetch) {
        self.fetch = fetch;
    }

    pub fn fetch(&self) -> Fetch {
        self.fetch
    }

    /// Whether a transaction is open on this connection.
    pub fn in_transaction(&self) -> bool {
        self.depth > 0
    }

    pub(crate) fn reactor(&self) -> kera_async::Reactor {
        self.place.pool.reactor.clone()
    }

    /// Starts a transaction, or a savepoint inside the one that is open, whose name it returns.
    pub(crate) async fn enter(&mut self, options: &TransactionOptions) -> Result<Option<String>, DbError> {
        if self.depth == 0 {
            let written = options.begin_sql();
            let mut call = self.call(&written, StatementKind::Transaction).await?;
            let result = call.driver().begin(options).await;
            let result = call.finish(result, no_rows);
            self.settled(result).await?;
            self.entered();
            return Ok(None);
        }
        if !options.is_default() {
            return Err(DbError::usage("a transaction inside another is a savepoint, which takes no isolation level and is not read-only by itself"));
        }
        let name = format!("keratine_{}", self.depth);
        let written = format!("SAVEPOINT {}", name);
        let mut call = self.call(&written, StatementKind::Transaction).await?;
        let result = call.driver().savepoint(&name).await;
        let result = call.finish(result, no_rows);
        self.settled(result).await?;
        self.depth += 1;
        Ok(Some(name))
    }

    /// Notes that a transaction has been opened.
    pub(crate) fn entered(&mut self) {
        self.depth = 1;
        self.must_roll_back = false;
        self.lost = None;
    }

    /// Has the connection closed when it is dropped, and run nothing more until then.
    pub(crate) fn give_up(&mut self) {
        self.is_broken = true;
    }

    /// Ends what `enter` started: the transaction if `savepoint` is `None`, and that savepoint otherwise.
    pub(crate) async fn leave(&mut self, savepoint: &Option<String>, commit: bool) -> Result<(), DbError> {
        self.depth = self.depth.saturating_sub(1);
        let name = match savepoint {
            Some(name) => name,
            None => return self.end(commit).await,
        };
        let result = self.leave_savepoint(name, commit).await;
        if result.is_err() {
            self.must_roll_back = true;
        }
        result
    }

    async fn leave_savepoint(&mut self, name: &str, commit: bool) -> Result<(), DbError> {
        let written = if commit { format!("RELEASE SAVEPOINT {}", name) } else { format!("ROLLBACK TO SAVEPOINT {}", name) };
        let mut call = self.call(&written, StatementKind::Transaction).await?;
        let result = if commit { call.driver().release_savepoint(name).await } else { call.driver().rollback_to_savepoint(name).await };
        let result = call.finish(result, no_rows);
        self.settled(result).await
    }

    /// Commits or rolls back the transaction itself. One that the database has ended can't be committed, and gets a
    /// ROLLBACK all the same, for what the driver keeps of it.
    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let lost = if commit && !self.is_broken { self.check_transaction().await.err() } else { None };
        let refused = commit && self.must_roll_back;
        self.must_roll_back = false;
        self.lost = None;
        let result = if commit && !refused && lost.is_none() { self.commit().await } else { self.roll_back().await };
        if result.is_err() && !self.is_broken {
            // A transaction that didn't end as asked may still be open: end it, or let the connection run nothing more.
            self.end_what_is_open().await;
        }
        if let Some(lost) = lost {
            return Err(lost);
        }
        if refused {
            return Err(DbError::statement("the transaction was rolled back, since a savepoint inside it could not be ended"));
        }
        result
    }

    async fn commit(&mut self) -> Result<(), DbError> {
        let mut call = self.call("COMMIT", StatementKind::Transaction).await?;
        let result = call.driver().commit().await;
        let result = call.finish(result, no_rows);
        self.settled(result).await
    }

    async fn roll_back(&mut self) -> Result<(), DbError> {
        let mut call = self.call("ROLLBACK", StatementKind::Transaction).await?;
        let result = call.driver().rollback().await;
        let result = call.finish(result, no_rows);
        self.settled(result).await
    }

    /// Rolls back a transaction that is open, as one that a script or a statement of the application's own left; the
    /// connection is broken if one may be open still. The connection's drop closes it instead, since nothing can wait there.
    pub(crate) async fn end_what_is_open(&mut self) {
        if !self.is_broken && self.known() == Some(true) {
            let result = self.roll_back().await;
            self.is_broken = result.is_err() || self.known() != Some(false);
        }
    }

    /// Ends the connection's use by a single call of `AsyncDatabase`'s, whose result this gives.
    pub(crate) async fn done_with<T, E>(mut self, result: Result<T, E>) -> Result<T, E> {
        self.end_what_is_open().await;
        result
    }
}

impl Drop for AsyncPooledConnection {
    /// Lets the connection go back to the pool if its last reply has been read and no transaction is open on it, and has it
    /// closed otherwise, which `Place` does.
    fn drop(&mut self) {
        self.place.may_rest = !self.is_broken && self.known() == Some(false);
    }
}
