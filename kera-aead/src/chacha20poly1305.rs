//! The ChaCha20-Poly1305 AEAD (RFC 8439, section 2.8).

use crate::poly1305::Poly1305;
use crate::{chacha20, equal_in_constant_time, AeadError, TAG_LENGTH};

/// The most plaintext that one nonce may cover: the block counter runs from 1 to 2^32 - 1.
const MAX_PLAINTEXT: u64 = ((1u64 << 32) - 1) * 64;

/// ChaCha20-Poly1305: a 32-byte key, a 12-byte nonce and a 16-byte tag.
#[derive(Clone)]
pub struct ChaCha20Poly1305 {
    key: [u8; 32],
}

/// The key is wiped when it goes.
impl Drop for ChaCha20Poly1305 {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.key);
    }
}

impl ChaCha20Poly1305 {
    pub fn new(key: &[u8; 32]) -> ChaCha20Poly1305 {
        ChaCha20Poly1305 { key: *key }
    }

    /// A key from a slice, which has to be 32 bytes long.
    pub fn from_slice(key: &[u8]) -> Result<ChaCha20Poly1305, AeadError> {
        match <[u8; 32]>::try_from(key) {
            Ok(key) => Ok(ChaCha20Poly1305::new(&key)),
            Err(_) => Err(AeadError::KeyLength),
        }
    }

    /// The tag over the associated data and the ciphertext, each padded to 16 bytes, then their lengths, under the
    /// one-time key from block 0 of the key stream (RFC 8439, 2.6 and 2.8).
    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let mut first = chacha20::block(&self.key, 0, nonce);
        let mut one_time_key = [0u8; 32];
        one_time_key.copy_from_slice(&first[..32]);
        let mut mac = Poly1305::new(&one_time_key);
        kera_wipe::wipe(&mut first);
        kera_wipe::wipe(&mut one_time_key);
        let zeros = [0u8; 16];
        mac.update(aad);
        mac.update(&zeros[..(16 - aad.len() % 16) % 16]);
        mac.update(ciphertext);
        mac.update(&zeros[..(16 - ciphertext.len() % 16) % 16]);
        mac.update(&(aad.len() as u64).to_le_bytes());
        mac.update(&(ciphertext.len() as u64).to_le_bytes());
        mac.finish()
    }

    /// The ciphertext followed by the 16-byte tag. The nonce must never repeat under one key.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, AeadError> {
        if plaintext.len() as u64 > MAX_PLAINTEXT {
            return Err(AeadError::TooLong);
        }
        let mut sealed = Vec::with_capacity(plaintext.len() + TAG_LENGTH);
        sealed.extend_from_slice(plaintext);
        chacha20::apply_key_stream(&self.key, 1, nonce, &mut sealed);
        let tag = self.tag(nonce, aad, &sealed);
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }

    /// The plaintext, if the tag at the end of `sealed` is right; otherwise only an error.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AeadError> {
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
        chacha20::apply_key_stream(&self.key, 1, nonce, &mut plaintext);
        Ok(plaintext)
    }
}
