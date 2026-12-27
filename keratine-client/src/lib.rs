//! An HTTP/1.1 client over TCP, and over TLS 1.3 with `kera-tls` for `https`, which speaks HTTP/2 with `kera-h2` to a
//! server that chooses it by ALPN.
//!
//! ```ignore
//! let client = Client::with_system_anchors()?;
//! let response = client.get("https://www.google.com/")?;
//! let created = client.send(&Request::post("http://127.0.0.1:8080/todos")?.header("Content-Type", "application/json").text("{}"))?;
//! ```
//!
//! A connection whose response leaves it open goes back to a pool, and the next request to the same origin takes it;
//! `ClientConfig::max_idle_per_origin` and `idle_timeout` bound the pool, and 0 turns it off. Over TLS, the client
//! offers `h2` and then `http/1.1` by ALPN; a server that chooses `h2` gets one connection for its origin, which the
//! requests of every thread share as streams. `ClientConfig::http2 = false` offers `http/1.1` alone.
//! A response's head is parsed by `parse_response_head`, and its body framed by `keratine::wire`'s `Inbox`, which are
//! plain Rattle with contracts that the build proves, since a response comes from the network: the same proofs that
//! keep the server's request parser from being read two ways keep a response from being read two ways.
//!
//! `Client::send_streaming` returns once the head has come, with a `StreamingResponse` whose body is an `io::Read` that
//! reads it as it comes, past `max_body_bytes`.
//!
//! `Client::upload` sends a `RequestBody`, which a closure, a reader or a `BodySource` makes as it is sent, in place of one
//! that is in memory. With `Expect: 100-continue` a request's body waits until the server says that it wants it.
//!
//! A body is read by its `Content-Length`, as chunks, or until the connection closes. Over TLS, an end without
//! close_notify is not a clean end, so a body that only the end frames is reported as `ClientError::BodyCut` then,
//! as is any body that ends before its length or its last chunk.
//!
//! The crate is separate from `keratine-core`, so that a server doesn't take TLS with it.

#![targets("x86_64-linux")]

mod body;
mod client;
mod connection;
mod error;
mod h2;
mod response_head;
mod streaming;
mod upload;
mod url;

pub use body::{BodySource, RequestBody, SourceError};
pub use client::{Client, ClientConfig, Request, Response};
pub use error::{ClientError, Phase};
pub use response_head::{framing, parse_response_head, Framing, HeadError, ResponseHead};
pub use streaming::StreamingResponse;
pub use url::Url;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod tests_async;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod upload_tests;
#[cfg(test)]
mod continue_tests;
#[cfg(test)]
mod trust_tests;
#[cfg(test)]
mod stall_tests;
