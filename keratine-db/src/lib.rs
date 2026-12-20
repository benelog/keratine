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
//!
//! `db.named()` is a `NamedDatabase`, which takes `:name` placeholders instead, as Spring's
//! `NamedParameterJdbcTemplate` does:
//!
//! ```ignore
//! let todos = db.named().query_map(
//!     "SELECT id, title FROM todo WHERE done = :done AND id IN (:ids)",
//!     named_params! { done: false, ids: list(ids) },
//!     |row| Ok(Todo { id: row.get("id")?, title: row.get("title")? }),
//! )?;
//! ```

//!
//! The types follow Spring's templates, with one difference that Rattle's borrowing asks for: a transaction is a
//! value that the code holds, not a connection found in a thread-local.
//!
//! | | `?` placeholders | `:name` placeholders |
//! |---|---|---|
//! | the pool, shared by cloning | `Database` | `NamedDatabase` |
//! | one connection, for one thread | `PooledConnection` | `NamedConnection` |
//!
//! Each of the four has `execute`, `query`, `query_one`, `query_map`, `insert`, `query_each` and `execute_many`.
//! `transaction` runs a closure on a `Transaction`, which is a `PooledConnection` between BEGIN and COMMIT, and
//! `transaction_with` takes an isolation level or read-only, as a `TransactionTemplate` does:
//!
//! ```ignore
//! db.transaction(|tx| {
//!     let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id")?;
//!     tx.named().execute("UPDATE list SET newest = :id", named_params! { id: id })
//! })?;
//! ```
//!
//! `notes/decisions.md`, "keratine-db as a whole", says why the types are these.

mod connection;
mod database;
mod driver;
mod error;
mod named;
mod observe;
mod pool;
mod pooled;
mod row;
mod transaction;
mod value;

pub use connection::{Connect, Connection, Fetch};
pub use database::Database;
pub use driver::{percent_decode, scheme_of, DbUrl, Driver, Drivers};
pub use error::{DbError, ErrorKind};
pub use named::{list, IntoParam, NamedConnection, NamedDatabase, NamedParams, Param};
pub use observe::{DbTarget, StatementEvent, StatementKind, StatementObserver};
pub use pool::{PoolConfig, PoolState, PoolView};
pub use pooled::PooledConnection;
pub use row::Row;
pub use transaction::{Isolation, Transaction, TransactionOptions};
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

/// Turns `name: value` pairs into `&NamedParams`, for a statement's `:name` placeholders.
///
/// A value is anything that converts to `Value`, or `list(values)` for `IN (:name)`.
/// A name that isn't a Rust identifier, such as `type`, goes in with `NamedParams::add`.
#[macro_export]
macro_rules! named_params {
    () => {
        &$crate::NamedParams::new()
    };
    ($($name:ident : $value:expr),+ $(,)?) => {
        &$crate::NamedParams::new()$(.add(stringify!($name), $value))+
    };
}

#[cfg(test)]
mod tests;
