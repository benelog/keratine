//! AES-GCM (NIST SP 800-38D) with 12-byte nonces and 16-byte tags, as TLS 1.3 uses it.

use crate::aes::Aes;
use crate::bitsliced::{Bitsliced, Counters};
use crate::{equal_in_constant_time, AeadError, TAG_LENGTH};

/// The most plaintext that one nonce may cover: 2^32 - 2 blocks, since the 32-bit counter starts at 2.
const MAX_PLAINTEXT: u64 = ((1u64 << 32) - 2) * 16;

const M0: u64 = 0x1111_1111_1111_1111;
const M1: u64 = 0x2222_2222_2222_2222;
const M2: u64 = 0x4444_4444_4444_4444;
const M3: u64 = 0x8888_8888_8888_8888;

/// The four parts of `y` that `multiply_low` takes, split once for a key's halves.
fn parts(y: u64) -> [u64; 4] {
    [y & M0, y & M1, y & M2, y & M3]
}

/// The low 64 bits of the carry-less product of `x` and `y`, given as its `parts`.
///
/// Each operand is split into four parts whose set bits are four places apart, and the parts are multiplied as
/// integers. A column of a product sums at most 16 bits, and below bit 64 only a column at bit 60 or above has 16,
/// whose carry goes past bit 63; every other carry stays within the three bits above its column, which the masks
/// clear. So the masked sums are the carry-less product. x86-64's `imul` takes the same time whatever its operands.
fn multiply_low(x: u64, y: &[u64; 4]) -> u64 {
    let (x0, x1, x2, x3) = (x & M0, x & M1, x & M2, x & M3);
    let [y0, y1, y2, y3] = *y;
    let z0 = x0.wrapping_mul(y0) ^ x1.wrapping_mul(y3) ^ x2.wrapping_mul(y2) ^ x3.wrapping_mul(y1);
    let z1 = x0.wrapping_mul(y1) ^ x1.wrapping_mul(y0) ^ x2.wrapping_mul(y3) ^ x3.wrapping_mul(y2);
    let z2 = x0.wrapping_mul(y2) ^ x1.wrapping_mul(y1) ^ x2.wrapping_mul(y0) ^ x3.wrapping_mul(y3);
    let z3 = x0.wrapping_mul(y3) ^ x1.wrapping_mul(y2) ^ x2.wrapping_mul(y1) ^ x3.wrapping_mul(y0);
    (z0 & M0) | (z1 & M1) | (z2 & M2) | (z3 & M3)
}

/// The bits of `x` in the opposite order.
fn reverse(x: u64) -> u64 {
    let x = ((x & 0x5555_5555_5555_5555) << 1) | ((x >> 1) & 0x5555_5555_5555_5555);
    let x = ((x & 0x3333_3333_3333_3333) << 2) | ((x >> 2) & 0x3333_3333_3333_3333);
    let x = ((x & 0x0f0f_0f0f_0f0f_0f0f) << 4) | ((x >> 4) & 0x0f0f_0f0f_0f0f_0f0f);
    x.swap_bytes()
}

/// A power of GHASH's key as `products` uses it: each 64-bit half, their XOR, and the three reversed, in parts.
fn halves(key: u128) -> [[u64; 4]; 6] {
    let high = (key >> 64) as u64;
    let low = key as u64;
    [
        parts(low),
        parts(high),
        parts(low ^ high),
        parts(reverse(low)),
        parts(reverse(high)),
        parts(reverse(low ^ high)),
    ]
}

/// The six products of `y`'s halves with a power's, which `reduce` finishes: GCM's multiplication by BearSSL's
/// `ghash_ctmul64` method.
///
/// Read big-endian, a block holds its polynomial bit-reflected, and the carry-less product of two reflected
/// polynomials is their reflected product shifted right by one. Karatsuba's three products of 64-bit halves give the
/// low half of each 128-bit product, and the same products of the reversed halves give the high half, reversed.
fn products(y: u128, h: &[[u64; 4]; 6]) -> [u64; 6] {
    let y1 = (y >> 64) as u64;
    let y0 = y as u64;
    let y0r = reverse(y0);
    let y1r = reverse(y1);
    [
        multiply_low(y0, &h[0]),
        multiply_low(y1, &h[1]),
        multiply_low(y0 ^ y1, &h[2]),
        multiply_low(y0r, &h[3]),
        multiply_low(y1r, &h[4]),
        multiply_low(y0r ^ y1r, &h[5]),
    ]
}

/// The element of GF(2^128) that `products` began: the 256-bit product put together, shifted back by one, and reduced
/// modulo x^128 + x^7 + x^2 + x + 1 by shifts and XORs. Every step is linear, so the products of several blocks may
/// be XORed first and reduced once.
fn reduce(z: [u64; 6]) -> u128 {
    let [z0, z1, z2, z0h, z1h, z2h] = z;
    let z2 = z2 ^ z0 ^ z1;
    let z2h = z2h ^ z0h ^ z1h;
    let z0h = reverse(z0h) >> 1;
    let z1h = reverse(z1h) >> 1;
    let z2h = reverse(z2h) >> 1;

    let v0 = z0;
    let v1 = z0h ^ z2;
    let v2 = z1 ^ z2h;
    let v3 = z1h;
    let v3 = (v3 << 1) | (v2 >> 63);
    let v2 = (v2 << 1) | (v1 >> 63);
    let v1 = (v1 << 1) | (v0 >> 63);
    let v0 = v0 << 1;

    let v2 = v2 ^ v0 ^ (v0 >> 1) ^ (v0 >> 2) ^ (v0 >> 7);
    let v1 = v1 ^ (v0 << 63) ^ (v0 << 62) ^ (v0 << 57);
    let v3 = v3 ^ v1 ^ (v1 >> 1) ^ (v1 >> 2) ^ (v1 >> 7);
    let v2 = v2 ^ (v1 << 63) ^ (v1 << 62) ^ (v1 << 57);
    ((v3 as u128) << 64) | (v2 as u128)
}

/// GHASH's key H and its powers up to H^4, which let four blocks share one reduction.
#[derive(Clone)]
pub(crate) struct HashKey {
    powers: [[[u64; 4]; 6]; 4],
}

/// H lets anyone forge tags, so it is wiped with the key.
impl Drop for HashKey {
    fn drop(&mut self) {
        for power in self.powers.iter_mut() {
            for half in power.iter_mut() {
                kera_wipe::wipe_u64(half);
            }
        }
    }
}

impl HashKey {
    pub(crate) fn new(key: u128) -> HashKey {
        let first = halves(key);
        let square = reduce(products(key, &first));
        let cube = reduce(products(square, &first));
        let fourth = reduce(products(cube, &first));
        HashKey { powers: [first, halves(square), halves(cube), halves(fourth)] }
    }

    /// `y` times H in GF(2^128) as GCM defines it, with the first bit of a block as the coefficient of x^0 (NIST SP
    /// 800-38D, 6.3). No branch and no memory index depends on `y` or H.
    pub(crate) fn multiply(&self, y: u128) -> u128 {
        reduce(products(y, &self.powers[0]))
    }

    /// Four steps of GHASH at once: `(hash ^ b0)·H^4 + b1·H^3 + b2·H^2 + b3·H`, which is what multiplying in each
    /// block in turn gives.
    pub(crate) fn multiply4(&self, hash: u128, blocks: [u128; 4]) -> u128 {
        let a = products(hash ^ blocks[0], &self.powers[3]);
        let b = products(blocks[1], &self.powers[2]);
        let c = products(blocks[2], &self.powers[1]);
        let d = products(blocks[3], &self.powers[0]);
        reduce([
            a[0] ^ b[0] ^ c[0] ^ d[0],
            a[1] ^ b[1] ^ c[1] ^ d[1],
            a[2] ^ b[2] ^ c[2] ^ d[2],
            a[3] ^ b[3] ^ c[3] ^ d[3],
            a[4] ^ b[4] ^ c[4] ^ d[4],
            a[5] ^ b[5] ^ c[5] ^ d[5],
        ])
    }
}

/// The bytes as a block, padded with zeros to 16.
fn block_of(bytes: &[u8]) -> u128 {
    let mut block = [0u8; 16];
    block[..bytes.len()].copy_from_slice(bytes);
    u128::from_be_bytes(block)
}

/// The block that two little-endian words of `Bitsliced`'s output make.
fn block_from_words(first: u64, second: u64) -> u128 {
    ((first.swap_bytes() as u128) << 64) | (second.swap_bytes() as u128)
}

/// GHASH's state after `data`, padded to a block: four blocks at a time, then one at a time.
fn absorb(key: &HashKey, hash: u128, data: &[u8]) -> u128 {
    let mut hash = hash;
    let mut rest = data;
    while rest.len() >= 64 {
        let blocks = [block_of(&rest[..16]), block_of(&rest[16..32]), block_of(&rest[32..48]), block_of(&rest[48..64])];
        hash = key.multiply4(hash, blocks);
        rest = &rest[64..];
    }
    for chunk in rest.chunks(16) {
        hash = key.multiply(hash ^ block_of(chunk));
    }
    hash
}

/// GHASH over the associated data and the ciphertext, each padded to a block, then their lengths in bits.
fn ghash(key: &HashKey, aad: &[u8], ciphertext: &[u8]) -> u128 {
    let hash = absorb(key, absorb(key, 0, aad), ciphertext);
    let lengths = ((aad.len() as u128 * 8) << 64) | (ciphertext.len() as u128 * 8);
    key.multiply(hash ^ lengths)
}

/// AES-GCM under one expanded key, whatever its size. Its parts wipe themselves when it is dropped.
#[derive(Clone)]
struct Gcm {
    aes: Bitsliced,
    hash_key: HashKey,
}

impl Gcm {
    fn new(aes: Aes) -> Gcm {
        let aes = Bitsliced::new(&aes);
        let zeros = aes.encrypt4(&[[0u8; 16]; 4]);
        let hash_key = HashKey::new(block_from_words(zeros[0], zeros[1]));
        Gcm { aes, hash_key }
    }

    /// XORs the key stream that starts at counter 2 into `data`, four blocks at a time, a word at a time where a
    /// chunk is whole.
    fn apply_key_stream(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let counters = Counters::new(nonce);
        let mut counter: u32 = 2;
        for big in data.chunks_mut(256) {
        let streams = self.aes.encrypt_counters16(&counters, counter);
        for (index, chunk) in big.chunks_mut(64).enumerate() {
            let stream = streams[index];
            if chunk.len() == 64 {
                for i in 0..8 {
                    let at = 8 * i;
                    let mut word = [0u8; 8];
                    word.copy_from_slice(&chunk[at..at + 8]);
                    chunk[at..at + 8].copy_from_slice(&(u64::from_le_bytes(word) ^ stream[i]).to_le_bytes());
                }
            } else {
                for i in 0..chunk.len() {
                    chunk[i] ^= (stream[i / 8] >> (8 * (i % 8))) as u8;
                }
            }
        }
            counter = counter.wrapping_add(16);
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let first = self.aes.encrypt_counters(&Counters::new(nonce), 1);
        let mask = block_from_words(first[0], first[1]);
        (ghash(&self.hash_key, aad, ciphertext) ^ mask).to_be_bytes()
    }

    fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, AeadError> {
        if plaintext.len() as u64 > MAX_PLAINTEXT {
            return Err(AeadError::TooLong);
        }
        let mut sealed = Vec::with_capacity(plaintext.len() + TAG_LENGTH);
        sealed.extend_from_slice(plaintext);
        self.apply_key_stream(nonce, &mut sealed);
        let tag = self.tag(nonce, aad, &sealed);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AeadError> {
        if sealed.len() < TAG_LENGTH {
            return Err(AeadError::Forged);
        }
        let (ciphertext, tag) = sealed.split_at(sealed.len() - TAG_LENGTH);
        if ciphertext.len() as u64 > MAX_PLAINTEXT {
            return Err(AeadError::TooLong);
        }
        if !equal_in_constant_time(&self.tag(nonce, aad, ciphertext), tag) {
            return Err(AeadError::Forged);
        }
        let mut plaintext = ciphertext.to_vec();
        self.apply_key_stream(nonce, &mut plaintext);
        Ok(plaintext)
    }
}

/// AES-128-GCM: a 16-byte key, a 12-byte nonce and a 16-byte tag.
#[derive(Clone)]
pub struct Aes128Gcm {
    gcm: Gcm,
}

impl Aes128Gcm {
    pub fn new(key: &[u8; 16]) -> Aes128Gcm {
        Aes128Gcm { gcm: Gcm::new(Aes::new_128(key)) }
    }

    /// A key from a slice, which has to be 16 bytes long.
    pub fn from_slice(key: &[u8]) -> Result<Aes128Gcm, AeadError> {
        match <[u8; 16]>::try_from(key) {
            Ok(key) => Ok(Aes128Gcm::new(&key)),
            Err(_) => Err(AeadError::KeyLength),
        }
    }

    /// The ciphertext followed by the 16-byte tag. The nonce must never repeat under one key.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, AeadError> {
        self.gcm.seal(nonce, aad, plaintext)
    }

    /// The plaintext, if the tag at the end of `sealed` is right; otherwise only an error.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AeadError> {
        self.gcm.open(nonce, aad, sealed)
    }
}

/// AES-256-GCM: a 32-byte key, a 12-byte nonce and a 16-byte tag.
#[derive(Clone)]
pub struct Aes256Gcm {
    gcm: Gcm,
}

impl Aes256Gcm {
    pub fn new(key: &[u8; 32]) -> Aes256Gcm {
        Aes256Gcm { gcm: Gcm::new(Aes::new_256(key)) }
    }

    /// A key from a slice, which has to be 32 bytes long.
    pub fn from_slice(key: &[u8]) -> Result<Aes256Gcm, AeadError> {
        match <[u8; 32]>::try_from(key) {
            Ok(key) => Ok(Aes256Gcm::new(&key)),
            Err(_) => Err(AeadError::KeyLength),
        }
    }

    /// The ciphertext followed by the 16-byte tag. The nonce must never repeat under one key.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, AeadError> {
        self.gcm.seal(nonce, aad, plaintext)
    }

    /// The plaintext, if the tag at the end of `sealed` is right; otherwise only an error.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AeadError> {
        self.gcm.open(nonce, aad, sealed)
    }
}
