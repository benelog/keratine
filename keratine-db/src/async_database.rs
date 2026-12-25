use std::sync::Arc;

use kera_async::Reactor;

use crate::async_pool::{acquire, AsyncPool};
use crate::pool::Viewed;
use crate::{AsyncConnect, AsyncPooledConnection, AsyncTransaction, BatchParams, DbError, DbTarget, Fetch, Params, PoolConfig, PoolState, PoolView, Row, StatementObserver, TransactionOptions, Waiting};

/// A pool of connections whose statements are futures, shared by cloning: a `Database` for `async fn`s, such as Keratine's
/// async handlers. A future that waits for a connection or for the database holds no thread.
///
/// ```ignore
/// let db = AsyncDatabase::new(options, &reactor, PoolConfig::default());
/// let id = db.transaction(|tx| Box::pin(async move {
///     let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id").await?;
///     tx.execute("UPDATE list SET newest = :id", named_params! { id: id }).await?;
///     Ok::<i64, DbError>(id)
/// })).await?;
/// ```
///
/// It has `Database`'s methods, and shares its SQL, `Params`, rows, errors, options and observers. Its connections are its
/// own: a program that uses both has two pools, each with a `max_connections` that counts against the server's.
///
/// **A future may be dropped before it is ready**, by a time limit such as `Reactor::timeout`, or because the client has
/// left. One that waits for a connection loses its place and nothing else; one whose statement had begun, or that had a
/// transaction open, has its connection closed, so nothing of it reaches the next caller. The database may have run that one
/// statement, and rolls a transaction back when it sees the connection's end.
#[derive(Clone)]
pub struct AsyncDatabase {
    pool: Arc<AsyncPool>,
    observer: Option<Arc<dyn StatementObserver>>,
    fetch: Fetch,
}

impl AsyncDatabase {
    /// A pool that opens connections through `connector` as callers need them, at most `config.max_connections`
    /// and no more than the connector's `connection_limit`. They wait on `reactor`, as does the pool for its time limits.
    pub fn new<C: AsyncConnect + 'static>(connector: C, reactor: &Reactor, config: PoolConfig) -> AsyncDatabase {
        AsyncDatabase { pool: Arc::new(AsyncPool::new(connector, reactor, config)), observer: None, fetch: Fetch::Configured }
    }

    /// This pool with an observer that sees every statement run through it, and through its clones made after.
    /// The observer is shown the pool first, through `StatementObserver::observing`.
    ///
    /// It hears of a statement on the thread that polled the future as it became ready, or that dropped it before that.
    pub fn observed<O: StatementObserver + 'static>(mut self, observer: O) -> AsyncDatabase {
        observer.observing(&self.view());
        let observer: Arc<dyn StatementObserver> = Arc::new(observer);
        self.observer = Some(observer);
        self
    }

    /// This pool with `query_each` fetching rows as `fetch` says, in place of what the URL's options say.
    pub fn with_fetch(&self, fetch: Fetch) -> AsyncDatabase {
        AsyncDatabase { pool: self.pool.clone(), observer: self.observer.clone(), fetch }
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

    /// A connection for this future alone, which goes back to the pool when dropped. One on which a script or a statement
    /// of the application's own left a transaction open is closed instead, since a drop can't wait for a ROLLBACK.
    pub async fn connection(&self) -> Result<AsyncPooledConnection, DbError> {
        Ok(AsyncPooledConnection::new(acquire(&self.pool).await?, self.observer.clone(), self.fetch))
    }

    /// Runs one statement that returns no rows; returns how many rows it changed.
    pub async fn execute<P: Params>(&self, sql: &str, params: P) -> Result<u64, DbError> {
        let mut connection = self.connection().await?;
        let result = connection.execute(sql, params).await;
        connection.done_with(result).await
    }

    pub async fn query<P: Params>(&self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        let mut connection = self.connection().await?;
        let result = connection.query(sql, params).await;
        connection.done_with(result).await
    }

    /// The first row, or `None` if there is none.
    pub async fn query_one<P: Params>(&self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        let mut connection = self.connection().await?;
        let result = connection.query_one(sql, params).await;
        connection.done_with(result).await
    }

    /// Each row turned into a `T` by `map`.
    pub async fn query_map<T, P, F>(&self, sql: &str, params: P, map: F) -> Result<Vec<T>, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        let mut connection = self.connection().await?;
        let result = connection.query_map(sql, params, map).await;
        connection.done_with(result).await
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`, on every database.
    ///
    /// It is for an INSERT of one row, as `Database::insert` is.
    pub async fn insert<P: Params>(&self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        let mut connection = self.connection().await?;
        let result = connection.insert(sql, params, key).await;
        connection.done_with(result).await
    }

    /// Hands each row to `each` as it arrives, keeping none, fetched as `with_fetch` or the URL's options say;
    /// returns the count. `each` runs between two waits and is no future, so it may not block.
    pub async fn query_each<P, F>(&self, sql: &str, params: P, each: F) -> Result<u64, DbError>
    where
        P: Params,
        F: FnMut(&Row) -> Result<(), DbError> + Send,
    {
        let mut connection = self.connection().await?;
        let result = connection.query_each(sql, params, each).await;
        connection.done_with(result).await
    }

    /// Runs one statement for each element of `batch`, a list of values or a `NamedParams` each; returns the rows
    /// changed in all.
    pub async fn execute_many<B: BatchParams>(&self, sql: &str, batch: B) -> Result<u64, DbError> {
        let mut connection = self.connection().await?;
        let result = connection.execute_many(sql, batch).await;
        connection.done_with(result).await
    }

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    pub async fn execute_batch(&self, sql: &str) -> Result<(), DbError> {
        let mut connection = self.connection().await?;
        let result = connection.execute_batch(sql).await;
        connection.done_with(result).await
    }

    /// Runs `work` in a transaction on one connection: COMMIT if its future gives `Ok`, ROLLBACK if it gives `Err`, and
    /// neither if this is dropped first, which closes the connection.
    ///
    /// `work` gives a boxed future that borrows its transaction, and may borrow what is around it:
    /// `db.transaction(|tx| Box::pin(async move { … })).await`. A statement run on this `AsyncDatabase` from inside, and not
    /// on `tx`, takes another connection and is outside the transaction.
    pub async fn transaction<'env, T, E, F>(&self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: for<'t, 'c> FnOnce(&'t mut AsyncTransaction<'c, 'env>) -> Waiting<'t, T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work).await
    }

    /// `transaction`, started with an isolation level or read-only.
    pub async fn transaction_with<'env, T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: for<'t, 'c> FnOnce(&'t mut AsyncTransaction<'c, 'env>) -> Waiting<'t, T, E>,
    {
        let mut connection = self.connection().await?;
        let result = connection.transaction_with(options, work).await;
        connection.done_with(result).await
    }
}
