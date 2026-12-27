//! Keratine: a web framework written in Rattle.
//!
//! A handler is a function from a `&Request` to a `Result<Response, HttpError>`, registered as a closure or a function
//! name. Nothing is scanned or looked up by name at run time: what runs is what the code registers.
//!
//! ```ignore
//! let mut app = App::new();
//! app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
//! app.start(8080)?.join();
//! ```
//!
//! A program that runs under a container's runtime, Kubernetes or systemd stops on SIGTERM instead of `join`ing:
//! `Shutdown::subscribe()` first in `main`, then `server.stop_on(shutdown)`.
//!
//! A handler that waits for another service can be an `async fn`, which `App::get_async` registers and which holds no thread
//! while it waits.
//!
//! A panic in Rattle aborts the whole process, since nothing unwinds. So every method that can fail on a request's
//! input returns a `Result` instead of panicking, and a handler passes failures on with `?`.

#![targets("x86_64-linux")]

mod app;
mod body;
mod date;
mod error;
mod event;
mod guard;
mod h2;
mod halfway;
/// A request's head, parsed with proved contracts; `keratine-client` reuses its field parsing for responses.
pub mod head;
mod headers;
mod later;
mod method;
mod observe;
mod percent;
mod pieces;
mod poll;
mod request;
mod response;
mod router;
mod routes;
mod secure;
mod server;
mod shutdown;
mod state;
mod status;
mod stream;
mod unsent;
mod upload;
mod url;
/// The bytes of HTTP/1.1 with no IO, framed with proved contracts; `keratine-client` reads responses with it.
pub mod wire;

pub use app::{App, BeforeResult, Draining, HandlerResult};
pub use body::Body;
pub use error::HttpError;
pub use event::{event_stream, Event, EventSender};
pub use guard::guarded;
pub use headers::Headers;
pub use kera_json::{json_fields, FromJson, Json, JsonError, ToJson};
pub use kera_multipart::{FileHead, Form, FormPiece, FormReader, Part};
pub use later::{guarded_async, with_async, Answering, GuardedAsync, WithAsync};
pub use method::Method;
pub use observe::{Outcome, Refused, RequestObserver};
pub use request::Request;
pub use response::{Cookie, Response, SameSite};
pub use routes::Routes;
pub use secure::{Secure, SecureConnection};
pub use server::{Listen, Server, ServerConfig, Stopped};
pub use shutdown::Shutdown;
pub use state::with;
pub use status::Status;
pub use stream::{body_channel, BodyReceiver, BodySender, BodySource, BodyWaker, Piece, SendError};
pub use percent::{percent_decode, percent_encode};
pub use upload::{BodySink, Taken, Upload};
pub use url::parse_query;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod before_body_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod h2_tests;
#[cfg(test)]
mod late_tests;
#[cfg(test)]
mod later_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod unrouted_tests;
#[cfg(test)]
mod upload_tests;
