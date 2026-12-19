//! Database access that every driver shares: values, rows, errors, the `Connection` trait, a pool, transactions, and
//! `Drivers`, which picks a driver by a URL's scheme.
//!
//! SQL is written by hand, with `?` placeholders for parameters on every database; a driver whose database numbers
//! them, as PostgreSQL's `$1` does, rewrites them. Rows come back as values that the
//! caller reads by column name, so the mapping from a row to a type is ordinary code in the application:
//!
//! ```ignore
//! let todos = db.query_map("SELECT id, title FROM todo WHERE done = ?", params![false], |row| {
//!     Ok(Todo { id: row.get("id")?, title: row.get("title")? })
//! })?;
//! ```

mod connection;
mod driver;
mod error;
mod observe;
mod pool;
mod row;
mod value;

pub use connection::{Connect, Connection, Executed, Fetch};
pub use driver::{percent_decode, scheme_of, DbUrl, Driver, Drivers};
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
