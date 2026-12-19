//! ECDSA signature verification on P-384 (FIPS 186-5, section 6.4.2; curve from SP 800-186), by the curve-generic
//! code in `ecdsa.rs` with six limbs.
//!
//! Many public certificate chains need it: their roots and intermediates have P-384 keys and sign with
//! ecdsa-with-SHA384. Every value is public, so, as for P-256, the code branches freely.

use crate::der::parse_signature;
use crate::ecdsa::{check_point, verify, Parameters};
#[cfg(test)]
use crate::montgomery::write_be;
use crate::EccError;

const P384: Parameters<6> = Parameters {
    p: [
        0x0000_0000_ffff_ffff, 0xffff_ffff_0000_0000, 0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff, 0xffff_ffff_ffff_ffff, 0xffff_ffff_ffff_ffff,
    ],
    n: [
        0xecec_196a_ccc5_2973, 0x581a_0db2_48b0_a77a, 0xc763_4d81_f437_2ddf,
        0xffff_ffff_ffff_ffff, 0xffff_ffff_ffff_ffff, 0xffff_ffff_ffff_ffff,
    ],
    b: [
        0x2a85_c8ed_d3ec_2aef, 0xc656_398d_8a2e_d19d, 0x0314_088f_5013_875a,
        0x181d_9c6e_fe81_4112, 0x988e_056b_e3f8_2d19, 0xb331_2fa7_e23e_e7e4,
    ],
    gx: [
        0x3a54_5e38_7276_0ab7, 0x5502_f25d_bf55_296c, 0x59f7_41e0_8254_2a38,
        0x6e1d_3b62_8ba7_9b98, 0x8eb1_c71e_f320_ad74, 0xaa87_ca22_be8b_0537,
    ],
    gy: [
        0x7a43_1d7c_90ea_0e5f, 0x0a60_b1ce_1d7e_819d, 0xe9da_3113_b5f0_b8c0,
        0xf8f4_1dbd_289a_147c, 0x5d9e_98bf_9292_dc29, 0x3617_de4a_9626_2c6f,
    ],
};

/// A P-384 public key: a point on the curve, not the point at infinity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P384PublicKey {
    x: [u8; 48],
    y: [u8; 48],
}

impl P384PublicKey {
    /// Reads an uncompressed SEC1 point, `04 || x || y` of 97 bytes, and checks that it lies on the curve.
    ///
    /// Compressed points are refused: TLS 1.3 and X.509 send uncompressed ones.
    pub fn from_sec1(bytes: &[u8]) -> Result<P384PublicKey, EccError> {
        if bytes.len() != 97 || bytes[0] != 0x04 {
            return Err(EccError::InvalidPublicKey);
        }
        let mut x = [0u8; 48];
        let mut y = [0u8; 48];
        x.copy_from_slice(&bytes[1..49]);
        y.copy_from_slice(&bytes[49..97]);
        check_point(&P384, &x, &y)?;
        Ok(P384PublicKey { x, y })
    }

    /// The key as an uncompressed SEC1 point.
    pub fn to_sec1(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(97);
        bytes.push(0x04);
        bytes.extend_from_slice(&self.x);
        bytes.extend_from_slice(&self.y);
        bytes
    }

    /// Verifies a DER-encoded ECDSA signature over a message's hash. A hash longer than 48 bytes is cut to its first 48,
    /// and a shorter one, such as SHA-256's, is taken whole, as FIPS 186-5 says.
    pub fn verify_prehashed(&self, digest: &[u8], signature: &[u8]) -> Result<(), EccError> {
        let (r, s) = parse_signature(signature, 48)?;
        verify(&P384, &self.x, &self.y, digest, &r, &s)
    }

    /// Verifies a DER-encoded ECDSA signature over `message` with SHA-384, the pairing that TLS 1.3 names
    /// `ecdsa_secp384r1_sha384`.
    pub fn verify_sha384(&self, message: &[u8], signature: &[u8]) -> Result<(), EccError> {
        self.verify_prehashed(&kera_sha::sha384(message), signature)
    }

    /// Verifies a signature given as its two 48-byte big-endian numbers, r and s.
    pub fn verify_components(&self, digest: &[u8], r_bytes: &[u8; 48], s_bytes: &[u8; 48]) -> Result<(), EccError> {
        verify(&P384, &self.x, &self.y, digest, r_bytes, s_bytes)
    }
}

#[cfg(test)]
pub(crate) fn generator_sec1() -> Vec<u8> {
    let mut bytes = vec![0u8; 97];
    bytes[0] = 0x04;
    write_be(&P384.gx, &mut bytes[1..49]);
    write_be(&P384.gy, &mut bytes[49..97]);
    bytes
}
