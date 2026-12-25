//! Locks by name, for work that one connection does at a time, whichever process it belongs to.

use std::time::{Duration, Instant};

use crate::pooled::no_rows;
use crate::{Connection, DbError, ErrorKind, Lock, PooledConnection, StatementKind};

/// How long the pool waits before it asks again for a lock that another connection has.
pub(crate) const ASK_AGAIN_MILLIS: u64 = 100;

fn wait_for(connection: &mut Box<dyn Connection>, name: &str, limit: Duration) -> Result<Lock, DbError> {
    let started = Instant::now();
    loop {
        let lock = connection.lock(name, limit.saturating_sub(started.elapsed()))?;
        if lock != Lock::Busy {
            return Ok(lock);
        }
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            let message = format!("the lock {} didn't come free within {} ms: another connection holds it", name, limit.as_millis());
            return Err(DbError::new(ErrorKind::Concurrency, &message));
        }
        std::thread::sleep(left.min(Duration::from_millis(ASK_AGAIN_MILLIS)));
    }
}

impl PooledConnection {
    /// Runs `work` while this connection holds the lock called `name`, which one connection to the database has at a
    /// time, in this process or another. It waits for the lock for `limit`, and then fails with
    /// `ErrorKind::Concurrency`, without having run `work`.
    ///
    /// The lock is let go when `work` returns, before the connection goes back to the pool, and the database lets it go
    /// if the connection breaks or the process dies.
    ///
    /// It is no transaction: what `work` ran stays, also if it returns `Err`, and statements that belong together go in
    /// `transaction` inside it. On SQLite and libSQL the lock is the database's write transaction, so there every other
    /// writer waits too, whatever the name, all that `work` ran is kept only as the lock is let go, and an error of that
    /// is returned here.
    pub fn with_lock<T, E, F>(&mut self, name: &str, limit: Duration, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut PooledConnection) -> Result<T, E>,
    {
        self.take_lock(name, limit)?;
        let outcome = work(self);
        let released = self.release_lock(name);
        // As in `transaction`, the closure's error is the one to report.
        let value = outcome?;
        released?;
        Ok(value)
    }

    fn take_lock(&mut self, name: &str, limit: Duration) -> Result<(), DbError> {
        if self.in_transaction() || self.holds_lock {
            return Err(DbError::usage("a connection takes a lock outside a transaction, and one lock at a time"));
        }
        let lock = self.observed(&format!("LOCK {}", name), StatementKind::Transaction, no_rows, |connection| wait_for(connection, name, limit))?;
        self.holds_lock = true;
        if lock == Lock::HeldByTransaction {
            self.entered();
        }
        Ok(())
    }

    fn release_lock(&mut self, name: &str) -> Result<(), DbError> {
        self.holds_lock = false;
        if self.in_transaction() {
            return self.leave(&None, true);
        }
        let released = self.observed(&format!("UNLOCK {}", name), StatementKind::Transaction, no_rows, |connection| connection.unlock(name));
        if released.is_err() {
            // It may have the lock still, which goes with the connection.
            self.give_up();
        }
        released
    }
}
