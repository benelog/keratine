//! AES-GCM (NIST SP 800-38D) with 12-byte nonces and 16-byte tags, as TLS 1.3 uses it.

use crate::aes::Aes;
use crate::{equal_in_constant_time, AeadError, TAG_LENGTH};

/// The most plaintext that one nonce may cover: 2^32 - 2 blocks, since the 32-bit counter starts at 2.
const MAX_PLAINTEXT: u64 = ((1u64 << 32) - 2) * 16;

/// Multiplies two elements of GF(2^128) as GCM defines them, with the first bit of a block as the coefficient of x^0.
///
/// Each of `x`'s 128 bits picks by a mask whether `v` is added, and `v`'s low bit picks the reduction by a mask, so
/// no branch depends on either value.
fn multiply(x: u128, y: u128) -> u128 {
    let mut product = 0u128;
    let mut v = y;
    for i in 0..128 {
        let bit = (x >> (127 - i)) & 1;
        product ^= v & 0u128.wrapping_sub(bit);
        let low = v & 1;
        v = (v >> 1) ^ ((0xe1u128 << 120) & 0u128.wrapping_sub(low));
    }
    product
}

/// The bytes as a block, padded with zeros to 16.
fn block_of(bytes: &[u8]) -> u128 {
    let mut block = [0u8; 16];
    block[..bytes.len()].copy_from_slice(bytes);
    u128::from_be_bytes(block)
}

/// GHASH over the associated data and the ciphertext, each padded to a block, then their lengths in bits.
fn ghash(key: u128, aad: &[u8], ciphertext: &[u8]) -> u128 {
    let mut hash = 0u128;
    for chunk in aad.chunks(16) {
        hash = multiply(hash ^ block_of(chunk), key);
    }
    for chunk in ciphertext.chunks(16) {
        hash = multiply(hash ^ block_of(chunk), key);
    }
    let lengths = ((aad.len() as u128 * 8) << 64) | (ciphertext.len() as u128 * 8);
    multiply(hash ^ lengths, key)
}

/// AES-GCM under one expanded key, whatever its size.
#[derive(Clone)]
struct Gcm {
    aes: Aes,
    hash_key: [u8; 16],
}

/// H lets anyone forge tags, so it is wiped with the key; `Aes` wipes its own round keys.
impl Drop for Gcm {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.hash_key);
    }
}

impl Gcm {
    fn new(aes: Aes) -> Gcm {
        let hash_key = aes.encrypt_block(&[0u8; 16]);
        Gcm { aes, hash_key }
    }

    /// The counter block: the nonce, then a 32-bit big-endian counter.
    fn counter_block(nonce: &[u8; 12], counter: u32) -> [u8; 16] {
        let mut block = [0u8; 16];
        block[..12].copy_from_slice(nonce);
        block[12..].copy_from_slice(&counter.to_be_bytes());
        block
    }

    /// XORs the key stream that starts at counter 2 into `data`.
    fn apply_key_stream(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut counter: u32 = 2;
        for chunk in data.chunks_mut(16) {
            let stream = self.aes.encrypt_block(&Gcm::counter_block(nonce, counter));
            for i in 0..chunk.len() {
                chunk[i] ^= stream[i];
            }
            counter = counter.wrapping_add(1);
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let mask = u128::from_be_bytes(self.aes.encrypt_block(&Gcm::counter_block(nonce, 1)));
        (ghash(u128::from_be_bytes(self.hash_key), aad, ciphertext) ^ mask).to_be_bytes()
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
