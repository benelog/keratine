use std::cmp::Ordering;

/// A non-negative integer of any size, as little-endian 32-bit limbs with no high zero limb.
///
/// It has what RSA's public operation needs: bytes in and out, multiplication, remainder and modular powers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    pub fn zero() -> BigUint {
        BigUint { limbs: Vec::new() }
    }

    pub fn from_u64(value: u64) -> BigUint {
        let mut number = BigUint { limbs: vec![value as u32, (value >> 32) as u32] };
        number.normalize();
        number
    }

    /// Reads a big-endian unsigned number; leading zero bytes are allowed.
    pub fn from_be_bytes(bytes: &[u8]) -> BigUint {
        let mut limbs = Vec::with_capacity(bytes.len() / 4 + 1);
        let mut end = bytes.len();
        while end > 0 {
            let start = if end >= 4 { end - 4 } else { 0 };
            let mut limb: u32 = 0;
            for &byte in &bytes[start..end] {
                limb = (limb << 8) | byte as u32;
            }
            limbs.push(limb);
            end = start;
        }
        let mut number = BigUint { limbs };
        number.normalize();
        number
    }

    /// The minimal big-endian bytes, and none for zero.
    pub fn to_be_bytes(&self) -> Vec<u8> {
        let length = (self.bits() + 7) / 8;
        match self.to_be_bytes_padded(length) {
            Some(bytes) => bytes,
            None => Vec::new(),
        }
    }

    /// Exactly `length` big-endian bytes, or `None` if the number needs more.
    pub fn to_be_bytes_padded(&self, length: usize) -> Option<Vec<u8>> {
        if (self.bits() + 7) / 8 > length {
            return None;
        }
        let mut bytes = vec![0u8; length];
        for i in 0..length {
            let limb = i / 4;
            if limb >= self.limbs.len() {
                break;
            }
            let shift = (i % 4) * 8;
            bytes[length - 1 - i] = (self.limbs[limb] >> shift) as u8;
        }
        Some(bytes)
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// The number of significant bits.
    pub fn bits(&self) -> usize {
        match self.limbs.last() {
            Some(&top) => (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize),
            None => 0,
        }
    }

    /// Bit `index`, counting from the least significant.
    pub fn bit(&self, index: usize) -> bool {
        let limb = index / 32;
        limb < self.limbs.len() && (self.limbs[limb] >> (index % 32)) & 1 == 1
    }

    pub fn compare(&self, other: &BigUint) -> Ordering {
        if self.limbs.len() != other.limbs.len() {
            return if self.limbs.len() < other.limbs.len() { Ordering::Less } else { Ordering::Greater };
        }
        let mut i = self.limbs.len();
        while i > 0 {
            i -= 1;
            if self.limbs[i] != other.limbs[i] {
                return if self.limbs[i] < other.limbs[i] { Ordering::Less } else { Ordering::Greater };
            }
        }
        Ordering::Equal
    }

    pub fn mul(&self, other: &BigUint) -> BigUint {
        if self.is_zero() || other.is_zero() {
            return BigUint::zero();
        }
        let mut out = vec![0u32; self.limbs.len() + other.limbs.len()];
        for i in 0..self.limbs.len() {
            let mut carry: u64 = 0;
            let left = self.limbs[i] as u64;
            for j in 0..other.limbs.len() {
                let sum = out[i + j] as u64 + left * other.limbs[j] as u64 + carry;
                out[i + j] = sum as u32;
                carry = sum >> 32;
            }
            out[i + other.limbs.len()] = carry as u32;
        }
        let mut number = BigUint { limbs: out };
        number.normalize();
        number
    }

    /// The remainder of division by `modulus`, which must not be zero.
    ///
    /// It is long division a limb at a time, Knuth's algorithm D (The Art of Computer Programming, volume 2, 4.3.1),
    /// with the quotient thrown away.
    pub fn rem(&self, modulus: &BigUint) -> BigUint {
        assert!(!modulus.is_zero(), "division by zero");
        if self.compare(modulus) == Ordering::Less {
            return self.clone();
        }
        let n = modulus.limbs.len();
        if n == 1 {
            let divisor = modulus.limbs[0] as u64;
            let mut remainder: u64 = 0;
            for &limb in self.limbs.iter().rev() {
                // `remainder` is below `divisor`, so the shifted sum fits in 64 bits.
                remainder = ((remainder << 32) | limb as u64) % divisor;
            }
            return BigUint::from_u64(remainder);
        }
        // D1: shift both until the divisor's top bit is set, so that each estimate of a quotient limb is at most two
        // too large.
        let shift = modulus.limbs[n - 1].leading_zeros();
        let divisor = shifted_left(&modulus.limbs, shift, n);
        let mut dividend = shifted_left(&self.limbs, shift, self.limbs.len() + 1);
        let top = divisor[n - 1] as u64;
        let next = divisor[n - 2] as u64;
        let mut j = self.limbs.len() - n + 1;
        while j > 0 {
            j -= 1;
            // D3: estimate the quotient limb from the top two limbs, and correct it by the third. Each window of
            // `n + 1` limbs is below `divisor * 2^32`, so the estimate is at most 2^32 + 1, and the corrections bring
            // it below 2^32 before it is multiplied.
            let numerator = ((dividend[j + n] as u64) << 32) | dividend[j + n - 1] as u64;
            let mut quotient = numerator / top;
            let mut rest = numerator % top;
            while quotient > LIMB_MAX || quotient * next > ((rest << 32) | dividend[j + n - 2] as u64) {
                quotient -= 1;
                rest += top;
                if rest > LIMB_MAX {
                    break;
                }
            }
            // D4: subtract `quotient * divisor` from the window.
            let mut carry: u64 = 0;
            let mut borrow: u64 = 0;
            for i in 0..n {
                // At most (2^32 - 1)^2 + (2^32 - 1), below 2^64.
                let product = quotient * divisor[i] as u64 + carry;
                carry = product >> 32;
                let taken = (product & LIMB_MAX) + borrow;
                let current = dividend[i + j] as u64;
                if current >= taken {
                    dividend[i + j] = (current - taken) as u32;
                    borrow = 0;
                } else {
                    dividend[i + j] = (current + (1u64 << 32) - taken) as u32;
                    borrow = 1;
                }
            }
            let taken = carry + borrow;
            let current = dividend[j + n] as u64;
            if current >= taken {
                dividend[j + n] = (current - taken) as u32;
            } else {
                // D6: the estimate was one too large, which happens about once in 2^31 limbs; add the divisor back,
                // and drop the carry out of the window, which cancels the borrow.
                dividend[j + n] = (current + (1u64 << 32) - taken) as u32;
                let mut carry: u64 = 0;
                for i in 0..n {
                    let sum = dividend[i + j] as u64 + divisor[i] as u64 + carry;
                    dividend[i + j] = sum as u32;
                    carry = sum >> 32;
                }
                dividend[j + n] = dividend[j + n].wrapping_add(carry as u32);
            }
        }
        // D8: the remainder is the low `n` limbs, shifted back.
        let mut limbs = vec![0u32; n];
        for i in 0..n {
            let high = if i + 1 < n { (dividend[i + 1] as u64) << 32 } else { 0 };
            limbs[i] = ((high | dividend[i] as u64) >> shift) as u32;
        }
        let mut number = BigUint { limbs };
        number.normalize();
        number
    }

    /// `self ^ exponent mod modulus`, by squaring and multiplying from the exponent's top bit.
    ///
    /// An odd modulus, which every RSA modulus is, works in Montgomery form, which reduces a product with no
    /// division; an even one reduces each product with `rem`.
    pub fn mod_pow(&self, exponent: &BigUint, modulus: &BigUint) -> BigUint {
        assert!(!modulus.is_zero(), "division by zero");
        if modulus.limbs[0] & 1 == 1 {
            return Montgomery::new(&modulus.limbs).pow(self, exponent, modulus);
        }
        let base = self.rem(modulus);
        let mut result = BigUint::from_u64(1).rem(modulus);
        let mut index = exponent.bits();
        while index > 0 {
            index -= 1;
            result = result.mul(&result).rem(modulus);
            if exponent.bit(index) {
                result = result.mul(&base).rem(modulus);
            }
        }
        result
    }

    /// The remainder as `rem` first computed it, one bit of `self` at a time; the tests hold `rem` and `mod_pow` to it.
    ///
    /// It shifts the bits in one at a time and subtracts whenever the remainder reaches the modulus: too slow for a
    /// TLS handshake, but short enough to check by eye.
    #[cfg(test)]
    pub(crate) fn rem_by_bits(&self, modulus: &BigUint) -> BigUint {
        assert!(!modulus.is_zero(), "division by zero");
        if self.compare(modulus) == Ordering::Less {
            return self.clone();
        }
        let width = modulus.limbs.len();
        let mut remainder = vec![0u32; width + 1];
        let mut index = self.bits();
        while index > 0 {
            index -= 1;
            let mut carry: u32 = if self.bit(index) { 1 } else { 0 };
            for limb in remainder.iter_mut() {
                let out = *limb >> 31;
                *limb = (*limb << 1) | carry;
                carry = out;
            }
            if at_least(&remainder, &modulus.limbs) {
                subtract(&mut remainder, &modulus.limbs);
            }
        }
        let mut number = BigUint { limbs: remainder };
        number.normalize();
        number
    }

    /// `mod_pow` as it first was, square and multiply with `rem_by_bits`, for the tests.
    #[cfg(test)]
    pub(crate) fn mod_pow_by_bits(&self, exponent: &BigUint, modulus: &BigUint) -> BigUint {
        let base = self.rem_by_bits(modulus);
        let mut result = BigUint::from_u64(1).rem_by_bits(modulus);
        let mut index = exponent.bits();
        while index > 0 {
            index -= 1;
            result = result.mul(&result).rem_by_bits(modulus);
            if exponent.bit(index) {
                result = result.mul(&base).rem_by_bits(modulus);
            }
        }
        result
    }

    /// The number's limbs, padded with zeros to `length`, which is at least as many as it has.
    fn padded(&self, length: usize) -> Vec<u32> {
        let mut limbs = self.limbs.clone();
        limbs.resize(length, 0);
        limbs
    }

    fn normalize(&mut self) {
        while let Some(&0) = self.limbs.last() {
            self.limbs.pop();
        }
    }
}

const LIMB_MAX: u64 = 0xffff_ffff;

/// `limbs * 2^shift` in `length` limbs, for a `shift` below 32 and a `length` that holds the result.
fn shifted_left(limbs: &[u32], shift: u32, length: usize) -> Vec<u32> {
    let mut out = vec![0u32; length];
    let mut carry: u32 = 0;
    for i in 0..limbs.len() {
        let wide = (limbs[i] as u64) << shift;
        out[i] = wide as u32 | carry;
        carry = (wide >> 32) as u32;
    }
    if limbs.len() < length {
        out[limbs.len()] = carry;
    }
    out
}

/// An odd modulus of `k` limbs with what Montgomery multiplication needs, where R is 2^(32k).
///
/// A number `a` below the modulus stands for `a * R mod modulus`, and `multiply` takes two such numbers to the one that
/// stands for their product with `k` multiplications by a limb and no division (Montgomery, "Modular multiplication
/// without trial division", 1985), in the CIOS order of Koç, Acar and Kaliski, "Analyzing and comparing Montgomery
/// multiplication algorithms", 1996.
struct Montgomery<'a> {
    modulus: &'a [u32],
    /// `-modulus^-1 mod 2^32`.
    negated_inverse: u32,
}

impl<'a> Montgomery<'a> {
    /// For an odd `modulus` with no high zero limb.
    fn new(modulus: &'a [u32]) -> Montgomery<'a> {
        // Newton's iteration doubles the correct low bits of the inverse each time, from 1 bit to 32.
        let mut inverse: u32 = 1;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2u32.wrapping_sub(modulus[0].wrapping_mul(inverse)));
        }
        Montgomery { modulus, negated_inverse: 0u32.wrapping_sub(inverse) }
    }

    /// `base ^ exponent mod modulus`, where `modulus` is the number whose limbs this holds.
    fn pow(&self, base: &BigUint, exponent: &BigUint, modulus: &BigUint) -> BigUint {
        let k = self.modulus.len();
        // R mod m is 1 in Montgomery form, and R^2 mod m turns a number into it.
        let mut power = vec![0u32; 2 * k + 1];
        power[2 * k] = 1;
        let r_squared = BigUint { limbs: power }.rem(modulus).padded(k);
        let mut power = vec![0u32; k + 1];
        power[k] = 1;
        let mut result = BigUint { limbs: power }.rem(modulus).padded(k);

        let mut scratch = vec![0u32; k + 2];
        let mut next = vec![0u32; k];
        self.multiply(&base.rem(modulus).padded(k), &r_squared, &mut scratch, &mut next);
        let base = next.clone();
        let mut index = exponent.bits();
        while index > 0 {
            index -= 1;
            self.multiply(&result, &result, &mut scratch, &mut next);
            std::mem::swap(&mut result, &mut next);
            if exponent.bit(index) {
                self.multiply(&result, &base, &mut scratch, &mut next);
                std::mem::swap(&mut result, &mut next);
            }
        }
        // Multiplying by 1 divides by R, which leaves Montgomery form.
        let mut one = vec![0u32; k];
        one[0] = 1;
        self.multiply(&result, &one, &mut scratch, &mut next);
        let mut number = BigUint { limbs: next };
        number.normalize();
        number
    }

    /// `out = a * b / R mod modulus`, for `a` and `b` of `k` limbs below the modulus; `t` is `k + 2` limbs of scratch.
    fn multiply(&self, a: &[u32], b: &[u32], t: &mut [u32], out: &mut [u32]) {
        let m = self.modulus;
        let k = m.len();
        for limb in t.iter_mut() {
            *limb = 0;
        }
        // Each round adds `a[i] * b` and then the multiple of the modulus that clears `t`'s low limb, and drops that
        // limb, which divides by 2^32. `t` stays below `2 * modulus`, so `t[k + 1]` is at most 1 between rounds.
        for i in 0..k {
            let left = a[i] as u64;
            let mut carry: u64 = 0;
            for j in 0..k {
                // At most (2^32 - 1) + (2^32 - 1)^2 + (2^32 - 1), which is 2^64 - 1.
                let sum = t[j] as u64 + left * b[j] as u64 + carry;
                t[j] = sum as u32;
                carry = sum >> 32;
            }
            let sum = t[k] as u64 + carry;
            t[k] = sum as u32;
            t[k + 1] = (sum >> 32) as u32;

            let factor = t[0].wrapping_mul(self.negated_inverse) as u64;
            let sum = t[0] as u64 + factor * m[0] as u64;
            let mut carry = sum >> 32;
            for j in 1..k {
                let sum = t[j] as u64 + factor * m[j] as u64 + carry;
                t[j - 1] = sum as u32;
                carry = sum >> 32;
            }
            let sum = t[k] as u64 + carry;
            t[k - 1] = sum as u32;
            t[k] = t[k + 1] + (sum >> 32) as u32;
        }
        // `t` is below `2 * modulus`, so one subtraction brings it below the modulus.
        let mut reduce = t[k] != 0;
        if !reduce {
            reduce = true;
            let mut i = k;
            while i > 0 {
                i -= 1;
                if t[i] != m[i] {
                    reduce = t[i] > m[i];
                    break;
                }
            }
        }
        if reduce {
            let mut borrow: u64 = 0;
            for i in 0..k {
                let taken = m[i] as u64 + borrow;
                let current = t[i] as u64;
                if current >= taken {
                    out[i] = (current - taken) as u32;
                    borrow = 0;
                } else {
                    out[i] = (current + (1u64 << 32) - taken) as u32;
                    borrow = 1;
                }
            }
        } else {
            out.copy_from_slice(&t[..k]);
        }
    }
}

/// Whether `value`, which has one limb more than `modulus`, is at least `modulus`.
#[cfg(test)]
fn at_least(value: &[u32], modulus: &[u32]) -> bool {
    if value[modulus.len()] != 0 {
        return true;
    }
    let mut i = modulus.len();
    while i > 0 {
        i -= 1;
        if value[i] != modulus[i] {
            return value[i] > modulus[i];
        }
    }
    true
}

/// `value -= modulus`, given that `value` is at least `modulus`.
#[cfg(test)]
fn subtract(value: &mut [u32], modulus: &[u32]) {
    let mut borrow: u64 = 0;
    for i in 0..value.len() {
        let taken = if i < modulus.len() { modulus[i] as u64 } else { 0 } + borrow;
        let current = value[i] as u64;
        if current >= taken {
            value[i] = (current - taken) as u32;
            borrow = 0;
        } else {
            value[i] = (current + (1u64 << 32) - taken) as u32;
            borrow = 1;
        }
    }
}
