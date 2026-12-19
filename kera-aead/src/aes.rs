//! The AES block cipher (FIPS 197), encryption only, which is all that GCM's counter mode needs.
//!
//! The S-box is computed, not looked up: the inverse in GF(2^8) is x^254, found by multiplications that use masks
//! in place of branches, on eight bytes at a time packed into a `u64`, then the affine map. So no branch and no
//! memory index depends on the key or the data. It is slow, so it serves only the key expansion and the tests, as the
//! reference for `bitsliced`, which encrypts GCM's blocks.

/// The low seven bits of each byte of a `u64`.
const LOW_SEVEN: u64 = 0x7f7f_7f7f_7f7f_7f7f;
/// The low bit of each byte of a `u64`.
const LOW_BIT: u64 = 0x0101_0101_0101_0101;

/// Multiplies each of the eight bytes by x in GF(2^8), modulo x^8 + x^4 + x^3 + x + 1.
fn times_x(bytes: u64) -> u64 {
    ((bytes & LOW_SEVEN) << 1) ^ ((bytes >> 7) & LOW_BIT).wrapping_mul(0x1b)
}

/// Multiplies eight pairs of bytes in GF(2^8), lane by lane. A lane of `b` picks which multiples of `a` to add by a
/// mask, so the time is the same for every value.
fn multiply(a: u64, b: u64) -> u64 {
    let mut power = a;
    let mut product = 0u64;
    for bit in 0..8 {
        let mask = ((b >> bit) & LOW_BIT).wrapping_mul(0xff);
        product ^= power & mask;
        power = times_x(power);
    }
    product
}

/// Rotates each byte left by `count`, which is from 1 to 7.
fn rotate_bytes(bytes: u64, count: u32) -> u64 {
    let high = LOW_BIT.wrapping_mul((0xffu64 << count) & 0xff);
    let low = LOW_BIT.wrapping_mul(0xffu64 >> (8 - count));
    ((bytes << count) & high) | ((bytes >> (8 - count)) & low)
}

/// The S-box of eight bytes at once: the inverse, x^254 (which takes 0 to 0), then the affine map.
pub(crate) fn sub_bytes8(x: u64) -> u64 {
    let x2 = multiply(x, x);
    let x3 = multiply(x2, x);
    let x6 = multiply(x3, x3);
    let x7 = multiply(x6, x);
    let x14 = multiply(x7, x7);
    let x15 = multiply(x14, x);
    let x30 = multiply(x15, x15);
    let x31 = multiply(x30, x);
    let x62 = multiply(x31, x31);
    let x63 = multiply(x62, x);
    let x126 = multiply(x63, x63);
    let x127 = multiply(x126, x);
    let inverse = multiply(x127, x127);
    inverse
        ^ rotate_bytes(inverse, 1)
        ^ rotate_bytes(inverse, 2)
        ^ rotate_bytes(inverse, 3)
        ^ rotate_bytes(inverse, 4)
        ^ LOW_BIT.wrapping_mul(0x63)
}

fn sub_bytes(state: &mut [u8; 16]) {
    let mut low = [0u8; 8];
    let mut high = [0u8; 8];
    low.copy_from_slice(&state[..8]);
    high.copy_from_slice(&state[8..]);
    let low = sub_bytes8(u64::from_le_bytes(low)).to_le_bytes();
    let high = sub_bytes8(u64::from_le_bytes(high)).to_le_bytes();
    state[..8].copy_from_slice(&low);
    state[8..].copy_from_slice(&high);
}

/// Byte `row + 4 * column` moves left by `row` columns.
fn shift_rows(state: &mut [u8; 16]) {
    let old = *state;
    for row in 1..4 {
        for column in 0..4 {
            state[row + 4 * column] = old[row + 4 * ((column + row) % 4)];
        }
    }
}

/// Doubles each byte of a column in GF(2^8).
fn double_column(column: u32) -> u32 {
    ((column & 0x7f7f_7f7f) << 1) ^ ((column >> 7) & 0x0101_0101).wrapping_mul(0x1b)
}

/// Each output byte is 2·a(i) + 3·a(i+1) + a(i+2) + a(i+3), with a column read little-endian into a `u32`.
fn mix_columns(state: &mut [u8; 16]) {
    for c in 0..4 {
        let at = 4 * c;
        let column = u32::from_le_bytes([state[at], state[at + 1], state[at + 2], state[at + 3]]);
        let next = column.rotate_right(8);
        let mixed = double_column(column ^ next) ^ next ^ column.rotate_right(16) ^ column.rotate_right(24);
        state[at..at + 4].copy_from_slice(&mixed.to_le_bytes());
    }
}

fn add_round_key(state: &mut [u8; 16], key: &[u8; 16]) {
    for i in 0..16 {
        state[i] ^= key[i];
    }
}

fn sub_word(word: [u8; 4]) -> [u8; 4] {
    let packed = u64::from_le_bytes([word[0], word[1], word[2], word[3], 0, 0, 0, 0]);
    let out = sub_bytes8(packed).to_le_bytes();
    [out[0], out[1], out[2], out[3]]
}

/// An expanded AES key: 10 rounds for a 16-byte key, 14 for a 32-byte one.
#[derive(Clone)]
pub(crate) struct Aes {
    round_keys: [[u8; 16]; 15],
    rounds: usize,
}

/// The round keys give the key back, so they are wiped when the key goes.
impl Drop for Aes {
    fn drop(&mut self) {
        for key in self.round_keys.iter_mut() {
            kera_wipe::wipe(key);
        }
    }
}

impl Aes {
    pub(crate) fn new_128(key: &[u8; 16]) -> Aes {
        Aes::expand(key, 4, 10)
    }

    pub(crate) fn new_256(key: &[u8; 32]) -> Aes {
        Aes::expand(key, 8, 14)
    }

    /// The key expansion of FIPS 197, 5.2, for a key of `words` 32-bit words.
    fn expand(key: &[u8], words: usize, rounds: usize) -> Aes {
        let total = 4 * (rounds + 1);
        let mut w = [[0u8; 4]; 60];
        for i in 0..words {
            w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
        }
        let mut round_constant: u8 = 1;
        for i in words..total {
            let mut temp = w[i - 1];
            if i % words == 0 {
                temp = sub_word([temp[1], temp[2], temp[3], temp[0]]);
                temp[0] ^= round_constant;
                round_constant = (times_x(round_constant as u64) & 0xff) as u8;
            } else if words > 6 && i % words == 4 {
                temp = sub_word(temp);
            }
            for j in 0..4 {
                w[i][j] = w[i - words][j] ^ temp[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 15];
        for round in 0..=rounds {
            for word in 0..4 {
                round_keys[round][4 * word..4 * word + 4].copy_from_slice(&w[4 * round + word]);
            }
        }
        for word in w.iter_mut() {
            kera_wipe::wipe(word);
        }
        Aes { round_keys, rounds }
    }

    pub(crate) fn rounds(&self) -> usize {
        self.rounds
    }

    pub(crate) fn round_key(&self, round: usize) -> &[u8; 16] {
        &self.round_keys[round]
    }

    pub(crate) fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut state = *block;
        add_round_key(&mut state, &self.round_keys[0]);
        for round in 1..self.rounds {
            sub_bytes(&mut state);
            shift_rows(&mut state);
            mix_columns(&mut state);
            add_round_key(&mut state, &self.round_keys[round]);
        }
        sub_bytes(&mut state);
        shift_rows(&mut state);
        add_round_key(&mut state, &self.round_keys[self.rounds]);
        state
    }
}
