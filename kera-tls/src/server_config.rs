//! What a server presents and accepts: its certificate chain and key, and the suites, groups and application
//! protocols that it chooses from.

use std::fmt;

use kera_ecc::{EccError, P256PrivateKey};
use pki_types::pem::{self, PemObject};
use pki_types::{CertificateDer, PrivateKeyDer};
use webpki::EndEntityCert;
use zeroize::Zeroize;

use crate::handshake::{SECP256R1, X25519};
use crate::CipherSuite;

/// A group for the key exchange (RFC 8446, 4.2.7) that the server can take a share in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamedGroup {
    /// x25519, 0x001d.
    X25519,
    /// secp256r1, which is P-256, 0x0017.
    Secp256r1,
}

impl NamedGroup {
    pub fn code(self) -> u16 {
        match self {
            NamedGroup::X25519 => X25519,
            NamedGroup::Secp256r1 => SECP256R1,
        }
    }

    /// The name that RFC 8446 gives it.
    pub fn name(self) -> &'static str {
        match self {
            NamedGroup::X25519 => "x25519",
            NamedGroup::Secp256r1 => "secp256r1",
        }
    }
}

/// Why a server's configuration couldn't be made. Nothing in it holds a byte of the private key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConfigError {
    /// The PEM text of the chain isn't PEM, as pki-types' reader says.
    Pem(String),
    /// The PEM text of the key isn't PEM; what is wrong isn't said, since the text is the key's.
    KeyPem,
    /// The chain has no certificate.
    NoCertificate,
    /// The PEM text holds no private key.
    NoPrivateKey,
    /// The key isn't a P-256 key, or its DER is malformed, as `kera_ecc` says.
    Key(EccError),
    /// webpki can't read the first certificate of the chain, or its key usage doesn't allow signatures.
    Certificate(webpki::Error),
    /// The first certificate's public key isn't the key's.
    KeyMismatch,
    /// The chain is longer than a Certificate message holds.
    ChainTooLong,
    /// An application protocol's name is empty or longer than 255 bytes, or the names don't fit in the extension.
    AlpnProtocol,
}

impl fmt::Display for ServerConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerConfigError::Pem(message) => write!(f, "the certificate chain is not PEM: {}", message),
            ServerConfigError::KeyPem => write!(f, "the private key is not PEM"),
            ServerConfigError::NoCertificate => write!(f, "the certificate chain is empty"),
            ServerConfigError::NoPrivateKey => write!(f, "no private key was found in the PEM text"),
            ServerConfigError::Key(error) => write!(f, "the private key: {}", error),
            ServerConfigError::Certificate(error) => write!(f, "the server's certificate: {}", error),
            ServerConfigError::KeyMismatch => write!(f, "the private key is not the key of the chain's first certificate"),
            ServerConfigError::ChainTooLong => write!(f, "the certificate chain is too long for a TLS Certificate message"),
            ServerConfigError::AlpnProtocol => write!(f, "an ALPN protocol name is empty or longer than 255 bytes"),
        }
    }
}

impl std::error::Error for ServerConfigError {}

/// The most bytes that a Certificate message's list may hold, the certificates and their lengths: a three-byte length
/// bounds it.
const MAX_CERTIFICATE_LIST: usize = 0xff_ffff;

/// How a server's connections are made: the chain that it presents, its key, which signs CertificateVerify, and the
/// suites, groups and application protocols that it chooses from, in its order.
///
/// It is checked when it is made: the chain has a certificate, webpki can read the first, the key is that
/// certificate's, and the certificate's key usage, if it has one, allows signatures. The key is wiped when the configuration is dropped and never printed: `Debug` shows its public key.
/// Connections share one configuration through an `Arc`.
#[derive(Debug)]
pub struct ServerConfig {
    pub(crate) chain: Vec<CertificateDer<'static>>,
    pub(crate) key: P256PrivateKey,
    pub(crate) cipher_suites: Vec<CipherSuite>,
    pub(crate) groups: Vec<NamedGroup>,
    pub(crate) alpn_protocols: Vec<Vec<u8>>,
}

impl ServerConfig {
    /// A configuration that presents `chain`, the server's own certificate first, and signs with `key`, which has
    /// to be the first certificate's key.
    ///
    /// It chooses the suites AES-128-GCM, ChaCha20-Poly1305 and AES-256-GCM, the groups X25519 and secp256r1, in
    /// those orders, and no application protocol.
    pub fn new(chain: Vec<CertificateDer<'static>>, key: P256PrivateKey) -> Result<ServerConfig, ServerConfigError> {
        let leaf = match chain.first() {
            Some(leaf) => leaf,
            None => return Err(ServerConfigError::NoCertificate),
        };
        let mut list_length: usize = 0;
        for certificate in &chain {
            list_length = list_length.saturating_add(certificate.as_ref().len()).saturating_add(5);
            if certificate.as_ref().len() > MAX_CERTIFICATE_LIST {
                return Err(ServerConfigError::ChainTooLong);
            }
        }
        if list_length > MAX_CERTIFICATE_LIST {
            return Err(ServerConfigError::ChainTooLong);
        }
        let parsed = EndEntityCert::try_from(leaf).map_err(ServerConfigError::Certificate)?;
        // The key is the leaf's if webpki verifies its signature with the leaf's public key: that compares the key
        // and its curve with the certificate's as a client will.
        let probe = b"kera-tls: is this the key of the certificate?";
        let signature = key.sign_sha256(probe).to_der();
        match parsed.verify_signature(kera_webpki_algs::ecdsa_p256_sha256(), probe, &signature) {
            Ok(()) => {}
            // A key usage without digitalSignature forbids the signature, which a client refuses (RFC 8446, 4.4.2.2).
            Err(error @ webpki::Error::KeyUsageMissingDigitalSignature) => return Err(ServerConfigError::Certificate(error)),
            Err(_) => return Err(ServerConfigError::KeyMismatch),
        }
        Ok(ServerConfig {
            chain,
            key,
            cipher_suites: vec![CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256, CipherSuite::Aes256GcmSha384],
            groups: vec![NamedGroup::X25519, NamedGroup::Secp256r1],
            alpn_protocols: Vec::new(),
        })
    }

    /// Reads the chain, every `CERTIFICATE` block of `chain_pem` with the server's own first, and the key, the
    /// first private key in `key_pem`, which may be PKCS #8 (`PRIVATE KEY`) or SEC 1 (`EC PRIVATE KEY`), as
    /// `openssl genpkey` and `openssl ecparam -genkey` write them. The DER of the key is wiped once it is read.
    pub fn from_pem(chain_pem: &[u8], key_pem: &[u8]) -> Result<ServerConfig, ServerConfigError> {
        let mut chain = Vec::new();
        for block in CertificateDer::pem_slice_iter(chain_pem) {
            chain.push(block.map_err(|error| ServerConfigError::Pem(format!("{}", error)))?);
        }
        let mut der = match PrivateKeyDer::from_pem_slice(key_pem) {
            Ok(der) => der,
            Err(pem::Error::NoItemsFound) => return Err(ServerConfigError::NoPrivateKey),
            Err(_) => return Err(ServerConfigError::KeyPem),
        };
        let key = match &der {
            PrivateKeyDer::Pkcs8(key) => P256PrivateKey::from_pkcs8_der(key.secret_pkcs8_der()),
            PrivateKeyDer::Sec1(key) => P256PrivateKey::from_sec1_der(key.secret_sec1_der()),
            _ => Err(EccError::UnsupportedKey),
        };
        der.zeroize();
        ServerConfig::new(chain, key.map_err(ServerConfigError::Key)?)
    }

    /// The suites chosen from, in the server's order: the first that the client offers is taken. An empty list
    /// keeps the default.
    pub fn cipher_suites(mut self, suites: &[CipherSuite]) -> ServerConfig {
        if !suites.is_empty() {
            self.cipher_suites = suites.to_vec();
        }
        self
    }

    /// The groups whose shares are taken, in the server's order: the first of them that the client sent a share in
    /// is taken, and if it sent none, a HelloRetryRequest asks for the first of them that it supports. An empty list
    /// keeps the default.
    pub fn key_exchange_groups(mut self, groups: &[NamedGroup]) -> ServerConfig {
        if !groups.is_empty() {
            self.groups = groups.to_vec();
        }
        self
    }

    /// The application protocols chosen from by ALPN (RFC 7301), in the server's order, such as `b"h2"` and
    /// `b"http/1.1"`: the first of them that the client offers is chosen, and a client that offers some but none of
    /// these gets no_application_protocol. A client that offers none gets none. A name has 1 to 255 bytes.
    pub fn alpn_protocols(mut self, protocols: &[&[u8]]) -> Result<ServerConfig, ServerConfigError> {
        let total: usize = protocols.iter().map(|protocol| protocol.len() + 1).sum();
        if protocols.iter().any(|protocol| protocol.is_empty() || protocol.len() > 255) || total > 0xff00 {
            return Err(ServerConfigError::AlpnProtocol);
        }
        self.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        Ok(self)
    }

    /// The certificates presented, the server's own first.
    pub fn certificate_chain(&self) -> &[CertificateDer<'static>] {
        &self.chain
    }
}
