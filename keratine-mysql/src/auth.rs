//! The answers to a server's authentication challenge.

use kera_rsa::{encrypt_oaep_random, OaepHash, PublicKey};
use keratine_db::DbError;

pub(crate) const NATIVE: &str = "mysql_native_password";
pub(crate) const CACHING_SHA2: &str = "caching_sha2_password";

/// `SHA1(password) XOR SHA1(scramble + SHA1(SHA1(password)))`.
pub(crate) fn native_password(password: &str, scramble: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let stage1 = kera_sha::sha1(password.as_bytes());
    let stage2 = kera_sha::sha1(&stage1);
    let mut hasher = kera_sha::Sha1::new();
    hasher.update(scramble);
    hasher.update(&stage2);
    let mask = hasher.finish();
    let mut out = Vec::with_capacity(20);
    for i in 0..20 {
        out.push(stage1[i] ^ mask[i]);
    }
    out
}

/// `SHA256(password) XOR SHA256(SHA256(SHA256(password)) + scramble)`, the fast path of `caching_sha2_password`.
pub(crate) fn caching_sha2_password(password: &str, scramble: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let stage1 = kera_sha::sha256(password.as_bytes());
    let stage2 = kera_sha::sha256(&stage1);
    let mut hasher = kera_sha::Sha256::new();
    hasher.update(&stage2);
    hasher.update(scramble);
    let mask = hasher.finish();
    let mut out = Vec::with_capacity(32);
    for i in 0..32 {
        out.push(stage1[i] ^ mask[i]);
    }
    out
}

/// The first answer for `plugin`.
pub(crate) fn scramble_for(plugin: &str, password: &str, scramble: &[u8]) -> Result<Vec<u8>, DbError> {
    match plugin {
        NATIVE => Ok(native_password(password, scramble)),
        CACHING_SHA2 => Ok(caching_sha2_password(password, scramble)),
        other => Err(DbError::connection(&format!("the server asks for authentication by {}, which this driver doesn't support", other))),
    }
}

/// The password, NUL-terminated and XORed with the scramble, encrypted to the server's key with RSA-OAEP (SHA-1),
/// for `caching_sha2_password`'s full authentication.
pub(crate) fn encrypted_password(password: &str, scramble: &[u8], pem: &str) -> Result<Vec<u8>, DbError> {
    let key = PublicKey::from_pem(pem).map_err(|e| DbError::connection(&format!("the server's RSA key: {}", e)))?;
    let mut message: Vec<u8> = password.as_bytes().to_vec();
    message.push(0);
    if !scramble.is_empty() {
        for i in 0..message.len() {
            message[i] ^= scramble[i % scramble.len()];
        }
    }
    encrypt_oaep_random(&key, OaepHash::Sha1, b"", &message).map_err(|e| DbError::connection(&format!("cannot encrypt the password: {}", e)))
}
