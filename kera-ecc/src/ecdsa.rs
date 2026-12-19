//! ECDSA signature verification (FIPS 186-5, section 6.4.2) on a short Weierstrass curve y² = x³ - 3x + b over a
//! prime field of `L` 64-bit limbs, in Jacobian coordinates: P-256 with four limbs, P-384 with six (SP 800-186).
//!
//! Every value here is public: the key, the message's hash and the signature. So the code branches on them freely
//! and makes no claim to constant time.

use crate::montgomery::{from_be_slice, is_zero, less_than, small, subtract, Modulus};
use crate::EccError;

/// A curve's constants, as plain numbers of `L` limbs, least significant first.
pub(crate) struct Parameters<const L: usize> {
    /// The field's prime.
    pub(crate) p: [u64; L],
    /// The order of the generator, which is the group's order: both curves have cofactor 1.
    pub(crate) n: [u64; L],
    pub(crate) b: [u64; L],
    pub(crate) gx: [u64; L],
    pub(crate) gy: [u64; L],
}

/// A point in Jacobian coordinates (X/Z², Y/Z³), each in Montgomery form, or the point at infinity.
#[derive(Clone, Copy)]
struct Point<const L: usize> {
    x: [u64; L],
    y: [u64; L],
    z: [u64; L],
    infinity: bool,
}

/// The field, the group order and the constants, in Montgomery form where they are field elements.
struct Curve<const L: usize> {
    p: Modulus<L>,
    n: Modulus<L>,
    one: [u64; L],
    b: [u64; L],
}

impl<const L: usize> Curve<L> {
    fn new(parameters: &Parameters<L>) -> Curve<L> {
        let p = Modulus::new(parameters.p);
        let one = p.to_montgomery(&small::<L>(1));
        let b = p.to_montgomery(&parameters.b);
        Curve { p, n: Modulus::new(parameters.n), one, b }
    }

    fn infinity() -> Point<L> {
        Point { x: [0; L], y: [0; L], z: [0; L], infinity: true }
    }

    fn affine(&self, x: &[u64; L], y: &[u64; L]) -> Point<L> {
        Point { x: *x, y: *y, z: self.one, infinity: false }
    }

    /// Whether (x, y), in Montgomery form, satisfies y² = x³ - 3x + b.
    fn on_curve(&self, x: &[u64; L], y: &[u64; L]) -> bool {
        let f = &self.p;
        let left = f.mul(y, y);
        let x_cubed = f.mul(&f.mul(x, x), x);
        let three_x = f.add(&f.add(x, x), x);
        let right = f.add(&f.sub(&x_cubed, &three_x), &self.b);
        left == right
    }

    /// 2P, by the formulas for a = -3 ("dbl-2001-b" in the Explicit-Formulas Database).
    fn double(&self, point: &Point<L>) -> Point<L> {
        if point.infinity || is_zero(&point.y) {
            return Self::infinity();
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
    fn add(&self, a: &Point<L>, b: &Point<L>) -> Point<L> {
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
            return if s1 == s2 { self.double(a) } else { Self::infinity() };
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
    fn double_multiply(&self, u1: &[u64; L], g: &Point<L>, u2: &[u64; L], q: &Point<L>) -> Point<L> {
        let both = self.add(g, q);
        let mut result = Self::infinity();
        for i in (0..64 * L).rev() {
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

/// Checks that big-endian coordinates `x` and `y`, of `8 * L` bytes each, are below p and name a point on the curve.
pub(crate) fn check_point<const L: usize>(parameters: &Parameters<L>, x: &[u8], y: &[u8]) -> Result<(), EccError> {
    let (x_limbs, y_limbs) = (from_be_slice::<L>(x), from_be_slice::<L>(y));
    if !less_than(&x_limbs, &parameters.p) || !less_than(&y_limbs, &parameters.p) {
        return Err(EccError::InvalidPublicKey);
    }
    let curve = Curve::new(parameters);
    if !curve.on_curve(&curve.p.to_montgomery(&x_limbs), &curve.p.to_montgomery(&y_limbs)) {
        return Err(EccError::InvalidPublicKey);
    }
    Ok(())
}

/// Verifies the signature (r, s), given as `8 * L` big-endian bytes each, over a message's hash by the key (x, y),
/// which `check_point` has accepted. A hash longer than `8 * L` bytes is cut to its leftmost ones, as FIPS 186-5 says;
/// that is the same as cutting it to the order's bit length, since both orders fill their top limb.
pub(crate) fn verify<const L: usize>(
    parameters: &Parameters<L>,
    x: &[u8],
    y: &[u8],
    digest: &[u8],
    r_bytes: &[u8],
    s_bytes: &[u8],
) -> Result<(), EccError> {
    let size = 8 * L;
    let curve = Curve::new(parameters);
    let order = &parameters.n;
    let r = from_be_slice::<L>(r_bytes);
    let s = from_be_slice::<L>(s_bytes);
    if is_zero(&r) || is_zero(&s) || !less_than(&r, order) || !less_than(&s, order) {
        return Err(EccError::BadSignature);
    }
    // e is the hash's leftmost bits as a number, reduced modulo n; one subtraction is enough below 2^(64·L) < 2n.
    let mut e_bytes = vec![0u8; size];
    if digest.len() >= size {
        e_bytes.copy_from_slice(&digest[..size]);
    } else {
        e_bytes[size - digest.len()..].copy_from_slice(digest);
    }
    let mut e = from_be_slice::<L>(&e_bytes);
    if !less_than(&e, order) {
        e = subtract(&e, order).0;
    }

    let n = &curve.n;
    let w = n.invert(&n.to_montgomery(&s));
    let u1 = n.from_montgomery(&n.mul(&n.to_montgomery(&e), &w));
    let u2 = n.from_montgomery(&n.mul(&n.to_montgomery(&r), &w));

    let p = &curve.p;
    let g = curve.affine(&p.to_montgomery(&parameters.gx), &p.to_montgomery(&parameters.gy));
    let q = curve.affine(&p.to_montgomery(&from_be_slice::<L>(x)), &p.to_montgomery(&from_be_slice::<L>(y)));
    let point = curve.double_multiply(&u1, &g, &u2, &q);
    if point.infinity {
        return Err(EccError::BadSignature);
    }
    let z_inverse = p.invert(&point.z);
    let z_inverse_squared = p.mul(&z_inverse, &z_inverse);
    let mut affine_x = p.from_montgomery(&p.mul(&point.x, &z_inverse_squared));
    if !less_than(&affine_x, order) {
        affine_x = subtract(&affine_x, order).0;
    }
    if affine_x == r {
        Ok(())
    } else {
        Err(EccError::BadSignature)
    }
}
