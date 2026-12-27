//! A `keratine_db` driver for libSQL servers, such as Turso's and `sqld`, that speaks Hrana over HTTP.
//!
//! Each call is a `POST /v3/pipeline` in JSON, sent by `keratine_client` and read by `kera_json`, so the driver is
//! plain Rattle with no C, and a program that links it has no foreign code. libSQL is SQLite's dialect, so the SQL is
//! what `keratine_sqlite` takes, and `Connect::target` names the system `sqlite`, which is what an application branches
//! on for a table's definition. What it supports:
//!
//! - **One exchange a statement.** Outside a transaction each call is one HTTP exchange that opens a stream on the
//!   server, runs the statement and closes the stream, so a connection of this driver holds no socket of its own:
//!   `keratine_client` keeps the TCP or TLS connections and hands them to whoever sends next. `is_alive` is therefore
//!   the trait's default, which asks nothing, since there is nothing between statements that could have died.
//! - **A transaction is a stream kept open.** `begin` sends no `close`, and the baton that the server returns goes
//!   with each later request until `commit` or `rollback` closes the stream. A transaction that held the write lock
//!   for about five seconds while another waited is ended by the server (`TRANSACTION_TIMEOUT`), and its statement
//!   fails with `Concurrency`; a stream that the server dropped, as it does one that rests for about ten seconds, or
//!   that an exchange lost, fails it with `Connection`. Either way every later statement of the transaction fails the
//!   same way without being sent, since a new stream would run it outside the transaction, and so does `commit`.
//!   SQLite can roll a transaction back by itself, as a failed `INSERT OR ROLLBACK` does, so each request in one asks
//!   `get_autocommit` behind its statement, in the same exchange, and what follows such a rollback is refused too.
//!   That question is Hrana 3's, so a server that speaks only Hrana 2 is an error at the first statement.
//! - **A right that the token lacks is a `Statement` error.** The server answers a write with 403 where the token may
//!   only read, runs none of the request, and closes the stream, so in a transaction every later statement and `commit`
//!   fail too, with `Statement`; the connection is good for what comes after. A token that is missing, wrong or expired
//!   gets 401, a `Connection` error as a refused login is on the other databases, and so is every other status, and a
//!   403 that isn't the server's own, such as a proxy's.
//! - **Statements:** `execute` and `query` are Hrana's `execute`, which the server refuses for more than one statement
//!   (`SQL_MANY_STATEMENTS`) and for parameters that don't match the statement's (`ARGS_INVALID`), and
//!   `execute_batch` is its `sequence`, a script with no parameters.
//! - **Batches:** `execute_many` is Hrana's `batch`, up to a thousand rows for each exchange, whose every step runs
//!   only if the one before it succeeded, so it stops at the first error and keeps the rows before it, as SQLite's
//!   batch does outside a transaction. There the server commits each row by itself, so an exchange has only as many rows
//!   as take it about two seconds, or a tenth of a shorter `read_timeout`, from a hundred in the first. The error says how
//!   many rows are kept, and if an answer was lost, how many more may be.
//! - **`insert`** returns the `last_insert_rowid` that the server reports with the INSERT, as the SQLite driver does, and the
//!   key that `RETURNING` gives for an INSERT that may update a row, `ON CONFLICT … DO UPDATE`,
//!   or whose table is `WITHOUT ROWID`; the second is known by the server's refusal to return its rowid.
//! - **Values** are SQLite's five. An integer travels as text in both directions, so all 64 bits arrive; a blob as
//!   base64; a NaN as NULL, as SQLite binds it, and an infinite float, which JSON can't carry, is refused.
//! - **Only a SELECT is sent twice.** If a kept HTTP connection fails before anything of the response came, a
//!   statement that starts with SELECT is sent once more over a new one; any other fails, since the server may have
//!   run it. The client keeps an idle connection for 3 seconds only, since Turso closes one that has rested for 4 to 5.
//! - **The wait for the server** is 20 seconds, or `read_timeout`, by the URL or `LibsqlOptions::read_timeout`, with 0 for
//!   ever: a statement that takes the server longer fails.
//! - **An answer that doesn't come** is a `Connection` error, which says that the server can't be reached only where it had
//!   nothing to run, and otherwise what may have become of the statement, or of the transaction that is lost with it.
//!
//! - **Futures, for an `AsyncDatabase`.** `Drivers::open_async` and `LibsqlOptions::async_pool` give the same driver whose
//!   exchanges wait on a reactor and hold no thread. A statement on its own closes its stream in the same exchange, and may
//!   have run if its future is dropped. A transaction that is dropped is handed to a thread, which is there only while there
//!   is one: it waits up to 500 ms for the answer that was under way, and then rolls back, so that other writers have the
//!   write lock. A COMMIT that was under way is finished. A program that ends before that leaves the transaction to the
//!   server, which rolls it back once another writer has waited for it, five seconds after it took the lock at the latest,
//!   or once its stream has rested for ten.
//!
//! Left out: read-only transactions, which the server takes but does not enforce, so `begin` refuses them with a
//! `Usage` error; `query_each` as a stream or a cursor (it reads the whole result, as `/v3/pipeline` sends it, up to
//! the client's 16 MiB for a body); and WebSocket, whose URLs are read as their HTTP forms.

#![targets("x86_64-linux")]

mod async_connection;
mod connection;
mod endings;
mod options;
mod session;
mod wire;

pub use connection::LibsqlConnection;
pub use options::{LibsqlDriver, LibsqlOptions};

#[cfg(test)]
mod async_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trust_tests;
