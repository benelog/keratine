//! A `keratine_db` driver for MySQL (and MariaDB) that speaks the client/server protocol itself.
//!
//! It is plain Rattle over a TCP socket, with no C library, so the code that parses what the server sends is
//! inside what Rattle proves. What it supports:
//!
//! - authentication by `caching_sha2_password` (MySQL 8's default) and `mysql_native_password`;
//! - statements without parameters over the text protocol, and with parameters as server-side prepared statements,
//!   so a parameter never becomes part of the SQL text;
//! - scripts of several statements in `execute_batch`, which turns multi-statements on for that call alone.
//!
//! There is no TLS yet. Without it, `caching_sha2_password` sends the password encrypted to the server's RSA key on a
//! connection's first login after a server restart, which needs that key: give it with `server_public_key`, or let
//! the driver ask the server with `allow_public_key_retrieval`, which trusts whoever answers on the network.

mod auth;
mod connection;
mod options;
mod packet;
mod protocol;

pub use connection::MySqlConnection;
pub use options::MySqlOptions;

#[cfg(test)]
mod tests;
