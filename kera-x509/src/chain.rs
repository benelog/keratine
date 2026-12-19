//! Certification paths (RFC 5280, section 6, narrowed to what a TLS client needs): from a server's certificate
//! through the intermediates that it presents to a trust anchor.

use crate::certificate::DIGITAL_SIGNATURE;
use crate::{Certificate, X509Error};

/// Where Debian, Ubuntu and their kin keep the system's trust anchors.
pub const SYSTEM_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";

/// The most intermediates that a path may have between the leaf and the anchor.
pub const MAX_INTERMEDIATES: usize = 8;

/// The most certificates that a server may present, the leaf included.
pub const MAX_PRESENTED: usize = 16;

/// The most signatures that one search may check. Each candidate costs one, so a peer that sends many certificates
/// with the same names can't make the search take long.
const MAX_SIGNATURE_CHECKS: usize = 64;

/// The certificates that are trusted without a signature: a CA bundle, or one self-signed certificate.
///
/// An anchor is its subject name and its key. Its own dates, signature and path length are not checked, as RFC 5280
/// treats anchors, but one that says in basicConstraints that it is not a CA signs nothing.
#[derive(Clone, Debug, Default)]
pub struct TrustAnchors {
    anchors: Vec<Certificate>,
    skipped: usize,
}

impl TrustAnchors {
    pub fn new() -> TrustAnchors {
        TrustAnchors { anchors: Vec::new(), skipped: 0 }
    }

    /// Reads every `CERTIFICATE` block of a PEM text. A block that isn't a certificate that this crate can read is
    /// skipped and counted, since a system bundle may hold some; a text that isn't PEM is an error.
    pub fn from_pem(text: &str) -> Result<TrustAnchors, X509Error> {
        let mut anchors = TrustAnchors::new();
        for block in crate::pem::certificate_blocks(text)? {
            match Certificate::from_der(&block) {
                Ok(certificate) => anchors.anchors.push(certificate),
                Err(_) => anchors.skipped += 1,
            }
        }
        Ok(anchors)
    }

    /// Reads a PEM file, such as `SYSTEM_BUNDLE`.
    pub fn from_pem_file(path: &str) -> Result<TrustAnchors, X509Error> {
        match std::fs::read_to_string(path) {
            Ok(text) => TrustAnchors::from_pem(&text),
            Err(error) => Err(X509Error::Io(format!("cannot read {}: {}", path, error))),
        }
    }

    /// Reads the system's bundle, `SYSTEM_BUNDLE`.
    pub fn system() -> Result<TrustAnchors, X509Error> {
        TrustAnchors::from_pem_file(SYSTEM_BUNDLE)
    }

    pub fn add(&mut self, certificate: Certificate) {
        self.anchors.push(certificate);
    }

    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// How many blocks of the PEM text could not be read.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    pub fn certificates(&self) -> &[Certificate] {
        &self.anchors
    }
}

/// Checks a TLS server's certificates: `chain[0]` is the server's own, the rest are intermediates in any order.
///
/// The server's certificate has to name `host` (if one is given; see `Certificate::matches_host`), allow
/// digitalSignature if it has keyUsage, and allow serverAuth if it has extKeyUsage; then `verify_chain` has to pass.
pub fn verify_server(chain: &[Certificate], anchors: &TrustAnchors, host: Option<&str>, now: i64) -> Result<(), X509Error> {
    let leaf = match chain.first() {
        Some(leaf) => leaf,
        None => return Err(X509Error::NoCertificate),
    };
    if chain.len() > MAX_PRESENTED {
        return Err(X509Error::ChainTooLong);
    }
    if let Some(host) = host {
        if !leaf.matches_host(host) {
            return Err(X509Error::NameMismatch);
        }
    }
    if let Some(bits) = leaf.key_usage() {
        if bits & DIGITAL_SIGNATURE == 0 {
            return Err(X509Error::Usage);
        }
    }
    if !leaf.allows_server_auth() {
        return Err(X509Error::Usage);
    }
    verify_chain(leaf, &chain[1..], anchors, now)
}

/// Checks that a path leads from `leaf` through some of `intermediates` to one of `anchors`, at `now` (seconds since
/// the Unix epoch).
///
/// Along the path, each certificate's signature verifies with the next one's key, each certificate is within its
/// dates, has no critical extension that this crate doesn't know, and each intermediate is a CA (basicConstraints
/// with cA, and keyCertSign if it has keyUsage) whose pathLenConstraint allows the intermediates below it. Names are
/// compared as encoded bytes. A leaf that is itself one of the anchors, byte for byte, is trusted as it is.
///
/// The search tries every candidate whose subject is the issuer wanted, so a cross-signed intermediate or an extra
/// certificate does not stop it; on failure it reports the first reason that it met.
pub fn verify_chain(leaf: &Certificate, intermediates: &[Certificate], anchors: &TrustAnchors, now: i64) -> Result<(), X509Error> {
    if intermediates.len() >= MAX_PRESENTED {
        return Err(X509Error::ChainTooLong);
    }
    if anchors.anchors.iter().any(|anchor| anchor.der() == leaf.der()) {
        return within_dates(leaf, now);
    }
    within_dates(leaf, now)?;
    if leaf.has_unknown_critical_extension() {
        return Err(X509Error::UnknownCriticalExtension);
    }
    let mut search = Search { anchors, intermediates, now, checks: 0, used: vec![false; intermediates.len()], first_error: None };
    if search.from(leaf, 0) {
        return Ok(());
    }
    Err(search.first_error.unwrap_or(X509Error::UnknownIssuer))
}

fn within_dates(certificate: &Certificate, now: i64) -> Result<(), X509Error> {
    let (not_before, not_after) = certificate.validity();
    if now < not_before {
        return Err(X509Error::NotYetValid);
    }
    if now > not_after {
        return Err(X509Error::Expired);
    }
    Ok(())
}

struct Search<'a> {
    anchors: &'a TrustAnchors,
    intermediates: &'a [Certificate],
    now: i64,
    checks: usize,
    used: Vec<bool>,
    first_error: Option<X509Error>,
}

impl<'a> Search<'a> {
    fn note(&mut self, error: X509Error) {
        if self.first_error.is_none() {
            self.first_error = Some(error);
        }
    }

    /// Checks `child`'s signature with `issuer`'s key, counting the check.
    fn signed(&mut self, child: &Certificate, issuer: &Certificate) -> bool {
        if self.checks >= MAX_SIGNATURE_CHECKS {
            self.note(X509Error::ChainTooLong);
            return false;
        }
        self.checks += 1;
        match child.verify_signed_by(issuer.public_key()) {
            Ok(()) => true,
            Err(error) => {
                self.note(error);
                false
            }
        }
    }

    /// Whether a path leads from `current` to an anchor. `below` counts the intermediates between `current` and the
    /// leaf that aren't self-issued, which is what pathLenConstraint limits. The depth of the recursion is at most
    /// `MAX_INTERMEDIATES`.
    fn from(&mut self, current: &Certificate, below: usize) -> bool {
        let anchors = self.anchors;
        for anchor in anchors.anchors.iter() {
            if anchor.subject() != current.issuer() {
                continue;
            }
            if let Some(constraints) = anchor.basic_constraints() {
                if !constraints.is_ca {
                    self.note(X509Error::NotCa);
                    continue;
                }
            }
            if self.signed(current, anchor) {
                return true;
            }
        }
        if below >= MAX_INTERMEDIATES {
            self.note(X509Error::ChainTooLong);
            return false;
        }
        let intermediates = self.intermediates;
        for (index, candidate) in intermediates.iter().enumerate() {
            if self.used[index] || candidate.subject() != current.issuer() {
                continue;
            }
            if !candidate.is_ca() {
                self.note(X509Error::NotCa);
                continue;
            }
            if let Err(error) = within_dates(candidate, self.now) {
                self.note(error);
                continue;
            }
            if candidate.has_unknown_critical_extension() {
                self.note(X509Error::UnknownCriticalExtension);
                continue;
            }
            if let Some(constraints) = candidate.basic_constraints() {
                if let Some(limit) = constraints.path_length {
                    if (limit as usize) < below {
                        self.note(X509Error::PathLength);
                        continue;
                    }
                }
            }
            if !self.signed(current, candidate) {
                continue;
            }
            let self_issued = candidate.subject() == candidate.issuer();
            self.used[index] = true;
            if self.from(candidate, if self_issued { below } else { below + 1 }) {
                return true;
            }
            self.used[index] = false;
        }
        false
    }
}
