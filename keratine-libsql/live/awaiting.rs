//! The async half behind the plain one's traits, so that every check of the plain half runs over the futures too.

use std::time::Duration;

use kera_async::{block_on, Reactor};
use keratine_db::{AsyncConnect, AsyncConnection, Connect, Connection, DbError, DbTarget, Lock, Row, TransactionOptions, Value};
use keratine_libsql::LibsqlOptions;

/// The driver's futures behind the calls that block, each awaited where it is made.
pub struct Awaiting {
    options: LibsqlOptions,
    reactor: Reactor,
}

impl Awaiting {
    pub fn new(options: LibsqlOptions, reactor: &Reactor) -> Awaiting {
        Awaiting { options, reactor: reactor.clone() }
    }
}

impl Connect for Awaiting {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Awaited { inner: block_on(self.options.connect_async(&self.reactor))? }))
    }

    fn target(&self) -> DbTarget {
        self.options.target()
    }
}

struct Awaited {
    inner: Box<dyn AsyncConnection>,
}

impl Connection for Awaited {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        block_on(self.inner.execute(sql, params))
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        block_on(self.inner.query(sql, params))
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        block_on(self.inner.execute_batch(sql))
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        block_on(self.inner.insert(sql, params, key))
    }

    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        block_on(self.inner.execute_many(sql, batch))
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        block_on(self.inner.begin(options))
    }

    fn commit(&mut self) -> Result<(), DbError> {
        block_on(self.inner.commit())
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        block_on(self.inner.rollback())
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(self.inner.in_transaction())
    }

    fn lock(&mut self, name: &str, _limit: Duration) -> Result<Lock, DbError> {
        block_on(self.inner.lock(name))
    }
}
