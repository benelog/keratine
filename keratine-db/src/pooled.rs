use std::sync::Arc;
use std::time::Instant;

use crate::pool::Pool;
use crate::{BatchParams, Connection, DbError, ErrorKind, Fetch, Params, Row, StatementEvent, StatementKind, StatementObserver, TransactionOptions, Value};

/// A connection borrowed from the pool, for one thread, which goes back to the pool when dropped.
///
/// This is where every statement runs: `Database` takes one of these for each call, and a `Transaction` holds one
/// until it ends. Each statement is timed and shown to the observer here, and a connection error marks the connection
/// broken: every later call on it is a connection error too, and it is closed instead of returned.
///
/// A statement's parameters are any `Params`: `params![…]` for `?` placeholders, or `named_params! { … }` for `:name`
/// ones, which become `?`s before the driver sees the SQL.
pub struct PooledConnection {
    connection: Option<Box<dyn Connection>>,
    pool: Arc<Pool>,
    observer: Option<Arc<dyn StatementObserver>>,
    fetch: Fetch,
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

pub(crate) fn no_rows<T>(_: &T) -> Option<u64> {
    None
}

pub(crate) fn that_many(rows: &u64) -> Option<u64> {
    Some(*rows)
}

impl PooledConnection {
    pub(crate) fn new(connection: Box<dyn Connection>, pool: Arc<Pool>, observer: Option<Arc<dyn StatementObserver>>, fetch: Fetch) -> PooledConnection {
        PooledConnection { connection: Some(connection), pool, observer, fetch, is_broken: false, depth: 0, must_roll_back: false, failed: None, lost: None, holds_lock: false }
    }

    fn inner(&mut self) -> &mut Box<dyn Connection> {
        match &mut self.connection {
            Some(connection) => connection,
            None => unreachable!("a pooled connection is present until it is dropped"),
        }
    }

    /// Runs one call of the driver, shows it to the observer as the statement `written`, and marks the connection
    /// broken if it failed with a connection error. Everything that reaches the driver goes through here.
    ///
    /// On a broken connection nothing runs, COMMIT and ROLLBACK included: the reply to the call that failed may still
    /// come, and the next call would read it as its own. Nor does anything run inside a transaction that the database
    /// has ended, where it would commit by itself.
    pub(crate) fn observed<T, R, F>(&mut self, written: &str, kind: StatementKind, rows: R, run: F) -> Result<T, DbError>
    where
        R: FnOnce(&T) -> Option<u64>,
        F: FnOnce(&mut Box<dyn Connection>) -> Result<T, DbError>,
    {
        if self.is_broken {
            return Err(DbError::connection("an earlier call broke this database connection, so nothing more runs on it"));
        }
        if self.depth > 0 {
            self.check_transaction()?;
        }
        let started = Instant::now();
        let result = run(self.inner());
        if let Some(observer) = &self.observer {
            let elapsed = started.elapsed();
            let (rows, error) = match &result {
                Ok(value) => (rows(value), None),
                Err(error) => (None, Some(error)),
            };
            observer.statement(&StatementEvent { target: &self.pool.target, sql: written, kind, rows, error, elapsed });
        }
        self.failed = result.as_ref().err().map(|error| error.kind());
        if self.failed == Some(ErrorKind::Connection) {
            self.is_broken = true;
        }
        result
    }

    /// An error if the transaction that `enter` started is no longer open: the database rolled it back, as MySQL does
    /// with a deadlock's victim and SQLite with `INSERT OR ROLLBACK`, or a statement of the application's ended it, as
    /// COMMIT does and DDL on MySQL. The error is `Concurrency` if the statement before failed with that.
    fn check_transaction(&mut self) -> Result<(), DbError> {
        if let Some(lost) = &self.lost {
            return Err(lost.clone());
        }
        match self.inner().in_transaction() {
            Ok(Some(false)) => {
                let kind = if self.failed == Some(ErrorKind::Concurrency) { ErrorKind::Concurrency } else { ErrorKind::Statement };
                let lost = DbError::new(kind, "the transaction had ended before this: the database rolled it back over an error, or a statement in it ended it");
                self.lost = Some(lost.clone());
                Err(lost)
            }
            Ok(_) => Ok(()),
            Err(error) => {
                // A driver that can't learn it from the database has lost step with it.
                self.is_broken = true;
                Err(error)
            }
        }
    }

    // The five statements below take the SQL twice: `sql` is what the driver runs, with `?` placeholders, and
    // `written` is what the application wrote and the observer sees, which differs when it wrote `:name`s.

    fn run_execute(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        self.observed(written, StatementKind::Execute, that_many, |connection| connection.execute(sql, params))
    }

    fn run_query(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.observed(written, StatementKind::Query, |rows: &Vec<Row>| Some(rows.len() as u64), |connection| connection.query(sql, params))
    }

    fn run_insert(&mut self, written: &str, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.observed(written, StatementKind::Execute, |_: &i64| Some(1), |connection| connection.insert(sql, params, key))
    }

    fn run_query_each(&mut self, written: &str, sql: &str, params: &[Value], each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        let fetch = self.fetch;
        self.observed(written, StatementKind::Query, that_many, |connection| connection.query_each(sql, params, fetch, each))
    }

    fn run_execute_many(&mut self, written: &str, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.observed(written, StatementKind::Execute, that_many, |connection| connection.execute_many(sql, batch))
    }

    /// Runs one statement that returns no rows, binding `params` to its placeholders; returns how many rows it
    /// changed, as `JdbcTemplate::update` does.
    pub fn execute<P: Params>(&mut self, sql: &str, params: P) -> Result<u64, DbError> {
        params.bind(sql, |positional, values| self.run_execute(sql, positional, values))
    }

    /// Runs one statement and returns all its rows.
    pub fn query<P: Params>(&mut self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        params.bind(sql, |positional, values| self.run_query(sql, positional, values))
    }

    /// The first row, or `None` if there is none.
    pub fn query_one<P: Params>(&mut self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        let mut rows = self.query(sql, params)?;
        Ok(if rows.is_empty() { None } else { Some(rows.swap_remove(0)) })
    }

    /// Each row turned into a `T` by `map`, as a `RowMapper` does.
    pub fn query_map<T, P, F>(&mut self, sql: &str, params: P, mut map: F) -> Result<Vec<T>, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        let rows = self.query(sql, params)?;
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
    pub fn insert<P: Params>(&mut self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        params.bind(sql, |positional, values| self.run_insert(sql, positional, values, key))
    }

    /// Hands each row to `each` as it arrives, keeping none, fetched as `set_fetch` or the connection's options say;
    /// returns the count.
    pub fn query_each<P, F>(&mut self, sql: &str, params: P, mut each: F) -> Result<u64, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        params.bind(sql, |positional, values| self.run_query_each(sql, positional, values, &mut each))
    }

    /// Runs one statement for each element of `batch`, a list of values or a `NamedParams` each; returns the rows
    /// changed in all. With names, every element has to make the same SQL, so a list bound in one has the same
    /// length in all.
    pub fn execute_many<B: BatchParams>(&mut self, sql: &str, batch: B) -> Result<u64, DbError> {
        batch.bind(sql, |positional, rows| self.run_execute_many(sql, positional, rows))
    }

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    pub fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.observed(sql, StatementKind::Batch, no_rows, |connection| connection.execute_batch(sql))
    }

    /// How `query_each` fetches rows on this connection from now on, as `JdbcTemplate::setFetchSize` sets it.
    /// A connection starts with the setting of the `Database` it came from.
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

    /// Starts a transaction, or a savepoint inside the one that is open, whose name it returns.
    pub(crate) fn enter(&mut self, options: &TransactionOptions) -> Result<Option<String>, DbError> {
        if self.depth == 0 {
            self.observed(&options.begin_sql(), StatementKind::Transaction, no_rows, |connection| connection.begin(options))?;
            self.entered();
            return Ok(None);
        }
        if !options.is_default() {
            return Err(DbError::usage("a transaction inside another is a savepoint, which takes no isolation level and is not read-only by itself"));
        }
        let name = format!("keratine_{}", self.depth);
        self.observed(&format!("SAVEPOINT {}", name), StatementKind::Transaction, no_rows, |connection| connection.savepoint(&name))?;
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
    pub(crate) fn leave(&mut self, savepoint: &Option<String>, commit: bool) -> Result<(), DbError> {
        self.depth = self.depth.saturating_sub(1);
        let name = match savepoint {
            Some(name) => name,
            None => return self.end(commit),
        };
        let result = if commit {
            self.observed(&format!("RELEASE SAVEPOINT {}", name), StatementKind::Transaction, no_rows, |connection| connection.release_savepoint(name))
        } else {
            self.observed(&format!("ROLLBACK TO SAVEPOINT {}", name), StatementKind::Transaction, no_rows, |connection| connection.rollback_to_savepoint(name))
        };
        if result.is_err() {
            self.must_roll_back = true;
        }
        result
    }

    /// Commits or rolls back the transaction itself. One that the database has ended can't be committed, and gets a
    /// ROLLBACK all the same, for what the driver keeps of it.
    fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let lost = if commit && !self.is_broken { self.check_transaction().err() } else { None };
        let refused = commit && self.must_roll_back;
        self.must_roll_back = false;
        self.lost = None;
        let result = if commit && !refused && lost.is_none() {
            self.observed("COMMIT", StatementKind::Transaction, no_rows, |connection| connection.commit())
        } else {
            self.observed("ROLLBACK", StatementKind::Transaction, no_rows, |connection| connection.rollback())
        };
        if result.is_err() && !self.is_broken {
            // A transaction that didn't end as asked may still be open, as SQLite's is when a deferred foreign key
            // refuses its COMMIT: end it, or let the connection run nothing more if that can't be known.
            let is_told = matches!(self.inner().in_transaction(), Ok(Some(_)));
            self.is_broken = !(is_told && self.end_what_is_open().is_ok());
        }
        if let Some(lost) = lost {
            return Err(lost);
        }
        if refused {
            return Err(DbError::statement("the transaction was rolled back, since a savepoint inside it could not be ended"));
        }
        result
    }

    /// Rolls back a transaction that the driver says is open; an error if one may be open still.
    fn end_what_is_open(&mut self) -> Result<(), DbError> {
        if self.inner().in_transaction()? != Some(true) {
            return Ok(());
        }
        self.observed("ROLLBACK", StatementKind::Transaction, no_rows, |connection| connection.rollback())?;
        if self.inner().in_transaction()? == Some(true) {
            return Err(DbError::statement("the transaction is open after its ROLLBACK"));
        }
        Ok(())
    }
}

impl Drop for PooledConnection {
    /// Gives the connection back to the pool, with no transaction open on it: one that a script or a statement of the
    /// application's own left open is rolled back, and the connection is closed if that fails.
    fn drop(&mut self) {
        if !self.is_broken && self.end_what_is_open().is_err() {
            self.is_broken = true;
        }
        let connection = self.connection.take();
        if self.is_broken {
            drop(connection);
            self.pool.give_back(None);
        } else {
            self.pool.give_back(connection);
        }
    }
}
