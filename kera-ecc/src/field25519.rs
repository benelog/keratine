//! Arithmetic modulo p = 2^255 - 19 in five 51-bit limbs, for X25519.
//!
//! Every operation does the same steps whatever the values: products are summed in `u128` and carried in a fixed
//! order, and nothing branches on a limb or uses one as an index.

const MASK_51: u64 = (1 << 51) - 1;

/// An element of the field, with limbs that may run a few bits past 51 between carries.
#[derive(Clone, Copy)]
pub(crate) struct Fe(pub(crate) [u64; 5]);

fn load_64(bytes: &[u8; 32], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

impl Fe {
    pub(crate) const ZERO: Fe = Fe([0; 5]);
    pub(crate) const ONE: Fe = Fe([1, 0, 0, 0, 0]);

    /// Reads 32 little-endian bytes and ignores the top bit, as RFC 7748 asks of a u-coordinate.
    pub(crate) fn from_bytes(bytes: &[u8; 32]) -> Fe {
        Fe([
            load_64(bytes, 0) & MASK_51,
            (load_64(bytes, 6) >> 3) & MASK_51,
            (load_64(bytes, 12) >> 6) & MASK_51,
            (load_64(bytes, 19) >> 1) & MASK_51,
            (load_64(bytes, 24) >> 12) & MASK_51,
        ])
    }

    /// Carries each limb into the next, and the top one back into the bottom times 19.
    fn carry(self) -> Fe {
        let mut h = self.0;
        for i in 0..4 {
            h[i + 1] += h[i] >> 51;
            h[i] &= MASK_51;
        }
        h[0] += (h[4] >> 51) * 19;
        h[4] &= MASK_51;
        h[1] += h[0] >> 51;
        h[0] &= MASK_51;
        Fe(h)
    }

    /// The canonical 32 little-endian bytes: fully reduced below p.
    pub(crate) fn to_bytes(self) -> [u8; 32] {
        let mut h = self.carry().carry().0;
        // q is 1 if h is at least p, found by adding 19 and seeing whether that carries past 2^255.
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;
        h[0] += 19 * q;
        for i in 0..4 {
            h[i + 1] += h[i] >> 51;
            h[i] &= MASK_51;
        }
        h[4] &= MASK_51;
        let words = [h[0] | (h[1] << 51), (h[1] >> 13) | (h[2] << 38), (h[2] >> 26) | (h[3] << 25), (h[3] >> 39) | (h[4] << 12)];
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[8 * i..8 * i + 8].copy_from_slice(&words[i].to_le_bytes());
        }
        out
    }

    pub(crate) fn add(self, other: Fe) -> Fe {
        let (a, b) = (self.0, other.0);
        Fe([a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3], a[4] + b[4]])
    }

    /// `self - other`, computed as `self + 4p - other` so that no limb goes below zero, then carried.
    pub(crate) fn sub(self, other: Fe) -> Fe {
        let (a, b) = (self.0, other.0);
        let low = 4 * (MASK_51 - 18);
        let high = 4 * MASK_51;
        Fe([a[0] + low - b[0], a[1] + high - b[1], a[2] + high - b[2], a[3] + high - b[3], a[4] + high - b[4]]).carry()
    }

    pub(crate) fn mul(self, other: Fe) -> Fe {
        let a = self.0.map(|limb| limb as u128);
        let b = other.0.map(|limb| limb as u128);
        let (b1, b2, b3, b4) = (b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19);
        let r0 = a[0] * b[0] + a[1] * b4 + a[2] * b3 + a[3] * b2 + a[4] * b1;
        let r1 = a[0] * b[1] + a[1] * b[0] + a[2] * b4 + a[3] * b3 + a[4] * b2;
        let r2 = a[0] * b[2] + a[1] * b[1] + a[2] * b[0] + a[3] * b4 + a[4] * b3;
        let r3 = a[0] * b[3] + a[1] * b[2] + a[2] * b[1] + a[3] * b[0] + a[4] * b4;
        let r4 = a[0] * b[4] + a[1] * b[3] + a[2] * b[2] + a[3] * b[1] + a[4] * b[0];
        reduce_wide([r0, r1, r2, r3, r4])
    }

    pub(crate) fn square(self) -> Fe {
        self.mul(self)
    }

    /// `self` squared `count` times.
    fn square_times(self, count: usize) -> Fe {
        let mut x = self;
        for _ in 0..count {
            x = x.square();
        }
        x
    }

    /// Multiplies by a small constant.
    pub(crate) fn mul_small(self, factor: u64) -> Fe {
        let mut wide = [0u128; 5];
        for i in 0..5 {
            wide[i] = self.0[i] as u128 * factor as u128;
        }
        reduce_wide(wide)
    }

    /// `self^(p - 2)`, the inverse (and 0 for 0), by the addition chain of curve25519's reference code.
    pub(crate) fn invert(self) -> Fe {
        let z2 = self.square();
        let z9 = z2.square_times(2).mul(self);
        let z11 = z9.mul(z2);
        let z_5_0 = z11.square().mul(z9);
        let z_10_0 = z_5_0.square_times(5).mul(z_5_0);
        let z_20_0 = z_10_0.square_times(10).mul(z_10_0);
        let z_40_0 = z_20_0.square_times(20).mul(z_20_0);
        let z_50_0 = z_40_0.square_times(10).mul(z_10_0);
        let z_100_0 = z_50_0.square_times(50).mul(z_50_0);
        let z_200_0 = z_100_0.square_times(100).mul(z_100_0);
        let z_250_0 = z_200_0.square_times(50).mul(z_50_0);
        z_250_0.square_times(5).mul(z11)
    }
}

/// Carries five sums of products into 51-bit limbs; what passes 2^255 comes back times 19.
fn reduce_wide(r: [u128; 5]) -> Fe {
    let mask = MASK_51 as u128;
    let mut r = r;
    for i in 0..4 {
        r[i + 1] += r[i] >> 51;
        r[i] &= mask;
    }
    let bottom = r[0] + (r[4] >> 51) * 19;
    r[4] &= mask;
    let h0 = (bottom & mask) as u64;
    let h1 = r[1] as u64 + (bottom >> 51) as u64;
    Fe([h0, h1, r[2] as u64, r[3] as u64, r[4] as u64])
}

/// Swaps `a` and `b` if `swap` is 1 and leaves them if it is 0, by a mask, with no branch.
pub(crate) fn conditional_swap(a: &mut Fe, b: &mut Fe, swap: u64) {
    let mask = 0u64.wrapping_sub(swap);
    for i in 0..5 {
        let t = mask & (a.0[i] ^ b.0[i]);
        a.0[i] ^= t;
        b.0[i] ^= t;
    }
}
