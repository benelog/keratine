//! Arithmetic modulo p = 2^255 - 19 in five 51-bit limbs, for X25519.
//!
//! Every operation does the same steps whatever the values: products are summed in `u128` and carried in a fixed
//! order, and nothing branches on a limb or uses one as an index. The arithmetic on limbs is written with `wrapping_*`
//! so that the dialect's overflow checks, which would be branches on secret values, are not compiled in; the comments
//! give the bounds that keep every sum from wrapping.

const MASK_51: u64 = (1 << 51) - 1;

/// 4p in limbs: 4 · (2^51 - 19), then 4 · (2^51 - 1) four times.
const FOUR_P: [u64; 5] = [(1 << 53) - 76, (1 << 53) - 4, (1 << 53) - 4, (1 << 53) - 4, (1 << 53) - 4];

/// An element of the field, with limbs that may run a few bits past 51 between carries.
#[derive(Clone, Copy)]
pub(crate) struct Fe(pub(crate) [u64; 5]);

fn load_64(bytes: &[u8; 32], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

/// The sum of the products of five pairs of limbs. With limbs below 2^54 and factors below 2^59, it stays below 2^116.
fn dot(a: &[u64; 5], b: [u64; 5]) -> u128 {
    let mut sum = 0u128;
    for i in 0..5 {
        sum = sum.wrapping_add((a[i] as u128).wrapping_mul(b[i] as u128));
    }
    sum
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

    /// Carries each limb into the next, and the top one back into the bottom times 19. With limbs below 2^63 on the
    /// way in, they leave below 2^51, but for the second, which may reach 2^51 + 2^16.
    fn carry(self) -> Fe {
        let mut h = self.0;
        for i in 0..4 {
            h[i + 1] = h[i + 1].wrapping_add(h[i] >> 51);
            h[i] &= MASK_51;
        }
        h[0] = h[0].wrapping_add((h[4] >> 51).wrapping_mul(19));
        h[4] &= MASK_51;
        h[1] = h[1].wrapping_add(h[0] >> 51);
        h[0] &= MASK_51;
        Fe(h)
    }

    /// The canonical 32 little-endian bytes: fully reduced below p.
    pub(crate) fn to_bytes(self) -> [u8; 32] {
        let mut h = self.carry().carry().0;
        // h is now below 2^255 + 2^51. q is 1 if h is at least p, found by adding 19 and seeing whether that carries
        // past 2^255; then h + 19q, cut to 255 bits, is h - pq.
        let mut q = h[0].wrapping_add(19) >> 51;
        for i in 1..5 {
            q = h[i].wrapping_add(q) >> 51;
        }
        h[0] = h[0].wrapping_add(q.wrapping_mul(19));
        for i in 0..4 {
            h[i + 1] = h[i + 1].wrapping_add(h[i] >> 51);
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

    /// The sum, not carried: limbs below 2^52 on the way in leave below 2^53.
    pub(crate) fn add(self, other: Fe) -> Fe {
        let mut h = self.0;
        for i in 0..5 {
            h[i] = h[i].wrapping_add(other.0[i]);
        }
        Fe(h)
    }

    /// `self - other`, computed as `self + 4p - other` so that no limb goes below zero, then carried. The ladder
    /// subtracts only products, whose limbs are below 2^52, and 4p's are at least 2^53 - 76.
    pub(crate) fn sub(self, other: Fe) -> Fe {
        let mut h = self.0;
        for i in 0..5 {
            h[i] = h[i].wrapping_add(FOUR_P[i]).wrapping_sub(other.0[i]);
        }
        Fe(h).carry()
    }

    /// The product, with what passes 2^255 folded back in times 19. Limbs below 2^54 keep every sum below 2^116.
    pub(crate) fn mul(self, other: Fe) -> Fe {
        let a = &self.0;
        let [b0, b1, b2, b3, b4] = other.0;
        let (c1, c2, c3, c4) = (b1.wrapping_mul(19), b2.wrapping_mul(19), b3.wrapping_mul(19), b4.wrapping_mul(19));
        reduce_wide([
            dot(a, [b0, c4, c3, c2, c1]),
            dot(a, [b1, b0, c4, c3, c2]),
            dot(a, [b2, b1, b0, c4, c3]),
            dot(a, [b3, b2, b1, b0, c4]),
            dot(a, [b4, b3, b2, b1, b0]),
        ])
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

    /// Multiplies by a constant below 2^17.
    pub(crate) fn mul_small(self, factor: u64) -> Fe {
        let mut wide = [0u128; 5];
        for i in 0..5 {
            wide[i] = (self.0[i] as u128).wrapping_mul(factor as u128);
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

/// Carries five sums below 2^117 into 51-bit limbs; what passes 2^255 comes back times 19. The top carry is below
/// 2^67, so the bottom sum stays below 2^72, and the limbs leave below 2^51, but for the second, below 2^51 + 2^21.
fn reduce_wide(r: [u128; 5]) -> Fe {
    let mask = MASK_51 as u128;
    let mut r = r;
    for i in 0..4 {
        r[i + 1] = r[i + 1].wrapping_add(r[i] >> 51);
        r[i] &= mask;
    }
    let bottom = r[0].wrapping_add((r[4] >> 51).wrapping_mul(19));
    r[4] &= mask;
    let h0 = (bottom & mask) as u64;
    let h1 = (r[1] as u64).wrapping_add((bottom >> 51) as u64);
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
