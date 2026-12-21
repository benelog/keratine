//! Transactions, as Spring's `TransactionTemplate` runs them: a closure is the unit of work, `TransactionOptions` is
//! its `TransactionDefinition`, and the `Transaction` it is handed is its `TransactionStatus`.
//!
//! What differs from Spring is where the statements go.
//! There a `JdbcTemplate` finds the transaction's connection in a thread-local; here the closure gets the
//! transaction and runs its statements on it, so the code shows which statements are inside.

use std::ops::{Deref, DerefMut};

use crate::{DbError, PooledConnection};

/// How much a transaction sees of what others change while it runs, in SQL's four levels.
///
/// A database that has no such level gives the next stronger one, as the SQL standard allows: PostgreSQL runs
/// `ReadUncommitted` as `ReadCommitted`, and SQLite runs every level as `Serializable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl Isolation {
    /// The level as SQL writes it, such as `REPEATABLE READ`.
    pub fn sql(&self) -> &'static str {
        match self {
            Isolation::ReadUncommitted => "READ UNCOMMITTED",
            Isolation::ReadCommitted => "READ COMMITTED",
            Isolation::RepeatableRead => "REPEATABLE READ",
            Isolation::Serializable => "SERIALIZABLE",
        }
    }
}

/// What a transaction is started with, as Spring's `TransactionDefinition` says it.
///
/// ```ignore
/// let report = TransactionOptions::new().isolation(Isolation::RepeatableRead).read_only();
/// let total = db.transaction_with(report, |tx| …)?;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransactionOptions {
    /// The isolation level, or `None` for the database's default.
    pub isolation: Option<Isolation>,
    /// Whether the database refuses every change inside the transaction.
    pub read_only: bool,
}

impl TransactionOptions {
    /// The database's default isolation level, reading and writing.
    pub fn new() -> TransactionOptions {
        TransactionOptions { isolation: None, read_only: false }
    }

    pub fn isolation(mut self, isolation: Isolation) -> TransactionOptions {
        self.isolation = Some(isolation);
        self
    }

    /// The database refuses every change inside the transaction.
    pub fn read_only(mut self) -> TransactionOptions {
        self.read_only = true;
        self
    }

    /// Whether these ask for nothing, so that a plain `BEGIN` starts the transaction.
    pub fn is_default(&self) -> bool {
        self.isolation.is_none() && !self.read_only
    }

    /// `BEGIN` with the options in standard SQL's words, as observers are shown it: the driver may spell it another
    /// way, or in two statements.
    pub fn begin_sql(&self) -> String {
        let mut sql = String::from("BEGIN");
        if let Some(isolation) = self.isolation {
            sql.push_str(" ISOLATION LEVEL ");
            sql.push_str(isolation.sql());
        }
        if self.read_only {
            sql.push_str(" READ ONLY");
        }
        sql
    }
}

/// One transaction's connection, which `transaction` commits or rolls back when the closure returns.
///
/// It runs everything that a `PooledConnection` runs, since it dereferences to its connection: `tx.execute(…)`,
/// `tx.query_map(…)`, with `?` or `:name` placeholders, and `tx.transaction(…)` for a savepoint.
/// A function that takes a `&mut Transaction` says that it has to run inside one, and a function that takes a
/// `&mut PooledConnection` runs inside or outside, since `&mut Transaction` coerces to it.
pub struct Transaction<'a> {
    connection: &'a mut PooledConnection,
    rollback_only: bool,
}

impl Transaction<'_> {
    pub(crate) fn new(connection: &mut PooledConnection) -> Transaction<'_> {
        Transaction { connection, rollback_only: false }
    }

    /// Has the transaction roll back even if the closure returns `Ok`, as `TransactionStatus::setRollbackOnly` does:
    /// for a dry run, or a test that leaves nothing behind. Inside a nested transaction it rolls back to the
    /// savepoint only.
    pub fn set_rollback_only(&mut self) {
        self.rollback_only = true;
    }

    pub fn is_rollback_only(&self) -> bool {
        self.rollback_only
    }
}

impl Deref for Transaction<'_> {
    type Target = PooledConnection;

    fn deref(&self) -> &PooledConnection {
        self.connection
    }
}

impl DerefMut for Transaction<'_> {
    fn deref_mut(&mut self) -> &mut PooledConnection {
        self.connection
    }
}

impl PooledConnection {
    /// Runs `work` in a transaction on this connection: COMMIT if it returns `Ok`, ROLLBACK if it returns `Err`.
    ///
    /// The error type is the caller's, so a handler can return its own errors from inside, as long as a `DbError`
    /// converts into it.
    ///
    /// A transaction that the database ended before `work` returned, as MySQL ends a deadlock's victim, runs nothing
    /// more, and is an error here even if `work` swallowed the one that ended it.
    ///
    /// Inside another transaction, as `tx.transaction(…)`, it is a savepoint, Spring's `PROPAGATION_NESTED`: an `Err`
    /// undoes only what `work` ran, and the outer transaction goes on if its closure handles that error.
    pub fn transaction<T, E, F>(&mut self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Transaction) -> Result<T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work)
    }

    /// `transaction`, started with an isolation level or read-only.
    /// A nested transaction takes no options, since a savepoint has the isolation of the transaction around it.
    pub fn transaction_with<T, E, F>(&mut self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Transaction) -> Result<T, E>,
    {
        let savepoint = self.enter(&options)?;
        let (outcome, rollback_only) = {
            let mut transaction = Transaction::new(self);
            let outcome = work(&mut transaction);
            (outcome, transaction.rollback_only)
        };
        match outcome {
            Ok(value) => {
                self.leave(&savepoint, !rollback_only)?;
                Ok(value)
            }
            Err(error) => {
                // The closure's error is the one to report, whatever the rollback says.
                let _ = self.leave(&savepoint, false);
                Err(error)
            }
        }
    }
}
