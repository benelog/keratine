//! A `keratine_db` driver for PostgreSQL that speaks its frontend/backend protocol 3.0 itself.
//!
//! It is plain Rattle over a TCP socket, with no C library such as libpq, so the code that reads what the server sends
//! is inside what Rattle proves memory safe. What it supports:
//!
//! - authentication by SCRAM-SHA-256 (PostgreSQL's default since version 14), which also checks that the server knows
//!   the password, and by a password in clear over TLS alone; md5 is refused, and so is a password in clear without TLS;
//! - statements with `?` placeholders, as on every other database: the driver numbers them as `$1`, `$2`, … outside
//!   strings, quoted identifiers, comments and dollar quotes, and `??` stands for PostgreSQL's `?` operator;
//! - every statement in `execute` and `query` over the extended protocol, so a parameter never becomes SQL text and
//!   one call runs one statement; each connection keeps up to `statement_cache` of them parsed, by their SQL text;
//! - scripts of several statements in `execute_batch`, over the simple protocol;
//! - large results in `query_each`, read a row at a time as they arrive, or with `fetch_size` so many rows for each
//!   Execute, with Flush in place of Sync so that the portal stays open between them, outside a transaction too;
//! - batches in `execute_many`, as Bind and Execute for each row after one Parse, a thousand rows for each round trip
//!   and one Sync at the end, so outside a transaction a batch is all or nothing; with `rewrite_batched_inserts`, an
//!   INSERT's rows also go as statements of up to 128 rows, as the JDBC driver's `reWriteBatchedInserts` sends them;
//! - `insert` with the generated key, by appending `RETURNING key`, as PostgreSQL's JDBC driver does, or `, key` to a
//!   `RETURNING` that the INSERT has already;
//! - no COPY to or from the client: `COPY … FROM STDIN` is an error, and what `COPY … TO STDOUT` sends is dropped;
//! - TLS 1.3 by `kera_tls`, as `sslmode` asks, with the server's certificate checked.
//!
//! It has both halves of `keratine_db`: `PostgresConnection` blocks its thread for a `Database`, and
//! `AsyncPostgresConnection` gives futures for an `AsyncDatabase`. What either sends and reads is in `session.rs` once.
//!
//! Values come back as `keratine_db` has them: integers as `Int`, floats as `Float`, a boolean as `Int` 1 or 0, bytea as
//! `Blob`, and every other type, NUMERIC and dates included, as `Text`, so no precision is lost to a float or a time
//! zone. Parameters go as text with no type, and the server reads each as the type that its place in the statement
//! wants, so `params![true]` binds to a BOOLEAN column as 1 does.

#![targets("x86_64-linux")]

mod async_connection;
mod channel;
mod connection;
mod message;
mod options;
mod scram;
mod session;
mod sql;

pub use async_connection::AsyncPostgresConnection;
pub use connection::PostgresConnection;
pub use options::{PostgresDriver, PostgresOptions, SslMode};

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
