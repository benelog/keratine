//! What a driver's async half implements: `Connection` and `Connect` with futures in place of calls that block.

use std::future::{ready, Future};
use std::pin::Pin;

use kera_async::Reactor;

use crate::{Connect, Connection, DbError, DbTarget, Fetch, Lock, Row, TransactionOptions, Value};

/// A future that a caller awaits for a `T`, boxed so that it can stand behind a `dyn`, or come from a closure that lends it
/// what it borrows: `Box::pin(async move { … })`.
pub type Waiting<'a, T, E = DbError> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// `Connection` for a driver whose calls are futures. Each method does what `Connection`'s of the same name does, so its
/// documentation is there; what differs is said here.
///
/// **A future may be dropped at any wait**, by a time limit or because the client it worked for has left. The driver has
/// nothing to do about it: the pool calls no method again on a connection that has had one dropped, and drops it. So a
/// driver may keep half a reply in its buffer over a wait, and need not be able to go on from there.
///
/// **Dropping the connection closes it, and may not wait.** A goodbye that the protocol has is sent only if the socket takes
/// it at once, and none after a write that was dropped or failed, since a part of a message may have gone out. The database
/// then ends the session, and rolls back what it had open.
///
/// No method blocks its thread, which is a server's worker or whatever else polls the future.
pub trait AsyncConnection: Send {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64>;

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>>;

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()>;

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], key: &'a str) -> Waiting<'a, i64>;

    /// `each` is called between two waits, and is no future itself.
    ///
    /// The default reads every row first, as `query` does; a driver overrides it to read them as `fetch` says.
    fn query_each<'a>(&'a mut self, sql: &'a str, params: &'a [Value], fetch: Fetch, each: &'a mut (dyn FnMut(&Row) -> Result<(), DbError> + Send)) -> Waiting<'a, u64> {
        let _ = fetch;
        Box::pin(async move {
            let rows = self.query(sql, params).await?;
            for row in &rows {
                each(row)?;
            }
            Ok(rows.len() as u64)
        })
    }

    /// The default runs them one at a time; a driver overrides it to save round trips.
    fn execute_many<'a>(&'a mut self, sql: &'a str, batch: &'a [Vec<Value>]) -> Waiting<'a, u64> {
        Box::pin(async move {
            let mut total = 0u64;
            for params in batch {
                total = total.saturating_add(self.execute(sql, params).await?);
            }
            Ok(total)
        })
    }

    /// The default sends `BEGIN`, and refuses options.
    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        if !options.is_default() {
            return Box::pin(ready(Err(DbError::usage("this database's driver starts a transaction with no isolation level and not read-only"))));
        }
        self.execute_batch("BEGIN")
    }

    fn commit(&mut self) -> Waiting<'_, ()> {
        self.execute_batch("COMMIT")
    }

    fn rollback(&mut self) -> Waiting<'_, ()> {
        self.execute_batch("ROLLBACK")
    }

    fn savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move { self.execute_batch(&format!("SAVEPOINT {}", name)).await })
    }

    fn rollback_to_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move { self.execute_batch(&format!("ROLLBACK TO SAVEPOINT {}; RELEASE SAVEPOINT {}", name, name)).await })
    }

    fn release_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move { self.execute_batch(&format!("RELEASE SAVEPOINT {}", name)).await })
    }

    /// Whether a transaction is open on the connection, whoever opened it, from what the database last said. `None` says
    /// that its last reply left it open, as an error does on MySQL, and `ask_in_transaction` finds out.
    ///
    /// It is no future, since the pool asks when a connection is dropped and nothing can wait: one that isn't
    /// `Some(false)` is closed and not kept. So it has no default, and a driver that always said `None` would log in again
    /// for each connection handed out.
    fn in_transaction(&self) -> Option<bool>;

    /// Asks the database what `in_transaction` couldn't say, which it can afterwards. The pool calls it only after a call that
    /// failed and left `None`: at once outside a transaction, and before the next statement inside one. It closes the
    /// connection if this fails.
    ///
    /// The default fails, for a driver whose `in_transaction` always knows.
    fn ask_in_transaction(&mut self) -> Waiting<'_, bool> {
        Box::pin(ready(Err(DbError::connection("the driver can't tell whether a transaction is open on this connection"))))
    }

    /// Asks for the lock and doesn't wait for it: `Lock::Busy` if another connection has it, and the pool asks again. A lock
    /// that `Lock::HeldByTransaction` tells of is committed with `commit`.
    fn lock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, Lock> {
        Box::pin(ready(Err(DbError::usage(&format!("this database's driver has no locks, so it can't take the lock {}", name)))))
    }

    fn unlock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(ready(Err(DbError::usage(&format!("this database's driver has no locks, so it doesn't hold the lock {}", name)))))
    }

    /// Asks the server for a sign of life, by the cheapest round trip that runs nothing. An error says that the connection
    /// is dead, and so does no answer: the pool gives up waiting by itself, so the driver sets no limit for it.
    ///
    /// `Connection::is_alive` is this with a limit.
    fn ping(&mut self) -> Waiting<'_, ()> {
        Box::pin(ready(Ok(())))
    }
}

/// `Connect` for a driver that has an async half: the same options open connections of either kind.
///
/// `target` and `connection_limit` are `Connect`'s, and hold for both.
pub trait AsyncConnect: Connect {
    /// Opens a connection whose waits are on `reactor`, within the driver's own time limit, such as `connect_timeout`.
    ///
    /// The pool drops the future where its caller has less time than that, so there is no twin of `connect_within`.
    /// Dropping it closes what was opened so far.
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>>;
}

impl Connect for Box<dyn AsyncConnect> {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        (**self).connect()
    }

    fn connect_within(&self, limit: std::time::Duration) -> Result<Box<dyn Connection>, DbError> {
        (**self).connect_within(limit)
    }

    fn target(&self) -> DbTarget {
        (**self).target()
    }

    fn connection_limit(&self) -> Option<usize> {
        (**self).connection_limit()
    }
}

impl AsyncConnect for Box<dyn AsyncConnect> {
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        (**self).connect_async(reactor)
    }
}
