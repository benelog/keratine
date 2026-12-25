//! Transactions and locks on an `AsyncPooledConnection`, whose work is a future that borrows the connection.

use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

use crate::lock::ASK_AGAIN_MILLIS;
use crate::pooled::no_rows;
use crate::{AsyncConnection, AsyncPooledConnection, DbError, ErrorKind, Lock, StatementKind, TransactionOptions, Waiting};

/// What a transaction, a savepoint or a lock holds of its connection while its work runs. The work may be dropped at a wait
/// between two calls, when no call is there to break the connection, and its half must not be taken for the whole by
/// whoever still holds the connection: this breaks it then.
struct Unfinished<'c> {
    connection: &'c mut AsyncPooledConnection,
    is_finished: bool,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if !self.is_finished {
            self.connection.give_up();
        }
    }
}

/// One transaction's connection, which `transaction` commits or rolls back when the closure's future is ready: a
/// `Transaction` for an `AsyncDatabase`.
///
/// It dereferences to its connection, so it runs everything that one does, `tx.transaction(…)` for a savepoint included.
/// A function takes it as `&mut AsyncTransaction<'_, '_>`; `'env` is what the closure borrows from around it.
pub struct AsyncTransaction<'c, 'env> {
    held: Unfinished<'c>,
    rollback_only: bool,
    env: PhantomData<&'env ()>,
}

impl AsyncTransaction<'_, '_> {
    /// Has the transaction roll back even if the closure's future gives `Ok`, as `Transaction::set_rollback_only` does.
    pub fn set_rollback_only(&mut self) {
        self.rollback_only = true;
    }

    pub fn is_rollback_only(&self) -> bool {
        self.rollback_only
    }
}

impl Deref for AsyncTransaction<'_, '_> {
    type Target = AsyncPooledConnection;

    fn deref(&self) -> &AsyncPooledConnection {
        self.held.connection
    }
}

impl DerefMut for AsyncTransaction<'_, '_> {
    fn deref_mut(&mut self) -> &mut AsyncPooledConnection {
        self.held.connection
    }
}

/// The connection that holds a lock, which `AsyncPooledConnection::with_lock` lends to its closure. It dereferences to its
/// connection.
pub struct AsyncLocked<'c, 'env> {
    held: Unfinished<'c>,
    env: PhantomData<&'env ()>,
}

impl Deref for AsyncLocked<'_, '_> {
    type Target = AsyncPooledConnection;

    fn deref(&self) -> &AsyncPooledConnection {
        self.held.connection
    }
}

impl DerefMut for AsyncLocked<'_, '_> {
    fn deref_mut(&mut self) -> &mut AsyncPooledConnection {
        self.held.connection
    }
}

/// Asks for the lock until it has it or `limit` is over, and waits on the reactor between.
async fn wait_for(connection: &mut Box<dyn AsyncConnection>, reactor: &kera_async::Reactor, name: &str, limit: Duration) -> Result<Lock, DbError> {
    let started = Instant::now();
    loop {
        let lock = connection.lock(name).await?;
        if lock != Lock::Busy {
            return Ok(lock);
        }
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            let message = format!("the lock {} didn't come free within {} ms: another connection holds it", name, limit.as_millis());
            return Err(DbError::new(ErrorKind::Concurrency, &message));
        }
        reactor.sleep(left.min(Duration::from_millis(ASK_AGAIN_MILLIS))).await;
    }
}

impl AsyncPooledConnection {
    /// Runs `work` in a transaction on this connection: COMMIT if its future gives `Ok`, ROLLBACK if it gives `Err`.
    ///
    /// ```ignore
    /// connection.transaction(|tx| Box::pin(async move { tx.execute("…", params![title]).await })).await?;
    /// ```
    ///
    /// It does what `PooledConnection::transaction` does, savepoints included. **Dropped before it is ready, the
    /// transaction is rolled back** by the connection's end: the connection runs nothing more, and is closed instead of
    /// going back to the pool. A savepoint that is dropped takes the transaction around it with it. Dropped during its
    /// COMMIT, it may have been committed or not, as after a connection that broke there.
    pub async fn transaction<'env, T, E, F>(&mut self, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: for<'t, 'c> FnOnce(&'t mut AsyncTransaction<'c, 'env>) -> Waiting<'t, T, E>,
    {
        self.transaction_with(TransactionOptions::new(), work).await
    }

    /// `transaction`, started with an isolation level or read-only.
    /// A nested transaction takes no options, since a savepoint has the isolation of the transaction around it.
    pub async fn transaction_with<'env, T, E, F>(&mut self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: for<'t, 'c> FnOnce(&'t mut AsyncTransaction<'c, 'env>) -> Waiting<'t, T, E>,
    {
        let savepoint = self.enter(&options).await?;
        let mut transaction = AsyncTransaction { held: Unfinished { connection: self, is_finished: false }, rollback_only: false, env: PhantomData };
        let outcome = work(&mut transaction).await;
        let commit = outcome.is_ok() && !transaction.rollback_only;
        let left = transaction.held.connection.leave(&savepoint, commit).await;
        transaction.held.is_finished = true;
        // The closure's error is the one to report, whatever the rollback says.
        let value = outcome?;
        left?;
        Ok(value)
    }

    /// Runs `work` while this connection holds the lock called `name`, as `PooledConnection::with_lock` does. It waits for
    /// the lock for `limit`, holding no thread, and then fails with `ErrorKind::Concurrency`, without having run `work`.
    ///
    /// Dropped before it is ready, it closes the connection, with which the database lets the lock go.
    pub async fn with_lock<'env, T, E, F>(&mut self, name: &str, limit: Duration, work: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: for<'t, 'c> FnOnce(&'t mut AsyncLocked<'c, 'env>) -> Waiting<'t, T, E>,
    {
        self.take_lock(name, limit).await?;
        let mut locked = AsyncLocked { held: Unfinished { connection: self, is_finished: false }, env: PhantomData };
        let outcome = work(&mut locked).await;
        let released = locked.held.connection.release_lock(name).await;
        // `release_lock` has given the connection up itself if the lock may be held still.
        locked.held.is_finished = true;
        let value = outcome?;
        released?;
        Ok(value)
    }

    async fn take_lock(&mut self, name: &str, limit: Duration) -> Result<(), DbError> {
        if self.in_transaction() || self.holds_lock {
            return Err(DbError::usage("a connection takes a lock outside a transaction, and one lock at a time"));
        }
        let reactor = self.reactor();
        let written = format!("LOCK {}", name);
        let mut call = self.call(&written, StatementKind::Transaction).await?;
        let result = wait_for(call.driver(), &reactor, name, limit).await;
        let result = call.finish(result, no_rows);
        let lock = self.settled(result).await?;
        self.holds_lock = true;
        if lock == Lock::HeldByTransaction {
            self.entered();
        }
        Ok(())
    }

    async fn release_lock(&mut self, name: &str) -> Result<(), DbError> {
        self.holds_lock = false;
        if self.in_transaction() {
            return self.leave(&None, true).await;
        }
        let written = format!("UNLOCK {}", name);
        let mut call = self.call(&written, StatementKind::Transaction).await?;
        let result = call.driver().unlock(name).await;
        let released = call.finish(result, no_rows);
        if released.is_err() {
            // It may have the lock still, which goes with the connection.
            self.give_up();
        }
        released
    }
}
