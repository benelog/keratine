//! The certificates that a client trusts: a CA bundle in PEM, or certificates added one by one.

use std::fmt;

use pki_types::pem::PemObject;
use pki_types::{CertificateDer, TrustAnchor};

/// Where Debian, Ubuntu and their kin keep the system's trust anchors.
pub const SYSTEM_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";

/// The certificates that a server's chain may lead to, as webpki takes them: each one's subject, key and name
/// constraints.
///
/// The PEM text is read with rustls-pki-types' reader and each certificate with `webpki::anchor_from_trusted_cert`,
/// so no other X.509 parser is on the way. An anchor's own dates and signature are not checked, as RFC 5280 treats
/// anchors.
#[derive(Clone, Debug, Default)]
pub struct TrustAnchors {
    anchors: Vec<TrustAnchor<'static>>,
    skipped: usize,
}

impl TrustAnchors {
    pub fn new() -> TrustAnchors {
        TrustAnchors { anchors: Vec::new(), skipped: 0 }
    }

    /// Reads every `CERTIFICATE` block of a PEM text; other blocks, and text between blocks, are passed over.
    /// A block that webpki can't read as a certificate is skipped and counted, since a system bundle may hold some;
    /// a text that isn't PEM, such as a block with no end line or a body that isn't base64, is an error.
    pub fn from_pem(text: &str) -> Result<TrustAnchors, AnchorsError> {
        let mut anchors = TrustAnchors::new();
        for block in CertificateDer::pem_slice_iter(text.as_bytes()) {
            let der = block.map_err(|error| AnchorsError::Pem(format!("{}", error)))?;
            if anchors.add(&der).is_err() {
                anchors.skipped += 1;
            }
        }
        Ok(anchors)
    }

    /// Reads a PEM file, such as `SYSTEM_BUNDLE`.
    pub fn from_pem_file(path: &str) -> Result<TrustAnchors, AnchorsError> {
        match std::fs::read_to_string(path) {
            Ok(text) => TrustAnchors::from_pem(&text),
            Err(error) => Err(AnchorsError::Io(format!("cannot read {}: {}", path, error))),
        }
    }

    /// Reads the system's bundle, `SYSTEM_BUNDLE`.
    pub fn system() -> Result<TrustAnchors, AnchorsError> {
        TrustAnchors::from_pem_file(SYSTEM_BUNDLE)
    }

    /// Trusts a certificate given in DER, if webpki can read it.
    pub fn add(&mut self, certificate: &CertificateDer<'_>) -> Result<(), AnchorsError> {
        match webpki::anchor_from_trusted_cert(certificate) {
            Ok(anchor) => {
                self.anchors.push(anchor.to_owned());
                Ok(())
            }
            Err(error) => Err(AnchorsError::Certificate(error)),
        }
    }

    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// How many blocks of the PEM text webpki could not read as a certificate.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    pub(crate) fn as_slice(&self) -> &[TrustAnchor<'static>] {
        &self.anchors
    }
}

/// Why trust anchors could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorsError {
    /// A file could not be read.
    Io(String),
    /// The text is not PEM; the message says where it breaks, and a `CaFile`'s names the file.
    Pem(String),
    /// webpki can't read the certificate given to `TrustAnchors::add`.
    Certificate(webpki::Error),
    /// The file of a `CaFile`, which this names, has no certificate that webpki can read.
    Empty(String),
}

impl fmt::Display for AnchorsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnchorsError::Io(message) => write!(f, "{}", message),
            AnchorsError::Pem(message) => write!(f, "not a PEM text: {}", message),
            AnchorsError::Certificate(error) => write!(f, "not a certificate to trust: {}", error),
            AnchorsError::Empty(path) => write!(f, "no certificate in {}", path),
        }
    }
}

impl std::error::Error for AnchorsError {}
