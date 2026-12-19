//! The key schedule (RFC 8446, 7.1): HKDF over the suite's hash, HKDF-Expand-Label, Derive-Secret, and the traffic
//! keys of each direction.

use crate::error::TlsError;

/// The hash of a cipher suite, which HKDF, the transcript and Finished use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hash {
    Sha256,
    Sha384,
}

impl Hash {
    pub(crate) fn length(self) -> usize {
        match self {
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
        }
    }

    pub(crate) fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => kera_sha::sha256(data).to_vec(),
            Hash::Sha384 => kera_sha::sha384(data).to_vec(),
        }
    }

    pub(crate) fn hmac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => kera_sha::hmac_sha256(key, data).to_vec(),
            Hash::Sha384 => kera_sha::hmac_sha384(key, data).to_vec(),
        }
    }

    pub(crate) fn extract(self, salt: &[u8], ikm: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => kera_sha::hkdf_sha256_extract(salt, ikm).to_vec(),
            Hash::Sha384 => kera_sha::hkdf_sha384_extract(salt, ikm).to_vec(),
        }
    }

    pub(crate) fn expand(self, prk: &[u8], info: &[u8], length: usize) -> Result<Vec<u8>, TlsError> {
        let expanded = match self {
            Hash::Sha256 => kera_sha::hkdf_sha256_expand(prk, info, length),
            Hash::Sha384 => kera_sha::hkdf_sha384_expand(prk, info, length),
        };
        expanded.map_err(|_| TlsError::internal("HKDF-Expand was asked for too much"))
    }
}

/// HkdfLabel (RFC 8446, 7.1): the length, `"tls13 " + label` and the context, each with its length.
pub(crate) fn hkdf_label(label: &[u8], context: &[u8], length: usize) -> Vec<u8> {
    let mut info = Vec::with_capacity(4 + 6 + label.len() + context.len());
    info.push((length >> 8) as u8);
    info.push(length as u8);
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    info
}

/// HKDF-Expand-Label(secret, label, context, length).
pub(crate) fn expand_label(hash: Hash, secret: &[u8], label: &[u8], context: &[u8], length: usize) -> Result<Vec<u8>, TlsError> {
    hash.expand(secret, &hkdf_label(label, context, length), length)
}

/// Derive-Secret(secret, label, messages), given the hash of the messages.
pub(crate) fn derive_secret(hash: Hash, secret: &[u8], label: &[u8], transcript_hash: &[u8]) -> Result<Vec<u8>, TlsError> {
    expand_label(hash, secret, label, transcript_hash, hash.length())
}

/// A secret of the key schedule, wiped when it is dropped. A move keeps the bytes where they are, on the heap.
pub(crate) struct Secret(Vec<u8>);

impl Secret {
    pub(crate) fn new(bytes: Vec<u8>) -> Secret {
        Secret(bytes)
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.0);
    }
}

/// The secrets of one handshake, as the schedule makes them in turn.
pub(crate) struct Schedule {
    pub(crate) hash: Hash,
    pub(crate) handshake_secret: Secret,
    pub(crate) client_handshake: Secret,
    pub(crate) server_handshake: Secret,
}

impl Schedule {
    /// From the (EC)DHE shared secret and the hash of ClientHello..ServerHello. With no PSK, the early secret is
    /// HKDF-Extract of zeros.
    pub(crate) fn handshake(hash: Hash, shared_secret: &[u8], hello_hash: &[u8]) -> Result<Schedule, TlsError> {
        let zeros = vec![0u8; hash.length()];
        let early = Secret::new(hash.extract(&[], &zeros));
        let derived = Secret::new(derive_secret(hash, early.bytes(), b"derived", &hash.digest(&[]))?);
        let handshake_secret = Secret::new(hash.extract(derived.bytes(), shared_secret));
        let client_handshake = Secret::new(derive_secret(hash, handshake_secret.bytes(), b"c hs traffic", hello_hash)?);
        let server_handshake = Secret::new(derive_secret(hash, handshake_secret.bytes(), b"s hs traffic", hello_hash)?);
        Ok(Schedule { hash, handshake_secret, client_handshake, server_handshake })
    }

    /// The master secret.
    pub(crate) fn master(&self) -> Result<Secret, TlsError> {
        let hash = self.hash;
        let derived = Secret::new(derive_secret(hash, self.handshake_secret.bytes(), b"derived", &hash.digest(&[]))?);
        Ok(Secret::new(hash.extract(derived.bytes(), &vec![0u8; hash.length()])))
    }
}

/// verify_data of Finished: HMAC(finished_key, transcript hash), with finished_key from the sender's handshake
/// traffic secret.
pub(crate) fn finished_data(hash: Hash, traffic_secret: &[u8], transcript_hash: &[u8]) -> Result<Vec<u8>, TlsError> {
    let key = Secret::new(expand_label(hash, traffic_secret, b"finished", &[], hash.length())?);
    Ok(hash.hmac(key.bytes(), transcript_hash))
}

/// The next application traffic secret, for KeyUpdate (RFC 8446, 7.2).
pub(crate) fn next_traffic_secret(hash: Hash, secret: &[u8]) -> Result<Secret, TlsError> {
    Ok(Secret::new(expand_label(hash, secret, b"traffic upd", &[], hash.length())?))
}
