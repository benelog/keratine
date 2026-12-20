//! RSA public-key encryption with OAEP padding and signature verification with PSS and PKCS #1 v1.5 (RFC 8017), and
//! the PEM and DER encodings of a public key.
//!
//! Only the public half is here: a client that encrypts a secret to a server's key, or checks a server's signature,
//! needs nothing else. The arithmetic is plain and not constant-time, which is safe for public-key operations, where
//! every input but the message is public, and the message is masked by OAEP's random seed before it reaches the
//! arithmetic. A signature and its message are public too.

mod base64;
mod bigint;
mod der;
mod error;
mod oaep;
mod signature;

pub use base64::{decode as decode_base64, encode as encode_base64};
pub use bigint::BigUint;
pub use der::PublicKey;
pub use error::RsaError;
pub use oaep::{encrypt_oaep, encrypt_oaep_random, random_bytes, OaepHash};
pub use signature::{verify_pkcs1v15, verify_pss, SignatureHash};

#[cfg(test)]
mod reduction_tests;
#[cfg(test)]
mod tests;
