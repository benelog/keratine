//! What the tests and the live checks of a driver with two halves share.
//!
//! - `Half` opens a `Db`, which is a `Database` or an `AsyncDatabase` behind one set of calls that block, so a check that is
//!   written once runs over either. The futures are run by `block_on`, one inside the other where a transaction's work runs
//!   statements, which holds the thread: fine for a check, and wrong in a handler.
//! - `drop_at` drops a future at the wait of one's choice.
//! - `certificate` has one for `localhost`, for a server that a test runs itself.

#![targets("x86_64-linux")]

mod both;
pub mod certificate;
mod dropped;

pub use both::{Conn, Db, Half, One};
pub use dropped::drop_at;
