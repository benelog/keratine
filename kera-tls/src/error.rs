//! Errors, and the alerts (RFC 8446, 6) that report them to the peer.

use std::fmt;

use webpki::Error as CertificateError;

pub const CLOSE_NOTIFY: u8 = 0;
pub const UNEXPECTED_MESSAGE: u8 = 10;
pub const BAD_RECORD_MAC: u8 = 20;
pub const RECORD_OVERFLOW: u8 = 22;
pub const HANDSHAKE_FAILURE: u8 = 40;
pub const BAD_CERTIFICATE: u8 = 42;
pub const UNSUPPORTED_CERTIFICATE: u8 = 43;
pub const CERTIFICATE_EXPIRED: u8 = 45;
pub const CERTIFICATE_UNKNOWN: u8 = 46;
pub const ILLEGAL_PARAMETER: u8 = 47;
pub const UNKNOWN_CA: u8 = 48;
pub const DECODE_ERROR: u8 = 50;
pub const DECRYPT_ERROR: u8 = 51;
pub const PROTOCOL_VERSION: u8 = 70;
pub const INTERNAL_ERROR: u8 = 80;
pub const USER_CANCELED: u8 = 90;
pub const MISSING_EXTENSION: u8 = 109;
pub const UNSUPPORTED_EXTENSION: u8 = 110;
pub const NO_APPLICATION_PROTOCOL: u8 = 120;

/// Why a connection failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    /// Reading from or writing to the underlying stream failed, or it ended early.
    Io(String),
    /// The peer sent this fatal alert. One that came before the keys, or in the clear after them, may be anyone's.
    AlertReceived(u8),
    /// The peer broke the protocol, or offered nothing that this side supports; this side sent `alert`.
    Protocol { alert: u8, reason: &'static str },
    /// webpki refused the server's certificate; the client sent the alert that `alert()` gives.
    Certificate(CertificateError),
    /// The connection was already closed, or failed before.
    Closed,
    /// A `ClientConnection` or a `ServerConnection` was given data to send before its handshake was over; nothing was
    /// sent.
    Handshaking,
}

impl TlsError {
    pub(crate) fn protocol(alert: u8, reason: &'static str) -> TlsError {
        TlsError::Protocol { alert, reason }
    }

    pub(crate) fn decode(reason: &'static str) -> TlsError {
        TlsError::Protocol { alert: DECODE_ERROR, reason }
    }

    pub(crate) fn internal(reason: &'static str) -> TlsError {
        TlsError::Protocol { alert: INTERNAL_ERROR, reason }
    }

    /// The alert that this side sends for the error, if it sends one.
    pub fn alert(&self) -> Option<u8> {
        match self {
            TlsError::Io(_) | TlsError::AlertReceived(_) | TlsError::Closed | TlsError::Handshaking => None,
            TlsError::Protocol { alert, .. } => Some(*alert),
            TlsError::Certificate(error) => Some(certificate_alert(error)),
        }
    }
}

/// The alert for a certificate that webpki refused: what kera-tls sent when kera-x509 checked chains, for the same
/// reasons, and bad_certificate for the rest, which includes broken signatures, constraints and DER.
fn certificate_alert(error: &CertificateError) -> u8 {
    match error {
        CertificateError::CertExpired { .. } | CertificateError::CertNotValidYet { .. } => CERTIFICATE_EXPIRED,
        CertificateError::UnknownIssuer => UNKNOWN_CA,
        CertificateError::UnsupportedSignatureAlgorithm(_)
        | CertificateError::UnsupportedSignatureAlgorithmForPublicKey(_)
        | CertificateError::UnsupportedCertVersion => UNSUPPORTED_CERTIFICATE,
        CertificateError::CertNotValidForName(_)
        | CertificateError::RequiredEkuNotFound(_)
        | CertificateError::CaUsedAsEndEntity => CERTIFICATE_UNKNOWN,
        _ => BAD_CERTIFICATE,
    }
}

/// An alert's name, for messages.
pub fn alert_name(alert: u8) -> &'static str {
    match alert {
        CLOSE_NOTIFY => "close_notify",
        UNEXPECTED_MESSAGE => "unexpected_message",
        BAD_RECORD_MAC => "bad_record_mac",
        RECORD_OVERFLOW => "record_overflow",
        HANDSHAKE_FAILURE => "handshake_failure",
        BAD_CERTIFICATE => "bad_certificate",
        UNSUPPORTED_CERTIFICATE => "unsupported_certificate",
        CERTIFICATE_EXPIRED => "certificate_expired",
        CERTIFICATE_UNKNOWN => "certificate_unknown",
        ILLEGAL_PARAMETER => "illegal_parameter",
        UNKNOWN_CA => "unknown_ca",
        DECODE_ERROR => "decode_error",
        DECRYPT_ERROR => "decrypt_error",
        PROTOCOL_VERSION => "protocol_version",
        INTERNAL_ERROR => "internal_error",
        USER_CANCELED => "user_canceled",
        MISSING_EXTENSION => "missing_extension",
        UNSUPPORTED_EXTENSION => "unsupported_extension",
        NO_APPLICATION_PROTOCOL => "no_application_protocol",
        _ => "an alert",
    }
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlsError::Io(message) => write!(f, "TLS transport: {}", message),
            TlsError::AlertReceived(alert) => write!(f, "the TLS peer sent {} ({})", alert_name(*alert), alert),
            TlsError::Protocol { alert, reason } => write!(f, "TLS: {} (sent {})", reason, alert_name(*alert)),
            TlsError::Certificate(error) => write!(f, "TLS: the server's certificate: {}", error),
            TlsError::Closed => write!(f, "the TLS connection is closed"),
            TlsError::Handshaking => write!(f, "the TLS handshake is not over"),
        }
    }
}

impl std::error::Error for TlsError {}
