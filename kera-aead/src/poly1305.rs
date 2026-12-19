//! The Poly1305 one-time authenticator (RFC 8439, section 2.5), in five 26-bit limbs with 64-bit products.
//!
//! The limbs are carried the same way whatever their values, and the last reduction picks `h` or `h - p` by a
//! mask, so the time depends only on the message's length.

const MASK_26: u32 = 0x03ff_ffff;

fn word_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(crate) struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u32; 4],
    buffer: [u8; 16],
    filled: usize,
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

    /// Adds a 16-byte block, with 2^128 added if `full`, or 2^(8·length) placed by the caller if not, and multiplies
    /// by `r` modulo 2^130 - 5.
    fn block(&mut self, block: &[u8; 16], high_bit: u32) {
        let [r0, r1, r2, r3, r4] = self.r;
        let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
        let h0 = self.h[0].wrapping_add(word_at(block, 0) & MASK_26) as u64;
        let h1 = self.h[1].wrapping_add((word_at(block, 3) >> 2) & MASK_26) as u64;
        let h2 = self.h[2].wrapping_add((word_at(block, 6) >> 4) & MASK_26) as u64;
        let h3 = self.h[3].wrapping_add((word_at(block, 9) >> 6) & MASK_26) as u64;
        let h4 = self.h[4].wrapping_add((word_at(block, 12) >> 8) | high_bit) as u64;
        let (r0, r1, r2, r3, r4) = (r0 as u64, r1 as u64, r2 as u64, r3 as u64, r4 as u64);
        let (s1, s2, s3, s4) = (s1 as u64, s2 as u64, s3 as u64, s4 as u64);

        let d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        d1 += d0 >> 26;
        let mut n0 = (d0 as u32) & MASK_26;
        d2 += d1 >> 26;
        let mut n1 = (d1 as u32) & MASK_26;
        d3 += d2 >> 26;
        let n2 = (d2 as u32) & MASK_26;
        d4 += d3 >> 26;
        let n3 = (d3 as u32) & MASK_26;
        let carry = (d4 >> 26) as u32;
        let n4 = (d4 as u32) & MASK_26;
        n0 = n0.wrapping_add(carry.wrapping_mul(5));
        n1 = n1.wrapping_add(n0 >> 26);
        n0 &= MASK_26;
        self.h = [n0, n1, n2, n3, n4];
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
            let sum = words[i] as u64 + self.pad[i] as u64 + carry;
            tag[4 * i..4 * i + 4].copy_from_slice(&(sum as u32).to_le_bytes());
            carry = sum >> 32;
        }
        tag
    }
}
