//! The driver's half for `AsyncDatabase` (#212): SQLite's own work runs on the thread that polls, as in a `Database`, and what
//! gives the thread back is the wait for another writer, which is what can take long.
//!
//! A connection here never sleeps in SQLite's busy handler or on the turn's condition variable: each call of the plain half
//! is tried with no patience at all, and one that was refused for a lock is tried again once the turn has come, or after a
//! while on the reactor's timer if the lock is another process's.
//! `notes/decisions/async-drivers.md` ("SQLite's async half: only its locks are waited for (#212)") says why it is so.

use std::time::{Duration, Instant};

use kera_async::Reactor;
use keratine_db::{AsyncConnect, AsyncConnection, Connection, DbError, Fetch, Lock, Row, TransactionOptions, Value, Waiting};

use crate::{SqliteConnection, SqliteOptions, SQLITE_BUSY};

/// SQLITE_BUSY_SNAPSHOT: a transaction that only read wants to write after another connection has committed, which it never
/// can, however long it waits.
const SQLITE_BUSY_SNAPSHOT: i64 = 517;

/// How many milliseconds to wait before each new try for a lock that another process holds, and the last for every one after:
/// those of the busy handler that `sqlite3_busy_timeout` installs.
static DELAYS: [u64; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];

/// One connection of an `AsyncDatabase` to an SQLite database.
pub(crate) struct AsyncSqliteConnection {
    /// Its busy timeout and its turn's are zero, so nothing that it runs waits.
    pub(crate) connection: SqliteConnection,
    reactor: Reactor,
    busy_timeout: Duration,
}

/// Whether a statement failed for a lock that another connection holds and may let go of, so that it may succeed later.
fn may_pass(error: &DbError) -> bool {
    error.code().map_or(false, |code| code & 0xff == SQLITE_BUSY as i64 && code != SQLITE_BUSY_SNAPSHOT)
}

impl AsyncSqliteConnection {
    /// Runs `attempt` until it isn't refused for a lock: it waits for the turn to write for at most the busy timeout, and
    /// for the lock of a connection that doesn't share the turn for as long again, as the plain half does.
    ///
    /// SQLite has undone a statement that it refused so, and nothing runs while this waits, so a future that is dropped
    /// there leaves nothing half done.
    async fn patiently<T, F>(&mut self, mut attempt: F) -> Result<T, DbError>
    where
        F: FnMut(&mut SqliteConnection) -> Result<T, DbError>,
    {
        let mut refused: Option<Instant> = None;
        let mut tries = 0;
        loop {
            self.connection.missed_turn = false;
            let result = attempt(&mut self.connection);
            // `run_statement` gives a turn that was waited for back itself; this is for an attempt that ends before that, as one
            // for which SQLite has no memory left to prepare the statement does.
            self.connection.give_turn_back();
            let error = match result {
                Err(error) if may_pass(&error) => error,
                result => return result,
            };
            if self.connection.missed_turn {
                if let Some(turn) = self.connection.turn.clone() {
                    turn.wait(&self.reactor, self.busy_timeout).await?;
                    self.connection.holds_turn = true;
                }
                continue;
            }
            let since = *refused.get_or_insert_with(Instant::now);
            let left = self.busy_timeout.saturating_sub(since.elapsed());
            if left.is_zero() {
                return Err(error);
            }
            let delay = DELAYS.get(tries).copied().unwrap_or(100);
            tries += 1;
            self.reactor.sleep(Duration::from_millis(delay).min(left)).await;
        }
    }

    /// `query_each`. A statement that was refused after it had handed over a row isn't run again, since `each` would see
    /// that row twice.
    pub(crate) async fn each_row<F>(&mut self, sql: &str, params: &[Value], fetch: Fetch, mut each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        self.patiently(|connection| {
            let mut has_begun = false;
            let result = connection.query_each(sql, params, fetch, &mut |row| {
                has_begun = true;
                each(row)
            });
            match result {
                Err(error) if !has_begun => Err(error),
                result => Ok(result),
            }
        })
        .await?
    }
}

impl AsyncConnection for AsyncSqliteConnection {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        Box::pin(self.patiently(move |connection| connection.execute(sql, params)))
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        Box::pin(self.patiently(move |connection| connection.query(sql, params)))
    }

    /// A script goes on at the statement that was refused, and runs none twice.
    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        let mut done = 0;
        Box::pin(self.patiently(move |connection| connection.run_script(sql, &mut done)))
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], key: &'a str) -> Waiting<'a, i64> {
        Box::pin(self.patiently(move |connection| connection.insert(sql, params, key)))
    }

    fn query_each<'a>(&'a mut self, sql: &'a str, params: &'a [Value], fetch: Fetch, each: &'a mut (dyn FnMut(&Row) -> Result<(), DbError> + Send)) -> Waiting<'a, u64> {
        Box::pin(self.each_row(sql, params, fetch, move |row: &Row| each(row)))
    }

    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        Box::pin(self.patiently(move |connection| connection.begin(options)))
    }

    fn commit(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.patiently(|connection| connection.commit()))
    }

    fn rollback(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.patiently(|connection| connection.rollback()))
    }

    fn savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.patiently(move |connection| connection.savepoint(name)))
    }

    fn rollback_to_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.patiently(move |connection| connection.rollback_to_savepoint(name)))
    }

    fn release_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.patiently(move |connection| connection.release_savepoint(name)))
    }

    /// SQLite always knows.
    fn in_transaction(&self) -> Option<bool> {
        Some(self.connection.is_in_transaction())
    }

    /// The write transaction, as in the plain half; the pool asks again if it is busy.
    fn lock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, Lock> {
        Box::pin(async move { self.connection.lock(name, Duration::ZERO) })
    }
}

impl SqliteOptions {
    pub(crate) async fn open_async(&self, reactor: &Reactor) -> Result<AsyncSqliteConnection, DbError> {
        let mut opened = AsyncSqliteConnection { connection: self.open_handle(Duration::ZERO)?, reactor: reactor.clone(), busy_timeout: self.busy_timeout };
        if self.wal {
            opened.patiently(|connection| connection.set_wal()).await?;
        }
        for sql in &self.setup {
            opened.execute_batch(sql).await?;
        }
        Ok(opened)
    }
}

impl AsyncConnect for SqliteOptions {
    /// Its connections share the turn to write with every other that these options and their clones open, those of a
    /// `Database` included.
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        Box::pin(async move {
            let connection: Box<dyn AsyncConnection> = Box::new(self.open_async(reactor).await?);
            Ok(connection)
        })
    }
}
