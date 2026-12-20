//! RSA signature verification (RFC 8017): RSASSA-PSS (section 8.1.2) and RSASSA-PKCS1-v1_5 (section 8.2.2), with
//! SHA-256, SHA-384 or SHA-512.
//!
//! Verification uses only public values, so it need not run in constant time.

use crate::oaep::mgf1_with;
use crate::{BigUint, PublicKey, RsaError};

/// The hash that a signature covers, which PSS also uses for MGF1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureHash {
    Sha256,
    Sha384,
    Sha512,
}

impl SignatureHash {
    pub fn length(self) -> usize {
        match self {
            SignatureHash::Sha256 => 32,
            SignatureHash::Sha384 => 48,
            SignatureHash::Sha512 => 64,
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            SignatureHash::Sha256 => kera_sha::sha256(data).to_vec(),
            SignatureHash::Sha384 => kera_sha::sha384(data).to_vec(),
            SignatureHash::Sha512 => kera_sha::sha512(data).to_vec(),
        }
    }

    /// The DER of the DigestInfo's AlgorithmIdentifier and the OCTET STRING's header, before the hash itself
    /// (RFC 8017, 9.2, note 1).
    fn digest_info_prefix(self) -> &'static [u8] {
        match self {
            SignatureHash::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04,
                0x20,
            ],
            SignatureHash::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04,
                0x30,
            ],
            SignatureHash::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04,
                0x40,
            ],
        }
    }
}

/// RSAVP1 (RFC 8017, 5.2.2): the signature, which has to be exactly as long as the modulus and below it, raised to
/// the public exponent.
fn open_signature(key: &PublicKey, signature: &[u8]) -> Result<BigUint, RsaError> {
    if signature.len() != key.size() {
        return Err(RsaError::new("the signature is not as long as the modulus"));
    }
    let s = BigUint::from_be_bytes(signature);
    if s.compare(key.modulus()) != std::cmp::Ordering::Less {
        return Err(RsaError::new("the signature is not below the modulus"));
    }
    Ok(s.mod_pow(key.exponent(), key.modulus()))
}

/// Verifies an RSASSA-PKCS1-v1_5 signature over `message`.
///
/// It builds the one encoding that the message has and compares it whole, so no other DigestInfo is accepted, not even
/// one without the NULL parameters.
pub fn verify_pkcs1v15(key: &PublicKey, hash: SignatureHash, message: &[u8], signature: &[u8]) -> Result<(), RsaError> {
    let size = key.size();
    let prefix = hash.digest_info_prefix();
    let digest_info_length = prefix.len() + hash.length();
    if size < digest_info_length + 11 {
        return Err(RsaError::new("the RSA key is too short for the hash"));
    }
    let mut expected = Vec::with_capacity(size);
    expected.push(0x00);
    expected.push(0x01);
    expected.resize(size - digest_info_length - 1, 0xff);
    expected.push(0x00);
    expected.extend_from_slice(prefix);
    expected.extend_from_slice(&hash.digest(message));

    let encoded = match open_signature(key, signature)?.to_be_bytes_padded(size) {
        Some(encoded) => encoded,
        None => return Err(RsaError::new("the signature does not verify")),
    };
    if encoded != expected {
        return Err(RsaError::new("the signature does not verify"));
    }
    Ok(())
}

/// Verifies an RSASSA-PSS signature over `message`, with MGF1 over the same hash and a salt as long as the hash, as
/// TLS 1.3 requires (RFC 8446, 4.2.3).
pub fn verify_pss(key: &PublicKey, hash: SignatureHash, message: &[u8], signature: &[u8]) -> Result<(), RsaError> {
    let invalid = || RsaError::new("the signature does not verify");
    let em_bits = key.modulus().bits() - 1;
    let em_length = (em_bits + 7) / 8;
    let h_length = hash.length();
    let salt_length = h_length;
    if em_length < h_length + salt_length + 2 {
        return Err(RsaError::new("the RSA key is too short for the hash"));
    }
    let encoded = match open_signature(key, signature)?.to_be_bytes_padded(em_length) {
        Some(encoded) => encoded,
        None => return Err(invalid()),
    };

    // EMSA-PSS-VERIFY (RFC 8017, 9.1.2), steps 3 to 13.
    if encoded[em_length - 1] != 0xbc {
        return Err(invalid());
    }
    let db_length = em_length - h_length - 1;
    let masked_db = &encoded[..db_length];
    let h = &encoded[db_length..em_length - 1];
    let unused_bits = 8 * em_length - em_bits;
    let top_mask = (0xffu32 >> unused_bits) as u8;
    if masked_db[0] & !top_mask != 0 {
        return Err(invalid());
    }
    let db_mask = mgf1_with(|data| hash.digest(data), h, db_length);
    let mut db: Vec<u8> = masked_db.iter().zip(db_mask.iter()).map(|(a, b)| a ^ b).collect();
    db[0] &= top_mask;
    let padding_length = em_length - h_length - salt_length - 2;
    if db[..padding_length].iter().any(|&byte| byte != 0) || db[padding_length] != 0x01 {
        return Err(invalid());
    }
    let salt = &db[db_length - salt_length..];
    let mut m_prime = vec![0u8; 8];
    m_prime.extend_from_slice(&hash.digest(message));
    m_prime.extend_from_slice(salt);
    if hash.digest(&m_prime).as_slice() != h {
        return Err(invalid());
    }
    Ok(())
}
