use std::time::Duration;

use crate::{DbError, PoolView};

/// What a connector connects to, for logs and traces. It never holds a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbTarget {
    /// The database's kind as OpenTelemetry names it, such as `sqlite`, `mysql` or `postgresql`.
    pub system: String,
    /// The database's name: SQLite's file, MySQL's schema or PostgreSQL's database.
    pub namespace: Option<String>,
    /// The server's host and port, for a database behind a network.
    pub host: Option<String>,
    pub port: Option<u16>,
}

impl DbTarget {
    /// A target that says only what kind of database it is.
    pub fn new(system: &str) -> DbTarget {
        DbTarget { system: String::from(system), namespace: None, host: None, port: None }
    }
}

/// Which of a connection's methods ran a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// `execute`: one statement that returns no rows.
    Execute,
    /// `query`: one statement that returns rows.
    Query,
    /// `execute_batch`: statements separated by `;`, such as a schema script.
    Batch,
    /// A transaction's start or end, or a savepoint's, which the pool asks of the driver. The event's `sql` says it
    /// in standard SQL, as `BEGIN ISOLATION LEVEL SERIALIZABLE` or `ROLLBACK TO SAVEPOINT keratine_1`, whatever
    /// the driver sent. So is a lock's, as `LOCK name` and `UNLOCK name`, whose time has the wait for it.
    Transaction,
}

/// One statement that ran, as a `StatementObserver` sees it once it has finished.
pub struct StatementEvent<'a> {
    pub target: &'a DbTarget,
    /// The SQL as the application wrote it, with `?` or `:name` for each parameter; the parameters themselves are not here.
    /// SQL with `:name`s is shown with its names, so a list's length doesn't make it another statement.
    pub sql: &'a str,
    pub kind: StatementKind,
    /// The rows that a query returned, or that an execute changed.
    pub rows: Option<u64>,
    pub error: Option<&'a DbError>,
    /// The time the database took, from the call to its result.
    pub elapsed: Duration,
}

/// Sees each statement that a `Database` runs, as a tracer does.
///
/// The call comes on the thread that ran the statement, right after it ran, so an observer can link it to what that
/// thread was doing, such as the request that `keratine` was serving.
/// It must not panic: a panic aborts the process.
pub trait StatementObserver: Send + Sync {
    fn statement(&self, event: &StatementEvent<'_>);

    /// Called once by `Database::observed`, with the pool that the observer is given to, so that it may keep a view
    /// of the pool's state, as a metrics reader does.
    fn observing(&self, _pool: &PoolView) {}
}
