//! The alphabets of RFC 1951, 3.2.5.

pub const MIN_MATCH: usize = 3;
pub const MAX_MATCH: usize = 258;
pub const MAX_DISTANCE: usize = 32768;

/// Literals, the end of block and the 29 length symbols; the fixed code has two more that never occur.
pub const LITERAL_SYMBOLS: usize = 286;
pub const DISTANCE_SYMBOLS: usize = 30;
pub const END_OF_BLOCK: usize = 256;

/// A symbol with the extra bits that follow it.
pub struct Coded {
    /// Below `LITERAL_SYMBOLS` for a length and below `DISTANCE_SYMBOLS` for a distance.
    pub symbol: usize,
    pub extra_bits: u32,
    pub extra: u32,
}

/// The symbol for a match length. A length outside 3..=258 is taken as the nearest one inside.
pub fn length_symbol(length: usize) -> Coded {
    let offset = length.clamp(MIN_MATCH, MAX_MATCH) - MIN_MATCH;
    if offset < 8 {
        return Coded { symbol: 257 + offset, extra_bits: 0, extra: 0 };
    }
    if offset == 255 {
        return Coded { symbol: 285, extra_bits: 0, extra: 0 };
    }
    // offset is 8..=254, so its top bit is bit 3 to 7.
    let top = 31 - (offset as u32).leading_zeros();
    let extra_bits = top - 2;
    let symbol = 257 + 4 * (top as usize - 1) + ((offset >> extra_bits) & 3);
    Coded { symbol, extra_bits, extra: offset as u32 & ((1 << extra_bits) - 1) }
}

/// The symbol for a match distance. A distance outside 1..=32768 is taken as the nearest one inside.
pub fn distance_symbol(distance: usize) -> Coded {
    let offset = distance.clamp(1, MAX_DISTANCE) - 1;
    if offset < 4 {
        return Coded { symbol: offset, extra_bits: 0, extra: 0 };
    }
    // offset is 4..=32767, so its top bit is bit 2 to 14.
    let top = 31 - (offset as u32).leading_zeros();
    let extra_bits = top - 1;
    let symbol = 2 * top as usize + ((offset >> extra_bits) & 1);
    Coded { symbol, extra_bits, extra: offset as u32 & ((1 << extra_bits) - 1) }
}

/// The code lengths of the fixed Huffman code for literals and lengths (RFC 1951, 3.2.6).
pub fn fixed_literal_lengths() -> Vec<u8> {
    let mut lengths = Vec::with_capacity(288);
    for symbol in 0..288 {
        lengths.push(if symbol < 144 {
            8
        } else if symbol < 256 {
            9
        } else if symbol < 280 {
            7
        } else {
            8
        });
    }
    lengths
}

/// The fixed code for distances: 5 bits each.
pub fn fixed_distance_lengths() -> Vec<u8> {
    vec![5u8; DISTANCE_SYMBOLS]
}
