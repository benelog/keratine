use crate::{DbError, DbTarget, Row, Value};

/// What a statement that returns no rows did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Executed {
    pub rows_affected: u64,
    /// The key that an INSERT generated, if the database reports one.
    pub last_insert_id: Option<i64>,
}

/// One open connection to a database. A driver implements this, and the pool hands it to one thread at a time.
pub trait Connection: Send {
    /// Runs one statement that returns no rows, binding `params` to its `?` placeholders in order.
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError>;

    /// Runs one statement and returns all its rows.
    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError>;

    /// Runs several statements separated by `;`, with no parameters, as a schema script is.
    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError>;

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
}
