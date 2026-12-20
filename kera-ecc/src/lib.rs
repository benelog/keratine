//! X25519 key exchange (RFC 7748), ECDH on P-256 (SEC 1), ECDSA signature verification on P-256 and P-384
//! (FIPS 186-5), and ECDSA signing on P-256 with SHA-256 and the nonces of RFC 6979, for TLS 1.3.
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
//! P-384.
//!
//! ECDSA signing on P-256 handles the private scalar and the nonce, so it is written as ECDH is, on the same field
//! arithmetic and ladder, with arithmetic modulo the group's order in the same style (`p256_sign.rs`). Its private key
//! is read from PKCS #8 or SEC 1 DER (`der.rs`), is wiped when it is dropped, and gives its public key.
//!
//! The crate depends on nothing but std, `kera_sha` and `kera_wipe`.

mod der;
mod ecdsa;
mod field25519;
mod montgomery;
mod p256;
mod p256_ecdh;
mod p256_sign;
mod p384;
mod x25519;

use std::fmt;

pub use p256::P256PublicKey;
pub use p256_ecdh::{p256_public_key, p256_secret_is_valid, p256_shared_secret};
pub use p256_sign::{P256PrivateKey, P256Signature};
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
    /// A private key's DER is not PKCS #8 or SEC 1 as their RFCs give it, or the public key in it doesn't match its
    /// scalar.
    InvalidPrivateKey,
    /// A private key is for another algorithm or curve than ECDSA on P-256.
    UnsupportedKey,
}

impl fmt::Display for EccError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EccError::InvalidPublicKey => write!(f, "the public key is not a point on the curve"),
            EccError::BadSignature => write!(f, "the signature is malformed or does not verify"),
            EccError::WeakSharedSecret => write!(f, "the X25519 shared secret is all zeros"),
            EccError::InvalidSecretKey => write!(f, "the P-256 secret scalar is out of range"),
            EccError::InvalidPrivateKey => write!(f, "the private key is not a well-formed PKCS #8 or SEC 1 P-256 key"),
            EccError::UnsupportedKey => write!(f, "the private key is not an ECDSA key on P-256"),
        }
    }
}

impl std::error::Error for EccError {}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_p384;
#[cfg(test)]
mod tests_sign;
