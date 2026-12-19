//! SHA-1, SHA-256, SHA-384 and SHA-512, HMAC with SHA-256 and SHA-384, HKDF (RFC 5869) with either, and PBKDF2 (RFC
//! 8018) with HMAC-SHA-256.
//!
//! The crate depends on nothing but std. SHA-1 is here for protocols that still name it, such as MySQL's
//! `mysql_native_password` and RSA-OAEP's default mask; it is broken for collision resistance, so new designs use SHA-256.
//! SHA-384 and HKDF are what TLS 1.3's key schedule needs, and PBKDF2 is what SCRAM-SHA-256 salts a password with.
//!
//! The hashes have no branch and no memory index that depends on the data, so HMAC and HKDF over a secret key run in
//! time that depends only on the lengths. That is how the code is written, and the disassembly of the hashes, HMAC
//! and HKDF shows conditional jumps only on loop counters, public indices and lengths; nothing proves it, and
//! `tools/constant-time.sh` lists what to read again after a compiler change.
//!
//! A hasher's state and block buffer, HMAC's pads and HKDF's intermediate blocks are wiped with `kera_wipe` when they
//! are dropped, since after an HMAC key's pad the state is as good as the key.

mod blocks;
mod hkdf;
mod hmac;
mod pbkdf2;
mod sha1;
mod sha256;
mod sha512;

pub use hkdf::{hkdf_sha256_expand, hkdf_sha256_extract, hkdf_sha384_expand, hkdf_sha384_extract, HkdfError};
pub use hmac::{hmac_sha256, hmac_sha384, HmacSha256, HmacSha384};
pub use pbkdf2::pbkdf2_hmac_sha256;
pub use sha1::Sha1;
pub use sha256::Sha256;
pub use sha512::{Sha384, Sha512};

/// The SHA-1 digest of `data`.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut hasher = Sha1::new();
    hasher.update(data);
    hasher.finish()
}

/// The SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finish()
}

/// The SHA-384 digest of `data`.
pub fn sha384(data: &[u8]) -> [u8; 48] {
    let mut hasher = Sha384::new();
    hasher.update(data);
    hasher.finish()
}

/// The SHA-512 digest of `data`.
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(data);
    hasher.finish()
}

/// Lowercase hexadecimal, two digits a byte.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    text
}

#[cfg(test)]
mod tests;
