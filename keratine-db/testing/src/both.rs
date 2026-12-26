//! A `Database` or an `AsyncDatabase`, and what is reached through either, behind calls that block.

use std::fmt;
use std::future::ready;
use std::io;
use std::time::Duration;

use kera_async::{block_on, Reactor};
use keratine_db::{
    AsyncConnect, AsyncConnection, AsyncDatabase, AsyncPooledConnection, BatchParams, Connection, Database, DbError, DbTarget, Drivers, Fetch, Lock, Params,
    PoolConfig, PoolState, PooledConnection, Row, TransactionOptions, Value,
};

/// Which half of a driver a check runs over.
#[derive(Clone)]
pub enum Half {
    /// `Connection`, in a `Database`.
    Plain,
    /// `AsyncConnection`, in an `AsyncDatabase` that waits on this reactor.
    Async(Reactor),
}

/// `the plain half` or `the async half`, for what a check prints.
impl fmt::Display for Half {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Half::Plain => "the plain half",
            Half::Async(_) => "the async half",
        })
    }
}

impl Half {
    /// Each of the two, the second with a reactor of its own.
    pub fn both() -> io::Result<Vec<Half>> {
        Ok(vec![Half::Plain, Half::Async(Reactor::start()?)])
    }

    /// A pool over this half of `connector`.
    pub fn pool<C: AsyncConnect + 'static>(&self, connector: C, config: PoolConfig) -> Db {
        match self {
            Half::Plain => Db::Plain(Database::new(connector, config)),
            Half::Async(reactor) => Db::Async(AsyncDatabase::new(connector, reactor, config)),
        }
    }

    /// A pool over the database that `url` names, as `Drivers::open` and `Drivers::open_async` give it.
    pub fn open(&self, drivers: &Drivers, url: &str, config: PoolConfig) -> Result<Db, DbError> {
        Ok(match self {
            Half::Plain => Db::Plain(drivers.open(url, config)?),
            Half::Async(reactor) => Db::Async(drivers.open_async(url, reactor, config)?),
        })
    }

    /// One connection of the driver's own, with no pool around it.
    pub fn connect<C: AsyncConnect>(&self, connector: &C) -> Result<One, DbError> {
        Ok(match self {
            Half::Plain => One::Plain(connector.connect()?),
            Half::Async(reactor) => One::Async(block_on(connector.connect_async(reactor))?),
        })
    }
}

/// A pool of either half, with the methods that both have.
#[derive(Clone)]
pub enum Db {
    Plain(Database),
    Async(AsyncDatabase),
}

impl Db {
    pub fn with_fetch(&self, fetch: Fetch) -> Db {
        match self {
            Db::Plain(db) => Db::Plain(db.with_fetch(fetch)),
            Db::Async(db) => Db::Async(db.with_fetch(fetch)),
        }
    }

    pub fn target(&self) -> &DbTarget {
        match self {
            Db::Plain(db) => db.target(),
            Db::Async(db) => db.target(),
        }
    }

    pub fn state(&self) -> PoolState {
        match self {
            Db::Plain(db) => db.state(),
            Db::Async(db) => db.state(),
        }
    }

    pub fn execute<P: Params>(&self, sql: &str, params: P) -> Result<u64, DbError> {
        match self {
            Db::Plain(db) => db.execute(sql, params),
            Db::Async(db) => block_on(db.execute(sql, params)),
        }
    }

    pub fn query<P: Params>(&self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        match self {
            Db::Plain(db) => db.query(sql, params),
            Db::Async(db) => block_on(db.query(sql, params)),
        }
    }

    pub fn query_one<P: Params>(&self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        match self {
            Db::Plain(db) => db.query_one(sql, params),
            Db::Async(db) => block_on(db.query_one(sql, params)),
        }
    }

    pub fn query_map<T, P: Params, F: FnMut(&Row) -> Result<T, DbError>>(&self, sql: &str, params: P, map: F) -> Result<Vec<T>, DbError> {
        match self {
            Db::Plain(db) => db.query_map(sql, params, map),
            Db::Async(db) => block_on(db.query_map(sql, params, map)),
        }
    }

    pub fn insert<P: Params>(&self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        match self {
            Db::Plain(db) => db.insert(sql, params, key),
            Db::Async(db) => block_on(db.insert(sql, params, key)),
        }
    }

    pub fn query_each<P: Params, F: FnMut(&Row) -> Result<(), DbError> + Send>(&self, sql: &str, params: P, each: F) -> Result<u64, DbError> {
        match self {
            Db::Plain(db) => db.query_each(sql, params, each),
            Db::Async(db) => block_on(db.query_each(sql, params, each)),
        }
    }

    pub fn execute_many<B: BatchParams>(&self, sql: &str, batch: B) -> Result<u64, DbError> {
        match self {
            Db::Plain(db) => db.execute_many(sql, batch),
            Db::Async(db) => block_on(db.execute_many(sql, batch)),
        }
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbError> {
        match self {
            Db::Plain(db) => db.execute_batch(sql),
            Db::Async(db) => block_on(db.execute_batch(sql)),
        }
    }

    pub fn transaction<T, E, F>(&self, work: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work)
    }

    pub fn transaction_with<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        self.held(|connection| connection.transaction_with(options, work))
    }

    /// Runs `work` with a connection of the pool, which goes back afterwards.
    pub fn held<T, E, F>(&self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        match self {
            Db::Plain(db) => {
                let mut held = db.connection()?;
                work(&mut Conn::over(Kind::Plain(&mut held)))
            }
            Db::Async(db) => {
                let mut held = block_on(db.connection())?;
                work(&mut Conn::over(Kind::Async(&mut held)))
            }
        }
    }
}

enum Kind<'t> {
    Plain(&'t mut PooledConnection),
    Async(&'t mut AsyncPooledConnection),
}

/// A connection of a pool of either half, in a transaction or not.
pub struct Conn<'t> {
    kind: Kind<'t>,
    rollback_only: bool,
}

impl<'t> Conn<'t> {
    fn over(kind: Kind<'t>) -> Conn<'t> {
        Conn { kind, rollback_only: false }
    }

    pub fn execute<P: Params>(&mut self, sql: &str, params: P) -> Result<u64, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.execute(sql, params),
            Kind::Async(connection) => block_on(connection.execute(sql, params)),
        }
    }

    pub fn query<P: Params>(&mut self, sql: &str, params: P) -> Result<Vec<Row>, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.query(sql, params),
            Kind::Async(connection) => block_on(connection.query(sql, params)),
        }
    }

    pub fn query_one<P: Params>(&mut self, sql: &str, params: P) -> Result<Option<Row>, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.query_one(sql, params),
            Kind::Async(connection) => block_on(connection.query_one(sql, params)),
        }
    }

    pub fn insert<P: Params>(&mut self, sql: &str, params: P, key: &str) -> Result<i64, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.insert(sql, params, key),
            Kind::Async(connection) => block_on(connection.insert(sql, params, key)),
        }
    }

    pub fn query_each<P: Params, F: FnMut(&Row) -> Result<(), DbError> + Send>(&mut self, sql: &str, params: P, each: F) -> Result<u64, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.query_each(sql, params, each),
            Kind::Async(connection) => block_on(connection.query_each(sql, params, each)),
        }
    }

    pub fn execute_many<B: BatchParams>(&mut self, sql: &str, batch: B) -> Result<u64, DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.execute_many(sql, batch),
            Kind::Async(connection) => block_on(connection.execute_many(sql, batch)),
        }
    }

    pub fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        match &mut self.kind {
            Kind::Plain(connection) => connection.execute_batch(sql),
            Kind::Async(connection) => block_on(connection.execute_batch(sql)),
        }
    }

    pub fn set_fetch(&mut self, fetch: Fetch) {
        match &mut self.kind {
            Kind::Plain(connection) => connection.set_fetch(fetch),
            Kind::Async(connection) => connection.set_fetch(fetch),
        }
    }

    /// Has the transaction that this is the connection of roll back even if its work gives `Ok`.
    pub fn set_rollback_only(&mut self) {
        self.rollback_only = true;
    }

    pub fn transaction<T, E, F>(&mut self, work: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work)
    }

    pub fn transaction_with<T, E, F>(&mut self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        match &mut self.kind {
            Kind::Plain(connection) => connection.transaction_with(options, |tx| {
                let (outcome, rollback_only) = run(Kind::Plain(&mut **tx), work);
                if rollback_only {
                    tx.set_rollback_only();
                }
                outcome
            }),
            // The work runs before there is a future of it, so it need be neither `Send` nor the future's to borrow.
            Kind::Async(connection) => block_on(connection.transaction_with(options, |tx| {
                let (outcome, rollback_only) = run(Kind::Async(&mut **tx), work);
                if rollback_only {
                    tx.set_rollback_only();
                }
                Box::pin(ready(outcome))
            })),
        }
    }

    /// Runs `work` while this connection holds the lock `name`, for which it waits up to `limit`.
    pub fn with_lock<T, E, F>(&mut self, name: &str, limit: Duration, work: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
        F: FnOnce(&mut Conn<'_>) -> Result<T, E>,
    {
        match &mut self.kind {
            Kind::Plain(connection) => connection.with_lock(name, limit, |held| run(Kind::Plain(held), work).0),
            Kind::Async(connection) => block_on(connection.with_lock(name, limit, |held| Box::pin(ready(run(Kind::Async(&mut **held), work).0)))),
        }
    }
}

/// What `work` gives over `kind`, and whether it asked for a rollback.
fn run<T, F: FnOnce(&mut Conn<'_>) -> T>(kind: Kind<'_>, work: F) -> (T, bool) {
    let mut connection = Conn::over(kind);
    let outcome = work(&mut connection);
    (outcome, connection.rollback_only)
}

/// A connection of either half that stands in no pool, for what the driver itself does.
pub enum One {
    Plain(Box<dyn Connection>),
    Async(Box<dyn AsyncConnection>),
}

impl One {
    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        match self {
            One::Plain(connection) => connection.execute(sql, params),
            One::Async(connection) => block_on(connection.execute(sql, params)),
        }
    }

    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        match self {
            One::Plain(connection) => connection.query(sql, params),
            One::Async(connection) => block_on(connection.query(sql, params)),
        }
    }

    /// `query_each` with `each` as both halves take it.
    pub fn query_each<F: FnMut(&Row) -> Result<(), DbError> + Send>(&mut self, sql: &str, params: &[Value], fetch: Fetch, mut each: F) -> Result<u64, DbError> {
        match self {
            One::Plain(connection) => connection.query_each(sql, params, fetch, &mut each),
            One::Async(connection) => block_on(connection.query_each(sql, params, fetch, &mut each)),
        }
    }

    pub fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        match self {
            One::Plain(connection) => connection.execute_many(sql, batch),
            One::Async(connection) => block_on(connection.execute_many(sql, batch)),
        }
    }

    pub fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        match self {
            One::Plain(connection) => connection.execute_batch(sql),
            One::Async(connection) => block_on(connection.execute_batch(sql)),
        }
    }

    /// Whether a transaction is open, or `None` where the last reply didn't say and the driver's async half would have to
    /// ask.
    pub fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        match self {
            One::Plain(connection) => connection.in_transaction(),
            One::Async(connection) => Ok(connection.in_transaction()),
        }
    }

    /// Whether the connection still works. The plain half gives each wait `limit`; the async half has none here, as the pool
    /// has one around it.
    pub fn is_alive(&mut self, limit: Duration) -> bool {
        match self {
            One::Plain(connection) => connection.is_alive(limit),
            One::Async(connection) => block_on(connection.ping()).is_ok(),
        }
    }

    /// Asks for the lock `name` without waiting for it.
    pub fn lock(&mut self, name: &str) -> Result<Lock, DbError> {
        match self {
            One::Plain(connection) => connection.lock(name, Duration::ZERO),
            One::Async(connection) => block_on(connection.lock(name)),
        }
    }

    pub fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        match self {
            One::Plain(connection) => connection.unlock(name),
            One::Async(connection) => block_on(connection.unlock(name)),
        }
    }
}
