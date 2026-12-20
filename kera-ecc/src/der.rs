//! DER: the encoding of an ECDSA signature, `SEQUENCE { r INTEGER, s INTEGER }` (RFC 3279, 2.2.3), read and
//! written, and the two forms of a P-256 private key, PKCS #8 (RFC 5958) and SEC 1's `ECPrivateKey` (RFC 5915), read.
//!
//! The signature's reader is strict, since a signature that two parsers read two ways is a malleability bug: lengths
//! in their shortest form, integers positive and minimal, and no byte left over.
//!
//! The key's readers are strict too, and branch only on tags, lengths and object identifiers, which say nothing of the
//! scalar; its 32 bytes are copied out whole and never looked at here.

use crate::EccError;

/// Reads a tag and a short-form length, the only form that a P-256 or P-384 signature can have in DER: the contents of a
/// P-384 signature's SEQUENCE are at most 2 + 49 + 2 + 49 = 102 bytes, below the 128 that would need the long form,
/// and DER forbids the long form for a shorter length.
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

/// A positive, minimally encoded INTEGER below 2^(8·size), as `size` big-endian bytes.
fn integer(contents: &[u8], size: usize) -> Result<Vec<u8>, EccError> {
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
    if digits.len() > size {
        return Err(EccError::BadSignature);
    }
    let mut out = vec![0u8; size];
    out[size - digits.len()..].copy_from_slice(digits);
    Ok(out)
}

/// The signature's r and s, as `size` big-endian bytes each: 32 for P-256, 48 for P-384.
pub(crate) fn parse_signature(der: &[u8], size: usize) -> Result<(Vec<u8>, Vec<u8>), EccError> {
    let (sequence, rest) = item(der, 0x30)?;
    if !rest.is_empty() {
        return Err(EccError::BadSignature);
    }
    let (r, rest) = item(sequence, 0x02)?;
    let (s, rest) = item(rest, 0x02)?;
    if !rest.is_empty() {
        return Err(EccError::BadSignature);
    }
    Ok((integer(r, size)?, integer(s, size)?))
}

/// The DER of a signature (r, s), each 32 big-endian bytes: each INTEGER with its leading zero bytes dropped, and one
/// zero byte put back in front of a top bit that is set, so that the number reads as positive. The contents are at most
/// 2 + 33 + 2 + 33 = 70 bytes, so every length is in the short form.
pub(crate) fn encode_signature(r: &[u8; 32], s: &[u8; 32]) -> Vec<u8> {
    let r = minimal_integer(r);
    let s = minimal_integer(s);
    let mut out = Vec::with_capacity(72);
    out.push(0x30);
    out.push((r.len() + s.len()) as u8);
    out.extend_from_slice(&r);
    out.extend_from_slice(&s);
    out
}

/// An INTEGER's tag, length and contents for a non-negative number in big-endian bytes.
fn minimal_integer(number: &[u8]) -> Vec<u8> {
    let mut start = 0;
    while start + 1 < number.len() && number[start] == 0 {
        start += 1;
    }
    let digits = &number[start..];
    let pad = digits[0] & 0x80 != 0;
    let length = digits.len() + pad as usize;
    let mut out = Vec::with_capacity(2 + length);
    out.push(0x02);
    out.push(length as u8);
    if pad {
        out.push(0);
    }
    out.extend_from_slice(digits);
    out
}

/// Why a private key's DER was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyRefusal {
    /// It is not DER of the form that RFC 5958 or RFC 5915 gives.
    Malformed,
    /// It is well formed, for another algorithm or curve than ECDSA on P-256.
    Unsupported,
}

/// id-ecPublicKey, 1.2.840.10045.2.1 (RFC 5480, 2.1.1), with its tag and length.
const EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// secp256r1, 1.2.840.10045.3.1.7 (RFC 5480, 2.1.1.1), with its tag and length.
const SECP256R1: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// Reads one element of tag `tag`: its contents and what follows it. A length takes the short form below 128 and the
/// long form of one or two bytes above, each the shortest that holds it, as DER requires; a key on P-256 is never
/// longer than a few hundred bytes.
fn element(bytes: &[u8], tag: u8) -> Result<(&[u8], &[u8]), KeyRefusal> {
    if bytes.len() < 2 || bytes[0] != tag {
        return Err(KeyRefusal::Malformed);
    }
    let (length, rest) = match bytes[1] {
        short @ 0..=0x7f => (short as usize, &bytes[2..]),
        0x81 if bytes.len() >= 3 && bytes[2] >= 0x80 => (bytes[2] as usize, &bytes[3..]),
        0x82 if bytes.len() >= 4 && bytes[2] != 0 => ((bytes[2] as usize) << 8 | bytes[3] as usize, &bytes[4..]),
        _ => return Err(KeyRefusal::Malformed),
    };
    if length > rest.len() {
        return Err(KeyRefusal::Malformed);
    }
    Ok((&rest[..length], &rest[length..]))
}

/// Reads an element of tag `tag` if the bytes start with one, and leaves them as they are if not.
fn optional(bytes: &[u8], tag: u8) -> Result<(Option<&[u8]>, &[u8]), KeyRefusal> {
    if bytes.first() == Some(&tag) {
        let (contents, rest) = element(bytes, tag)?;
        Ok((Some(contents), rest))
    } else {
        Ok((None, bytes))
    }
}

/// A P-256 private key's scalar, as the 32 big-endian bytes that its DER holds, and the uncompressed SEC 1 point of
/// its public key if the DER gives one, for the caller to compare with the key that the scalar makes.
pub(crate) struct KeyParts<'a> {
    pub(crate) scalar: [u8; 32],
    pub(crate) public: Option<&'a [u8]>,
}

impl Drop for KeyParts<'_> {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.scalar);
    }
}

/// Reads a PKCS #8 `PrivateKeyInfo` (RFC 5958, 2), the `PRIVATE KEY` of PEM:
///
/// ```text
/// SEQUENCE { version INTEGER (0 or 1),
///            privateKeyAlgorithm SEQUENCE { id-ecPublicKey, secp256r1 },
///            privateKey OCTET STRING (an ECPrivateKey),
///            attributes [0] IMPLICIT OPTIONAL,
///            publicKey [1] IMPLICIT BIT STRING OPTIONAL (version 1 only) }
/// ```
///
/// A key whose algorithm is not id-ecPublicKey, or whose curve is not named as secp256r1, is `Unsupported`.
pub(crate) fn parse_pkcs8(der: &[u8]) -> Result<KeyParts<'_>, KeyRefusal> {
    let (info, rest) = element(der, 0x30)?;
    if !rest.is_empty() {
        return Err(KeyRefusal::Malformed);
    }
    let (version, rest) = element(info, 0x02)?;
    if version.len() != 1 || version[0] > 1 {
        return Err(KeyRefusal::Malformed);
    }
    let version_two = version[0] == 1;
    // The algorithm's identifier, then its parameters: Ed25519 has none, RSA a NULL, and an EC key its curve.
    let (algorithm, rest) = element(rest, 0x30)?;
    let (_, parameters) = element(algorithm, 0x06)?;
    let identifier = &algorithm[..algorithm.len() - parameters.len()];
    if identifier != EC_PUBLIC_KEY || parameters != SECP256R1 {
        return Err(KeyRefusal::Unsupported);
    }
    let (private_key, rest) = element(rest, 0x04)?;
    let (_attributes, rest) = optional(rest, 0xa0)?;
    let (public_key, rest) = optional(rest, 0x81)?;
    if !rest.is_empty() || (public_key.is_some() && !version_two) {
        return Err(KeyRefusal::Malformed);
    }
    let mut parts = parse_ec_private_key(private_key, false)?;
    if let Some(bits) = public_key {
        let point = bit_string_point(bits)?;
        match parts.public {
            Some(inner) if inner != point => return Err(KeyRefusal::Malformed),
            _ => parts.public = Some(point),
        }
    }
    Ok(parts)
}

/// Reads a SEC 1 `ECPrivateKey` (RFC 5915, 3), the `EC PRIVATE KEY` of PEM, standing alone; its curve has to be named,
/// since nothing else says which it is.
pub(crate) fn parse_sec1(der: &[u8]) -> Result<KeyParts<'_>, KeyRefusal> {
    parse_ec_private_key(der, true)
}

/// Reads an `ECPrivateKey`:
///
/// ```text
/// SEQUENCE { version INTEGER (1),
///            privateKey OCTET STRING (32 bytes for P-256),
///            parameters [0] EXPLICIT namedCurve OPTIONAL,
///            publicKey [1] EXPLICIT BIT STRING OPTIONAL }
/// ```
///
/// RFC 5915 says that its implementations always give the parameters; inside PKCS #8 the algorithm names the curve, and
/// OpenSSL leaves them out, so they are required only where `curve_required` says.
fn parse_ec_private_key(der: &[u8], curve_required: bool) -> Result<KeyParts<'_>, KeyRefusal> {
    let (key, rest) = element(der, 0x30)?;
    if !rest.is_empty() {
        return Err(KeyRefusal::Malformed);
    }
    let (version, rest) = element(key, 0x02)?;
    if version.len() != 1 || version[0] != 1 {
        return Err(KeyRefusal::Malformed);
    }
    let (private_key, rest) = element(rest, 0x04)?;
    let (parameters, rest) = optional(rest, 0xa0)?;
    let (public_key, rest) = optional(rest, 0xa1)?;
    if !rest.is_empty() {
        return Err(KeyRefusal::Malformed);
    }
    match parameters {
        Some(curve) => {
            // Read as an element first, so that a malformed one is told from one for another curve.
            let (_, after) = element(curve, 0x06)?;
            if !after.is_empty() {
                return Err(KeyRefusal::Malformed);
            }
            if curve != SECP256R1 {
                return Err(KeyRefusal::Unsupported);
            }
        }
        None if curve_required => return Err(KeyRefusal::Malformed),
        None => {}
    }
    // RFC 5915: the octet string is ceiling(log2(n) / 8) bytes long, 32 for P-256; another length is another curve's
    // key or a malformed one.
    if private_key.len() != 32 {
        return Err(KeyRefusal::Malformed);
    }
    let public = match public_key {
        Some(wrapped) => {
            let (bits, after) = element(wrapped, 0x03)?;
            if !after.is_empty() {
                return Err(KeyRefusal::Malformed);
            }
            Some(bit_string_point(bits)?)
        }
        None => None,
    };
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(private_key);
    Ok(KeyParts { scalar, public })
}

/// The point in a BIT STRING's contents: no unused bits, then the point's bytes.
fn bit_string_point(bits: &[u8]) -> Result<&[u8], KeyRefusal> {
    if bits.first() != Some(&0) {
        return Err(KeyRefusal::Malformed);
    }
    Ok(&bits[1..])
}
