use std::fs::File;
use std::io::Read;

use crate::{BigUint, PublicKey, RsaError};

/// The hash that OAEP and its mask generation (MGF1) use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OaepHash {
    Sha1,
    Sha256,
}

impl OaepHash {
    pub fn length(self) -> usize {
        match self {
            OaepHash::Sha1 => 20,
            OaepHash::Sha256 => 32,
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            OaepHash::Sha1 => kera_sha::sha1(data).to_vec(),
            OaepHash::Sha256 => kera_sha::sha256(data).to_vec(),
        }
    }
}

/// MGF1 (RFC 8017, B.2.1) with OAEP's hash.
pub(crate) fn mgf1(hash: OaepHash, seed: &[u8], length: usize) -> Vec<u8> {
    mgf1_with(|data| hash.digest(data), seed, length)
}

/// MGF1 (RFC 8017, B.2.1): hashes of the seed and a counter, joined and cut to `length`.
pub(crate) fn mgf1_with<F: Fn(&[u8]) -> Vec<u8>>(digest: F, seed: &[u8], length: usize) -> Vec<u8> {
    let mut mask = Vec::with_capacity(length + 64);
    let mut counter: u32 = 0;
    let mut input = seed.to_vec();
    while mask.len() < length {
        input.truncate(seed.len());
        input.extend_from_slice(&counter.to_be_bytes());
        mask.extend_from_slice(&digest(&input));
        counter = counter.wrapping_add(1);
    }
    mask.truncate(length);
    mask
}

/// RSAES-OAEP-ENCRYPT (RFC 8017, 7.1.1) with a seed that the caller gives, as long as the hash.
///
/// The seed has to be fresh and random for each message; `encrypt_oaep_random` takes one from the system.
pub fn encrypt_oaep(key: &PublicKey, hash: OaepHash, label: &[u8], message: &[u8], seed: &[u8]) -> Result<Vec<u8>, RsaError> {
    let size = key.size();
    let digest_length = hash.length();
    if seed.len() != digest_length {
        return Err(RsaError::new("the OAEP seed is not as long as the hash"));
    }
    if message.len() + 2 * digest_length + 2 > size {
        return Err(RsaError::new("the message is too long for the RSA key"));
    }

    let mut block = hash.digest(label);
    block.resize(size - message.len() - digest_length - 2, 0);
    block.push(0x01);
    block.extend_from_slice(message);

    let block_mask = mgf1(hash, seed, block.len());
    for i in 0..block.len() {
        block[i] ^= block_mask[i];
    }
    let seed_mask = mgf1(hash, &block, digest_length);
    let mut encoded = Vec::with_capacity(size);
    encoded.push(0x00);
    for i in 0..digest_length {
        encoded.push(seed[i] ^ seed_mask[i]);
    }
    encoded.extend_from_slice(&block);

    let ciphertext = BigUint::from_be_bytes(&encoded).mod_pow(key.exponent(), key.modulus());
    match ciphertext.to_be_bytes_padded(size) {
        Some(bytes) => Ok(bytes),
        None => Err(RsaError::new("the ciphertext is longer than the key")),
    }
}

/// `encrypt_oaep` with a seed from `/dev/urandom`.
pub fn encrypt_oaep_random(key: &PublicKey, hash: OaepHash, label: &[u8], message: &[u8]) -> Result<Vec<u8>, RsaError> {
    let seed = random_bytes(hash.length())?;
    encrypt_oaep(key, hash, label, message, &seed)
}

/// `length` bytes from the kernel's random source.
pub fn random_bytes(length: usize) -> Result<Vec<u8>, RsaError> {
    let mut bytes = vec![0u8; length];
    let mut source = match File::open("/dev/urandom") {
        Ok(source) => source,
        Err(_) => return Err(RsaError::new("cannot open /dev/urandom")),
    };
    if source.read_exact(&mut bytes).is_err() {
        return Err(RsaError::new("cannot read /dev/urandom"));
    }
    Ok(bytes)
}
