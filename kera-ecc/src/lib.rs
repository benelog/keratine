//! X25519 key exchange (RFC 7748) and ECDSA signature verification on P-256 (FIPS 186-5), for TLS 1.3.
//!
//! X25519 handles a secret scalar, so it is written to run in constant time: a Montgomery ladder of the same field
//! operations at every step, field arithmetic modulo 2^255 - 19 in fixed 51-bit limbs with no branch on their
//! values, and swaps by masks. Constant time is a goal that is tested, not proved: Rattle proves memory safety, not
//! timing, and its optimizer could bring back a branch. The tests check the results; the absence of secret-dependent
//! branches was checked by reading the code and the disassembly of the inner functions, as `notes/decisions.md` says.
//!
//! ECDSA verification works only on public values, the key, the hash and the signature, so it branches freely.
//! It does not sign: a TLS client verifies the server's signature and has no need to make one.
//!
//! The crate depends on nothing but std and `kera_sha`.

mod der;
mod field25519;
mod montgomery;
mod p256;
mod x25519;

use std::fmt;

pub use p256::P256PublicKey;
pub use x25519::{x25519, x25519_public_key, x25519_shared_secret};

/// Why a key or a signature was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EccError {
    /// The bytes are not an uncompressed point on the curve.
    InvalidPublicKey,
    /// The signature is malformed, out of range, or does not verify.
    BadSignature,
    /// X25519 gave all zeros, which a peer's point of small order causes.
    WeakSharedSecret,
}

impl fmt::Display for EccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EccError::InvalidPublicKey => write!(f, "the public key is not a point on the curve"),
            EccError::BadSignature => write!(f, "the signature is malformed or does not verify"),
            EccError::WeakSharedSecret => write!(f, "the X25519 shared secret is all zeros"),
        }
    }
}

impl std::error::Error for EccError {}

#[cfg(test)]
mod tests;
