//! What a client trusts and offers.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kera_x509::TrustAnchors;

use crate::CipherSuite;

/// How one connection is made: the server's name, the anchors that its certificate has to lead to, and the suites
/// offered.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    pub(crate) server_name: String,
    pub(crate) anchors: Arc<TrustAnchors>,
    pub(crate) verifies_chain: bool,
    pub(crate) verifies_host: bool,
    pub(crate) time: Option<i64>,
    pub(crate) cipher_suites: Vec<CipherSuite>,
    pub(crate) alpn_protocols: Vec<Vec<u8>>,
}

impl TlsConfig {
    /// A configuration that checks the server's chain against `anchors` and its certificate against `server_name`,
    /// a DNS name or an IP address. A DNS name is also sent as server_name (SNI).
    pub fn new(server_name: &str, anchors: Arc<TrustAnchors>) -> TlsConfig {
        TlsConfig {
            server_name: server_name.to_string(),
            anchors,
            verifies_chain: true,
            verifies_host: true,
            time: None,
            cipher_suites: vec![CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256, CipherSuite::Aes256GcmSha384],
            alpn_protocols: Vec::new(),
        }
    }

    /// Whether the server's certificate has to name `server_name`; on by default. Turning it off still checks the
    /// chain, so it suits a private CA whose server certificates name no host, as MySQL's generated ones don't.
    pub fn verify_host_name(mut self, verifies: bool) -> TlsConfig {
        self.verifies_host = verifies;
        self
    }

    /// Checks nothing about the server's certificate but that it signed the handshake: anyone on the path can then
    /// read and change the connection. For tests only.
    pub fn insecure_skip_verification(mut self) -> TlsConfig {
        self.verifies_chain = false;
        self.verifies_host = false;
        self
    }

    /// Checks certificates' dates against this time, in seconds since the Unix epoch, in place of the system clock.
    pub fn time(mut self, unix_seconds: i64) -> TlsConfig {
        self.time = Some(unix_seconds);
        self
    }

    /// The suites offered, in order of preference. The default is AES-128-GCM, which RFC 8446 makes mandatory and
    /// which kera-aead seals at least as fast as ChaCha20-Poly1305, then ChaCha20-Poly1305 and AES-256-GCM. An empty
    /// list keeps the default.
    pub fn cipher_suites(mut self, suites: &[CipherSuite]) -> TlsConfig {
        if !suites.is_empty() {
            self.cipher_suites = suites.to_vec();
        }
        self
    }

    /// The application protocols offered by ALPN (RFC 7301), in order of preference, such as `b"h2"` and
    /// `b"http/1.1"`; `TlsStream::alpn_protocol` gives the one the server chose, if it chose one. None is offered by
    /// default. A name has 1 to 255 bytes, and the handshake fails with an internal_error before anything is sent if
    /// one hasn't.
    pub fn alpn_protocols(mut self, protocols: &[&[u8]]) -> TlsConfig {
        self.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        self
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub(crate) fn now(&self) -> i64 {
        match self.time {
            Some(time) => time,
            None => match SystemTime::now().duration_since(UNIX_EPOCH) {
                Ok(elapsed) => elapsed.as_secs() as i64,
                Err(_) => 0,
            },
        }
    }
}
