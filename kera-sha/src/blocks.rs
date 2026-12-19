//! The 64-byte block buffer and the length padding that SHA-1 and SHA-256 share.

pub(crate) trait Compress {
    fn compress(&mut self, block: &[u8]);
}

pub(crate) struct Blocks {
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Blocks {
    pub(crate) fn new() -> Blocks {
        Blocks { block: [0; 64], filled: 0, length: 0 }
    }

    pub(crate) fn update<C: Compress>(&mut self, core: &mut C, data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        let mut rest = data;
        if self.filled > 0 {
            let take = (64 - self.filled).min(rest.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&rest[..take]);
            self.filled += take;
            rest = &rest[take..];
            if self.filled < 64 {
                return;
            }
            let block = self.block;
            core.compress(&block);
            self.filled = 0;
        }
        while rest.len() >= 64 {
            core.compress(&rest[..64]);
            rest = &rest[64..];
        }
        self.block[..rest.len()].copy_from_slice(rest);
        self.filled = rest.len();
    }

    /// Appends 0x80, zeros, and the message's length in bits, big-endian.
    pub(crate) fn finish<C: Compress>(&mut self, core: &mut C) {
        let bits = self.length.wrapping_mul(8);
        let used = (self.filled + 1) % 64;
        let zeros = if used <= 56 { 56 - used } else { 120 - used };
        let mut tail = Vec::with_capacity(1 + zeros + 8);
        tail.push(0x80);
        tail.resize(1 + zeros, 0);
        tail.extend_from_slice(&bits.to_be_bytes());
        let length = self.length;
        self.update(core, &tail);
        self.length = length;
    }
}

/// The block may hold a secret that was hashed, such as an HMAC key's pad.
impl Drop for Blocks {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.block);
    }
}

pub(crate) fn word_at(block: &[u8], index: usize) -> u32 {
    let at = index * 4;
    u32::from_be_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]])
}
