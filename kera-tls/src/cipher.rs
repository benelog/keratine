//! The cipher suites, and the record protection of one direction (RFC 8446, 5.2 and 5.3).

use kera_aead::{Aes128Gcm, Aes256Gcm, ChaCha20Poly1305};

use crate::error::{TlsError, BAD_RECORD_MAC};
use crate::schedule::{expand_label, Hash, Secret};

/// The TLS 1.3 cipher suites that this crate's client offers and its server chooses from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CipherSuite {
    /// TLS_AES_128_GCM_SHA256, 0x1301, the one that RFC 8446 makes mandatory.
    Aes128GcmSha256,
    /// TLS_AES_256_GCM_SHA384, 0x1302.
    Aes256GcmSha384,
    /// TLS_CHACHA20_POLY1305_SHA256, 0x1303.
    ChaCha20Poly1305Sha256,
}

impl CipherSuite {
    pub fn code(self) -> u16 {
        match self {
            CipherSuite::Aes128GcmSha256 => 0x1301,
            CipherSuite::Aes256GcmSha384 => 0x1302,
            CipherSuite::ChaCha20Poly1305Sha256 => 0x1303,
        }
    }

    pub fn from_code(code: u16) -> Option<CipherSuite> {
        match code {
            0x1301 => Some(CipherSuite::Aes128GcmSha256),
            0x1302 => Some(CipherSuite::Aes256GcmSha384),
            0x1303 => Some(CipherSuite::ChaCha20Poly1305Sha256),
            _ => None,
        }
    }

    /// The name that RFC 8446 gives it.
    pub fn name(self) -> &'static str {
        match self {
            CipherSuite::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            CipherSuite::Aes256GcmSha384 => "TLS_AES_256_GCM_SHA384",
            CipherSuite::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }

    pub(crate) fn hash(self) -> Hash {
        match self {
            CipherSuite::Aes256GcmSha384 => Hash::Sha384,
            _ => Hash::Sha256,
        }
    }

    fn key_length(self) -> usize {
        match self {
            CipherSuite::Aes128GcmSha256 => 16,
            _ => 32,
        }
    }
}

enum Aead {
    Aes128(Aes128Gcm),
    Aes256(Aes256Gcm),
    ChaCha(ChaCha20Poly1305),
}

/// The largest plaintext of one record (RFC 8446, 5.1).
pub(crate) const MAX_PLAINTEXT: usize = 1 << 14;

/// The largest ciphertext of one record: the plaintext, its content type and padding, and the tag (RFC 8446, 5.2).
pub(crate) const MAX_CIPHERTEXT: usize = MAX_PLAINTEXT + 256;

/// The protection of one direction: its AEAD key, its IV and the sequence number of its next record.
pub(crate) struct Protection {
    aead: Aead,
    iv: [u8; 12],
    sequence: u64,
}

/// The AEAD wipes its own key; the IV goes with it.
impl Drop for Protection {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.iv);
    }
}

impl Protection {
    /// The key and IV that a traffic secret gives (RFC 8446, 7.3).
    pub(crate) fn new(suite: CipherSuite, secret: &[u8]) -> Result<Protection, TlsError> {
        let hash = suite.hash();
        let key = Secret::new(expand_label(hash, secret, b"key", &[], suite.key_length())?);
        let iv_bytes = Secret::new(expand_label(hash, secret, b"iv", &[], 12)?);
        let bad_key = |_| TlsError::internal("a traffic key has the wrong length");
        let aead = match suite {
            CipherSuite::Aes128GcmSha256 => Aead::Aes128(Aes128Gcm::from_slice(key.bytes()).map_err(bad_key)?),
            CipherSuite::Aes256GcmSha384 => Aead::Aes256(Aes256Gcm::from_slice(key.bytes()).map_err(bad_key)?),
            CipherSuite::ChaCha20Poly1305Sha256 => Aead::ChaCha(ChaCha20Poly1305::from_slice(key.bytes()).map_err(bad_key)?),
        };
        let mut iv = [0u8; 12];
        iv.copy_from_slice(iv_bytes.bytes());
        Ok(Protection { aead, iv, sequence: 0 })
    }

    /// The nonce of the next record: the IV XOR the sequence number, big-endian in its last eight bytes. The number
    /// goes up only once the record is sealed or opened, so that a record that fails to open, which a server skips
    /// while it skips early data, leaves it as it was.
    fn nonce(&self) -> Result<[u8; 12], TlsError> {
        if self.sequence == u64::MAX {
            return Err(TlsError::internal("the record sequence number would wrap"));
        }
        let mut nonce = self.iv;
        let sequence = self.sequence.to_be_bytes();
        for i in 0..8 {
            nonce[4 + i] ^= sequence[i];
        }
        Ok(nonce)
    }

    /// TLSCiphertext for `content` of `content_type`: the header and the sealed TLSInnerPlaintext, without padding.
    pub(crate) fn seal(&mut self, content_type: u8, content: &[u8]) -> Result<Vec<u8>, TlsError> {
        let mut inner = Vec::with_capacity(content.len() + 1);
        inner.extend_from_slice(content);
        inner.push(content_type);
        let length = inner.len() + kera_aead::TAG_LENGTH;
        let header = [23u8, 0x03, 0x03, (length >> 8) as u8, length as u8];
        let nonce = self.nonce()?;
        let sealed = match &self.aead {
            Aead::Aes128(key) => key.seal(&nonce, &header, &inner),
            Aead::Aes256(key) => key.seal(&nonce, &header, &inner),
            Aead::ChaCha(key) => key.seal(&nonce, &header, &inner),
        };
        let sealed = sealed.map_err(|_| TlsError::internal("a record is too long to seal"))?;
        self.sequence += 1;
        let mut record = Vec::with_capacity(5 + sealed.len());
        record.extend_from_slice(&header);
        record.extend_from_slice(&sealed);
        Ok(record)
    }

    /// Opens a record's body under its header, and gives the real content type and the content, with the padding
    /// removed.
    pub(crate) fn open(&mut self, header: &[u8], body: &[u8]) -> Result<(u8, Vec<u8>), TlsError> {
        let nonce = self.nonce()?;
        let opened = match &self.aead {
            Aead::Aes128(key) => key.open(&nonce, header, body),
            Aead::Aes256(key) => key.open(&nonce, header, body),
            Aead::ChaCha(key) => key.open(&nonce, header, body),
        };
        let mut inner = opened.map_err(|_| TlsError::protocol(BAD_RECORD_MAC, "a record failed authentication"))?;
        self.sequence += 1;
        if inner.len() > MAX_PLAINTEXT + 1 {
            return Err(TlsError::protocol(crate::error::RECORD_OVERFLOW, "a record's plaintext is too long"));
        }
        // The padding is zeros after the content type, which is the last byte that isn't zero. The scan's time
        // depends on the padding's length, which RFC 8446 (5.4) accepts.
        while let Some(&last) = inner.last() {
            if last != 0 {
                break;
            }
            inner.pop();
        }
        match inner.pop() {
            Some(content_type) => Ok((content_type, inner)),
            None => Err(TlsError::protocol(crate::error::UNEXPECTED_MESSAGE, "a record has no content type")),
        }
    }
}
