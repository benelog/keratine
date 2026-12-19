//! The Poly1305 one-time authenticator (RFC 8439, section 2.5), in five 26-bit limbs with 64-bit products.
//!
//! The limbs are carried the same way whatever their values, and the last reduction picks `h` or `h - p` by a
//! mask, so the time depends only on the message's length.

const MASK_26: u32 = 0x03ff_ffff;

fn word_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The sum of the products of five pairs of limbs.
fn dot(a: &[u64; 5], b: [u64; 5]) -> u64 {
    let mut sum = 0u64;
    for i in 0..5 {
        sum = sum.wrapping_add(a[i].wrapping_mul(b[i]));
    }
    sum
}

pub(crate) struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u32; 4],
    buffer: [u8; 16],
    filled: usize,
}

/// The one-time key would let anyone forge a tag for this message, so it is wiped.
impl Drop for Poly1305 {
    fn drop(&mut self) {
        kera_wipe::wipe_u32(&mut self.r);
        kera_wipe::wipe_u32(&mut self.pad);
        kera_wipe::wipe(&mut self.buffer);
    }
}

impl Poly1305 {
    /// A fresh authenticator under a one-time key: `r`, which is clamped, then `s`.
    pub(crate) fn new(key: &[u8; 32]) -> Poly1305 {
        let r = [
            word_at(key, 0) & 0x03ff_ffff,
            (word_at(key, 3) >> 2) & 0x03ff_ff03,
            (word_at(key, 6) >> 4) & 0x03ff_c0ff,
            (word_at(key, 9) >> 6) & 0x03f0_3fff,
            (word_at(key, 12) >> 8) & 0x000f_ffff,
        ];
        let pad = [word_at(key, 16), word_at(key, 20), word_at(key, 24), word_at(key, 28)];
        Poly1305 { r, h: [0; 5], pad, buffer: [0; 16], filled: 0 }
    }

    /// Adds a 16-byte block, with 2^128 added when `high_bit` is 2^24 (a full block; a partial one is padded by the
    /// caller and passes 0), and multiplies by `r` modulo 2^130 - 5.
    ///
    /// The arithmetic is written with `wrapping_*` so that no overflow check, which would branch on secret values, is
    /// compiled in. The limbs of `h` come in below 2^27 and those of `r` below 2^26, so each of the five products
    /// summed for a limb is below 2^56, and no sum wraps.
    fn block(&mut self, block: &[u8; 16], high_bit: u32) {
        let r = self.r.map(|limb| limb as u64);
        let s = [0, r[1].wrapping_mul(5), r[2].wrapping_mul(5), r[3].wrapping_mul(5), r[4].wrapping_mul(5)];
        let h = [
            self.h[0].wrapping_add(word_at(block, 0) & MASK_26) as u64,
            self.h[1].wrapping_add((word_at(block, 3) >> 2) & MASK_26) as u64,
            self.h[2].wrapping_add((word_at(block, 6) >> 4) & MASK_26) as u64,
            self.h[3].wrapping_add((word_at(block, 9) >> 6) & MASK_26) as u64,
            self.h[4].wrapping_add((word_at(block, 12) >> 8) | high_bit) as u64,
        ];
        let mut d = [
            dot(&h, [r[0], s[4], s[3], s[2], s[1]]),
            dot(&h, [r[1], r[0], s[4], s[3], s[2]]),
            dot(&h, [r[2], r[1], r[0], s[4], s[3]]),
            dot(&h, [r[3], r[2], r[1], r[0], s[4]]),
            dot(&h, [r[4], r[3], r[2], r[1], r[0]]),
        ];
        for i in 0..4 {
            d[i + 1] = d[i + 1].wrapping_add(d[i] >> 26);
        }
        let mut next = d.map(|limb| (limb as u32) & MASK_26);
        // The top carry is below 2^30, so five times it fits in 32 bits.
        next[0] = next[0].wrapping_add(((d[4] >> 26) as u32).wrapping_mul(5));
        next[1] = next[1].wrapping_add(next[0] >> 26);
        next[0] &= MASK_26;
        self.h = next;
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        for &byte in data {
            self.buffer[self.filled] = byte;
            self.filled += 1;
            if self.filled == 16 {
                let block = self.buffer;
                self.block(&block, 1 << 24);
                self.filled = 0;
            }
        }
    }

    /// The 16-byte tag: a last partial block with a 1 byte after it, then `h` fully reduced, plus `s`, modulo 2^128.
    pub(crate) fn finish(mut self) -> [u8; 16] {
        if self.filled > 0 {
            let mut block = [0u8; 16];
            block[..self.filled].copy_from_slice(&self.buffer[..self.filled]);
            block[self.filled] = 1;
            self.block(&block, 0);
        }
        let [mut h0, mut h1, mut h2, mut h3, mut h4] = self.h;
        h2 = h2.wrapping_add(h1 >> 26);
        h1 &= MASK_26;
        h3 = h3.wrapping_add(h2 >> 26);
        h2 &= MASK_26;
        h4 = h4.wrapping_add(h3 >> 26);
        h3 &= MASK_26;
        h0 = h0.wrapping_add((h4 >> 26).wrapping_mul(5));
        h4 &= MASK_26;
        h1 = h1.wrapping_add(h0 >> 26);
        h0 &= MASK_26;

        // g = h + 5 - 2^130, which is h - p; its sign picks h or g.
        let mut g0 = h0.wrapping_add(5);
        let mut g1 = h1.wrapping_add(g0 >> 26);
        g0 &= MASK_26;
        let mut g2 = h2.wrapping_add(g1 >> 26);
        g1 &= MASK_26;
        let mut g3 = h3.wrapping_add(g2 >> 26);
        g2 &= MASK_26;
        let g4 = h4.wrapping_add(g3 >> 26).wrapping_sub(1 << 26);
        g3 &= MASK_26;
        let keep_g = (g4 >> 31).wrapping_sub(1);
        let keep_h = !keep_g;
        h0 = (h0 & keep_h) | (g0 & keep_g);
        h1 = (h1 & keep_h) | (g1 & keep_g);
        h2 = (h2 & keep_h) | (g2 & keep_g);
        h3 = (h3 & keep_h) | (g3 & keep_g);
        h4 = (h4 & keep_h) | (g4 & keep_g);

        let words = [h0 | (h1 << 26), (h1 >> 6) | (h2 << 20), (h2 >> 12) | (h3 << 14), (h3 >> 18) | (h4 << 8)];
        let mut tag = [0u8; 16];
        let mut carry = 0u64;
        for i in 0..4 {
            let sum = (words[i] as u64).wrapping_add(self.pad[i] as u64).wrapping_add(carry);
            tag[4 * i..4 * i + 4].copy_from_slice(&(sum as u32).to_le_bytes());
            carry = sum >> 32;
        }
        tag
    }
}
