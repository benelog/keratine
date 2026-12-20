//! One DEFLATE block: its tokens, and writing it in whichever of the three forms is smallest.

use crate::bits::BitWriter;
use crate::huffman::{canonical_codes, code_lengths, is_complete};
use crate::symbols::{
    distance_symbol, fixed_distance_lengths, fixed_literal_lengths, length_symbol, Coded, DISTANCE_SYMBOLS,
    END_OF_BLOCK, LITERAL_SYMBOLS,
};

/// The order in which a dynamic block's header sends the lengths of the code-length code (RFC 1951, 3.2.7).
const LENGTH_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
/// The largest stored block.
const STORED_MAX: usize = 65535;

/// The literals and matches of a block, with how often each symbol occurs.
pub struct Block {
    /// A literal is its byte; a match is `distance << 9 | length`, which is 512 or more.
    tokens: Vec<u32>,
    literals: [u32; LITERAL_SYMBOLS],
    distances: [u32; DISTANCE_SYMBOLS],
    /// The extra bits of all the matches.
    extra_bits: u64,
}

impl Block {
    pub fn new() -> Block {
        let mut block =
            Block { tokens: Vec::new(), literals: [0; LITERAL_SYMBOLS], distances: [0; DISTANCE_SYMBOLS], extra_bits: 0 };
        block.clear();
        block
    }

    pub fn clear(&mut self) {
        self.tokens.clear();
        self.literals = [0; LITERAL_SYMBOLS];
        self.distances = [0; DISTANCE_SYMBOLS];
        self.extra_bits = 0;
        // Every block ends with this symbol.
        self.literals[END_OF_BLOCK] = 1;
    }

    /// How many tokens the block has.
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn literal(&mut self, byte: u8) {
        self.tokens.push(byte as u32);
        // A byte is below 256 and there are 286 counters. A counter counts tokens, which a Vec holds, so it fits.
        self.literals[byte as usize] = self.literals[byte as usize].wrapping_add(1);
    }

    /// A match of `length` bytes, 3..=258, at `distance` back, 1..=32768.
    pub fn matched(&mut self, length: usize, distance: usize) {
        let length = length_symbol(length);
        let distance = distance_symbol(distance);
        // The symbols are below the sizes of their arrays, as `Coded` says.
        self.literals[length.symbol] = self.literals[length.symbol].wrapping_add(1);
        self.distances[distance.symbol] = self.distances[distance.symbol].wrapping_add(1);
        self.extra_bits += (length.extra_bits + distance.extra_bits) as u64;
        self.tokens.push(token(&length, &distance));
    }
}

/// A match as one number: the distance's symbol and extra bits above the length's.
/// Bits 0..5 are the length's extra bits, 5..10 its symbol less 257, 10..23 the distance's extra bits and 23..28 its
/// symbol, and bit 28 marks a match.
fn token(length: &Coded, distance: &Coded) -> u32 {
    let length_part = ((length.symbol as u32).wrapping_sub(257) & 31) << 5 | (length.extra & 31);
    let distance_part = (distance.symbol as u32 & 31) << 13 | (distance.extra & 0x1fff);
    1 << 28 | distance_part << 10 | length_part
}

/// A Huffman code: for each symbol its length and its code, bits reversed.
struct Code {
    lengths: Vec<u8>,
    codes: Vec<u16>,
}

impl Code {
    fn new(lengths: Vec<u8>) -> Code {
        let codes = canonical_codes(&lengths);
        Code { lengths, codes }
    }

    /// Writes the symbol's code. A symbol outside the code writes nothing.
    fn put(&self, writer: &mut BitWriter, symbol: usize) {
        if let (Some(&code), Some(&length)) = (self.codes.get(symbol), self.lengths.get(symbol)) {
            writer.put(code as u32, length as u32);
        }
    }
}

/// How many bits the symbols take: the sum of frequency times length.
fn cost(frequencies: &[u32], lengths: &[u8]) -> u64 {
    let mut bits = 0u64;
    for (&frequency, &length) in frequencies.iter().zip(lengths.iter()) {
        bits += frequency as u64 * length as u64;
    }
    bits
}

/// The header of a dynamic block, ready to write.
struct DynamicHeader {
    literal_count: usize,
    distance_count: usize,
    /// How many lengths of the code-length code are sent, in `LENGTH_ORDER`.
    length_count: usize,
    length_code: Code,
    /// The two codes' lengths, run-length coded: a symbol of the code-length code and its extra bits' value.
    runs: Vec<(u8, u8)>,
    /// What the header takes after the block's first three bits.
    bits: u64,
}

fn dynamic_header(literal_lengths: &[u8], distance_lengths: &[u8]) -> Option<DynamicHeader> {
    let literal_count = used(literal_lengths).max(257);
    let distance_count = used(distance_lengths).max(1);
    let mut lengths = Vec::with_capacity(literal_count + distance_count);
    lengths.extend_from_slice(literal_lengths.get(..literal_count)?);
    lengths.extend_from_slice(distance_lengths.get(..distance_count)?);
    let runs = run_lengths(&lengths);

    let mut frequencies = [0u32; 19];
    let mut bits = 14u64;
    for &(symbol, _) in runs.iter() {
        // The symbols are code lengths, at most 15, and 16, 17 and 18.
        let symbol = (symbol as usize).min(18);
        frequencies[symbol] += 1;
        bits += run_extra_bits(symbol) as u64;
    }
    let length_lengths = code_lengths(&frequencies, 7);
    if !is_complete(&length_lengths, 7) {
        return None;
    }
    let mut length_count = 19;
    while length_count > 4 && length_of(&length_lengths, LENGTH_ORDER[length_count - 1]) == 0 {
        length_count -= 1;
    }
    bits += 3 * length_count as u64 + cost(&frequencies, &length_lengths);
    Some(DynamicHeader { literal_count, distance_count, length_count, length_code: Code::new(length_lengths), runs, bits })
}

fn length_of(lengths: &[u8], symbol: usize) -> u8 {
    lengths.get(symbol).copied().unwrap_or(0)
}

/// How many lengths there are up to the last one that isn't 0.
fn used(lengths: &[u8]) -> usize {
    let mut count = lengths.len();
    while count > 0 && lengths[count - 1] == 0 {
        count -= 1;
    }
    count
}

fn run_extra_bits(symbol: usize) -> u32 {
    match symbol {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    }
}

/// Run-length codes the lengths: 16 repeats the last length 3 to 6 times, 17 is 3 to 10 zeros and 18 is 11 to 138.
fn run_lengths(lengths: &[u8]) -> Vec<(u8, u8)> {
    let mut runs = Vec::with_capacity(lengths.len());
    let mut i = 0;
    while i < lengths.len() {
        let value = lengths[i];
        let mut run = 1;
        while i + run < lengths.len() && lengths[i + run] == value {
            run += 1;
        }
        i += run;
        if value == 0 {
            zero_runs(&mut runs, run);
        } else {
            runs.push((value, 0));
            repeat_runs(&mut runs, value, run - 1);
        }
    }
    runs
}

fn zero_runs(runs: &mut Vec<(u8, u8)>, count: usize) {
    let mut count = count;
    while count >= 11 {
        let run = count.min(138);
        runs.push((18, (run - 11) as u8));
        count -= run;
    }
    if count >= 3 {
        runs.push((17, (count - 3) as u8));
        count = 0;
    }
    for _ in 0..count {
        runs.push((0, 0));
    }
}

fn repeat_runs(runs: &mut Vec<(u8, u8)>, value: u8, count: usize) {
    let mut count = count;
    while count >= 3 {
        let run = count.min(6);
        runs.push((16, (run - 3) as u8));
        count -= run;
    }
    for _ in 0..count {
        runs.push((value, 0));
    }
}

/// How many bits `raw` takes as stored blocks, when the last byte written has `used` bits in use.
pub fn stored_cost(raw: &[u8], used: u32) -> u64 {
    // Each block is three bits, padding to a byte, and two 16-bit lengths; all but the first start on a byte.
    let blocks = (raw.len().saturating_sub(1) / STORED_MAX) as u64 + 1;
    let first_padding = (13 - (used & 7)) & 7;
    // A slice has fewer than 2^63 bytes, so only the product can pass a u64, and then nothing is as small.
    (3 + first_padding as u64 + 32 + (blocks - 1) * 40).saturating_add((raw.len() as u64).saturating_mul(8))
}

/// Writes a block for the tokens in `block`, which stand for the bytes `raw`, in the smallest form.
pub fn write_block(writer: &mut BitWriter, block: &Block, raw: &[u8], last: bool) {
    let literal_lengths = code_lengths(&block.literals, 15);
    let distance_lengths = code_lengths(&block.distances, 15);
    let fixed_literals = fixed_literal_lengths();
    let fixed_distances = fixed_distance_lengths();

    let stored = stored_cost(raw, writer.bits_in_last_byte());
    let fixed = 3 + cost(&block.literals, &fixed_literals) + cost(&block.distances, &fixed_distances) + block.extra_bits;
    // A code that isn't complete would be a bug in `code_lengths`; the block then takes another form.
    let header = if is_complete(&literal_lengths, 15) && is_complete(&distance_lengths, 15) {
        dynamic_header(&literal_lengths, &distance_lengths)
    } else {
        None
    };
    let dynamic = match &header {
        Some(header) => {
            3 + header.bits
                + cost(&block.literals, &literal_lengths)
                + cost(&block.distances, &distance_lengths)
                + block.extra_bits
        }
        None => u64::MAX,
    };

    let last_bit = if last { 1 } else { 0 };
    if stored <= fixed && stored <= dynamic {
        write_stored(writer, raw, last);
        return;
    }
    match header {
        Some(header) if dynamic < fixed => {
            writer.put(last_bit | 2 << 1, 3);
            write_header(writer, &header);
            write_tokens(writer, block, &Code::new(literal_lengths), &Code::new(distance_lengths));
        }
        _ => {
            writer.put(last_bit | 1 << 1, 3);
            write_tokens(writer, block, &Code::new(fixed_literals), &Code::new(fixed_distances));
        }
    }
}

/// Writes `raw` as stored blocks, as many as its length needs and at least one.
pub fn write_stored(writer: &mut BitWriter, raw: &[u8], last: bool) {
    let mut rest = raw;
    loop {
        let size = rest.len().min(STORED_MAX);
        let (chunk, after) = rest.split_at(size);
        let last_bit = if last && after.is_empty() { 1 } else { 0 };
        writer.put(last_bit, 3);
        writer.align();
        writer.put(size as u32, 16);
        writer.put(!(size as u32), 16);
        writer.bytes(chunk);
        rest = after;
        if rest.is_empty() {
            return;
        }
    }
}

fn write_header(writer: &mut BitWriter, header: &DynamicHeader) {
    // The counts are 257..=286, 1..=30 and 4..=19, so none of these wraps.
    writer.put(header.literal_count.wrapping_sub(257) as u32, 5);
    writer.put(header.distance_count.wrapping_sub(1) as u32, 5);
    writer.put(header.length_count.wrapping_sub(4) as u32, 4);
    for &symbol in LENGTH_ORDER.iter().take(header.length_count) {
        writer.put(length_of(&header.length_code.lengths, symbol) as u32, 3);
    }
    for &(symbol, extra) in header.runs.iter() {
        header.length_code.put(writer, symbol as usize);
        writer.put(extra as u32, run_extra_bits(symbol as usize));
    }
}

fn write_tokens(writer: &mut BitWriter, block: &Block, literals: &Code, distances: &Code) {
    for &token in block.tokens.iter() {
        if token < 256 {
            literals.put(writer, token as usize);
        } else {
            let length_symbol = 257 + (token >> 5 & 31) as usize;
            literals.put(writer, length_symbol);
            writer.put(token & 31, length_extra_bits(length_symbol));
            let distance_symbol = (token >> 23 & 31) as usize;
            distances.put(writer, distance_symbol);
            writer.put(token >> 10 & 0x1fff, distance_extra_bits(distance_symbol));
        }
    }
    literals.put(writer, END_OF_BLOCK);
}

/// How many extra bits follow a length symbol, 257..=285.
fn length_extra_bits(symbol: usize) -> u32 {
    if symbol < 265 || symbol >= 285 {
        0
    } else {
        ((symbol - 261) / 4) as u32
    }
}

/// How many extra bits follow a distance symbol, 0..=29.
fn distance_extra_bits(symbol: usize) -> u32 {
    if symbol < 4 {
        0
    } else {
        (symbol.min(29) / 2 - 1) as u32
    }
}
