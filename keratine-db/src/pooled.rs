use std::sync::Arc;
use std::time::Instant;

use crate::pool::Pool;
use crate::{Connection, DbError, ErrorKind, Fetch, NamedConnection, Row, StatementEvent, StatementKind, StatementObserver, TransactionOptions, Value};

/// A connection borrowed from the pool, for one thread, which goes back to the pool when dropped.
///
/// This is where every statement runs: `Database` takes one of these for each call, and a `Transaction` holds one
/// until it ends. Each statement is timed and shown to the observer here, and a connection error marks the connection
/// broken, so that it is closed instead of returned.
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
}

fn no_rows<T>(_: &T) -> Option<u64> {
    None
}

fn that_many(rows: &u64) -> Option<u64> {
    Some(*rows)
}

impl PooledConnection {
    pub(crate) fn new(connection: Box<dyn Connection>, pool: Arc<Pool>, observer: Option<Arc<dyn StatementObserver>>, fetch: Fetch) -> PooledConnection {
        PooledConnection { connection: Some(connection), pool, observer, fetch, is_broken: false, depth: 0, must_roll_back: false }
    }

    fn inner(&mut self) -> &mut Box<dyn Connection> {
        match &mut self.connection {
            Some(connection) => connection,
            None => unreachable!("a pooled connection is present until it is dropped"),
        }
    }

    /// Runs one call of the driver, shows it to the observer as the statement `written`, and marks the connection
    /// broken if it failed with a connection error. Everything that reaches the driver goes through here.
    fn observed<T, R, F>(&mut self, written: &str, kind: StatementKind, rows: R, run: F) -> Result<T, DbError>
    where
        R: FnOnce(&T) -> Option<u64>,
        F: FnOnce(&mut Box<dyn Connection>) -> Result<T, DbError>,
    {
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
        if let Err(error) = &result {
            if error.kind() == ErrorKind::Connection {
                self.is_broken = true;
            }
        }
        result
    }

    // The five statements below take the SQL twice: `sql` is what the driver runs, with `?` placeholders, and
    // `written` is what the application wrote and the observer sees, which differs when it wrote `:name`s.

    pub(crate) fn run_execute(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        self.observed(written, StatementKind::Execute, that_many, |connection| connection.execute(sql, params))
    }

    pub(crate) fn run_query(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.observed(written, StatementKind::Query, |rows: &Vec<Row>| Some(rows.len() as u64), |connection| connection.query(sql, params))
    }

    pub(crate) fn run_insert(&mut self, written: &str, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.observed(written, StatementKind::Execute, |_: &i64| Some(1), |connection| connection.insert(sql, params, key))
    }

    pub(crate) fn run_query_each(&mut self, written: &str, sql: &str, params: &[Value], each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        let fetch = self.fetch;
        self.observed(written, StatementKind::Query, that_many, |connection| connection.query_each(sql, params, fetch, each))
    }

    pub(crate) fn run_execute_many(&mut self, written: &str, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.observed(written, StatementKind::Execute, that_many, |connection| connection.execute_many(sql, batch))
    }

    /// Runs one statement that returns no rows, binding `params` to its `?` placeholders in order; returns how many
    /// rows it changed, as `JdbcTemplate::update` does.
    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        self.run_execute(sql, sql, params)
    }

    /// Runs one statement and returns all its rows.
    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.run_query(sql, sql, params)
    }

    /// The first row, or `None` if there is none.
    pub fn query_one(&mut self, sql: &str, params: &[Value]) -> Result<Option<Row>, DbError> {
        Ok(first(self.query(sql, params)?))
    }

    /// Each row turned into a `T` by `map`, as a `RowMapper` does.
    pub fn query_map<T, F>(&mut self, sql: &str, params: &[Value], map: F) -> Result<Vec<T>, DbError>
    where
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        map_rows(self.query(sql, params)?, map)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`, on every database.
    pub fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.run_insert(sql, sql, params, key)
    }

    /// Hands each row to `each` as it arrives, keeping none, fetched as `set_fetch` or the connection's options say;
    /// returns the count.
    pub fn query_each<F>(&mut self, sql: &str, params: &[Value], mut each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.run_query_each(sql, sql, params, &mut each)
    }

    /// Runs one statement for each list of parameters in `batch`; returns the rows changed in all.
    pub fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.run_execute_many(sql, sql, batch)
    }

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    pub fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.observed(sql, StatementKind::Batch, no_rows, |connection| connection.execute_batch(sql))
    }

    /// This connection for SQL with `:name` placeholders, beside its `?` ones.
    pub fn named(&mut self) -> NamedConnection<'_> {
        NamedConnection::new(self)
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
            self.depth = 1;
            self.must_roll_back = false;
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

    /// Commits or rolls back the transaction itself.
    fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let refused = commit && self.must_roll_back;
        self.must_roll_back = false;
        let result = if commit && !refused {
            self.observed("COMMIT", StatementKind::Transaction, no_rows, |connection| connection.commit())
        } else {
            self.observed("ROLLBACK", StatementKind::Transaction, no_rows, |connection| connection.rollback())
        };
        if result.is_err() {
            // A transaction that didn't end as asked may still be open; don't hand that connection to anyone else.
            self.is_broken = true;
        }
        if refused {
            return Err(DbError::statement("the transaction was rolled back, since a savepoint inside it could not be ended"));
        }
        result
    }
}

/// The first of `rows`, if there is one.
pub(crate) fn first(mut rows: Vec<Row>) -> Option<Row> {
    if rows.is_empty() { None } else { Some(rows.swap_remove(0)) }
}

/// Each of `rows` turned into a `T` by `map`, up to the first that fails.
pub(crate) fn map_rows<T, F>(rows: Vec<Row>, mut map: F) -> Result<Vec<T>, DbError>
where
    F: FnMut(&Row) -> Result<T, DbError>,
{
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(map(row)?);
    }
    Ok(out)
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let connection = self.connection.take();
        if self.is_broken {
            drop(connection);
            self.pool.give_back(None);
        } else {
            self.pool.give_back(connection);
        }
    }
}
