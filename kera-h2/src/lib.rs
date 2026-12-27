//! HTTP/2 (RFC 9113) for a client and a server, without I/O: the connection preface, frames, the states of the
//! streams, flow control both ways, and HPACK by `kera_hpack`. `Connection` is a client's side and `ServerConnection`
//! a server's.
//!
//! ```ignore
//! let mut h2 = Connection::new(Config::default());
//! socket.write_all(&h2.take_output())?;                    // the preface and the first SETTINGS
//! let id = h2.open_stream(&fields, true)?;                 // fields start with :method, :scheme, :authority, :path
//! socket.write_all(&h2.take_output())?;
//! loop {
//!     let count = socket.read(&mut buffer)?;
//!     h2.receive(&buffer[..count])?;
//!     socket.write_all(&h2.take_output())?;                // acknowledgements and WINDOW_UPDATEs
//!     let progress = h2.poll(id)?;                         // the head, data that came, whether it ended, trailers
//!     ...
//! }
//! ```
//!
//! The caller owns the socket and the threads: `Connection` takes the bytes that came and gives the bytes to send,
//! so one connection can carry the streams of several threads behind a lock, as `keratine-client` does.
//!
//! What a peer sends is first split into frames and read by `frame.rt`, which is plain Rattle with contracts that the
//! build proves: the header's fields, the length against `SETTINGS_MAX_FRAME_SIZE`, padding, and the payloads whose
//! layout is fixed. Each frame that names a stream then meets `streams.rt`, plain Rattle with proved contracts too:
//! the stream states of 5.1, which say what each frame does to its stream and which error refuses it, and the
//! flow-control windows of 5.2 and 6.9, which never pass 2^31 - 1, never let DATA out beyond the peer's window, and
//! refuse DATA beyond this side's. What a client sends a server is held to `rules.rt` and `request.rt`, plain Rattle
//! with contracts too: the preface, a stream's states as a server sees them, the windows' bounds, the settings'
//! ranges, and a request's head. The rest is dialect code, proved memory safe, and checked by its tests: the
//! connections that act on those verdicts, the fields of messages (8.2, 8.3), and limits against the floods that
//! HTTP/2 implementations have met.

#![targets("x86_64-linux")]

mod connection;
pub mod frame;
mod message;
mod streams;
pub mod request;
pub mod rules;
mod server;
pub mod write;

use std::fmt;

pub use connection::{Config, Connection, Head, Progress};
pub use kera_hpack::Field;
pub use message::is_connection_specific;
pub use request::RequestHead;
pub use server::{BodyPart, Event, HeadCheck, Room, ServerConfig, ServerConnection, Shortfall, WaitingResponse};

/// What a client sends first on a connection that speaks HTTP/2 (3.4), before its SETTINGS.
pub const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The ALPN name of HTTP/2 over TLS.
pub const ALPN: &[u8] = b"h2";

/// The largest window that flow control allows (6.9.1), and the largest stream identifier.
pub const MAX_WINDOW: u32 = 0x7fff_ffff;

/// The frame size that every peer accepts until its SETTINGS say more (6.5.2).
pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16384;

/// The window that every stream and the connection start with (6.9.2).
pub const DEFAULT_WINDOW: u32 = 65535;

/// The settings' identifiers (6.5.2).
pub const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
pub const SETTINGS_ENABLE_PUSH: u16 = 0x2;
pub const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
pub const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// An error code of RST_STREAM and GOAWAY (7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorCode(pub u32);

impl ErrorCode {
    pub const NO_ERROR: ErrorCode = ErrorCode(0x0);
    pub const PROTOCOL_ERROR: ErrorCode = ErrorCode(0x1);
    pub const INTERNAL_ERROR: ErrorCode = ErrorCode(0x2);
    pub const FLOW_CONTROL_ERROR: ErrorCode = ErrorCode(0x3);
    pub const SETTINGS_TIMEOUT: ErrorCode = ErrorCode(0x4);
    pub const STREAM_CLOSED: ErrorCode = ErrorCode(0x5);
    pub const FRAME_SIZE_ERROR: ErrorCode = ErrorCode(0x6);
    pub const REFUSED_STREAM: ErrorCode = ErrorCode(0x7);
    pub const CANCEL: ErrorCode = ErrorCode(0x8);
    pub const COMPRESSION_ERROR: ErrorCode = ErrorCode(0x9);
    pub const CONNECT_ERROR: ErrorCode = ErrorCode(0xa);
    pub const ENHANCE_YOUR_CALM: ErrorCode = ErrorCode(0xb);
    pub const INADEQUATE_SECURITY: ErrorCode = ErrorCode(0xc);
    pub const HTTP_1_1_REQUIRED: ErrorCode = ErrorCode(0xd);

    /// The code's name, or `UNKNOWN` for one that RFC 9113 doesn't define, which is read as `INTERNAL_ERROR` (7).
    pub fn name(&self) -> &'static str {
        match self.0 {
            0x0 => "NO_ERROR",
            0x1 => "PROTOCOL_ERROR",
            0x2 => "INTERNAL_ERROR",
            0x3 => "FLOW_CONTROL_ERROR",
            0x4 => "SETTINGS_TIMEOUT",
            0x5 => "STREAM_CLOSED",
            0x6 => "FRAME_SIZE_ERROR",
            0x7 => "REFUSED_STREAM",
            0x8 => "CANCEL",
            0x9 => "COMPRESSION_ERROR",
            0xa => "CONNECT_ERROR",
            0xb => "ENHANCE_YOUR_CALM",
            0xc => "INADEQUATE_SECURITY",
            0xd => "HTTP_1_1_REQUIRED",
            _ => "UNKNOWN",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:#x})", self.name(), self.0)
    }
}

/// Why a connection or a stream failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H2Error {
    /// The peer broke the protocol, and this side ended the connection with GOAWAY and this code.
    Connection(ErrorCode, &'static str),
    /// The peer ended the connection with GOAWAY and this code, and had acted on no stream above `last_stream`.
    GoAway { code: ErrorCode, last_stream: u32 },
    /// The peer reset the stream with this code.
    Reset(ErrorCode),
    /// The stream's response is malformed (8.1.1), and this side reset the stream with `PROTOCOL_ERROR`.
    Malformed(&'static str),
    /// The peer didn't act on the stream: it reset it with `REFUSED_STREAM`, or went away below it. The request can
    /// be sent again on another connection, whatever its method (8.7).
    Refused,
    /// This side reset the stream with this code, as it does when the stream breaks flow control.
    ResetHere(ErrorCode, &'static str),
    /// The connection takes no new stream: it failed, either side went away, or it has as many streams open as the
    /// peer allows.
    Closed,
    /// The request can't be sent as it is, such as one whose header list is longer than the peer's limit.
    Request(&'static str),
    /// No stream of this identifier is open.
    UnknownStream,
}

impl H2Error {
    /// Whether the request can be sent again on another connection with no risk that the peer acted on it twice.
    pub fn is_retryable(&self) -> bool {
        match self {
            H2Error::Refused => true,
            H2Error::Closed => true,
            _ => false,
        }
    }
}

impl fmt::Display for H2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            H2Error::Connection(code, reason) => write!(f, "HTTP/2 connection error {}: {}", code, reason),
            H2Error::GoAway { code, last_stream } => {
                write!(f, "the peer ended the HTTP/2 connection with {} after stream {}", code, last_stream)
            }
            H2Error::Reset(code) => write!(f, "the peer reset the HTTP/2 stream with {}", code),
            H2Error::Malformed(reason) => write!(f, "malformed HTTP/2 response: {}", reason),
            H2Error::Refused => write!(f, "the peer refused the HTTP/2 stream before acting on it"),
            H2Error::ResetHere(code, reason) => write!(f, "the HTTP/2 stream was reset with {}: {}", code, reason),
            H2Error::Closed => write!(f, "the HTTP/2 connection takes no new stream"),
            H2Error::Request(reason) => write!(f, "the request can't be sent over HTTP/2: {}", reason),
            H2Error::UnknownStream => write!(f, "no such HTTP/2 stream"),
        }
    }
}

impl std::error::Error for H2Error {}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod server_tests;
