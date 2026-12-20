//! ECDH on P-256 (SEC 1, 3.3.1), the secp256r1 group of TLS 1.3, for servers that won't take X25519, as MySQL 8.4
//! doesn't.
//!
//! The scalar is secret, so this is written to run in constant time, apart from `p256.rs`, which verifies
//! signatures over public values and branches freely:
//!
//! - field arithmetic in four 64-bit limbs in Montgomery form, where every carry, borrow and final reduction is
//!   taken by a mask, with `wrapping_*` and no conditional on the values;
//! - complete addition formulas for a = -3 (Renes, Costello and Batina, "Complete addition formulas for prime order
//!   elliptic curves", 2016, Algorithm 4), which need no case for the point at infinity or for doubling;
//! - a Montgomery ladder over all 256 bits of the scalar, with swaps by masks;
//! - the inverse of Z by Fermat's little theorem, whose exponent is public.
//!
//! The scalar's range is checked by masks too, and only the verdict is a branch. Constant time is a goal that is
//! tested, not proved, as for X25519.

use crate::montgomery::{from_be_bytes, to_be_bytes, Limbs, Modulus};
use crate::p256::P256PublicKey;
use crate::EccError;

const P: Limbs = [0xffff_ffff_ffff_ffff, 0x0000_0000_ffff_ffff, 0x0000_0000_0000_0000, 0xffff_ffff_0000_0001];
pub(crate) const N: Limbs = [0xf3b9_cac2_fc63_2551, 0xbce6_faad_a717_9e84, 0xffff_ffff_ffff_ffff, 0xffff_ffff_0000_0000];
const B: Limbs = [0x3bce_3c3e_27d2_604b, 0x651d_06b0_cc53_b0f6, 0xb3eb_bd55_7698_86bc, 0x5ac6_35d8_aa3a_93e7];
const GX: Limbs = [0xf4a1_3945_d898_c296, 0x7703_7d81_2deb_33a0, 0xf8bc_e6e5_63a4_40f2, 0x6b17_d1f2_e12c_4247];
const GY: Limbs = [0xcbb6_4068_37bf_51f5, 0x2bce_3357_6b31_5ece, 0x8ee7_eb4a_7c0f_9e16, 0x4fe3_42e2_fe1a_7f9b];

/// `-p^-1 mod 2^64`: p's low limb is all ones, so p is -1 modulo 2^64, and so is its inverse.
const NEGATED_INVERSE: u64 = 1;

/// All ones if `bit` is 1, zero if it is 0.
pub(crate) fn mask(bit: u64) -> u64 {
    0u64.wrapping_sub(bit)
}

/// `a` where `choice` is all ones, `b` where it is zero.
pub(crate) fn select(choice: u64, a: &Limbs, b: &Limbs) -> Limbs {
    let mut out = [0u64; 4];
    for i in 0..4 {
        out[i] = (a[i] & choice) | (b[i] & !choice);
    }
    out
}

/// `a + b` modulo 2^256, and the carry, 0 or 1.
pub(crate) fn add_limbs(a: &Limbs, b: &Limbs) -> (Limbs, u64) {
    let mut out = [0u64; 4];
    let mut carry = 0u64;
    for i in 0..4 {
        let (sum, first) = a[i].overflowing_add(b[i]);
        let (sum, second) = sum.overflowing_add(carry);
        out[i] = sum;
        carry = (first as u64) | (second as u64);
    }
    (out, carry)
}

/// `a - b` modulo 2^256, and the borrow, 0 or 1.
pub(crate) fn subtract_limbs(a: &Limbs, b: &Limbs) -> (Limbs, u64) {
    let mut out = [0u64; 4];
    let mut borrow = 0u64;
    for i in 0..4 {
        let (difference, first) = a[i].overflowing_sub(b[i]);
        let (difference, second) = difference.overflowing_sub(borrow);
        out[i] = difference;
        borrow = (first as u64) | (second as u64);
    }
    (out, borrow)
}

/// `a + b mod p`, for `a` and `b` below p.
fn add(a: &Limbs, b: &Limbs) -> Limbs {
    add_mod(a, b, &P)
}

/// `a + b mod m`, for `a` and `b` below an odd `m` of 256 bits or fewer: P here, and the group order in
/// `p256_sign.rs`.
pub(crate) fn add_mod(a: &Limbs, b: &Limbs, m: &Limbs) -> Limbs {
    let (sum, carry) = add_limbs(a, b);
    let (reduced, borrow) = subtract_limbs(&sum, m);
    // The sum is at least m if it carried out of 256 bits or subtracting m didn't borrow.
    select(mask(carry | (borrow ^ 1)), &reduced, &sum)
}

/// `a - b mod p`, for `a` and `b` below p.
fn sub(a: &Limbs, b: &Limbs) -> Limbs {
    let (difference, borrow) = subtract_limbs(a, b);
    let correction = select(mask(borrow), &P, &[0; 4]);
    add_limbs(&difference, &correction).0
}

/// The Montgomery product `a · b · 2^-256 mod p`.
fn mul(a: &Limbs, b: &Limbs) -> Limbs {
    montgomery_mul(a, b, &P, NEGATED_INVERSE)
}

/// The Montgomery product `a · b · 2^-256 mod m`, for `a` and `b` below an odd `m` of 256 bits or fewer, with
/// `negated_inverse` = -m^-1 mod 2^64, by coarsely integrated operand scanning. Each u128 sum is at most
/// (2^64 - 1)^2 + 2 (2^64 - 1) = 2^128 - 1, so `wrapping_*` never wraps; it only keeps out the overflow checks,
/// which would be branches on the operands.
pub(crate) fn montgomery_mul(a: &Limbs, b: &Limbs, m: &Limbs, negated_inverse: u64) -> Limbs {
    let mut t = [0u64; 6];
    for i in 0..4 {
        let mut carry: u64 = 0;
        for j in 0..4 {
            let x = (t[j] as u128).wrapping_add((a[j] as u128).wrapping_mul(b[i] as u128)).wrapping_add(carry as u128);
            t[j] = x as u64;
            carry = (x >> 64) as u64;
        }
        let x = (t[4] as u128).wrapping_add(carry as u128);
        t[4] = x as u64;
        t[5] = (x >> 64) as u64;

        let q = t[0].wrapping_mul(negated_inverse);
        let x = (t[0] as u128).wrapping_add((q as u128).wrapping_mul(m[0] as u128));
        let mut carry = (x >> 64) as u64;
        for j in 1..4 {
            let x = (t[j] as u128).wrapping_add((q as u128).wrapping_mul(m[j] as u128)).wrapping_add(carry as u128);
            t[j - 1] = x as u64;
            carry = (x >> 64) as u64;
        }
        let x = (t[4] as u128).wrapping_add(carry as u128);
        t[3] = x as u64;
        t[4] = t[5].wrapping_add((x >> 64) as u64);
        t[5] = 0;
    }
    // The result is below 2m: subtract m if it overflowed 256 bits or is at least m.
    let result = [t[0], t[1], t[2], t[3]];
    let (reduced, borrow) = subtract_limbs(&result, m);
    select(mask(t[4] | (borrow ^ 1)), &reduced, &result)
}

/// `a^(p - 2)`, the inverse of `a`, or zero for zero. The exponent is public, so its bits may steer the loop.
fn invert(a: &Limbs, one: &Limbs) -> Limbs {
    let exponent = subtract_limbs(&P, &[2, 0, 0, 0]).0;
    let mut result = *one;
    for i in (0..256).rev() {
        result = mul(&result, &result);
        if (exponent[i / 64] >> (i % 64)) & 1 == 1 {
            result = mul(&result, a);
        }
    }
    result
}

/// A point in homogeneous projective coordinates (X/Z, Y/Z), each in Montgomery form; Z = 0 is the point at
/// infinity.
#[derive(Clone, Copy)]
struct Projective {
    x: Limbs,
    y: Limbs,
    z: Limbs,
}

/// P + Q by Algorithm 4 of Renes, Costello and Batina, complete for every pair of points on a curve with a = -3,
/// including P = Q and either at infinity. `b` is the curve's b in Montgomery form. The step numbers are the
/// paper's.
fn point_add(b: &Limbs, p: &Projective, q: &Projective) -> Projective {
    let t0 = mul(&p.x, &q.x); // 1
    let t1 = mul(&p.y, &q.y); // 2
    let t2 = mul(&p.z, &q.z); // 3
    let xy_pairs = sub(&mul(&add(&p.x, &p.y), &add(&q.x, &q.y)), &add(&t0, &t1)); // 4 to 8
    let yz_pairs = sub(&mul(&add(&p.y, &p.z), &add(&q.y, &q.z)), &add(&t1, &t2)); // 9 to 13
    let xz_pairs = sub(&mul(&add(&p.x, &p.z), &add(&q.x, &q.z)), &add(&t0, &t2)); // 14 to 18
    let bzz = sub(&xz_pairs, &mul(b, &t2)); // 19, 20
    let bzz3 = add(&add(&bzz, &bzz), &bzz); // 21, 22
    let yy_minus = sub(&t1, &bzz3); // 23
    let yy_plus = add(&t1, &bzz3); // 24
    let zz3 = add(&add(&t2, &t2), &t2); // 26, 27
    let bxz = sub(&sub(&mul(b, &xz_pairs), &zz3), &t0); // 25, 28, 29
    let bxz3 = add(&add(&bxz, &bxz), &bxz); // 30, 31
    let xx3_minus_zz3 = sub(&add(&add(&t0, &t0), &t0), &zz3); // 32 to 34
    Projective {
        x: sub(&mul(&yy_plus, &xy_pairs), &mul(&yz_pairs, &bxz3)), // 35, 39, 40
        y: add(&mul(&yy_plus, &yy_minus), &mul(&xx3_minus_zz3, &bxz3)), // 36 to 38
        z: add(&mul(&yy_minus, &yz_pairs), &mul(&xy_pairs, &xx3_minus_zz3)), // 41 to 43
    }
}

/// Swaps `a` and `b` where `choice` is all ones, by masks.
fn conditional_swap(choice: u64, a: &mut Projective, b: &mut Projective) {
    for i in 0..4 {
        let x = choice & (a.x[i] ^ b.x[i]);
        a.x[i] ^= x;
        b.x[i] ^= x;
        let y = choice & (a.y[i] ^ b.y[i]);
        a.y[i] ^= y;
        b.y[i] ^= y;
        let z = choice & (a.z[i] ^ b.z[i]);
        a.z[i] ^= z;
        b.z[i] ^= z;
    }
}

/// `scalar · point` by a Montgomery ladder: the same two additions for every one of the 256 bits.
fn ladder(b: &Limbs, one: &Limbs, scalar: &Limbs, point: &Projective) -> Projective {
    let mut r0 = Projective { x: [0; 4], y: *one, z: [0; 4] };
    let mut r1 = *point;
    for i in (0..256).rev() {
        let choice = mask((scalar[i / 64] >> (i % 64)) & 1);
        conditional_swap(choice, &mut r0, &mut r1);
        r1 = point_add(b, &r0, &r1);
        r0 = point_add(b, &r0, &r0);
        conditional_swap(choice, &mut r0, &mut r1);
    }
    r0
}

/// Reads a secret scalar, which has to be in [1, n - 1].
pub(crate) fn scalar(secret: &[u8; 32]) -> Result<Limbs, EccError> {
    let limbs = from_be_bytes(secret);
    let below_n = subtract_limbs(&limbs, &N).1;
    let any_bit = limbs[0] | limbs[1] | limbs[2] | limbs[3];
    // 1 if some bit is set: the top bit of (any_bit | -any_bit).
    let nonzero = (any_bit | any_bit.wrapping_neg()) >> 63;
    if below_n & nonzero != 1 {
        return Err(EccError::InvalidSecretKey);
    }
    Ok(limbs)
}

/// `secret · G` as an affine point's coordinates in big-endian bytes: a public key, or the point whose x gives an
/// ECDSA signature's r.
pub(crate) fn multiply_base(secret: &[u8; 32]) -> Result<([u8; 32], [u8; 32]), EccError> {
    multiply(secret, &to_be_bytes(&GX), &to_be_bytes(&GY))
}

/// `secret · (x, y)` as an affine point's coordinates in big-endian bytes.
fn multiply(secret: &[u8; 32], x: &[u8; 32], y: &[u8; 32]) -> Result<([u8; 32], [u8; 32]), EccError> {
    let mut k = scalar(secret)?;
    // The point and the curve's constants are public, so `Modulus`, which branches, may convert them.
    let public = Modulus::new(P);
    let one = public.to_montgomery(&[1, 0, 0, 0]);
    let b = public.to_montgomery(&B);
    let point = Projective { x: public.to_montgomery(&from_be_bytes(x)), y: public.to_montgomery(&from_be_bytes(y)), z: one };
    let result = ladder(&b, &one, &k, &point);
    kera_wipe::wipe_u64(&mut k);
    let z_inverse = invert(&result.z, &one);
    let affine_x = mul(&mul(&result.x, &z_inverse), &[1, 0, 0, 0]);
    let affine_y = mul(&mul(&result.y, &z_inverse), &[1, 0, 0, 0]);
    // On a curve of prime order, k · P is never infinity for k in [1, n - 1] and P on the curve; a Z of zero would
    // mean a bug, so it is checked, and only that verdict branches.
    let z = result.z;
    if z[0] | z[1] | z[2] | z[3] == 0 {
        return Err(EccError::InvalidPublicKey);
    }
    Ok((to_be_bytes(&affine_x), to_be_bytes(&affine_y)))
}

/// Whether a secret scalar, 32 big-endian bytes, is in [1, n - 1], as `p256_public_key` and `p256_shared_secret`
/// need it to be, so that a caller that draws one at random can check it without a scalar multiplication. The
/// comparison is made by masks, and only its verdict branches.
pub fn p256_secret_is_valid(secret: &[u8; 32]) -> bool {
    match scalar(secret) {
        Ok(mut limbs) => {
            kera_wipe::wipe_u64(&mut limbs);
            true
        }
        Err(_) => false,
    }
}

/// The public key of a secret scalar, 32 big-endian bytes in [1, n - 1], as an uncompressed SEC1 point
/// `04 || x || y`. A scalar out of range is refused; a caller that draws one at random draws again.
pub fn p256_public_key(secret: &[u8; 32]) -> Result<[u8; 65], EccError> {
    let (x, y) = multiply_base(secret)?;
    let mut out = [0u8; 65];
    out[0] = 0x04;
    out[1..33].copy_from_slice(&x);
    out[33..].copy_from_slice(&y);
    Ok(out)
}

/// The ECDH shared secret with a peer's key, which `P256PublicKey::from_sec1` has checked to be on the curve: the
/// x-coordinate of `secret · peer`, as TLS 1.3 uses it (RFC 8446, 7.4.2).
pub fn p256_shared_secret(secret: &[u8; 32], peer: &P256PublicKey) -> Result<[u8; 32], EccError> {
    let (x, y) = peer.coordinates();
    Ok(multiply(secret, x, y)?.0)
}
