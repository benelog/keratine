//! Database access that every driver shares: values, rows, errors, the `Connection` trait, a pool and transactions.
//!
//! SQL is written by hand and sent as it is, with `?` placeholders for parameters. Rows come back as values that the
//! caller reads by column name, so the mapping from a row to a type is ordinary code in the application:
//!
//! ```ignore
//! let todos = db.query_map("SELECT id, title FROM todo WHERE done = ?", params![false], |row| {
//!     Ok(Todo { id: row.get("id")?, title: row.get("title")? })
//! })?;
//! ```

mod connection;
mod error;
mod observe;
mod pool;
mod row;
mod value;

pub use connection::{Connect, Connection, Executed};
pub use error::{DbError, ErrorKind};
pub use observe::{DbTarget, StatementEvent, StatementKind, StatementObserver};
pub use pool::{Database, PoolConfig, PoolState, PoolView, PooledConnection, Transaction};
pub use row::Row;
pub use value::{FromValue, Value};

/// Turns a list of expressions into `&[Value]`, for a statement's `?` placeholders.
#[macro_export]
macro_rules! params {
    () => {
        &[] as &[$crate::Value]
    };
    ($($value:expr),+ $(,)?) => {
        &[$($crate::Value::from($value)),+]
    };
}

#[cfg(test)]
mod tests;
