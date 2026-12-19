use crate::{sha256, sha384, Sha256, Sha384};

/// HMAC-SHA-256 (RFC 2104), computed incrementally.
pub struct HmacSha256 {
    inner: Sha256,
    outer_key: [u8; 64],
}

impl HmacSha256 {
    pub fn new(key: &[u8]) -> HmacSha256 {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&sha256(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner_key = [0u8; 64];
        let mut outer_key = [0u8; 64];
        for i in 0..64 {
            inner_key[i] = block[i] ^ 0x36;
            outer_key[i] = block[i] ^ 0x5c;
        }
        let mut inner = Sha256::new();
        inner.update(&inner_key);
        kera_wipe::wipe(&mut block);
        kera_wipe::wipe(&mut inner_key);
        HmacSha256 { inner, outer_key }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finish(mut self) -> [u8; 32] {
        let inner = std::mem::replace(&mut self.inner, Sha256::new());
        let inner_digest = inner.finish();
        let mut outer = Sha256::new();
        outer.update(&self.outer_key);
        outer.update(&inner_digest);
        outer.finish()
    }
}

/// The outer pad is the key XOR a constant.
impl Drop for HmacSha256 {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.outer_key);
    }
}

/// HMAC-SHA-256 of `message` under `key`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    mac.update(message);
    mac.finish()
}

/// HMAC-SHA-384 (RFC 2104 with SHA-384's 128-byte block), computed incrementally.
pub struct HmacSha384 {
    inner: Sha384,
    outer_key: [u8; 128],
}

impl HmacSha384 {
    pub fn new(key: &[u8]) -> HmacSha384 {
        let mut block = [0u8; 128];
        if key.len() > 128 {
            block[..48].copy_from_slice(&sha384(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner_key = [0u8; 128];
        let mut outer_key = [0u8; 128];
        for i in 0..128 {
            inner_key[i] = block[i] ^ 0x36;
            outer_key[i] = block[i] ^ 0x5c;
        }
        let mut inner = Sha384::new();
        inner.update(&inner_key);
        kera_wipe::wipe(&mut block);
        kera_wipe::wipe(&mut inner_key);
        HmacSha384 { inner, outer_key }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finish(mut self) -> [u8; 48] {
        let inner = std::mem::replace(&mut self.inner, Sha384::new());
        let inner_digest = inner.finish();
        let mut outer = Sha384::new();
        outer.update(&self.outer_key);
        outer.update(&inner_digest);
        outer.finish()
    }
}

/// The outer pad is the key XOR a constant.
impl Drop for HmacSha384 {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.outer_key);
    }
}

/// HMAC-SHA-384 of `message` under `key`.
pub fn hmac_sha384(key: &[u8], message: &[u8]) -> [u8; 48] {
    let mut mac = HmacSha384::new(key);
    mac.update(message);
    mac.finish()
}
