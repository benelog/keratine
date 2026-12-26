//! The connection of the async half, whose calls are futures.

use kera_async::Reactor;
use keratine_db::{AsyncConnection, DbError, Fetch, Limit, Lock, Row, TransactionOptions, Value, Waiting};

use crate::session::Session;
use crate::MySqlOptions;

/// One connection to a MySQL server whose calls are futures, which hold no thread while they wait for the server.
///
/// It does what `MySqlConnection` does, by the same code. A call that is dropped before it is ready leaves a reply that
/// nobody read, after which nothing more may be called: an `AsyncDatabase` sees to that, and who has the connection alone
/// drops it then.
pub struct AsyncMySqlConnection {
    session: Session,
}

impl AsyncMySqlConnection {
    /// Connects and logs in, holding each wait on the way to `limit`.
    pub(crate) async fn open(reactor: &Reactor, options: &MySqlOptions, limit: Limit) -> Result<AsyncMySqlConnection, DbError> {
        Ok(AsyncMySqlConnection { session: Session::open(Some(reactor), options, limit).await? })
    }

    pub fn server_version(&self) -> &str {
        self.session.server_version()
    }

    /// The TLS cipher suite of the connection, or `None` if it is plain TCP.
    pub fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.session.tls_cipher_suite()
    }

    /// How many statements this connection keeps prepared now; at most `statement_cache`.
    pub fn cached_statements(&self) -> usize {
        self.session.cached_statements()
    }
}

impl AsyncConnection for AsyncMySqlConnection {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        Box::pin(self.session.execute(sql, params))
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        Box::pin(self.session.query(sql, params))
    }

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.session.execute_batch(sql))
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], key: &'a str) -> Waiting<'a, i64> {
        Box::pin(self.session.insert(sql, params, key))
    }

    fn query_each<'a>(&'a mut self, sql: &'a str, params: &'a [Value], fetch: Fetch, each: &'a mut (dyn FnMut(&Row) -> Result<(), DbError> + Send)) -> Waiting<'a, u64> {
        Box::pin(self.session.query_each(sql, params, fetch, |row: &Row| each(row)))
    }

    fn execute_many<'a>(&'a mut self, sql: &'a str, batch: &'a [Vec<Value>]) -> Waiting<'a, u64> {
        Box::pin(self.session.execute_many(sql, batch))
    }

    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        Box::pin(self.session.begin(options))
    }

    fn commit(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.session.command("COMMIT"))
    }

    fn rollback(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.session.command("ROLLBACK"))
    }

    fn savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.session.savepoint(name))
    }

    fn rollback_to_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.session.rollback_to_savepoint(name))
    }

    fn release_savepoint<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.session.release_savepoint(name))
    }

    fn in_transaction(&self) -> Option<bool> {
        self.session.in_transaction()
    }

    fn ask_in_transaction(&mut self) -> Waiting<'_, bool> {
        Box::pin(self.session.ask_in_transaction())
    }

    fn lock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, Lock> {
        Box::pin(self.session.lock(name))
    }

    fn unlock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.session.unlock(name))
    }

    fn ping(&mut self) -> Waiting<'_, ()> {
        Box::pin(self.session.ping())
    }
}
