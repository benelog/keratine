//! The connection of the plain half, whose calls block.

use std::time::Duration;

use keratine_db::{Connection, DbError, Fetch, Limit, Lock, Row, TransactionOptions, Value};
use keratine_db_wire::now;

use crate::session::Session;
use crate::MySqlOptions;

/// One connection to a MySQL server.
///
/// `Session` has what each call sends and reads, as futures. Here the socket under it blocks, so each is ready at once.
pub struct MySqlConnection {
    session: Session,
}

impl MySqlConnection {
    /// Connects and logs in, holding each wait on the way to `limit`.
    pub(crate) fn open(options: &MySqlOptions, limit: Limit) -> Result<MySqlConnection, DbError> {
        Ok(MySqlConnection { session: now(Session::open(None, options, limit))? })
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

impl Connection for MySqlConnection {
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
        now(self.session.command("COMMIT"))
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        now(self.session.command("ROLLBACK"))
    }

    fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        now(self.session.savepoint(name))
    }

    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        now(self.session.rollback_to_savepoint(name))
    }

    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        now(self.session.release_savepoint(name))
    }

    /// Every reply but an error says it, so only after an error that may have changed it does this take a round trip.
    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        match self.session.in_transaction() {
            Some(is_open) => Ok(Some(is_open)),
            None => now(self.session.ask_in_transaction()).map(Some),
        }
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
