//! The connection of the plain half, whose calls block.

use std::time::Duration;

use keratine_db::{Connection, DbError, Fetch, Limit, Lock, Row, TransactionOptions, Value};
use keratine_db_wire::now;

use crate::session::Session;
use crate::PostgresOptions;

/// One connection to a PostgreSQL server.
///
/// `Session` has what each call sends and reads, as futures. Here the socket under it blocks, so each is ready at once.
pub struct PostgresConnection {
    session: Session,
}

impl PostgresConnection {
    /// Connects and logs in, holding each wait on the way to `limit`.
    pub(crate) fn open(options: &PostgresOptions, limit: Limit) -> Result<PostgresConnection, DbError> {
        Ok(PostgresConnection { session: now(Session::open(None, options, limit))? })
    }

    pub fn server_version(&self) -> &str {
        self.session.server_version()
    }

    /// The TLS cipher suite of the connection, or `None` if it is plain TCP.
    pub fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.session.tls_cipher_suite()
    }

    /// How many statements this connection keeps parsed now; at most `statement_cache`.
    pub fn cached_statements(&self) -> usize {
        self.session.cached_statements()
    }
}

impl Connection for PostgresConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        now(self.session.execute(sql, params))
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        now(self.session.query(sql, params))
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        now(self.session.execute_batch(sql))
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        now(self.session.insert(sql, params, key))
    }

    fn query_each(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        now(self.session.query_each(sql, params, fetch, |row: &Row| each(row)))
    }

    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        now(self.session.execute_many(sql, batch))
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        now(self.session.begin(options))
    }

    fn commit(&mut self) -> Result<(), DbError> {
        now(self.session.commit())
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(Some(self.session.in_transaction()))
    }

    fn lock(&mut self, name: &str, _limit: Duration) -> Result<Lock, DbError> {
        now(self.session.lock(name))
    }

    fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        now(self.session.unlock(name))
    }

    /// Each wait of the round trip, to write and to read, is held to `limit`.
    fn is_alive(&mut self, limit: Duration) -> bool {
        now(self.session.ping_within(Limit::LivenessCheck(limit))).is_ok()
    }
}
