//! RSA public-key encryption with OAEP padding (RFC 8017), and the PEM and DER encodings of a public key.
//!
//! Only the public half is here: a client that encrypts a secret to a server's key needs nothing else.
//! The arithmetic is plain and not constant-time, which is safe for public-key operations, where every input but the
//! message is public, and the message is masked by OAEP's random seed before it reaches the arithmetic.

mod base64;
mod bigint;
mod der;
mod error;
mod oaep;

pub use base64::decode as decode_base64;
pub use bigint::BigUint;
pub use der::PublicKey;
pub use error::RsaError;
pub use oaep::{encrypt_oaep, encrypt_oaep_random, random_bytes, OaepHash};

#[cfg(test)]
mod tests;
