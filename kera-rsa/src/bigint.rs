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
    /// It shifts the bits in one at a time and subtracts whenever the remainder reaches the modulus: slow next to
    /// long division, but short enough to check by eye, and fast enough for a public exponent.
    pub fn rem(&self, modulus: &BigUint) -> BigUint {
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

    /// `self ^ exponent mod modulus`, by squaring and multiplying from the exponent's top bit.
    pub fn mod_pow(&self, exponent: &BigUint, modulus: &BigUint) -> BigUint {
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

    fn normalize(&mut self) {
        while let Some(&0) = self.limbs.last() {
            self.limbs.pop();
        }
    }
}

/// Whether `value`, which has one limb more than `modulus`, is at least `modulus`.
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
