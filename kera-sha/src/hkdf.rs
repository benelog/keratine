//! HKDF (RFC 5869) over HMAC-SHA-256 and HMAC-SHA-384, as TLS 1.3's key schedule uses it.

use std::fmt;

use crate::{HmacSha256, HmacSha384};

/// HKDF-Expand was asked for more than 255 blocks of output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HkdfError;

impl fmt::Display for HkdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HKDF-Expand can't give more than 255 times the hash's length")
    }
}

impl std::error::Error for HkdfError {}

/// HKDF-Extract with SHA-256: the pseudorandom key `HMAC(salt, ikm)`. An empty salt stands for 32 zero bytes,
/// which HMAC treats the same way.
pub fn hkdf_sha256_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new(salt);
    mac.update(ikm);
    mac.finish()
}

/// HKDF-Expand with SHA-256: `length` bytes of output keying material from `prk` and `info`.
pub fn hkdf_sha256_expand(prk: &[u8], info: &[u8], length: usize) -> Result<Vec<u8>, HkdfError> {
    if length > 255 * 32 {
        return Err(HkdfError);
    }
    let mut out = Vec::with_capacity(length + 32);
    let mut previous: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while out.len() < length {
        let mut mac = HmacSha256::new(prk);
        mac.update(&previous);
        mac.update(info);
        mac.update(&[counter]);
        let mut block = mac.finish();
        out.extend_from_slice(&block);
        kera_wipe::wipe(&mut previous);
        previous = block.to_vec();
        kera_wipe::wipe(&mut block);
        counter = counter.wrapping_add(1);
    }
    kera_wipe::wipe(&mut previous);
    out.truncate(length);
    Ok(out)
}

/// HKDF-Extract with SHA-384. An empty salt stands for 48 zero bytes.
pub fn hkdf_sha384_extract(salt: &[u8], ikm: &[u8]) -> [u8; 48] {
    let mut mac = HmacSha384::new(salt);
    mac.update(ikm);
    mac.finish()
}

/// HKDF-Expand with SHA-384: `length` bytes of output keying material from `prk` and `info`.
pub fn hkdf_sha384_expand(prk: &[u8], info: &[u8], length: usize) -> Result<Vec<u8>, HkdfError> {
    if length > 255 * 48 {
        return Err(HkdfError);
    }
    let mut out = Vec::with_capacity(length + 48);
    let mut previous: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while out.len() < length {
        let mut mac = HmacSha384::new(prk);
        mac.update(&previous);
        mac.update(info);
        mac.update(&[counter]);
        let mut block = mac.finish();
        out.extend_from_slice(&block);
        kera_wipe::wipe(&mut previous);
        previous = block.to_vec();
        kera_wipe::wipe(&mut block);
        counter = counter.wrapping_add(1);
    }
    kera_wipe::wipe(&mut previous);
    out.truncate(length);
    Ok(out)
}
