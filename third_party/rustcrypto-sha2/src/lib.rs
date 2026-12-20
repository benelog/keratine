//! RustCrypto's `sha2` 0.11.3, its portable backend compiled unchanged as Rattle's Rust dialect, for #24.
//!
//! `consts.rs`, `sha256/soft*` and `sha512/soft*` are sha2's files as published, under its MIT or Apache-2.0
//! licence; this file and `sha256.rs` and `sha512.rs` are Keratine's.
//! The rest of the crate stays out: its hasher types come from `digest`, whose `hybrid-array` sizes arrays with
//! `typenum`, which the dialect refuses, and its other backends use `core::arch`, `asm!` and `cpufeatures`.
//! So the hashers below, with their buffering and padding, are Keratine's, around sha2's compression functions.
//!
//! It exists to weigh a port against `kera-sha`, which `notes/decisions/crypto.md` ("Porting RustCrypto and rustls")
//! does; nothing else depends on it.

#![targets("x86_64-linux")]

mod consts;
mod sha256;
mod sha512;

/// sha2's `compress256`: runs SHA-256's compression over whole blocks.
pub fn compress256(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    sha256::compress(state, blocks);
}

/// sha2's `compress512`: runs SHA-512's compression over whole blocks.
pub fn compress512(state: &mut [u64; 8], blocks: &[[u8; 128]]) {
    sha512::compress(state, blocks);
}

/// An incremental SHA-256 over `compress256`.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Sha256 {
    pub fn new() -> Sha256 {
        Sha256 { state: consts::H256_256, block: [0; 64], filled: 0, length: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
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
            compress256(&mut self.state, &[self.block]);
            self.filled = 0;
        }
        let (blocks, tail) = rest.as_chunks::<64>();
        compress256(&mut self.state, blocks);
        self.block[..tail.len()].copy_from_slice(tail);
        self.filled = tail.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.length.wrapping_mul(8);
        self.block[self.filled] = 0x80;
        for byte in &mut self.block[self.filled + 1..] {
            *byte = 0;
        }
        if self.filled >= 56 {
            compress256(&mut self.state, &[self.block]);
            self.block = [0; 64];
        }
        self.block[56..].copy_from_slice(&bits.to_be_bytes());
        compress256(&mut self.state, &[self.block]);
        let mut digest = [0u8; 32];
        for i in 0..8 {
            digest[i * 4..i * 4 + 4].copy_from_slice(&self.state[i].to_be_bytes());
        }
        digest
    }
}

impl Default for Sha256 {
    fn default() -> Sha256 {
        Sha256::new()
    }
}

/// An incremental SHA-512, or SHA-384 from its other start, over `compress512`.
pub struct Sha512 {
    state: [u64; 8],
    block: [u8; 128],
    filled: usize,
    length: u64,
}

impl Sha512 {
    pub fn new() -> Sha512 {
        Sha512::starting(consts::H512_512)
    }

    fn starting(state: [u64; 8]) -> Sha512 {
        Sha512 { state, block: [0; 128], filled: 0, length: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        let mut rest = data;
        if self.filled > 0 {
            let take = (128 - self.filled).min(rest.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&rest[..take]);
            self.filled += take;
            rest = &rest[take..];
            if self.filled < 128 {
                return;
            }
            compress512(&mut self.state, &[self.block]);
            self.filled = 0;
        }
        let (blocks, tail) = rest.as_chunks::<128>();
        compress512(&mut self.state, blocks);
        self.block[..tail.len()].copy_from_slice(tail);
        self.filled = tail.len();
    }

    fn finish_state(mut self) -> [u64; 8] {
        let bits = (self.length as u128).wrapping_mul(8);
        self.block[self.filled] = 0x80;
        for byte in &mut self.block[self.filled + 1..] {
            *byte = 0;
        }
        if self.filled >= 112 {
            compress512(&mut self.state, &[self.block]);
            self.block = [0; 128];
        }
        self.block[112..].copy_from_slice(&bits.to_be_bytes());
        compress512(&mut self.state, &[self.block]);
        self.state
    }

    pub fn finish(self) -> [u8; 64] {
        let state = self.finish_state();
        let mut digest = [0u8; 64];
        for i in 0..8 {
            digest[i * 8..i * 8 + 8].copy_from_slice(&state[i].to_be_bytes());
        }
        digest
    }
}

impl Default for Sha512 {
    fn default() -> Sha512 {
        Sha512::new()
    }
}

/// An incremental SHA-384.
pub struct Sha384(Sha512);

impl Sha384 {
    pub fn new() -> Sha384 {
        Sha384(Sha512::starting(consts::H512_384))
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finish(self) -> [u8; 48] {
        let state = self.0.finish_state();
        let mut digest = [0u8; 48];
        for i in 0..6 {
            digest[i * 8..i * 8 + 8].copy_from_slice(&state[i].to_be_bytes());
        }
        digest
    }
}

impl Default for Sha384 {
    fn default() -> Sha384 {
        Sha384::new()
    }
}

#[cfg(test)]
mod tests;
