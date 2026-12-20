use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{Connect, Connection, DbError, DbTarget, ErrorKind, Executed, Fetch, NamedDatabase, NamedParams, NamedTransaction, Row, StatementEvent, StatementKind, StatementObserver, Value};

/// How many connections a pool keeps, and how long a caller waits for one.
#[derive(Clone, Debug)]
pub struct PoolConfig {
    pub max_connections: usize,
    pub acquire_timeout: Duration,
}

impl Default for PoolConfig {
    fn default() -> PoolConfig {
        PoolConfig { max_connections: 10, acquire_timeout: Duration::from_secs(30) }
    }
}

struct Idle {
    connections: Vec<Box<dyn Connection>>,
    open: usize,
    /// Callers blocked until a connection comes back.
    waiting: usize,
}

/// How a pool's connections stand at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolState {
    /// Connections handed out, or being opened for a caller.
    pub used: usize,
    /// Open connections that wait in the pool.
    pub idle: usize,
    /// The most connections the pool opens.
    pub max: usize,
    /// Callers waiting for a connection to come back, because all `max` are used.
    pub waiting: usize,
}

/// A pool's state and target, without its connections or its observer, for a metrics reader to keep.
#[derive(Clone)]
pub struct PoolView {
    pool: Arc<Pool>,
}

impl PoolView {
    pub fn state(&self) -> PoolState {
        let idle = self.pool.idle.lock().unwrap();
        let resting = idle.connections.len();
        PoolState { used: idle.open.saturating_sub(resting), idle: resting, max: self.pool.config.max_connections, waiting: idle.waiting }
    }

    pub fn target(&self) -> &DbTarget {
        &self.pool.target
    }
}

struct Pool {
    connector: Box<dyn Connect>,
    target: DbTarget,
    config: PoolConfig,
    idle: Mutex<Idle>,
    returned: Condvar,
}

impl Pool {
    fn give_back(&self, connection: Option<Box<dyn Connection>>) {
        let mut idle = self.idle.lock().unwrap();
        match connection {
            Some(connection) => idle.connections.push(connection),
            None => idle.open -= 1,
        }
        drop(idle);
        self.returned.notify_one();
    }
}

/// A pool of connections, shared by cloning. This is what an application holds and passes to its services.
#[derive(Clone)]
pub struct Database {
    pool: Arc<Pool>,
    observer: Option<Arc<dyn StatementObserver>>,
}

impl Database {
    /// A pool that opens connections through `connector` as callers need them, at most `config.max_connections`
    /// and no more than the connector's `connection_limit`.
    pub fn new<C: Connect + 'static>(connector: C, mut config: PoolConfig) -> Database {
        let target = connector.target();
        if let Some(limit) = connector.connection_limit() {
            config.max_connections = config.max_connections.min(limit);
        }
        config.max_connections = config.max_connections.max(1);
        let pool = Pool {
            connector: Box::new(connector),
            target,
            config,
            idle: Mutex::new(Idle { connections: Vec::new(), open: 0, waiting: 0 }),
            returned: Condvar::new(),
        };
        Database { pool: Arc::new(pool), observer: None }
    }

    /// This pool with an observer that sees every statement run through it, and through its clones made after.
    /// The observer is shown the pool first, through `StatementObserver::observing`.
    pub fn observed<O: StatementObserver + 'static>(mut self, observer: O) -> Database {
        observer.observing(&self.view());
        let observer: Arc<dyn StatementObserver> = Arc::new(observer);
        self.observer = Some(observer);
        self
    }

    /// What the pool's connections are to.
    pub fn target(&self) -> &DbTarget {
        &self.pool.target
    }

    /// How the pool's connections stand now.
    pub fn state(&self) -> PoolState {
        self.view().state()
    }

    /// A handle on the pool's state that holds no connection and no observer.
    pub fn view(&self) -> PoolView {
        PoolView { pool: self.pool.clone() }
    }

    fn pooled(&self, connection: Box<dyn Connection>) -> PooledConnection {
        PooledConnection { connection: Some(connection), pool: self.pool.clone(), observer: self.observer.clone(), is_broken: false }
    }

    /// A connection for this thread alone, which goes back to the pool when dropped.
    pub fn connection(&self) -> Result<PooledConnection, DbError> {
        let deadline = Instant::now() + self.pool.config.acquire_timeout;
        let mut idle = self.pool.idle.lock().unwrap();
        loop {
            if let Some(mut connection) = idle.connections.pop() {
                drop(idle);
                if connection.is_alive() {
                    return Ok(self.pooled(connection));
                }
                self.pool.give_back(None);
                idle = self.pool.idle.lock().unwrap();
                continue;
            }
            if idle.open < self.pool.config.max_connections {
                idle.open += 1;
                drop(idle);
                return match self.pool.connector.connect() {
                    Ok(connection) => Ok(self.pooled(connection)),
                    Err(error) => {
                        self.pool.give_back(None);
                        Err(error)
                    }
                };
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(DbError::new(ErrorKind::PoolTimeout, "no database connection became free in time"));
            }
            idle.waiting += 1;
            idle = self.pool.returned.wait_timeout(idle, deadline - now).unwrap().0;
            idle.waiting -= 1;
        }
    }

    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        self.connection()?.execute(sql, params)
    }

    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.connection()?.query(sql, params)
    }

    /// The first row, or `None` if there is none.
    pub fn query_one(&self, sql: &str, params: &[Value]) -> Result<Option<Row>, DbError> {
        self.connection()?.query_one(sql, params)
    }

    /// Each row turned into a `T` by `map`.
    pub fn query_map<T, F>(&self, sql: &str, params: &[Value], map: F) -> Result<Vec<T>, DbError>
    where
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        self.connection()?.query_map(sql, params, map)
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbError> {
        self.connection()?.execute_batch(sql)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`, on every database.
    pub fn insert(&self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.connection()?.insert(sql, params, key)
    }

    /// Hands each row to `each` as it arrives, keeping none, as the connection's options say; returns the count.
    pub fn query_each<F>(&self, sql: &str, params: &[Value], each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.connection()?.query_each_with(sql, params, Fetch::Configured, each)
    }

    /// `query_each`, with the way rows are fetched given for this statement.
    pub fn query_each_with<F>(&self, sql: &str, params: &[Value], fetch: Fetch, each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.connection()?.query_each_with(sql, params, fetch, each)
    }

    /// Runs one statement for each list of parameters in `batch`; returns the rows changed in all.
    pub fn execute_many(&self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.connection()?.execute_many(sql, batch)
    }

    /// This pool for SQL with `:name` placeholders, as Spring's `NamedParameterJdbcTemplate` wraps a `JdbcTemplate`.
    pub fn named(&self) -> NamedDatabase {
        NamedDatabase::new(self.clone())
    }

    /// Runs `work` in a transaction on one connection: COMMIT if it returns `Ok`, ROLLBACK if it returns `Err`.
    ///
    /// The error type is the caller's, so a handler can return its own errors from inside, as long as a `DbError`
    /// converts into it.
    pub fn transaction<T, E, F>(&self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Transaction) -> Result<T, E>,
    {
        let mut connection = self.connection()?;
        connection.execute_batch("BEGIN")?;
        let outcome = {
            let mut transaction = Transaction { connection: &mut connection };
            work(&mut transaction)
        };
        match outcome {
            Ok(value) => {
                if let Err(error) = connection.execute_batch("COMMIT") {
                    // A failed COMMIT may leave the transaction open; don't hand that connection to anyone else.
                    connection.is_broken = true;
                    return Err(error.into());
                }
                Ok(value)
            }
            Err(error) => {
                if connection.execute_batch("ROLLBACK").is_err() {
                    connection.is_broken = true;
                }
                Err(error)
            }
        }
    }
}

/// A connection borrowed from the pool. A connection error marks it broken, and a broken one is closed instead of
/// returned.
pub struct PooledConnection {
    connection: Option<Box<dyn Connection>>,
    pool: Arc<Pool>,
    observer: Option<Arc<dyn StatementObserver>>,
    is_broken: bool,
}

impl PooledConnection {
    fn inner(&mut self) -> &mut Box<dyn Connection> {
        match &mut self.connection {
            Some(connection) => connection,
            None => unreachable!("a pooled connection is present until it is dropped"),
        }
    }

    fn check<T>(&mut self, result: Result<T, DbError>) -> Result<T, DbError> {
        if let Err(error) = &result {
            if error.kind() == ErrorKind::Connection {
                self.is_broken = true;
            }
        }
        result
    }

    /// Tells the observer, if there is one, about a statement that took `elapsed`.
    fn report(&self, sql: &str, kind: StatementKind, rows: Option<u64>, error: Option<&DbError>, elapsed: Duration) {
        if let Some(observer) = &self.observer {
            observer.statement(&StatementEvent { target: &self.pool.target, sql, kind, rows, error, elapsed });
        }
    }

    /// Runs `sql` and reports it to the observer as `written`, which differs when the application wrote `:name`s.
    fn run_execute(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        let started = Instant::now();
        let result = self.inner().execute(sql, params);
        match &result {
            Ok(executed) => self.report(written, StatementKind::Execute, Some(executed.rows_affected), None, started.elapsed()),
            Err(error) => self.report(written, StatementKind::Execute, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }

    fn run_query(&mut self, written: &str, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        let started = Instant::now();
        let result = self.inner().query(sql, params);
        match &result {
            Ok(rows) => self.report(written, StatementKind::Query, Some(rows.len() as u64), None, started.elapsed()),
            Err(error) => self.report(written, StatementKind::Query, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }

    fn run_insert(&mut self, written: &str, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let started = Instant::now();
        let result = self.inner().insert(sql, params, key);
        match &result {
            Ok(_) => self.report(written, StatementKind::Execute, Some(1), None, started.elapsed()),
            Err(error) => self.report(written, StatementKind::Execute, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }

    fn run_query_each(&mut self, written: &str, sql: &str, params: &[Value], fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        let started = Instant::now();
        let result = self.inner().query_each(sql, params, fetch, each);
        match &result {
            Ok(rows) => self.report(written, StatementKind::Query, Some(*rows), None, started.elapsed()),
            Err(error) => self.report(written, StatementKind::Query, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }

    fn run_execute_many(&mut self, written: &str, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        let started = Instant::now();
        let result = self.inner().execute_many(sql, batch);
        match &result {
            Ok(rows) => self.report(written, StatementKind::Execute, Some(*rows), None, started.elapsed()),
            Err(error) => self.report(written, StatementKind::Execute, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }

    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        self.run_execute(sql, sql, params)
    }

    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.run_query(sql, sql, params)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`.
    pub fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.run_insert(sql, sql, params, key)
    }

    /// Hands each row to `each` as it arrives, keeping none, as the connection's options say; returns the count.
    pub fn query_each<F>(&mut self, sql: &str, params: &[Value], each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.query_each_with(sql, params, Fetch::Configured, each)
    }

    /// `query_each`, with the way rows are fetched given for this statement.
    pub fn query_each_with<F>(&mut self, sql: &str, params: &[Value], fetch: Fetch, mut each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.run_query_each(sql, sql, params, fetch, &mut each)
    }

    /// Runs one statement for each list of parameters in `batch`; returns the rows changed in all.
    pub fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.run_execute_many(sql, sql, batch)
    }

    pub fn query_one(&mut self, sql: &str, params: &[Value]) -> Result<Option<Row>, DbError> {
        first(self.query(sql, params)?)
    }

    pub fn query_map<T, F>(&mut self, sql: &str, params: &[Value], map: F) -> Result<Vec<T>, DbError>
    where
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        map_rows(self.query(sql, params)?, map)
    }

    /// `execute` with `:name` placeholders. An observer sees the SQL as written, with its names.
    pub(crate) fn execute_named(&mut self, sql: &str, params: &NamedParams) -> Result<Executed, DbError> {
        let (positional, values) = params.expand(sql)?;
        self.run_execute(sql, &positional, &values)
    }

    /// `query` with `:name` placeholders. An observer sees the SQL as written, with its names.
    pub(crate) fn query_named(&mut self, sql: &str, params: &NamedParams) -> Result<Vec<Row>, DbError> {
        let (positional, values) = params.expand(sql)?;
        self.run_query(sql, &positional, &values)
    }

    pub(crate) fn query_one_named(&mut self, sql: &str, params: &NamedParams) -> Result<Option<Row>, DbError> {
        first(self.query_named(sql, params)?)
    }

    pub(crate) fn query_map_named<T, F>(&mut self, sql: &str, params: &NamedParams, map: F) -> Result<Vec<T>, DbError>
    where
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        map_rows(self.query_named(sql, params)?, map)
    }

    /// `insert` with `:name` placeholders.
    pub(crate) fn insert_named(&mut self, sql: &str, params: &NamedParams, key: &str) -> Result<i64, DbError> {
        let (positional, values) = params.expand(sql)?;
        self.run_insert(sql, &positional, &values, key)
    }

    /// `query_each` with `:name` placeholders.
    pub(crate) fn query_each_named<F>(&mut self, sql: &str, params: &NamedParams, mut each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        let (positional, values) = params.expand(sql)?;
        self.run_query_each(sql, &positional, &values, Fetch::Configured, &mut each)
    }

    /// `execute_many` with `:name` placeholders, one `NamedParams` for each run.
    /// Every element has to make the same SQL, so a list bound in one has the same length in all.
    pub(crate) fn execute_many_named(&mut self, sql: &str, batch: &[NamedParams]) -> Result<u64, DbError> {
        let mut positional = String::new();
        let mut rows = Vec::with_capacity(batch.len());
        for (i, params) in batch.iter().enumerate() {
            let (expanded, values) = params.expand(sql)?;
            if i == 0 {
                positional = expanded;
            } else if expanded != positional {
                return Err(DbError::statement("the lists bound in a batch differ in length, so its statements differ"));
            }
            rows.push(values);
        }
        if rows.is_empty() {
            return Ok(0);
        }
        self.run_execute_many(sql, &positional, &rows)
    }

    pub fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let started = Instant::now();
        let result = self.inner().execute_batch(sql);
        match &result {
            Ok(()) => self.report(sql, StatementKind::Batch, None, None, started.elapsed()),
            Err(error) => self.report(sql, StatementKind::Batch, None, Some(error), started.elapsed()),
        }
        self.check(result)
    }
}

fn first(mut rows: Vec<Row>) -> Result<Option<Row>, DbError> {
    if rows.is_empty() { Ok(None) } else { Ok(Some(rows.swap_remove(0))) }
}

fn map_rows<T, F>(rows: Vec<Row>, mut map: F) -> Result<Vec<T>, DbError>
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

/// The statements of one transaction, which `Database::transaction` commits or rolls back.
pub struct Transaction<'a> {
    connection: &'a mut PooledConnection,
}

impl Transaction<'_> {
    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        self.connection.execute(sql, params)
    }

    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.connection.query(sql, params)
    }

    /// Runs one INSERT and returns the key that the database generated for the column `key`.
    pub fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.connection.insert(sql, params, key)
    }

    /// Hands each row to `each` as it arrives, keeping none; returns the count.
    pub fn query_each<F>(&mut self, sql: &str, params: &[Value], each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.connection.query_each(sql, params, each)
    }

    /// `query_each`, with the way rows are fetched given for this statement.
    pub fn query_each_with<F>(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.connection.query_each_with(sql, params, fetch, each)
    }

    /// Runs one statement for each list of parameters in `batch`; returns the rows changed in all.
    pub fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        self.connection.execute_many(sql, batch)
    }

    pub fn query_one(&mut self, sql: &str, params: &[Value]) -> Result<Option<Row>, DbError> {
        self.connection.query_one(sql, params)
    }

    pub fn query_map<T, F>(&mut self, sql: &str, params: &[Value], map: F) -> Result<Vec<T>, DbError>
    where
        F: FnMut(&Row) -> Result<T, DbError>,
    {
        self.connection.query_map(sql, params, map)
    }

    /// This transaction's statements with `:name` placeholders, beside its `?` ones.
    pub fn named(&mut self) -> NamedTransaction<'_> {
        NamedTransaction::new(&mut *self.connection)
    }
}
