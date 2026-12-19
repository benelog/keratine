//! ECDSA signature verification on P-256 (FIPS 186-5, section 6.4.2; curve from SP 800-186), by the curve-generic
//! code in `ecdsa.rs` with four limbs.
//!
//! Every value here is public: the key, the message's hash and the signature. So the code branches on them freely
//! and makes no claim to constant time.

use crate::der::parse_signature;
use crate::ecdsa::{check_point, verify, Parameters};
#[cfg(test)]
use crate::montgomery::to_be_bytes;
use crate::EccError;

const P256: Parameters<4> = Parameters {
    p: [0xffff_ffff_ffff_ffff, 0x0000_0000_ffff_ffff, 0x0000_0000_0000_0000, 0xffff_ffff_0000_0001],
    n: [0xf3b9_cac2_fc63_2551, 0xbce6_faad_a717_9e84, 0xffff_ffff_ffff_ffff, 0xffff_ffff_0000_0000],
    b: [0x3bce_3c3e_27d2_604b, 0x651d_06b0_cc53_b0f6, 0xb3eb_bd55_7698_86bc, 0x5ac6_35d8_aa3a_93e7],
    gx: [0xf4a1_3945_d898_c296, 0x7703_7d81_2deb_33a0, 0xf8bc_e6e5_63a4_40f2, 0x6b17_d1f2_e12c_4247],
    gy: [0xcbb6_4068_37bf_51f5, 0x2bce_3357_6b31_5ece, 0x8ee7_eb4a_7c0f_9e16, 0x4fe3_42e2_fe1a_7f9b],
};

/// A P-256 public key: a point on the curve, not the point at infinity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P256PublicKey {
    x: [u8; 32],
    y: [u8; 32],
}

impl P256PublicKey {
    /// Reads an uncompressed SEC1 point, `04 || x || y`, and checks that it lies on the curve.
    ///
    /// Compressed points are refused: TLS 1.3 and X.509 send uncompressed ones.
    pub fn from_sec1(bytes: &[u8]) -> Result<P256PublicKey, EccError> {
        if bytes.len() != 65 || bytes[0] != 0x04 {
            return Err(EccError::InvalidPublicKey);
        }
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        x.copy_from_slice(&bytes[1..33]);
        y.copy_from_slice(&bytes[33..65]);
        check_point(&P256, &x, &y)?;
        Ok(P256PublicKey { x, y })
    }

    /// The point's affine coordinates, big-endian.
    pub(crate) fn coordinates(&self) -> (&[u8; 32], &[u8; 32]) {
        (&self.x, &self.y)
    }

    /// The key as an uncompressed SEC1 point.
    pub fn to_sec1(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(65);
        bytes.push(0x04);
        bytes.extend_from_slice(&self.x);
        bytes.extend_from_slice(&self.y);
        bytes
    }

    /// Verifies a DER-encoded ECDSA signature over a message's hash. A hash longer than 32 bytes is cut to its first 32,
    /// as FIPS 186-5 says.
    pub fn verify_prehashed(&self, digest: &[u8], signature: &[u8]) -> Result<(), EccError> {
        let (r, s) = parse_signature(signature, 32)?;
        verify(&P256, &self.x, &self.y, digest, &r, &s)
    }

    /// Verifies a DER-encoded ECDSA signature over `message` with SHA-256, the pairing that TLS 1.3 names
    /// `ecdsa_secp256r1_sha256`.
    pub fn verify_sha256(&self, message: &[u8], signature: &[u8]) -> Result<(), EccError> {
        self.verify_prehashed(&kera_sha::sha256(message), signature)
    }

    /// Verifies a signature given as its two 32-byte big-endian numbers, r and s.
    pub fn verify_components(&self, digest: &[u8], r_bytes: &[u8; 32], s_bytes: &[u8; 32]) -> Result<(), EccError> {
        verify(&P256, &self.x, &self.y, digest, r_bytes, s_bytes)
    }
}

#[cfg(test)]
pub(crate) fn generator_sec1() -> Vec<u8> {
    let mut bytes = vec![0x04];
    bytes.extend_from_slice(&to_be_bytes(&P256.gx));
    bytes.extend_from_slice(&to_be_bytes(&P256.gy));
    bytes
}
