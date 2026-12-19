use crate::{DbError, DbTarget, Row, Value};

/// What a statement that returns no rows did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Executed {
    pub rows_affected: u64,
    /// The key that an INSERT generated, if the database reports one.
    pub last_insert_id: Option<i64>,
}

/// How `query_each` takes a large result from the server, as JDBC's fetch size says.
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

/// One open connection to a database. A driver implements this, and the pool hands it to one thread at a time.
pub trait Connection: Send {
    /// Runs one statement that returns no rows, binding `params` to its `?` placeholders in order.
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError>;

    /// Runs one statement and returns all its rows.
    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError>;

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError>;

    /// Runs one INSERT and returns the key that the database generated for the column `key`, as JDBC's generated keys
    /// do, so that the same code gets the new row's id from every database.
    ///
    /// The default takes `last_insert_id` from `execute`, which SQLite and MySQL report for any INSERT; a database that
    /// doesn't, such as PostgreSQL, asks for the column instead.
    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let executed = self.execute(sql, params)?;
        match executed.last_insert_id {
            Some(id) => Ok(id),
            None => Err(DbError::statement(&format!("the database reported no generated {} for the INSERT", key))),
        }
    }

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
            total = total.saturating_add(self.execute(sql, params)?.rows_affected);
        }
        Ok(total)
    }

    /// Whether the connection still works; the pool asks before it hands out an idle one.
    fn is_alive(&mut self) -> bool {
        true
    }
}

/// Opens connections for a pool. A driver's options type implements it.
pub trait Connect: Send + Sync {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError>;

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

    fn target(&self) -> DbTarget {
        (**self).target()
    }

    fn connection_limit(&self) -> Option<usize> {
        (**self).connection_limit()
    }
}
