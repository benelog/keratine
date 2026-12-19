//! Arithmetic modulo an odd 256-bit number in Montgomery form, for P-256's field and its group order.
//!
//! ECDSA verification handles only public values, so this code may branch on them; it is not constant-time.

/// A 256-bit number as four 64-bit limbs, least significant first.
pub(crate) type Limbs = [u64; 4];

pub(crate) fn from_be_bytes(bytes: &[u8; 32]) -> Limbs {
    let mut limbs = [0u64; 4];
    for i in 0..4 {
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[24 - 8 * i..32 - 8 * i]);
        limbs[i] = u64::from_be_bytes(word);
    }
    limbs
}

pub(crate) fn to_be_bytes(limbs: &Limbs) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    for i in 0..4 {
        bytes[24 - 8 * i..32 - 8 * i].copy_from_slice(&limbs[i].to_be_bytes());
    }
    bytes
}

/// Whether `a < b`.
pub(crate) fn less_than(a: &Limbs, b: &Limbs) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

pub(crate) fn is_zero(a: &Limbs) -> bool {
    a[0] == 0 && a[1] == 0 && a[2] == 0 && a[3] == 0
}

/// `a - b` modulo 2^256, and whether it borrowed.
pub(crate) fn subtract(a: &Limbs, b: &Limbs) -> (Limbs, bool) {
    let mut out = [0u64; 4];
    let mut borrow = false;
    for i in 0..4 {
        let (difference, first) = a[i].overflowing_sub(b[i]);
        let (difference, second) = difference.overflowing_sub(borrow as u64);
        out[i] = difference;
        borrow = first || second;
    }
    (out, borrow)
}

/// `a + b` modulo 2^256, and whether it carried.
fn add(a: &Limbs, b: &Limbs) -> (Limbs, bool) {
    let mut out = [0u64; 4];
    let mut carry = false;
    for i in 0..4 {
        let (sum, first) = a[i].overflowing_add(b[i]);
        let (sum, second) = sum.overflowing_add(carry as u64);
        out[i] = sum;
        carry = first || second;
    }
    (out, carry)
}

/// An odd modulus with what Montgomery multiplication needs: `-m^-1 mod 2^64` and `2^512 mod m`.
pub(crate) struct Modulus {
    pub(crate) value: Limbs,
    negated_inverse: u64,
    r_squared: Limbs,
}

impl Modulus {
    pub(crate) fn new(value: Limbs) -> Modulus {
        // Newton's iteration doubles the correct low bits of the inverse each time, from 1 bit to 64.
        let mut inverse: u64 = 1;
        for _ in 0..6 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(value[0].wrapping_mul(inverse)));
        }
        let mut modulus = Modulus { value, negated_inverse: 0u64.wrapping_sub(inverse), r_squared: [0; 4] };
        let mut r = [1u64, 0, 0, 0];
        for _ in 0..512 {
            r = modulus.add(&r, &r);
        }
        modulus.r_squared = r;
        modulus
    }

    /// `a + b mod m`, for `a` and `b` below `m`.
    pub(crate) fn add(&self, a: &Limbs, b: &Limbs) -> Limbs {
        let (sum, carry) = add(a, b);
        if carry || !less_than(&sum, &self.value) {
            subtract(&sum, &self.value).0
        } else {
            sum
        }
    }

    /// `a - b mod m`, for `a` and `b` below `m`.
    pub(crate) fn sub(&self, a: &Limbs, b: &Limbs) -> Limbs {
        let (difference, borrow) = subtract(a, b);
        if borrow {
            add(&difference, &self.value).0
        } else {
            difference
        }
    }

    /// The Montgomery product `a · b · 2^-256 mod m`, by coarsely integrated operand scanning.
    pub(crate) fn mul(&self, a: &Limbs, b: &Limbs) -> Limbs {
        let m = &self.value;
        let mut t = [0u64; 6];
        for i in 0..4 {
            let mut carry: u64 = 0;
            for j in 0..4 {
                let x = t[j] as u128 + a[j] as u128 * b[i] as u128 + carry as u128;
                t[j] = x as u64;
                carry = (x >> 64) as u64;
            }
            let x = t[4] as u128 + carry as u128;
            t[4] = x as u64;
            t[5] = (x >> 64) as u64;

            let q = t[0].wrapping_mul(self.negated_inverse);
            let x = t[0] as u128 + q as u128 * m[0] as u128;
            let mut carry = (x >> 64) as u64;
            for j in 1..4 {
                let x = t[j] as u128 + q as u128 * m[j] as u128 + carry as u128;
                t[j - 1] = x as u64;
                carry = (x >> 64) as u64;
            }
            let x = t[4] as u128 + carry as u128;
            t[3] = x as u64;
            t[4] = t[5] + (x >> 64) as u64;
            t[5] = 0;
        }
        let result = [t[0], t[1], t[2], t[3]];
        if t[4] != 0 || !less_than(&result, m) {
            subtract(&result, m).0
        } else {
            result
        }
    }

    /// `a` in Montgomery form, for `a` below `m`.
    pub(crate) fn to_montgomery(&self, a: &Limbs) -> Limbs {
        self.mul(a, &self.r_squared)
    }

    pub(crate) fn from_montgomery(&self, a: &Limbs) -> Limbs {
        self.mul(a, &[1, 0, 0, 0])
    }

    /// `a^(m - 2)`, which is the inverse of `a` when `m` is prime, in Montgomery form.
    pub(crate) fn invert(&self, a: &Limbs) -> Limbs {
        let exponent = subtract(&self.value, &[2, 0, 0, 0]).0;
        let mut result = self.to_montgomery(&[1, 0, 0, 0]);
        for i in (0..256).rev() {
            result = self.mul(&result, &result);
            if (exponent[i / 64] >> (i % 64)) & 1 == 1 {
                result = self.mul(&result, a);
            }
        }
        result
    }
}
