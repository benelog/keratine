//! ECDSA signature verification on P-256 (FIPS 186-5, section 6.4.2; curve from SP 800-186), in Jacobian coordinates.
//!
//! Every value here is public: the key, the message's hash and the signature. So the code branches on them freely
//! and makes no claim to constant time.

use crate::der::parse_signature;
use crate::montgomery::{from_be_bytes, is_zero, less_than, subtract, to_be_bytes, Limbs, Modulus};
use crate::EccError;

const P: Limbs = [0xffff_ffff_ffff_ffff, 0x0000_0000_ffff_ffff, 0x0000_0000_0000_0000, 0xffff_ffff_0000_0001];
const N: Limbs = [0xf3b9_cac2_fc63_2551, 0xbce6_faad_a717_9e84, 0xffff_ffff_ffff_ffff, 0xffff_ffff_0000_0000];
const B: Limbs = [0x3bce_3c3e_27d2_604b, 0x651d_06b0_cc53_b0f6, 0xb3eb_bd55_7698_86bc, 0x5ac6_35d8_aa3a_93e7];
const GX: Limbs = [0xf4a1_3945_d898_c296, 0x7703_7d81_2deb_33a0, 0xf8bc_e6e5_63a4_40f2, 0x6b17_d1f2_e12c_4247];
const GY: Limbs = [0xcbb6_4068_37bf_51f5, 0x2bce_3357_6b31_5ece, 0x8ee7_eb4a_7c0f_9e16, 0x4fe3_42e2_fe1a_7f9b];

/// A point in Jacobian coordinates (X/Z², Y/Z³), each in Montgomery form, or the point at infinity.
#[derive(Clone, Copy)]
struct Point {
    x: Limbs,
    y: Limbs,
    z: Limbs,
    infinity: bool,
}

/// The field, the group order and the constants, in Montgomery form where they are field elements.
struct Curve {
    p: Modulus,
    n: Modulus,
    one: Limbs,
    b: Limbs,
}

impl Curve {
    fn new() -> Curve {
        let p = Modulus::new(P);
        let one = p.to_montgomery(&[1, 0, 0, 0]);
        let b = p.to_montgomery(&B);
        Curve { p, n: Modulus::new(N), one, b }
    }

    const INFINITY: Point = Point { x: [0; 4], y: [0; 4], z: [0; 4], infinity: true };

    fn affine(&self, x: &Limbs, y: &Limbs) -> Point {
        Point { x: *x, y: *y, z: self.one, infinity: false }
    }

    /// Whether (x, y), in Montgomery form, satisfies y² = x³ - 3x + b.
    fn on_curve(&self, x: &Limbs, y: &Limbs) -> bool {
        let f = &self.p;
        let left = f.mul(y, y);
        let x_cubed = f.mul(&f.mul(x, x), x);
        let three_x = f.add(&f.add(x, x), x);
        let right = f.add(&f.sub(&x_cubed, &three_x), &self.b);
        left == right
    }

    /// 2P, by the formulas for a = -3 ("dbl-2001-b" in the Explicit-Formulas Database).
    fn double(&self, point: &Point) -> Point {
        if point.infinity || is_zero(&point.y) {
            return Curve::INFINITY;
        }
        let f = &self.p;
        let delta = f.mul(&point.z, &point.z);
        let gamma = f.mul(&point.y, &point.y);
        let beta = f.mul(&point.x, &gamma);
        let product = f.mul(&f.sub(&point.x, &delta), &f.add(&point.x, &delta));
        let alpha = f.add(&f.add(&product, &product), &product);
        let beta2 = f.add(&beta, &beta);
        let beta4 = f.add(&beta2, &beta2);
        let beta8 = f.add(&beta4, &beta4);
        let x = f.sub(&f.mul(&alpha, &alpha), &beta8);
        let y_plus_z = f.add(&point.y, &point.z);
        let z = f.sub(&f.sub(&f.mul(&y_plus_z, &y_plus_z), &gamma), &delta);
        let gamma_squared = f.mul(&gamma, &gamma);
        let gamma2 = f.add(&gamma_squared, &gamma_squared);
        let gamma4 = f.add(&gamma2, &gamma2);
        let gamma8 = f.add(&gamma4, &gamma4);
        let y = f.sub(&f.mul(&alpha, &f.sub(&beta4, &x)), &gamma8);
        Point { x, y, z, infinity: false }
    }

    /// P + Q ("add-2007-bl"), with the cases that the formulas don't cover handled first.
    fn add(&self, a: &Point, b: &Point) -> Point {
        if a.infinity {
            return *b;
        }
        if b.infinity {
            return *a;
        }
        let f = &self.p;
        let z1z1 = f.mul(&a.z, &a.z);
        let z2z2 = f.mul(&b.z, &b.z);
        let u1 = f.mul(&a.x, &z2z2);
        let u2 = f.mul(&b.x, &z1z1);
        let s1 = f.mul(&a.y, &f.mul(&b.z, &z2z2));
        let s2 = f.mul(&b.y, &f.mul(&a.z, &z1z1));
        if u1 == u2 {
            return if s1 == s2 { self.double(a) } else { Curve::INFINITY };
        }
        let h = f.sub(&u2, &u1);
        let h2 = f.add(&h, &h);
        let i = f.mul(&h2, &h2);
        let j = f.mul(&h, &i);
        let s_difference = f.sub(&s2, &s1);
        let r = f.add(&s_difference, &s_difference);
        let v = f.mul(&u1, &i);
        let x = f.sub(&f.sub(&f.mul(&r, &r), &j), &f.add(&v, &v));
        let s1j = f.mul(&s1, &j);
        let y = f.sub(&f.mul(&r, &f.sub(&v, &x)), &f.add(&s1j, &s1j));
        let z_sum = f.add(&a.z, &b.z);
        let z = f.mul(&f.sub(&f.sub(&f.mul(&z_sum, &z_sum), &z1z1), &z2z2), &h);
        Point { x, y, z, infinity: false }
    }

    /// u1·G + u2·Q, by one pass over the bits of both scalars (Shamir's trick).
    fn double_multiply(&self, u1: &Limbs, g: &Point, u2: &Limbs, q: &Point) -> Point {
        let both = self.add(g, q);
        let mut result = Curve::INFINITY;
        for i in (0..256).rev() {
            result = self.double(&result);
            let first = (u1[i / 64] >> (i % 64)) & 1 == 1;
            let second = (u2[i / 64] >> (i % 64)) & 1 == 1;
            if first && second {
                result = self.add(&result, &both);
            } else if first {
                result = self.add(&result, g);
            } else if second {
                result = self.add(&result, q);
            }
        }
        result
    }
}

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
        let (x_limbs, y_limbs) = (from_be_bytes(&x), from_be_bytes(&y));
        if !less_than(&x_limbs, &P) || !less_than(&y_limbs, &P) {
            return Err(EccError::InvalidPublicKey);
        }
        let curve = Curve::new();
        if !curve.on_curve(&curve.p.to_montgomery(&x_limbs), &curve.p.to_montgomery(&y_limbs)) {
            return Err(EccError::InvalidPublicKey);
        }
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
        let (r_bytes, s_bytes) = parse_signature(signature)?;
        self.verify_components(digest, &r_bytes, &s_bytes)
    }

    /// Verifies a DER-encoded ECDSA signature over `message` with SHA-256, the pairing that TLS 1.3 names
    /// `ecdsa_secp256r1_sha256`.
    pub fn verify_sha256(&self, message: &[u8], signature: &[u8]) -> Result<(), EccError> {
        self.verify_prehashed(&kera_sha::sha256(message), signature)
    }

    /// Verifies a signature given as its two 32-byte big-endian numbers, r and s.
    pub fn verify_components(&self, digest: &[u8], r_bytes: &[u8; 32], s_bytes: &[u8; 32]) -> Result<(), EccError> {
        let curve = Curve::new();
        let r = from_be_bytes(r_bytes);
        let s = from_be_bytes(s_bytes);
        if is_zero(&r) || is_zero(&s) || !less_than(&r, &N) || !less_than(&s, &N) {
            return Err(EccError::BadSignature);
        }
        // e is the hash's leftmost 256 bits as a number, reduced modulo n; one subtraction is enough below 2^256.
        let mut e_bytes = [0u8; 32];
        if digest.len() >= 32 {
            e_bytes.copy_from_slice(&digest[..32]);
        } else {
            e_bytes[32 - digest.len()..].copy_from_slice(digest);
        }
        let mut e = from_be_bytes(&e_bytes);
        if !less_than(&e, &N) {
            e = subtract(&e, &N).0;
        }

        let n = &curve.n;
        let w = n.invert(&n.to_montgomery(&s));
        let u1 = n.from_montgomery(&n.mul(&n.to_montgomery(&e), &w));
        let u2 = n.from_montgomery(&n.mul(&n.to_montgomery(&r), &w));

        let p = &curve.p;
        let g = curve.affine(&p.to_montgomery(&GX), &p.to_montgomery(&GY));
        let q = curve.affine(&p.to_montgomery(&from_be_bytes(&self.x)), &p.to_montgomery(&from_be_bytes(&self.y)));
        let point = curve.double_multiply(&u1, &g, &u2, &q);
        if point.infinity {
            return Err(EccError::BadSignature);
        }
        let z_inverse = p.invert(&point.z);
        let z_inverse_squared = p.mul(&z_inverse, &z_inverse);
        let mut x = p.from_montgomery(&p.mul(&point.x, &z_inverse_squared));
        if !less_than(&x, &N) {
            x = subtract(&x, &N).0;
        }
        if x == r {
            Ok(())
        } else {
            Err(EccError::BadSignature)
        }
    }
}

#[cfg(test)]
pub(crate) fn generator_sec1() -> Vec<u8> {
    let mut bytes = vec![0x04];
    bytes.extend_from_slice(&to_be_bytes(&GX));
    bytes.extend_from_slice(&to_be_bytes(&GY));
    bytes
}
