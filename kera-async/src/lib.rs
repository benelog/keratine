//! What an `async fn` can wait for: a time, a TCP socket, and the addresses of a name.
//!
//! ```ignore
//! let reactor = Reactor::start()?;
//! let limit = Some(Limit::new("read_timeout", Duration::from_secs(30)));
//! let greeting = block_on(async {
//!     let addresses = reactor.look_up("db.internal", 5432, limit).await?;
//!     let stream = TcpStream::connect(&reactor, addresses[0], limit).await?;
//!     stream.write_all(b"hello", limit).await?;
//!     let mut buffer = [0u8; 1024];
//!     let count = stream.read(&mut buffer, limit).await?;
//!     Ok::<_, std::io::Error>(buffer[..count].to_vec())
//! })?;
//! ```
//!
//! Rattle has `async fn`, `Future` and `Waker`, and its std has nothing that wakes one.
//! A `Reactor` is one thread with an `epoll` set and the timers' queue, which wakes the `Waker` of whoever waits for a
//! socket or a time; it polls no future itself. Whoever has the future does, such as a server's worker or `block_on`.
//!
//! - **A future that is dropped leaves nothing behind.** Its waits and its timers go with it, and a question to the
//!   resolver that no thread has taken up yet.
//! - **A read that is dropped has read nothing,** and a `write_all` that is dropped may have written a part, so a stream
//!   on which one was dropped is of no use to a protocol.
//! - **A waker runs on the reactor's thread,** and holds every other wait up while it does: it hands its task on, and
//!   neither polls it there nor blocks.
//! - **A read that never has to wait gives its thread back all the same,** after 256 KiB, so a peer that sends faster than
//!   its bytes are read holds no server's worker; see `Budget`.
//! - **A time limit has a name,** such as the setting that it came from, and the error says it: `nothing came for 30 s
//!   (read_timeout)`.
//! - **A peer that takes a little at a time is not one that takes nothing,** though Linux tells a writer only of the room
//!   of a third of its buffer, so a write under a limit tries for itself meanwhile; see `Stall`.
//!
//! The proof says that all of this is memory safe. It doesn't say that a future that waits is woken: tests look for that.
//! `notes/decisions/async.md` ("What a future waits for: `kera-async` (#204)") in Keratine's repository says why it is
//! built this way.

#![targets("x86_64-linux")]

mod block_on;
mod budget;
mod limit;
mod names;
mod reactor;
mod stall;
mod system;
mod tcp;
mod timer;

#[cfg(test)]
mod tests;

pub use block_on::block_on;
pub use budget::Budget;
pub use limit::{ran_out, Elapsed, Limit};
pub use reactor::{Reactor, ReactorConfig, Waits};
pub use stall::Stall;
pub use tcp::{Interest, TcpStream, Wait};
pub use timer::Sleep;
