use std::sync::Arc;

use crate::pool::Pool;
use crate::{BatchParams, Connect, DbError, DbTarget, Fetch, Params, PoolConfig, PoolState, PoolView, PooledConnection, Row, StatementObserver, Transaction, TransactionOptions};

/// A pool of connections, shared by cloning. This is what an application holds and passes to its services, as it
/// would a `JdbcTemplate`.
///
/// Each statement method takes a connection from the pool, runs the statement on it as `PooledConnection`'s method
/// of the same name does, and gives the connection back. Statements that belong together run in `transaction`, or
/// on one `connection`.
///
/// A statement's parameters are any `Params`: `params![…]` for `?` placeholders, as a `JdbcTemplate` takes them, or
/// `named_params! { … }` for `:name` ones, as a `NamedParameterJdbcTemplate` does.
#[derive(Clone)]
pub struct Database {
    pool: Arc<Pool>,
    observer: Option<Arc<dyn StatementObserver>>,
    fetch: Fetch,
}

impl Database {
    /// A pool that opens connections through `connector` as callers need them, at most `config.max_connections`
    /// and no more than the connector's `connection_limit`.
    pub fn new<C: Connect + 'static>(connector: C, config: PoolConfig) -> Database {
        Database { pool: Arc::new(Pool::new(connector, config)), observer: None, fetch: Fetch::Configured }
    }

    /// This pool with an observer that sees every statement run through it, and through its clones made after.
    /// The observer is shown the pool first, through `StatementObserver::observing`.
    pub fn observed<O: StatementObserver + 'static>(mut self, observer: O) -> Database {
        observer.observing(&self.view());
        let observer: Arc<dyn StatementObserver> = Arc::new(observer);
        self.observer = Some(observer);
        self
    }

    /// This pool with `query_each` fetching rows as `fetch` says, in place of what the URL's options say, as a
    /// `JdbcTemplate` with its own fetch size: `db.with_fetch(Fetch::Cursor(1000)).query_each(…)`.
    pub fn with_fetch(&self, fetch: Fetch) -> Database {
        Database { pool: self.pool.clone(), observer: self.observer.clone(), fetch }
    }

    /// What the pool's connections are to.
    pub fn target(&self) -> &DbTarget {
        &self.pool.target
    }

    /// How the pool's connections stand now.
    pub fn state(&self) -> PoolState {
        self.pool.state()
    }

    /// A handle on the pool's state that holds no connection and no observer.
    pub fn view(&self) -> PoolView {
        PoolView::new(self.pool.clone())
    }

    /// A connection for this thread alone, which goes back to the pool when dropped.
    pub fn connection(&self) -> Result<PooledConnection, DbError> {
        Ok(PooledConnection::new(self.pool.acquire()?, self.pool.clone(), self.observer.clone(), self.fetch))
    }

    /// Runs one statement that returns no rows; returns how many rows it changed.
    pub fn execute<P: Params>(&self, sql: &str, params: P) -> Result<u64, DbError> {
        self.connection()?.execute(sql, params)
    }

    pub fn query<P: Params>(&self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        self.connection()?.query(sql, params)
    }

    /// The first row, or `None` if there is none.
    pub fn query_one<P: Params>(&self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        self.connection()?.query_one(sql, params)
    }

    /// Each row turned into a `T` by `map`.
    pub fn query_map<T, P, F>(&self, sql: &str, params: P, map: F) -> Result<Vec<T>, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        self.connection()?.query_map(sql, params, map)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`, on every database.
    ///
    /// It is for an INSERT of one row. Of several, each database gives the id that it has: PostgreSQL and MySQL the
    /// first row's, SQLite and libSQL the last one's, and the others can't be worked out from it.
    pub fn insert<P: Params>(&self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        self.connection()?.insert(sql, params, key)
    }

    /// Hands each row to `each` as it arrives, keeping none, fetched as `with_fetch` or the URL's options say;
    /// returns the count.
    pub fn query_each<P, F>(&self, sql: &str, params: P, each: F) -> Result<u64, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.connection()?.query_each(sql, params, each)
    }

    /// Runs one statement for each element of `batch`, a list of values or a `NamedParams` each; returns the rows
    /// changed in all.
    pub fn execute_many<B: BatchParams>(&self, sql: &str, batch: B) -> Result<u64, DbError> {
        self.connection()?.execute_many(sql, batch)
    }

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    pub fn execute_batch(&self, sql: &str) -> Result<(), DbError> {
        self.connection()?.execute_batch(sql)
    }

    /// Runs `work` in a transaction on one connection: COMMIT if it returns `Ok`, ROLLBACK if it returns `Err`, as
    /// `TransactionTemplate::execute` does.
    ///
    /// The error type is the caller's, so a handler can return its own errors from inside, as long as a `DbError`
    /// converts into it. A statement run on this `Database` from inside `work`, and not on its `Transaction`, takes
    /// another connection and is outside the transaction.
    pub fn transaction<T, E, F>(&self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Transaction) -> Result<T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work)
    }

    /// `transaction`, started with an isolation level or read-only.
    pub fn transaction_with<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Transaction) -> Result<T, E>,
    {
        self.connection()?.transaction_with(options, work)
    }
}
