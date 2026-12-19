//! The DER encoding of an ECDSA signature: `SEQUENCE { r INTEGER, s INTEGER }` (RFC 3279, 2.2.3).
//!
//! The reader is strict, since a signature that two parsers read two ways is a malleability bug: lengths in their
//! shortest form, integers positive and minimal, and no byte left over.

use crate::EccError;

/// Reads a tag and a short-form length, the only form that a P-256 signature, at most 72 bytes, can have in DER.
fn item(bytes: &[u8], tag: u8) -> Result<(&[u8], &[u8]), EccError> {
    if bytes.len() < 2 || bytes[0] != tag || bytes[1] >= 0x80 {
        return Err(EccError::BadSignature);
    }
    let length = bytes[1] as usize;
    let rest = &bytes[2..];
    if length > rest.len() {
        return Err(EccError::BadSignature);
    }
    Ok((&rest[..length], &rest[length..]))
}

/// A positive, minimally encoded INTEGER below 2^256, as 32 big-endian bytes.
fn integer(contents: &[u8]) -> Result<[u8; 32], EccError> {
    let first = match contents.first() {
        Some(&first) => first,
        None => return Err(EccError::BadSignature),
    };
    if first & 0x80 != 0 {
        return Err(EccError::BadSignature);
    }
    let mut digits = contents;
    if first == 0 && contents.len() > 1 {
        if contents[1] & 0x80 == 0 {
            return Err(EccError::BadSignature);
        }
        digits = &contents[1..];
    }
    if digits.len() > 32 {
        return Err(EccError::BadSignature);
    }
    let mut out = [0u8; 32];
    out[32 - digits.len()..].copy_from_slice(digits);
    Ok(out)
}

/// The signature's r and s, as 32 big-endian bytes each.
pub(crate) fn parse_signature(der: &[u8]) -> Result<([u8; 32], [u8; 32]), EccError> {
    let (sequence, rest) = item(der, 0x30)?;
    if !rest.is_empty() {
        return Err(EccError::BadSignature);
    }
    let (r, rest) = item(sequence, 0x02)?;
    let (s, rest) = item(rest, 0x02)?;
    if !rest.is_empty() {
        return Err(EccError::BadSignature);
    }
    Ok((integer(r)?, integer(s)?))
}
