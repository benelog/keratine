//! The connection under a driver that speaks its database server's protocol itself: TCP, or TLS over it.
//!
//! **A driver writes each exchange once, as an `async fn` over a `Wire`, for both of its halves.** A `Wire` is one of two
//! kinds, and its methods are the same:
//!
//! - One that was connected with a `Reactor` waits as a future does, and holds no thread. An `AsyncConnection` boxes the
//!   driver's futures and gives them out.
//! - One that was connected without waits inside the call, on a socket that blocks. So a future over it is ready at its
//!   first poll, and a `Connection` takes the result out of it with `now`.
//!
//! ```ignore
//! impl Session {                       // the protocol, over a Wire
//!     async fn query(&mut self, sql: &str) -> Result<Vec<Row>, DbError> { … self.wire.read(&mut buffer).await? … }
//! }
//! impl Connection for PlainConnection {
//!     fn query(&mut self, sql: &str) -> Result<Vec<Row>, DbError> { now(self.session.query(sql)) }
//! }
//! impl AsyncConnection for WaitingConnection {
//!     fn query<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, Vec<Row>> { Box::pin(self.session.query(sql)) }
//! }
//! ```
//!
//! The limits are `keratine_db::Limit`s, each wait is held to the one in force, and one that runs out is told in the same
//! words by both kinds.
//!
//! A `kera_tls::CaFile` in the driver's options holds the certificates to check the server against, which it reads once, and
//! again when their file has changed; `anchors_of` gives them to each login over TLS.
//!
//! The crate knows no database, only that there is a server that messages name. `notes/decisions/async-drivers.md` ("The
//! PostgreSQL driver's async half (#208)") in Keratine's repository says why it is built this way.

#![targets("x86_64-linux")]

mod now;
mod socket;
mod wire;

use std::sync::Arc;

use kera_tls::{CaFile, TrustAnchors};
use keratine_db::DbError;

pub use now::now;
pub use wire::Wire;

/// The certificates in `ca`'s file as it is now, for one login's `TlsConfig`. A file that can't be used is an error of kind
/// `Connection`.
pub fn anchors_of(ca: &CaFile) -> Result<Arc<TrustAnchors>, DbError> {
    ca.anchors().map_err(|error| DbError::connection(&format!("cannot read the certificates to trust: {}", error)))
}

#[cfg(test)]
mod tests;
