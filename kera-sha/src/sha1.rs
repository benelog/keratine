use crate::blocks::{word_at, Blocks, Compress};

const INITIAL: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];

struct State([u32; 5]);

/// SHA-1 hashes passwords for MySQL, so its state is wiped like SHA-256's.
impl Drop for State {
    fn drop(&mut self) {
        kera_wipe::wipe_u32(&mut self.0);
    }
}

impl Compress for State {
    fn compress(&mut self, block: &[u8]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = word_at(block, i);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.0;
        for i in 0..80 {
            let (mixed, constant) = if i < 20 {
                ((b & c) | (!b & d), 0x5a827999)
            } else if i < 40 {
                (b ^ c ^ d, 0x6ed9eba1)
            } else if i < 60 {
                ((b & c) | (b & d) | (c & d), 0x8f1bbcdc)
            } else {
                (b ^ c ^ d, 0xca62c1d6)
            };
            let next = a.rotate_left(5).wrapping_add(mixed).wrapping_add(e).wrapping_add(constant).wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        let added = [a, b, c, d, e];
        for i in 0..5 {
            self.0[i] = self.0[i].wrapping_add(added[i]);
        }
        kera_wipe::wipe_u32(&mut w);
    }
}

/// An incremental SHA-1: `update` as often as needed, then `finish`.
pub struct Sha1 {
    state: State,
    blocks: Blocks,
}

impl Sha1 {
    pub fn new() -> Sha1 {
        Sha1 { state: State(INITIAL), blocks: Blocks::new() }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.blocks.update(&mut self.state, data);
    }

    pub fn finish(mut self) -> [u8; 20] {
        self.blocks.finish(&mut self.state);
        let mut digest = [0u8; 20];
        for i in 0..5 {
            digest[i * 4..i * 4 + 4].copy_from_slice(&self.state.0[i].to_be_bytes());
        }
        digest
    }
}

impl Default for Sha1 {
    fn default() -> Sha1 {
        Sha1::new()
    }
}
