//! What a client trusts and offers.

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kera_x509::TrustAnchors;
use pki_types::{CertificateDer, SignatureVerificationAlgorithm, TrustAnchor};

use crate::CipherSuite;

/// How one connection is made: the server's name, the anchors that its certificate has to lead to, and the suites
/// offered.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    pub(crate) server_name: String,
    /// The anchors as webpki takes them, read once from the `TrustAnchors` given.
    pub(crate) roots: Arc<Vec<TrustAnchor<'static>>>,
    pub(crate) algorithms: Algorithms,
    pub(crate) verifies_chain: bool,
    pub(crate) verifies_host: bool,
    pub(crate) time: Option<i64>,
    pub(crate) cipher_suites: Vec<CipherSuite>,
    pub(crate) alpn_protocols: Vec<Vec<u8>>,
}

impl TlsConfig {
    /// A configuration that checks the server's chain against `anchors` and its certificate against `server_name`,
    /// a DNS name or an IP address. A DNS name is also sent as server_name (SNI).
    ///
    /// webpki does the checking, with kera_webpki_algs' signature algorithms; an anchor whose certificate webpki
    /// can't read is left out.
    pub fn new(server_name: &str, anchors: Arc<TrustAnchors>) -> TlsConfig {
        let mut roots = Vec::new();
        for certificate in anchors.certificates() {
            let der = CertificateDer::from(certificate.der());
            if let Ok(anchor) = webpki::anchor_from_trusted_cert(&der) {
                roots.push(anchor.to_owned());
            }
        }
        TlsConfig {
            server_name: server_name.to_string(),
            roots: Arc::new(roots),
            algorithms: Algorithms::keratine(),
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

    /// How many of the anchors given webpki read and checks chains against.
    pub fn trust_anchor_count(&self) -> usize {
        self.roots.len()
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

/// The signature algorithms that the server's chain and its CertificateVerify are checked with.
#[derive(Clone, Copy)]
pub(crate) struct Algorithms {
    /// Every algorithm that a certificate in the chain may be signed with.
    pub(crate) all: fn() -> Vec<&'static dyn SignatureVerificationAlgorithm>,
    /// The algorithm of a TLS 1.3 SignatureScheme, for CertificateVerify, if this client verifies that scheme there.
    pub(crate) for_scheme: fn(u16) -> Option<&'static dyn SignatureVerificationAlgorithm>,
}

impl Algorithms {
    /// kera_webpki_algs' algorithms, which tests may replace.
    pub(crate) fn keratine() -> Algorithms {
        Algorithms { all: kera_webpki_algs::all_verification_algs, for_scheme: keratine_for_scheme }
    }
}

impl fmt::Debug for Algorithms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Algorithms")
    }
}

/// The schemes that CertificateVerify may use (RFC 8446, 4.2.3): ECDSA with the curve and hash that the scheme names,
/// and RSASSA-PSS with an rsaEncryption key. PKCS #1 v1.5 is for certificates only.
pub(crate) fn keratine_for_scheme(scheme: u16) -> Option<&'static dyn SignatureVerificationAlgorithm> {
    match scheme {
        crate::handshake::ECDSA_SECP256R1_SHA256 => Some(kera_webpki_algs::ecdsa_p256_sha256()),
        crate::handshake::ECDSA_SECP384R1_SHA384 => Some(kera_webpki_algs::ecdsa_p384_sha384()),
        crate::handshake::RSA_PSS_RSAE_SHA256 => Some(kera_webpki_algs::rsa_pss_2048_8192_sha256_legacy_key()),
        crate::handshake::RSA_PSS_RSAE_SHA384 => Some(kera_webpki_algs::rsa_pss_2048_8192_sha384_legacy_key()),
        _ => None,
    }
}
