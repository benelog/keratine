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
//! The same methods take `:name` placeholders, as Spring's `NamedParameterJdbcTemplate` does, when the parameters
//! are given by name:
//!
//! ```ignore
//! let todos = db.query_map(
//!     "SELECT id, title FROM todo WHERE done = :done AND id IN (:ids)",
//!     named_params! { done: false, ids: list(ids) },
//!     |row| Ok(Todo { id: row.get("id")?, title: row.get("title")? }),
//! )?;
//! ```

//!
//! The types follow Spring's templates, with one difference that Rattle's borrowing asks for: a transaction is a
//! value that the code holds, not a connection found in a thread-local.
//!
//! `Database` is the pool, shared by cloning, and `PooledConnection` is one connection, for one thread.
//! Each has `execute`, `query`, `query_one`, `query_map`, `insert`, `query_each` and `execute_many`, and each of
//! those takes any `Params`: a `&[Value]` for `?` placeholders or a `&NamedParams` for `:name` ones.
//! `transaction` runs a closure on a `Transaction`, which is a `PooledConnection` between BEGIN and COMMIT, and
//! `transaction_with` takes an isolation level or read-only, as a `TransactionTemplate` does:
//!
//! ```ignore
//! db.transaction(|tx| {
//!     let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id")?;
//!     tx.execute("UPDATE list SET newest = :id", named_params! { id: id })
//! })?;
//! ```
//!
//! `AsyncDatabase` is the same for `async fn`s: a pool of its own, whose methods are futures that hold no thread while they
//! wait, over the reactor of `kera_async`. A driver has it by implementing `AsyncConnect` and `AsyncConnection` as well.
//!
//! `notes/decisions/keratine-db.md`, "keratine-db as a whole", says why the types are these.

mod async_connection;
mod async_database;
mod async_pool;
mod async_pooled;
mod async_transaction;
mod connection;
mod database;
mod driver;
mod error;
mod lock;
mod named;
mod observe;
mod params;
mod pool;
mod pooled;
mod row;
mod socket;
mod transaction;
mod value;

pub use async_connection::{AsyncConnect, AsyncConnection, Waiting};
pub use async_database::AsyncDatabase;
pub use async_pooled::AsyncPooledConnection;
pub use async_transaction::{AsyncLocked, AsyncTransaction};
pub use connection::{Connect, Connection, Fetch, Lock};
pub use database::Database;
pub use driver::{percent_decode, scheme_of, split_options, DbUrl, Driver, Drivers};
pub use error::{DbError, ErrorKind};
pub use named::{list, IntoParam, NamedParams, Param};
pub use observe::{DbTarget, StatementEvent, StatementKind, StatementObserver};
pub use params::{BatchParams, Bound, Params};
pub use pool::{PoolConfig, PoolState, PoolView};
pub use pooled::PooledConnection;
pub use row::Row;
pub use socket::{Limit, Socket};
pub use transaction::{Isolation, Transaction, TransactionOptions};
pub use value::{FromValue, Value};

/// Turns a list of expressions into `&[Value]`, for a statement's `?` placeholders.
#[macro_export]
macro_rules! params {
    () => {
        &[] as &[$crate::Value]
    };
    ($($value:expr),+ $(,)?) => {
        &[$($crate::Value::from($value)),+] as &[$crate::Value]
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
mod async_tests;
#[cfg(test)]
mod tests;
