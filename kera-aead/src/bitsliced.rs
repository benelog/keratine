//! AES bitsliced, on four blocks at once in eight `u64`s, or on sixteen in eight vectors of four `u64`s, which is how
//! GCM's counter mode runs it.
//!
//! The 512 bits of four blocks are spread over eight `u64`s so that word `i` holds bit `i` of every byte, and the
//! S-box is then a circuit of 113 XORs, ANDs and NOTs on whole words (Boyar and Peralta's, as BearSSL's `aes_ct64`
//! uses it). ShiftRows and MixColumns become shifts and rotations of the words. There is no table and no branch, so
//! no memory index and no jump depends on the key or the data. The layout and the circuit follow BearSSL's
//! `aes_ct64.c` by Thomas Pornin; the tests check them against FIPS 197 and against the byte-wise `Aes`.
//!
//! A `Simd<u64, 4>` holds four such words side by side, one for each group of four blocks, so the same circuit on
//! vectors does sixteen blocks for one block's work; the bulk of GCM's key stream comes from that. The rounds are
//! written out in macros rather than small functions, since a dev build doesn't inline those, and a call for each
//! word of each round cost a third of the time.

use core::simd::Simd;

use crate::aes::Aes;

/// The four bytes of a word, each moved to the low byte of a 16-bit group.
fn spread(word: u32) -> u64 {
    let x = word as u64;
    let x = (x | (x << 16)) & 0x0000_ffff_0000_ffff;
    (x | (x << 8)) & 0x00ff_00ff_00ff_00ff
}

/// The inverse of `spread`, on the low byte of each 16-bit group.
fn compact(x: u64) -> u64 {
    let x = x & 0x00ff_00ff_00ff_00ff;
    let x = (x | (x >> 8)) & 0x0000_ffff_0000_ffff;
    (x | (x >> 16)) & 0xffff_ffff
}

fn word_at(block: &[u8; 16], index: usize) -> u32 {
    u32::from_le_bytes([block[4 * index], block[4 * index + 1], block[4 * index + 2], block[4 * index + 3]])
}

/// Spreads the four little-endian words of one block over two `u64`s, a byte in every other byte: words 0 and 2 in
/// the first, 1 and 3 in the second.
fn interleave_in(block: &[u8; 16]) -> (u64, u64) {
    let (x0, x1) = (spread(word_at(block, 0)), spread(word_at(block, 1)));
    let (x2, x3) = (spread(word_at(block, 2)), spread(word_at(block, 3)));
    (x0 | (x2 << 8), x1 | (x3 << 8))
}

/// The inverse of `interleave_in`, as the block's two little-endian halves.
fn interleave_out(low: u64, high: u64) -> (u64, u64) {
    let (w0, w1) = (compact(low), compact(high));
    let (w2, w3) = (compact(low >> 8), compact(high >> 8));
    (w0 | (w1 << 32), w2 | (w3 << 32))
}

/// Swaps the bits of `a` that `high` selects with those of `b` that `low` selects, `shift` places apart.
fn swap(a: u64, b: u64, low: u64, high: u64, shift: u32) -> (u64, u64) {
    ((a & low) | ((b & low) << shift), ((a & high) >> shift) | (b & high))
}

/// Transposes the eight words as 8x8 bit matrices, so that word `i` gets bit `i` of each byte. It is its own
/// inverse.
fn ortho(q: [u64; 8]) -> [u64; 8] {
    let [mut q0, mut q1, mut q2, mut q3, mut q4, mut q5, mut q6, mut q7] = q;
    const L1: u64 = 0x5555_5555_5555_5555;
    const H1: u64 = 0xaaaa_aaaa_aaaa_aaaa;
    const L2: u64 = 0x3333_3333_3333_3333;
    const H2: u64 = 0xcccc_cccc_cccc_cccc;
    const L4: u64 = 0x0f0f_0f0f_0f0f_0f0f;
    const H4: u64 = 0xf0f0_f0f0_f0f0_f0f0;
    (q0, q1) = swap(q0, q1, L1, H1, 1);
    (q2, q3) = swap(q2, q3, L1, H1, 1);
    (q4, q5) = swap(q4, q5, L1, H1, 1);
    (q6, q7) = swap(q6, q7, L1, H1, 1);
    (q0, q2) = swap(q0, q2, L2, H2, 2);
    (q1, q3) = swap(q1, q3, L2, H2, 2);
    (q4, q6) = swap(q4, q6, L2, H2, 2);
    (q5, q7) = swap(q5, q7, L2, H2, 2);
    (q0, q4) = swap(q0, q4, L4, H4, 4);
    (q1, q5) = swap(q1, q5, L4, H4, 4);
    (q2, q6) = swap(q2, q6, L4, H4, 4);
    (q3, q7) = swap(q3, q7, L4, H4, 4);
    [q0, q1, q2, q3, q4, q5, q6, q7]
}

/// The four blocks in bitsliced form.
fn load(blocks: &[[u8; 16]; 4]) -> [u64; 8] {
    let mut q = [0u64; 8];
    for i in 0..4 {
        let (low, high) = interleave_in(&blocks[i]);
        q[i] = low;
        q[i + 4] = high;
    }
    ortho(q)
}

/// The four blocks back from bitsliced form, as eight little-endian words, two for each block in turn.
fn store(q: [u64; 8]) -> [u64; 8] {
    let q = ortho(q);
    let (a0, a1) = interleave_out(q[0], q[4]);
    let (b0, b1) = interleave_out(q[1], q[5]);
    let (c0, c1) = interleave_out(q[2], q[6]);
    let (d0, d1) = interleave_out(q[3], q[7]);
    [a0, a1, b0, b1, c0, c1, d0, d1]
}

/// The S-box on all 64 bytes at once: a linear map, a shared non-linear core that inverts in GF(2^8) by a tower of
/// subfields, and a linear map that includes AES's affine one (Boyar and Peralta, 2011).
macro_rules! sub_bytes_circuit {
    ($q:expr) => {{
    let q = $q;
    let x0 = q[7];
    let x1 = q[6];
    let x2 = q[5];
    let x3 = q[4];
    let x4 = q[3];
    let x5 = q[2];
    let x6 = q[1];
    let x7 = q[0];

    // The top linear map.
    let y14 = x3 ^ x5;
    let y13 = x0 ^ x6;
    let y9 = x0 ^ x3;
    let y8 = x0 ^ x5;
    let t0 = x1 ^ x2;
    let y1 = t0 ^ x7;
    let y4 = y1 ^ x3;
    let y12 = y13 ^ y14;
    let y2 = y1 ^ x0;
    let y5 = y1 ^ x6;
    let y3 = y5 ^ y8;
    let t1 = x4 ^ y12;
    let y15 = t1 ^ x5;
    let y20 = t1 ^ x1;
    let y6 = y15 ^ x7;
    let y10 = y15 ^ t0;
    let y11 = y20 ^ y9;
    let y7 = x7 ^ y11;
    let y17 = y10 ^ y11;
    let y19 = y10 ^ y8;
    let y16 = t0 ^ y11;
    let y21 = y13 ^ y16;
    let y18 = x0 ^ y16;

    // The non-linear core.
    let t2 = y12 & y15;
    let t3 = y3 & y6;
    let t4 = t3 ^ t2;
    let t5 = y4 & x7;
    let t6 = t5 ^ t2;
    let t7 = y13 & y16;
    let t8 = y5 & y1;
    let t9 = t8 ^ t7;
    let t10 = y2 & y7;
    let t11 = t10 ^ t7;
    let t12 = y9 & y11;
    let t13 = y14 & y17;
    let t14 = t13 ^ t12;
    let t15 = y8 & y10;
    let t16 = t15 ^ t12;
    let t17 = t4 ^ t14;
    let t18 = t6 ^ t16;
    let t19 = t9 ^ t14;
    let t20 = t11 ^ t16;
    let t21 = t17 ^ y20;
    let t22 = t18 ^ y19;
    let t23 = t19 ^ y21;
    let t24 = t20 ^ y18;

    let t25 = t21 ^ t22;
    let t26 = t21 & t23;
    let t27 = t24 ^ t26;
    let t28 = t25 & t27;
    let t29 = t28 ^ t22;
    let t30 = t23 ^ t24;
    let t31 = t22 ^ t26;
    let t32 = t31 & t30;
    let t33 = t32 ^ t24;
    let t34 = t23 ^ t33;
    let t35 = t27 ^ t33;
    let t36 = t24 & t35;
    let t37 = t36 ^ t34;
    let t38 = t27 ^ t36;
    let t39 = t29 & t38;
    let t40 = t25 ^ t39;

    let t41 = t40 ^ t37;
    let t42 = t29 ^ t33;
    let t43 = t29 ^ t40;
    let t44 = t33 ^ t37;
    let t45 = t42 ^ t41;
    let z0 = t44 & y15;
    let z1 = t37 & y6;
    let z2 = t33 & x7;
    let z3 = t43 & y16;
    let z4 = t40 & y1;
    let z5 = t29 & y7;
    let z6 = t42 & y11;
    let z7 = t45 & y17;
    let z8 = t41 & y10;
    let z9 = t44 & y12;
    let z10 = t37 & y3;
    let z11 = t33 & y4;
    let z12 = t43 & y13;
    let z13 = t40 & y5;
    let z14 = t29 & y2;
    let z15 = t42 & y9;
    let z16 = t45 & y14;
    let z17 = t41 & y8;

    // The bottom linear map, with the affine constant 0x63 as the NOTs.
    let t46 = z15 ^ z16;
    let t47 = z10 ^ z11;
    let t48 = z5 ^ z13;
    let t49 = z9 ^ z10;
    let t50 = z2 ^ z12;
    let t51 = z2 ^ z5;
    let t52 = z7 ^ z8;
    let t53 = z0 ^ z3;
    let t54 = z6 ^ z7;
    let t55 = z16 ^ z17;
    let t56 = z12 ^ t48;
    let t57 = t50 ^ t53;
    let t58 = z4 ^ t46;
    let t59 = z3 ^ t54;
    let t60 = t46 ^ t57;
    let t61 = z14 ^ t57;
    let t62 = t52 ^ t58;
    let t63 = t49 ^ t58;
    let t64 = z4 ^ t59;
    let t65 = t61 ^ t62;
    let t66 = z1 ^ t63;
    let s0 = t59 ^ t63;
    let s6 = t56 ^ !t62;
    let s7 = t48 ^ !t60;
    let t67 = t64 ^ t65;
    let s3 = t53 ^ t66;
    let s4 = t51 ^ t66;
    let s5 = t47 ^ t65;
    let s1 = t64 ^ !s3;
    let s2 = t55 ^ !t67;

    [s7, s6, s5, s4, s3, s2, s1, s0]
    }};
}

fn sub_bytes(q: [u64; 8]) -> [u64; 8] {
    sub_bytes_circuit!(q)
}

/// A word of sixteen blocks: lane `j` is the `u64` word of blocks `4j` to `4j + 3`.
type Wide = Simd<u64, 4>;

fn sub_bytes_wide(q: [Wide; 8]) -> [Wide; 8] {
    sub_bytes_circuit!(q)
}

/// A round key, the same in every lane.
fn wide_key(key: &[u64; 8]) -> [Wide; 8] {
    [
        Simd::splat(key[0]),
        Simd::splat(key[1]),
        Simd::splat(key[2]),
        Simd::splat(key[3]),
        Simd::splat(key[4]),
        Simd::splat(key[5]),
        Simd::splat(key[6]),
        Simd::splat(key[7]),
    ]
}

/// `rotate_right` of each lane by a constant.
macro_rules! rotate_wide {
    ($x:expr, $count:expr) => {{
        let x: Wide = $x;
        (x >> $count) | (x << (64 - $count))
    }};
}

/// `shift_row!` of each lane.
macro_rules! shift_row_wide {
    ($x:expr) => {{
        let x: Wide = $x;
        (x & Simd::splat(0x0000_0000_0000_ffff))
            | ((x & Simd::splat(0x0000_0000_fff0_0000)) >> 4)
            | ((x & Simd::splat(0x0000_0000_000f_0000)) << 12)
            | ((x & Simd::splat(0x0000_ff00_0000_0000)) >> 8)
            | ((x & Simd::splat(0x0000_00ff_0000_0000)) << 8)
            | ((x & Simd::splat(0xf000_0000_0000_0000)) >> 12)
            | ((x & Simd::splat(0x0fff_0000_0000_0000)) << 4)
    }};
}

/// `mix_round` of each lane.
fn mix_round_wide(q: [Wide; 8], key: &[Wide; 8]) -> [Wide; 8] {
    let q0 = shift_row_wide!(q[0]);
    let q1 = shift_row_wide!(q[1]);
    let q2 = shift_row_wide!(q[2]);
    let q3 = shift_row_wide!(q[3]);
    let q4 = shift_row_wide!(q[4]);
    let q5 = shift_row_wide!(q[5]);
    let q6 = shift_row_wide!(q[6]);
    let q7 = shift_row_wide!(q[7]);
    let r0 = rotate_wide!(q0, 16);
    let r1 = rotate_wide!(q1, 16);
    let r2 = rotate_wide!(q2, 16);
    let r3 = rotate_wide!(q3, 16);
    let r4 = rotate_wide!(q4, 16);
    let r5 = rotate_wide!(q5, 16);
    let r6 = rotate_wide!(q6, 16);
    let r7 = rotate_wide!(q7, 16);
    let s7 = q7 ^ r7;
    [
        s7 ^ r0 ^ rotate_wide!(q0 ^ r0, 32) ^ key[0],
        q0 ^ r0 ^ s7 ^ r1 ^ rotate_wide!(q1 ^ r1, 32) ^ key[1],
        q1 ^ r1 ^ r2 ^ rotate_wide!(q2 ^ r2, 32) ^ key[2],
        q2 ^ r2 ^ s7 ^ r3 ^ rotate_wide!(q3 ^ r3, 32) ^ key[3],
        q3 ^ r3 ^ s7 ^ r4 ^ rotate_wide!(q4 ^ r4, 32) ^ key[4],
        q4 ^ r4 ^ r5 ^ rotate_wide!(q5 ^ r5, 32) ^ key[5],
        q5 ^ r5 ^ r6 ^ rotate_wide!(q6 ^ r6, 32) ^ key[6],
        q6 ^ r6 ^ r7 ^ rotate_wide!(q7 ^ r7, 32) ^ key[7],
    ]
}

/// The last round of each lane, which has no MixColumns.
fn last_round_wide(q: [Wide; 8], key: &[Wide; 8]) -> [Wide; 8] {
    let q = sub_bytes_wide(q);
    [
        shift_row_wide!(q[0]) ^ key[0],
        shift_row_wide!(q[1]) ^ key[1],
        shift_row_wide!(q[2]) ^ key[2],
        shift_row_wide!(q[3]) ^ key[3],
        shift_row_wide!(q[4]) ^ key[4],
        shift_row_wide!(q[5]) ^ key[5],
        shift_row_wide!(q[6]) ^ key[6],
        shift_row_wide!(q[7]) ^ key[7],
    ]
}

/// ShiftRows on one word: in this layout each row is a 16-bit group, rotated by its own amount. It is a macro so
/// that a round is one function, which a dev build compiles without a call for each word.
macro_rules! shift_row {
    ($x:expr) => {{
        let x: u64 = $x;
        (x & 0x0000_0000_0000_ffff)
            | ((x & 0x0000_0000_fff0_0000) >> 4)
            | ((x & 0x0000_0000_000f_0000) << 12)
            | ((x & 0x0000_ff00_0000_0000) >> 8)
            | ((x & 0x0000_00ff_0000_0000) << 8)
            | ((x & 0xf000_0000_0000_0000) >> 12)
            | ((x & 0x0fff_0000_0000_0000) << 4)
    }};
}

fn shift_rows(q: [u64; 8]) -> [u64; 8] {
    [
        shift_row!(q[0]),
        shift_row!(q[1]),
        shift_row!(q[2]),
        shift_row!(q[3]),
        shift_row!(q[4]),
        shift_row!(q[5]),
        shift_row!(q[6]),
        shift_row!(q[7]),
    ]
}

/// ShiftRows, MixColumns and the round key. In MixColumns the rows of a column are the 16-bit groups of a word, so
/// rotations by 16 and 32 bits reach them, and doubling in GF(2^8) moves each bit plane up by one, with the top plane
/// reducing into planes 0, 1, 3 and 4.
fn mix_round(q: [u64; 8], key: &[u64; 8]) -> [u64; 8] {
    let q0 = shift_row!(q[0]);
    let q1 = shift_row!(q[1]);
    let q2 = shift_row!(q[2]);
    let q3 = shift_row!(q[3]);
    let q4 = shift_row!(q[4]);
    let q5 = shift_row!(q[5]);
    let q6 = shift_row!(q[6]);
    let q7 = shift_row!(q[7]);
    let r0 = q0.rotate_right(16);
    let r1 = q1.rotate_right(16);
    let r2 = q2.rotate_right(16);
    let r3 = q3.rotate_right(16);
    let r4 = q4.rotate_right(16);
    let r5 = q5.rotate_right(16);
    let r6 = q6.rotate_right(16);
    let r7 = q7.rotate_right(16);
    let s7 = q7 ^ r7;
    [
        s7 ^ r0 ^ (q0 ^ r0).rotate_right(32) ^ key[0],
        q0 ^ r0 ^ s7 ^ r1 ^ (q1 ^ r1).rotate_right(32) ^ key[1],
        q1 ^ r1 ^ r2 ^ (q2 ^ r2).rotate_right(32) ^ key[2],
        q2 ^ r2 ^ s7 ^ r3 ^ (q3 ^ r3).rotate_right(32) ^ key[3],
        q3 ^ r3 ^ s7 ^ r4 ^ (q4 ^ r4).rotate_right(32) ^ key[4],
        q4 ^ r4 ^ r5 ^ (q5 ^ r5).rotate_right(32) ^ key[5],
        q5 ^ r5 ^ r6 ^ (q6 ^ r6).rotate_right(32) ^ key[6],
        q6 ^ r6 ^ r7 ^ (q7 ^ r7).rotate_right(32) ^ key[7],
    ]
}

fn add_round_key(q: [u64; 8], key: &[u64; 8]) -> [u64; 8] {
    [q[0] ^ key[0], q[1] ^ key[1], q[2] ^ key[2], q[3] ^ key[3], q[4] ^ key[4], q[5] ^ key[5], q[6] ^ key[6], q[7] ^ key[7]]
}

/// The nonce of GCM's counter blocks, interleaved once for all of them: only the last word, the counter, changes.
pub(crate) struct Counters {
    low: u64,
    high: u64,
}

impl Counters {
    pub(crate) fn new(nonce: &[u8; 12]) -> Counters {
        let mut block = [0u8; 16];
        block[..12].copy_from_slice(nonce);
        let (low, high) = interleave_in(&block);
        Counters { low, high }
    }

    /// The four counter blocks from `first` on, in bitsliced form.
    fn load(&self, first: u32) -> [u64; 8] {
        let mut q = [self.low, self.low, self.low, self.low, self.high, self.high, self.high, self.high];
        for i in 0..4 {
            // The counter is big-endian in the block's last word, which is read little-endian.
            q[i + 4] |= spread(first.wrapping_add(i as u32).swap_bytes()) << 8;
        }
        ortho(q)
    }
}

/// An expanded AES key with each round key in bitsliced form, repeated for the four blocks.
#[derive(Clone)]
pub(crate) struct Bitsliced {
    round_keys: [[u64; 8]; 15],
    rounds: usize,
}

/// The round keys give the key back, so they are wiped when the key goes.
impl Drop for Bitsliced {
    fn drop(&mut self) {
        for key in self.round_keys.iter_mut() {
            kera_wipe::wipe_u64(key);
        }
    }
}

impl Bitsliced {
    pub(crate) fn new(aes: &Aes) -> Bitsliced {
        let mut round_keys = [[0u64; 8]; 15];
        for round in 0..=aes.rounds() {
            let key = aes.round_key(round);
            round_keys[round] = load(&[*key, *key, *key, *key]);
        }
        Bitsliced { round_keys, rounds: aes.rounds() }
    }

    /// Every round on four blocks in bitsliced form.
    fn rounds(&self, q: [u64; 8]) -> [u64; 8] {
        let mut q = add_round_key(q, &self.round_keys[0]);
        for round in 1..self.rounds {
            q = mix_round(sub_bytes(q), &self.round_keys[round]);
        }
        add_round_key(shift_rows(sub_bytes(q)), &self.round_keys[self.rounds])
    }

    /// Encrypts four blocks, and gives them as eight little-endian words, two for each block in turn.
    pub(crate) fn encrypt4(&self, blocks: &[[u8; 16]; 4]) -> [u64; 8] {
        store(self.rounds(load(blocks)))
    }

    /// The key stream of the sixteen counter blocks from `first` on, as four `encrypt_counters` would give it.
    pub(crate) fn encrypt_counters16(&self, counters: &Counters, first: u32) -> [[u64; 8]; 4] {
        let lanes = [
            counters.load(first),
            counters.load(first.wrapping_add(4)),
            counters.load(first.wrapping_add(8)),
            counters.load(first.wrapping_add(12)),
        ];
        let first_key = wide_key(&self.round_keys[0]);
        let mut q = [Simd::splat(0); 8];
        for i in 0..8 {
            q[i] = Simd::from_array([lanes[0][i], lanes[1][i], lanes[2][i], lanes[3][i]]) ^ first_key[i];
        }
        for round in 1..self.rounds {
            q = mix_round_wide(sub_bytes_wide(q), &wide_key(&self.round_keys[round]));
        }
        let q = last_round_wide(q, &wide_key(&self.round_keys[self.rounds]));
        let words = [
            q[0].to_array(),
            q[1].to_array(),
            q[2].to_array(),
            q[3].to_array(),
            q[4].to_array(),
            q[5].to_array(),
            q[6].to_array(),
            q[7].to_array(),
        ];
        let mut out = [[0u64; 8]; 4];
        for lane in 0..4 {
            let mut lane_words = [0u64; 8];
            for i in 0..8 {
                lane_words[i] = words[i][lane];
            }
            out[lane] = store(lane_words);
        }
        out
    }

    /// The key stream of the four counter blocks from `first` on, as `encrypt4` gives it.
    pub(crate) fn encrypt_counters(&self, counters: &Counters, first: u32) -> [u64; 8] {
        store(self.rounds(counters.load(first)))
    }
}
