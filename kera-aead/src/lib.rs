//! AES-128-GCM, AES-256-GCM (NIST SP 800-38D) and ChaCha20-Poly1305 (RFC 8439): the AEAD ciphers of TLS 1.3.
//!
//! Each cipher has a key type with `seal`, which gives the ciphertext followed by a 16-byte tag, and `open`, which
//! checks the tag before it decrypts and gives no plaintext if the tag is wrong. Nonces are 12 bytes, and the caller
//! must never use one twice under a key; TLS 1.3 builds them from a sequence number.
//!
//! These ciphers handle secrets, so they are written to run in constant time: no branch and no memory index depends
//! on a key, a plaintext or a tag. AES is bitsliced, its S-box a circuit of logic gates on whole words, GHASH
//! multiplies with integer multiplications whose carries never reach the bits that are kept, Poly1305 works in fixed
//! limbs and picks its last reduction by a mask, and tags are compared by OR-ing the XOR of every byte. Constant time is a goal that is tested, not proved: Rattle proves memory safety, not
//! timing, and its optimizer could bring back a branch. The tests check the results; the absence of secret-dependent
//! branches was checked by reading the code and the disassembly of the inner functions, as
//! `notes/decisions/crypto.md` says, and `tools/constant-time.sh` lists what to read again after a compiler change.
//!
//! A key's expanded form, GHASH's key and Poly1305's one-time key are wiped with `kera_wipe` when they are dropped.
//!
//! The crate depends on nothing but std and `kera_wipe`.

mod aes;
mod bitsliced;
mod chacha20;
mod chacha20poly1305;
mod gcm;
mod poly1305;

use std::fmt;

pub use chacha20poly1305::ChaCha20Poly1305;
pub use gcm::{Aes128Gcm, Aes256Gcm};

/// The length of every tag, in bytes.
pub const TAG_LENGTH: usize = 16;

/// The length of every nonce, in bytes.
pub const NONCE_LENGTH: usize = 12;

/// Why a message could not be sealed or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AeadError {
    /// The tag does not match: the message, its associated data or its nonce was changed, or the key is wrong.
    Forged,
    /// The message is longer than one nonce may cover.
    TooLong,
    /// The key has the wrong length for the cipher.
    KeyLength,
}

impl fmt::Display for AeadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AeadError::Forged => write!(f, "the message failed authentication"),
            AeadError::TooLong => write!(f, "the message is too long for one nonce"),
            AeadError::KeyLength => write!(f, "the key has the wrong length for the cipher"),
        }
    }
}

impl std::error::Error for AeadError {}

/// Whether two byte strings are equal, in time that depends only on their lengths.
pub fn equal_in_constant_time(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut difference = 0u8;
    for i in 0..a.len() {
        difference |= a[i] ^ b[i];
    }
    difference == 0
}

#[cfg(test)]
mod tests;
