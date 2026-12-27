//! A TLS 1.3 client (RFC 8446) over any `Read + Write`, such as a `TcpStream`, and a TLS 1.3 server.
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
//! `TlsStream::handshake_times` says how long the handshake's parts took. NewSessionTicket is read and ignored, for
//! the reasons that `notes/decisions/tls.md` gives (#48). What it doesn't: TLS 1.2 and older, resumption and 0-RTT,
//! client certificates (a CertificateRequest gets an empty Certificate), and other groups.
//!
//! `ClientConnection` is the client with no stream: it is fed the bytes that arrive and gives the bytes to send, for a
//! caller that waits for its socket in its own way, such as a future. `connect` runs it over a stream that blocks.
//!
//! The server (`ServerConfig`, `ServerConnection`, `accept`) presents a certificate chain with a P-256 key, which
//! signs CertificateVerify with ecdsa_secp256r1_sha256, and chooses a suite, an X25519 or P-256 share (asking for one
//! by HelloRetryRequest if the client sent none that it takes) and an ALPN protocol in its own order.
//! `ServerConnection` is a state machine that is fed the bytes that arrive and gives the bytes to send, with no IO of
//! its own; `accept` runs it over a stream that blocks. It does no resumption, 0-RTT, client certificates or TLS 1.2.
//!
//! Secrets are the X25519 and P-256 scalars, the key schedule's secrets and the traffic keys. X25519, P-256 ECDH and
//! the AEADs aim at constant time as `kera_ecc` and `kera_aead` describe, which is a goal that is tested, not proved;
//! SHA-2, HMAC and HKDF use wrapping arithmetic with no branch written on their data; Finished is compared in
//! constant time. What is not constant time: removing a record's padding takes time that depends on the padding's
//! length, as RFC 8446 (5.4) allows, and the certificate checks, which use public data only. Secrets are wiped from
//! memory when they are dropped, also in the middle of a handshake, within the limits that
//! `notes/decisions/crypto.md` gives.
//!
//! The crate depends on std, the other `kera_*` crates and the Rust-dialect ports of rustls-webpki and
//! rustls-pki-types under `third_party/`. `TrustAnchors` reads a PEM bundle with pki-types' PEM reader and
//! webpki's `anchor_from_trusted_cert`, so webpki's is the only X.509 parser on the way. `CaFile` gives those of a file as it
//! is now, for a program that connects for months, and reads it again only once it has changed.

mod anchors;
mod ca_file;
mod cipher;
mod client;
mod client_hello;
mod codec;
mod config;
mod error;
mod handshake;
mod record;
mod schedule;
mod server;
mod server_config;
mod server_stream;
mod stream;
mod times;

pub use anchors::{AnchorsError, TrustAnchors, SYSTEM_BUNDLE};
pub use ca_file::CaFile;
pub use cipher::CipherSuite;
pub use client::ClientConnection;
pub use config::TlsConfig;
pub use error::{alert_name, TlsError};
pub use server::ServerConnection;
pub use server_config::{NamedGroup, ServerConfig, ServerConfigError};
pub use server_stream::{accept, ServerStream};
pub use stream::{connect, TlsStream};
pub use times::HandshakeTimes;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ca_file;
#[cfg(test)]
mod tests_client;
#[cfg(test)]
mod tests_server;
