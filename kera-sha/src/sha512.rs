//! SHA-512 and SHA-384 (FIPS 180-4), which share one compression function and differ in their starting state and
//! in how much of the result they keep.

const ROUND_CONSTANTS: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc, 0x3956c25bf348b538,
    0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118, 0xd807aa98a3030242, 0x12835b0145706fbe,
    0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2, 0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235,
    0xc19bf174cf692694, 0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5, 0x983e5152ee66dfab,
    0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4, 0xc6e00bf33da88fc2, 0xd5a79147930aa725,
    0x06ca6351e003826f, 0x142929670a0e6e70, 0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df, 0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30, 0xd192e819d6ef5218,
    0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8, 0x19a4c116b8d2d0c8, 0x1e376c085141ab53,
    0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8, 0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3, 0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b, 0xca273eceea26619c,
    0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178, 0x06f067aa72176fba, 0x0a637dc5a2c898a6,
    0x113f9804bef90dae, 0x1b710b35131c471b, 0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c, 0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

const SHA512_INITIAL: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

const SHA384_INITIAL: [u64; 8] = [
    0xcbbb9d5dc1059ed8, 0x629a292a367cd507, 0x9159015a3070dd17, 0x152fecd8f70e5939,
    0x67332667ffc00b31, 0x8eb44a8768581511, 0xdb0c2e0d64f98fa7, 0x47b5481dbefa4fa4,
];

fn word_at(block: &[u8; 128], index: usize) -> u64 {
    let at = index * 8;
    let mut word = 0u64;
    for i in 0..8 {
        word = (word << 8) | block[at + i] as u64;
    }
    word
}

/// The state, the 128-byte block that is being filled, and the length so far, in bytes.
struct Core {
    state: [u64; 8],
    block: [u8; 128],
    filled: usize,
    length: u64,
}

/// The state and the block may hold a secret, as in HMAC; they are wiped when the hasher goes.
impl Drop for Core {
    fn drop(&mut self) {
        kera_wipe::wipe_u64(&mut self.state);
        kera_wipe::wipe(&mut self.block);
    }
}

impl Core {
    fn new(initial: [u64; 8]) -> Core {
        Core { state: initial, block: [0; 128], filled: 0, length: 0 }
    }

    fn compress(&mut self) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = word_at(&self.block, i);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let choice = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(choice).wrapping_add(ROUND_CONSTANTS[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let added = [a, b, c, d, e, f, g, h];
        for i in 0..8 {
            self.state[i] = self.state[i].wrapping_add(added[i]);
        }
        kera_wipe::wipe_u64(&mut w);
    }

    fn update(&mut self, data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        for &byte in data {
            self.block[self.filled] = byte;
            self.filled += 1;
            if self.filled == 128 {
                self.compress();
                self.filled = 0;
            }
        }
    }

    /// Appends 0x80, zeros, and the message's length in bits as 128 bits, big-endian, and gives the state.
    fn finish(mut self) -> [u64; 8] {
        let high_bits = self.length >> 61;
        let low_bits = self.length.wrapping_mul(8);
        let length = self.length;
        self.update(&[0x80]);
        while self.filled != 112 {
            self.update(&[0]);
        }
        self.update(&high_bits.to_be_bytes());
        self.update(&low_bits.to_be_bytes());
        self.length = length;
        self.state
    }
}

/// An incremental SHA-512: `update` as often as needed, then `finish`.
pub struct Sha512 {
    core: Core,
}

impl Sha512 {
    pub fn new() -> Sha512 {
        Sha512 { core: Core::new(SHA512_INITIAL) }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.core.update(data);
    }

    pub fn finish(self) -> [u8; 64] {
        let state = self.core.finish();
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

/// An incremental SHA-384: SHA-512 from another starting state, cut to 48 bytes.
pub struct Sha384 {
    core: Core,
}

impl Sha384 {
    pub fn new() -> Sha384 {
        Sha384 { core: Core::new(SHA384_INITIAL) }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.core.update(data);
    }

    pub fn finish(self) -> [u8; 48] {
        let state = self.core.finish();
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
