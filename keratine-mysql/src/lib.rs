//! A `keratine_db` driver for MySQL (and MariaDB) that speaks the client/server protocol itself.
//!
//! It is plain Rattle over a TCP socket, with no C library, so the code that parses what the server sends is
//! inside what Rattle proves. What it supports:
//!
//! - authentication by `caching_sha2_password` (MySQL 8's default) and `mysql_native_password`;
//! - statements without parameters over the text protocol, and with parameters as server-side prepared statements,
//!   so a parameter never becomes part of the SQL text; each connection keeps up to `statement_cache` of them
//!   prepared, by their SQL text, for their next use;
//! - scripts of several statements in `execute_batch`, which turns multi-statements on for that call alone;
//! - large results in `query_each`, streamed a row at a time as Connector/J's `setFetchSize(Integer.MIN_VALUE)` does,
//!   or, with `fetch_size`, fetched from a server-side cursor in groups, as `useCursorFetch` does;
//! - batches in `execute_many`, whose INSERTs `rewrite_batched_statements` sends as statements of many rows, as
//!   Connector/J's option of the same name does, but with the rows still parameters of a prepared statement;
//! - TLS 1.3 by `kera_tls`, if `tls` asks for it: after the server's greeting the driver sends SSLRequest, runs the
//!   TLS handshake on the socket, checks the server's certificate against `tls_ca` (or the system's bundle) and,
//!   unless `tls_verify_host` is off, its host name, and logs in over TLS.
//!
//! A connection is a `MySqlConnection`, whose calls block, or an `AsyncMySqlConnection`, whose calls are futures that hold
//! no thread while they wait for the server. `session.rs` has what either sends and reads, once.
//!
//! `caching_sha2_password` needs the password itself on a connection's first login after a server restart. Over TLS
//! it is sent as it is, inside the encrypted connection. Without TLS it is encrypted to the server's RSA key, which
//! needs that key: give it with `server_public_key`, or let the driver ask the server with
//! `allow_public_key_retrieval`, which trusts whoever answers on the network.
//!
//! What a server sends is read by plain Rattle with contracts, which the build proves: `frame.rt` takes packets from
//! the bytes, `fields.rt` reads their fields, `rows.rt` splits rows into values and `replies.rt` reads the other
//! replies. `packet.rs` sends and reads the packets over a `keratine_db_wire::Wire`, and `session.rs` has their sequence, and
//! turns values into `Value`s.

#![targets("x86_64-linux")]

mod async_connection;
mod auth;
mod batch;
mod connection;
mod fields;
mod frame;
mod options;
mod packet;
mod protocol;
mod replies;
mod rows;
mod session;

pub use async_connection::AsyncMySqlConnection;
pub use connection::MySqlConnection;
pub use options::{MySqlDriver, MySqlOptions, TlsMode};

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
