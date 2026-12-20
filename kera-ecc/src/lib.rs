//! X25519 key exchange (RFC 7748), ECDH on P-256 (SEC 1) and ECDSA signature verification on P-256 and P-384
//! (FIPS 186-5), for TLS 1.3.
//!
//! X25519 handles a secret scalar, so it is written to run in constant time: a Montgomery ladder of the same field
//! operations at every step, field arithmetic modulo 2^255 - 19 in fixed 51-bit limbs with no branch on their
//! values, and swaps by masks. Constant time is a goal that is tested, not proved: Rattle proves memory safety, not
//! timing, and its optimizer could bring back a branch. The tests check the results; the absence of secret-dependent
//! branches was checked by reading the code and the disassembly of the inner functions, as
//! `notes/decisions/crypto.md` says.
//!
//! ECDH on P-256 handles a secret scalar too, and is written the same way, with field arithmetic whose reductions
//! are picked by masks, complete addition formulas, and a ladder with swaps by masks (`p256_ecdh.rs`).
//!
//! ECDSA verification works only on public values, the key, the hash and the signature, so it branches freely.
//! One implementation over a field of `L` 64-bit limbs serves both curves (`ecdsa.rs`): four limbs for P-256, six for
//! P-384. It does not sign: a TLS client verifies the server's signature and has no need to make one.
//!
//! The crate depends on nothing but std and `kera_sha`.

mod der;
mod ecdsa;
mod field25519;
mod montgomery;
mod p256;
mod p256_ecdh;
mod p384;
mod x25519;

use std::fmt;

pub use p256::P256PublicKey;
pub use p256_ecdh::{p256_public_key, p256_shared_secret};
pub use p384::P384PublicKey;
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
    /// A P-256 secret scalar is zero or not below the group's order.
    InvalidSecretKey,
}

impl fmt::Display for EccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EccError::InvalidPublicKey => write!(f, "the public key is not a point on the curve"),
            EccError::BadSignature => write!(f, "the signature is malformed or does not verify"),
            EccError::WeakSharedSecret => write!(f, "the X25519 shared secret is all zeros"),
            EccError::InvalidSecretKey => write!(f, "the P-256 secret scalar is out of range"),
        }
    }
}

impl std::error::Error for EccError {}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_p384;
