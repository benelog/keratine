//! X.509 certificates for TLS server authentication (RFC 5280, RFC 6125): DER parsing, signatures, chains to trust
//! anchors from a PEM bundle, validity dates and host names.
//!
//! What a certificate says is read into `Certificate`: names as their encoded bytes, validity as Unix seconds,
//! the subject's key (RSA, P-256 or P-384), basicConstraints, keyUsage, extKeyUsage, and subjectAltName's dNSNames
//! and iPAddresses. Signatures by RSA PKCS #1 v1.5 and RSASSA-PSS with SHA-256 or SHA-384, and ECDSA P-256 or P-384
//! with SHA-256 or SHA-384, are checked; any other algorithm is refused when a signature by it is checked, and so are
//! keys of other kinds, such as P-521 or Ed25519.
//!
//! `verify_server` checks what a TLS server presents: the host name, the leaf's usage, and a path through the
//! intermediates to one of the `TrustAnchors`. There is no revocation (CRL, OCSP), no policy processing and no name
//! constraints: a certificate that marks nameConstraints critical, as RFC 5280 requires, is refused.
//!
//! Certificates come from the network, so every parse returns a `Result`, lengths are bounded
//! (`MAX_CERTIFICATE_LENGTH`, `MAX_PRESENTED`), the parser doesn't recurse, and the path search recurses at most
//! `MAX_INTERMEDIATES` deep and checks a bounded number of signatures. Everything here is public data, so nothing
//! needs constant time.
//!
//! The crate depends on nothing but std, `kera_sha`, `kera_rsa` and `kera_ecc`.
//!
//! `kera_tls` no longer checks chains with it: rustls-webpki does, and `kera_tls` takes only `TrustAnchors` from
//! here, to read a PEM bundle. `notes/decisions/tls.md` ("rustls-webpki in place of kera-x509") says why the crate
//! is to go.

mod certificate;
mod chain;
mod der;
mod host;
mod pem;
mod time;

use std::fmt;

pub use certificate::{
    verify_signature, BasicConstraints, Certificate, PublicKey, SignatureAlgorithm, DIGITAL_SIGNATURE, KEY_CERT_SIGN,
    MAX_CERTIFICATE_LENGTH,
};
pub use chain::{verify_chain, verify_server, TrustAnchors, MAX_INTERMEDIATES, MAX_PRESENTED, SYSTEM_BUNDLE};
pub use pem::MAX_PEM_LENGTH;

/// Why a certificate or a chain was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum X509Error {
    /// The DER or the PEM is not what X.509 allows; the text says what.
    Malformed(&'static str),
    /// A certificate or a PEM text is longer than this crate reads.
    TooLarge,
    /// A signature uses an algorithm that this crate doesn't verify.
    UnsupportedAlgorithm,
    /// An issuer's key is of a kind that this crate doesn't use, such as P-521 or Ed25519.
    UnsupportedKey,
    /// A signature does not verify, or its algorithm doesn't fit the issuer's key.
    BadSignature,
    /// A certificate's notAfter has passed.
    Expired,
    /// A certificate's notBefore has not come yet.
    NotYetValid,
    /// A certificate that signs another isn't a CA.
    NotCa,
    /// An intermediate's pathLenConstraint allows fewer intermediates below it.
    PathLength,
    /// A certificate has a critical extension that this crate doesn't read.
    UnknownCriticalExtension,
    /// No path leads to a trust anchor.
    UnknownIssuer,
    /// The server's certificate doesn't name the host.
    NameMismatch,
    /// The server's certificate isn't for TLS server authentication by its keyUsage or extKeyUsage.
    Usage,
    /// The chain is empty.
    NoCertificate,
    /// The chain has more certificates, or the search more candidates, than this crate checks.
    ChainTooLong,
    /// A file could not be read.
    Io(String),
}

impl fmt::Display for X509Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            X509Error::Malformed(what) => write!(f, "malformed certificate: {}", what),
            X509Error::TooLarge => write!(f, "the certificate or PEM text is too large"),
            X509Error::UnsupportedAlgorithm => write!(f, "a certificate is signed with an unsupported algorithm"),
            X509Error::UnsupportedKey => write!(f, "an issuer's key is of an unsupported kind"),
            X509Error::BadSignature => write!(f, "a certificate's signature does not verify"),
            X509Error::Expired => write!(f, "a certificate has expired"),
            X509Error::NotYetValid => write!(f, "a certificate is not yet valid"),
            X509Error::NotCa => write!(f, "a certificate that signs another is not a CA"),
            X509Error::PathLength => write!(f, "a CA's path length constraint is exceeded"),
            X509Error::UnknownCriticalExtension => write!(f, "a certificate has an unknown critical extension"),
            X509Error::UnknownIssuer => write!(f, "no path leads to a trusted certificate"),
            X509Error::NameMismatch => write!(f, "the certificate does not name the host"),
            X509Error::Usage => write!(f, "the certificate is not for TLS server authentication"),
            X509Error::NoCertificate => write!(f, "no certificate was presented"),
            X509Error::ChainTooLong => write!(f, "the chain is longer than this client checks"),
            X509Error::Io(message) => write!(f, "{}", message),
        }
    }
}

impl std::error::Error for X509Error {}

#[cfg(test)]
mod tests;
