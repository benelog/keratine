//! What can go wrong with a request.

use std::fmt;

use kera_h2::H2Error;
use kera_tls::{AnchorsError, TlsError};

/// The part of an exchange whose time ran out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Connecting, and the TLS handshake for `https`.
    Connect,
    /// Sending the request.
    Write,
    /// Waiting for the response's head.
    Head,
    /// Reading the response's body.
    Body,
}

impl Phase {
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Connect => "connecting",
            Phase::Write => "sending the request",
            Phase::Head => "waiting for the response's head",
            Phase::Body => "reading the response's body",
        }
    }
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The URL isn't an absolute `http` or `https` URL that this client can use.
    Url(String),
    /// The request has a method, a header or a body that can't be sent as it is.
    Request(String),
    /// The source of a `RequestBody` failed, or gave more or fewer bytes than were said. The request wasn't sent whole, and
    /// the server can tell.
    RequestBody(String),
    /// The host's name didn't resolve, or no address took the connection.
    Connect(String),
    /// An `https` request was made by a client that has no trust anchors.
    NoTrustAnchors,
    /// The file of the certificates to trust, or the system's bundle, can't be read or has none as it is now. No connection
    /// was made.
    CaFile(AnchorsError),
    /// The TLS handshake failed.
    Tls(TlsError),
    /// The time for a part of the exchange ran out.
    TimedOut(Phase),
    /// Reading or writing failed, or the connection ended before the response's head was whole.
    Io(String),
    /// The response's head was refused: it breaks HTTP/1.1's grammar, could be read two ways, or uses what this
    /// client doesn't read.
    BadResponse(&'static str),
    /// The connection ended before the body that the response's framing gives: `received` bytes of it came, of
    /// `expected` if `Content-Length` gave a length. Over TLS, this includes a body that runs until the connection
    /// closes when the server closed it without close_notify, since such a body could have been cut by anyone on the
    /// path.
    BodyCut { received: usize, expected: Option<usize> },
    /// The head or the body is longer than the client's limit.
    TooLarge(&'static str),
    /// The HTTP/2 connection or the request's stream failed: the server broke the protocol, reset the stream, or went
    /// away. A malformed HTTP/2 response is `BadResponse`, as an HTTP/1.1 one is.
    Http2(H2Error),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Url(reason) => write!(f, "bad URL: {}", reason),
            ClientError::Request(reason) => write!(f, "bad request: {}", reason),
            ClientError::RequestBody(reason) => write!(f, "the request's body failed: {}", reason),
            ClientError::Connect(reason) => write!(f, "cannot connect: {}", reason),
            ClientError::NoTrustAnchors => write!(f, "an https request needs trust anchors, which this client has none of"),
            ClientError::CaFile(error) => write!(f, "cannot read the certificates to trust: {}", error),
            ClientError::Tls(error) => write!(f, "{}", error),
            ClientError::TimedOut(phase) => write!(f, "timed out {}", phase.name()),
            ClientError::Io(reason) => write!(f, "{}", reason),
            ClientError::BadResponse(reason) => write!(f, "bad response: {}", reason),
            ClientError::BodyCut { received, expected: Some(expected) } => {
                write!(f, "the body was cut short: {} of {} bytes came", received, expected)
            }
            ClientError::BodyCut { received, expected: None } => {
                write!(f, "the body was cut short: the connection ended after {} bytes of it", received)
            }
            ClientError::TooLarge(what) => write!(f, "the response's {} is longer than the limit", what),
            ClientError::Http2(error) => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for ClientError {}
