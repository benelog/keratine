use std::time::Duration;

use crate::{DbError, DbTarget, Row, TransactionOptions, Value};

/// How `query_each` takes a large result from the server, as JDBC's fetch size says.
///
/// It is a setting of the `Database` or the `PooledConnection` that runs the query, as the fetch size is a setting of
/// Spring's `JdbcTemplate`: `db.with_fetch(Fetch::Cursor(1000))`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    /// As the connection's options say: a driver's `fetch_size` URL option makes it `Cursor`, and without one it is
    /// `Stream`.
    Configured,
    /// The server sends the whole result at once, and the driver hands over each row as it reads it, keeping none:
    /// MySQL's streaming result set, `setFetchSize(Integer.MIN_VALUE)` in Connector/J. The connection can run nothing
    /// else until the last row is read, and the server holds the result's locks until then.
    Stream,
    /// The server keeps the result in a cursor and sends at most this many rows for each request: Connector/J's
    /// `useCursorFetch=true` with a positive fetch size, and PostgreSQL's `Execute` with a row limit. MySQL keeps the
    /// cursor's rows in a temporary table.
    Cursor(u32),
}

impl Default for Fetch {
    fn default() -> Fetch {
        Fetch::Configured
    }
}

/// What came of asking for a lock with `Connection::lock`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// Another connection has it.
    Busy,
    /// This connection has it, until `Connection::unlock` or its end.
    Held,
    /// This connection has it by the transaction that `Connection::lock` has opened, until that ends.
    HeldByTransaction,
}

/// One open connection to a database. A driver implements this, and the pool hands it to one thread at a time.
pub trait Connection: Send {
    /// Runs one statement that returns no rows, binding `params` to its `?` placeholders in order, and returns how
    /// many rows it changed, as JDBC's `executeUpdate` does.
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError>;

    /// Runs one statement and returns all its rows.
    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError>;

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError>;

    /// Runs one INSERT and returns the key that the database generated for the column `key`, as JDBC's generated keys
    /// do, so that the same code gets the new row's id from every database.
    ///
    /// SQLite and MySQL report the last insert id with the INSERT's reply; a database that doesn't, such as
    /// PostgreSQL, asks for the column instead. An INSERT that generated no key is an error.
    ///
    /// It is for an INSERT of one row. Of several, each database gives the id that it has: PostgreSQL and MySQL the
    /// first row's, SQLite and libSQL the last one's, and the others can't be worked out from it.
    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError>;

    /// Runs one statement and hands each row to `each`, as it arrives, without keeping them, so that a result larger
    /// than memory can be read; returns how many rows there were. An error from `each` stops the reading, and the
    /// driver discards what the server still sends before it returns that error.
    ///
    /// The default reads every row first, as `query` does; a driver overrides it to read them as `fetch` says.
    fn query_each(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        let _ = fetch;
        let rows = self.query(sql, params)?;
        for row in &rows {
            each(row)?;
        }
        Ok(rows.len() as u64)
    }

    /// Runs one statement once for each list of parameters in `batch`, as JDBC's `addBatch` and `executeBatch` do, and
    /// returns how many rows they changed in all. It stops at the first error, which a caller in a transaction rolls
    /// back.
    ///
    /// The default runs them one at a time; a driver overrides it to save round trips, as MySQL's
    /// `rewrite_batched_statements` does by sending an INSERT's rows as one statement.
    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        let mut total = 0u64;
        for params in batch {
            total = total.saturating_add(self.execute(sql, params)?);
        }
        Ok(total)
    }

    /// Starts a transaction, as JDBC's `setAutoCommit(false)` does after `setTransactionIsolation` and `setReadOnly`.
    ///
    /// The default sends `BEGIN`, and refuses options, since no SQL for them is common to the databases: a driver
    /// overrides it with its database's own, such as PostgreSQL's `BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY`.
    /// A database that starts a transaction by itself, as Oracle does, sends nothing.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        if !options.is_default() {
            return Err(DbError::usage("this database's driver starts a transaction with no isolation level and not read-only"));
        }
        self.execute_batch("BEGIN")
    }

    /// Commits the transaction that `begin` started.
    fn commit(&mut self) -> Result<(), DbError> {
        self.execute_batch("COMMIT")
    }

    /// Rolls back the transaction that `begin` started.
    fn rollback(&mut self) -> Result<(), DbError> {
        self.execute_batch("ROLLBACK")
    }

    /// Marks a point inside a transaction that `rollback_to_savepoint` can return to, as JDBC's `setSavepoint` does.
    /// `name` is an identifier that the pool makes, such as `keratine_1`, and never the application's text.
    fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.execute_batch(&format!("SAVEPOINT {}", name))
    }

    /// Undoes what ran since the savepoint, and forgets it, so that a loop of them doesn't pile up; the transaction
    /// goes on.
    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.execute_batch(&format!("ROLLBACK TO SAVEPOINT {}; RELEASE SAVEPOINT {}", name, name))
    }

    /// Forgets the savepoint and keeps what ran since. A database with no such statement, as Oracle, does nothing.
    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.execute_batch(&format!("RELEASE SAVEPOINT {}", name))
    }

    /// Whether a transaction is open on the connection, whoever opened it: `begin`, or an SQL statement or a script of
    /// the application's own. `None` says that the driver can't tell.
    ///
    /// The pool asks when a connection comes back, and rolls an open transaction back. So a driver answers from what the
    /// database last said, with no round trip, and asks the database only where its last reply didn't say, as an error
    /// on MySQL doesn't.
    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(None)
    }

    /// Takes the lock called `name` for this connection, which no other connection to the same database can hold
    /// meanwhile, as an advisory lock does, and says whether it has it. The database lets it go when the connection
    /// ends, however it ends, so that a process that died leaves none behind.
    ///
    /// The driver waits for it for at most `limit`, or not at all: the pool asks again until the limit is over. So a
    /// server's driver asks without waiting, and its `read_timeout` holds each question and never the wait.
    ///
    /// A database that has no such lock and one writer at a time, as SQLite, opens its write transaction in its place,
    /// says `HeldByTransaction`, and shuts every writer out, whatever the name. The pool asks for no lock inside a
    /// transaction, and for one at a time.
    ///
    /// The default refuses, so that a driver without it never lets two run what one should.
    fn lock(&mut self, name: &str, limit: Duration) -> Result<Lock, DbError> {
        let _ = limit;
        Err(DbError::usage(&format!("this database's driver has no locks, so it can't take the lock {}", name)))
    }

    /// Lets go of the lock that `lock` said is `Held`; an error if the connection no longer had it. One that is
    /// `HeldByTransaction` goes with the transaction, which the pool commits.
    fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        Err(DbError::usage(&format!("this database's driver has no locks, so it doesn't hold the lock {}", name)))
    }

    /// Whether the connection still works; the pool asks before it hands out one that has rested for longer than
    /// `PoolConfig::validation_interval`.
    ///
    /// The answer has to come within `limit`, or the connection counts as dead: one whose server failed over, or that a
    /// NAT forgot, gives none at all, and the caller waits meanwhile. The limit is the check's own; a statement after it
    /// waits as long as the connection's options say.
    fn is_alive(&mut self, limit: Duration) -> bool {
        let _ = limit;
        true
    }
}

/// Opens connections for a pool. A driver's options type implements it.
pub trait Connect: Send + Sync {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError>;

    /// `connect`, for a caller who has `limit` left of its time: the pool calls it once a resting connection has turned
    /// out dead, when the server may be silent to a new one too. A driver that waits for a server gives up after
    /// `limit` where its own timeout is longer; the default doesn't.
    fn connect_within(&self, limit: Duration) -> Result<Box<dyn Connection>, DbError> {
        let _ = limit;
        self.connect()
    }

    /// What the connections are to, for observers. A driver names its database; the default says only that it is SQL.
    fn target(&self) -> DbTarget {
        DbTarget::new("other_sql")
    }

    /// The most connections that make sense, whatever the pool is asked for: one for SQLite's private in-memory
    /// database, whose every connection would see a database of its own. `None` puts no limit of its own.
    fn connection_limit(&self) -> Option<usize> {
        None
    }
}

impl Connect for Box<dyn Connect> {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        (**self).connect()
    }

    fn connect_within(&self, limit: Duration) -> Result<Box<dyn Connection>, DbError> {
        (**self).connect_within(limit)
    }

    fn target(&self) -> DbTarget {
        (**self).target()
    }

    fn connection_limit(&self) -> Option<usize> {
        (**self).connection_limit()
    }
}
