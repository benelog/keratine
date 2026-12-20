//! A TLS 1.3 client (RFC 8446) over any `Read + Write`, such as a `TcpStream`.
//!
//! ```ignore
//! let anchors = Arc::new(TrustAnchors::system()?);
//! let config = TlsConfig::new("www.example.com", anchors);
//! let mut tls = kera_tls::connect(TcpStream::connect("www.example.com:443")?, &config)?;
//! tls.write_all(b"GET / HTTP/1.1\r\nHost: www.example.com\r\nConnection: close\r\n\r\n")?;
//! ```
//!
//! What it does: a full handshake with an X25519 key share, or a P-256 one if the server asks for it by
//! HelloRetryRequest; the suites TLS_AES_128_GCM_SHA256, TLS_CHACHA20_POLY1305_SHA256 and TLS_AES_256_GCM_SHA384;
//! server authentication by ecdsa_secp256r1_sha256, ecdsa_secp384r1_sha384, rsa_pss_rsae_sha256 or
//! rsa_pss_rsae_sha384 over a certificate chain that rustls-webpki checks with `kera_webpki_algs`' signature
//! algorithms, which take RSA keys of 2048 bits or more; HelloRetryRequest with a cookie; middlebox
//! compatibility mode; ALPN (RFC 7301), when the configuration offers protocols; KeyUpdate; and alerts both ways.
//! NewSessionTicket is read and ignored. What it doesn't: TLS 1.2 and older, resumption and 0-RTT, client
//! certificates (a CertificateRequest gets an empty Certificate), other groups, and server-side TLS.
//!
//! Secrets are the X25519 and P-256 scalars, the key schedule's secrets and the traffic keys. X25519, P-256 ECDH and
//! the AEADs aim at constant time as `kera_ecc` and `kera_aead` describe, which is a goal that is tested, not proved;
//! SHA-2, HMAC and HKDF use wrapping arithmetic with no branch written on their data; Finished is compared in
//! constant time. What is not constant time: removing a record's padding takes time that depends on the padding's
//! length, as RFC 8446 (5.4) allows, and the certificate checks, which use public data only. Secrets are not wiped
//! from memory when they are dropped.
//!
//! The crate depends on std, the other `kera_*` crates and the Rust-dialect ports of rustls-webpki and
//! rustls-pki-types under `third_party/`. `TrustAnchors` reads a PEM bundle with pki-types' PEM reader and
//! webpki's `anchor_from_trusted_cert`, so webpki's is the only X.509 parser on the way.

mod anchors;
mod cipher;
mod codec;
mod config;
mod error;
mod handshake;
mod record;
mod schedule;
mod stream;

pub use anchors::{AnchorsError, TrustAnchors, SYSTEM_BUNDLE};
pub use cipher::CipherSuite;
pub use config::TlsConfig;
pub use error::{alert_name, TlsError};
pub use stream::{connect, TlsStream};

#[cfg(test)]
mod tests;
