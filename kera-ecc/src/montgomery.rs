//! Arithmetic modulo an odd number of `L` 64-bit limbs in Montgomery form, for the fields and group orders of P-256
//! (four limbs) and P-384 (six).
//!
//! ECDSA verification handles only public values, so this code may branch on them; it is not constant-time.

/// A 256-bit number as four 64-bit limbs, least significant first.
pub(crate) type Limbs = [u64; 4];

/// A number of `L` limbs from its `8 * L` big-endian bytes.
pub(crate) fn from_be_slice<const L: usize>(bytes: &[u8]) -> [u64; L] {
    // Every caller passes a fixed-size array of the right length; another length is a bug in this crate.
    assert!(bytes.len() == 8 * L);
    let mut limbs = [0u64; L];
    for i in 0..L {
        let mut word = [0u8; 8];
        let end = bytes.len() - 8 * i;
        word.copy_from_slice(&bytes[end - 8..end]);
        limbs[i] = u64::from_be_bytes(word);
    }
    limbs
}

/// A number's `8 * L` big-endian bytes, written to `out`, which has that length.
pub(crate) fn write_be<const L: usize>(limbs: &[u64; L], out: &mut [u8]) {
    assert!(out.len() == 8 * L);
    let length = out.len();
    for i in 0..L {
        out[length - 8 * i - 8..length - 8 * i].copy_from_slice(&limbs[i].to_be_bytes());
    }
}

pub(crate) fn from_be_bytes(bytes: &[u8; 32]) -> Limbs {
    from_be_slice(bytes)
}

pub(crate) fn to_be_bytes(limbs: &Limbs) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    write_be(limbs, &mut bytes);
    bytes
}

/// The number `value`, in `L` limbs.
pub(crate) fn small<const L: usize>(value: u64) -> [u64; L] {
    let mut limbs = [0u64; L];
    limbs[0] = value;
    limbs
}

/// Whether `a < b`.
pub(crate) fn less_than<const L: usize>(a: &[u64; L], b: &[u64; L]) -> bool {
    for i in (0..L).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

pub(crate) fn is_zero<const L: usize>(a: &[u64; L]) -> bool {
    for i in 0..L {
        if a[i] != 0 {
            return false;
        }
    }
    true
}

/// `a - b` modulo 2^(64·L), and whether it borrowed.
pub(crate) fn subtract<const L: usize>(a: &[u64; L], b: &[u64; L]) -> ([u64; L], bool) {
    let mut out = [0u64; L];
    let mut borrow = false;
    for i in 0..L {
        let (difference, first) = a[i].overflowing_sub(b[i]);
        let (difference, second) = difference.overflowing_sub(borrow as u64);
        out[i] = difference;
        borrow = first || second;
    }
    (out, borrow)
}

/// `a + b` modulo 2^(64·L), and whether it carried.
fn add<const L: usize>(a: &[u64; L], b: &[u64; L]) -> ([u64; L], bool) {
    let mut out = [0u64; L];
    let mut carry = false;
    for i in 0..L {
        let (sum, first) = a[i].overflowing_add(b[i]);
        let (sum, second) = sum.overflowing_add(carry as u64);
        out[i] = sum;
        carry = first || second;
    }
    (out, carry)
}

/// An odd modulus with what Montgomery multiplication needs: `-m^-1 mod 2^64` and `R² mod m`, where R is 2^(64·L).
pub(crate) struct Modulus<const L: usize> {
    pub(crate) value: [u64; L],
    negated_inverse: u64,
    r_squared: [u64; L],
}

impl<const L: usize> Modulus<L> {
    pub(crate) fn new(value: [u64; L]) -> Modulus<L> {
        // Newton's iteration doubles the correct low bits of the inverse each time, from 1 bit to 64.
        let mut inverse: u64 = 1;
        for _ in 0..6 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(value[0].wrapping_mul(inverse)));
        }
        let mut modulus = Modulus { value, negated_inverse: 0u64.wrapping_sub(inverse), r_squared: [0; L] };
        let mut r = small::<L>(1);
        for _ in 0..128 * L {
            r = modulus.add(&r, &r);
        }
        modulus.r_squared = r;
        modulus
    }

    /// `a + b mod m`, for `a` and `b` below `m`.
    pub(crate) fn add(&self, a: &[u64; L], b: &[u64; L]) -> [u64; L] {
        let (sum, carry) = add(a, b);
        if carry || !less_than(&sum, &self.value) {
            subtract(&sum, &self.value).0
        } else {
            sum
        }
    }

    /// `a - b mod m`, for `a` and `b` below `m`.
    pub(crate) fn sub(&self, a: &[u64; L], b: &[u64; L]) -> [u64; L] {
        let (difference, borrow) = subtract(a, b);
        if borrow {
            add(&difference, &self.value).0
        } else {
            difference
        }
    }

    /// The Montgomery product `a · b · R^-1 mod m`, by coarsely integrated operand scanning.
    ///
    /// The running sum is `t`, below 2m, with `top` and `overflow` as its two limbs above the `L` of `t`.
    pub(crate) fn mul(&self, a: &[u64; L], b: &[u64; L]) -> [u64; L] {
        let m = &self.value;
        let mut t = [0u64; L];
        let mut top: u64 = 0;
        for i in 0..L {
            let mut carry: u64 = 0;
            for j in 0..L {
                let x = t[j] as u128 + a[j] as u128 * b[i] as u128 + carry as u128;
                t[j] = x as u64;
                carry = (x >> 64) as u64;
            }
            let x = top as u128 + carry as u128;
            top = x as u64;
            let overflow = (x >> 64) as u64;

            let q = t[0].wrapping_mul(self.negated_inverse);
            let x = t[0] as u128 + q as u128 * m[0] as u128;
            let mut carry = (x >> 64) as u64;
            for j in 1..L {
                let x = t[j] as u128 + q as u128 * m[j] as u128 + carry as u128;
                t[j - 1] = x as u64;
                carry = (x >> 64) as u64;
            }
            let x = top as u128 + carry as u128;
            t[L - 1] = x as u64;
            top = overflow + (x >> 64) as u64;
        }
        if top != 0 || !less_than(&t, m) {
            subtract(&t, m).0
        } else {
            t
        }
    }

    /// `a` in Montgomery form, for `a` below `m`.
    pub(crate) fn to_montgomery(&self, a: &[u64; L]) -> [u64; L] {
        self.mul(a, &self.r_squared)
    }

    pub(crate) fn from_montgomery(&self, a: &[u64; L]) -> [u64; L] {
        self.mul(a, &small::<L>(1))
    }

    /// `a^(m - 2)`, which is the inverse of `a` when `m` is prime, in Montgomery form.
    pub(crate) fn invert(&self, a: &[u64; L]) -> [u64; L] {
        let exponent = subtract(&self.value, &small::<L>(2)).0;
        let mut result = self.to_montgomery(&small::<L>(1));
        for i in (0..64 * L).rev() {
            result = self.mul(&result, &result);
            if (exponent[i / 64] >> (i % 64)) & 1 == 1 {
                result = self.mul(&result, a);
            }
        }
        result
    }
}
