//! A gzip compressor: `gzip` gives one RFC 1952 member, `deflate` the raw RFC 1951 stream inside it, and `crc32` the
//! checksum that ends it.
//!
//! The matcher is LZ77 over a 32 KiB window with hash chains of bounded length and lazy matching, at about the effort
//! of `gzip -6`. Each block is written as the smallest of stored, fixed Huffman and dynamic Huffman.
//!
//! What it leaves out: decompression, streaming (the input is one slice and the output one `Vec`), levels, and the
//! optional header fields. The header has no name and no time, so the same input always gives the same bytes.
//! `notes/decisions/gzip.md` in Keratine's repository says why.
//!
//! No input makes it panic: every index is in range by construction, and where arithmetic is meant to wrap it says so.

mod bits;
mod block;
mod crc;
mod huffman;
mod matcher;
mod symbols;

#[cfg(test)]
mod tests;

pub use crc::crc32;

use bits::BitWriter;
use block::{write_block, Block};
use matcher::Matcher;
use symbols::MIN_MATCH;

/// A block ends once it has this many literals and matches, as zlib's does.
const BLOCK_TOKENS: usize = 16384;
/// How many earlier positions with the same hash a search looks at.
const MAX_CHAIN: usize = 128;
/// A search after a match this long looks at a quarter of the chain.
const GOOD_LENGTH: usize = 8;
/// A match this long is taken without looking for a better one at the next byte.
const MAX_LAZY: usize = 16;

/// Compresses `data` into one gzip member.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 + 32);
    // Magic, CM = deflate, no flags, MTIME = 0, XFL = 0, OS = unknown.
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
    let mut writer = BitWriter::new(out);
    deflate_into(&mut writer, data);
    let mut out = writer.finish();
    out.extend_from_slice(&crc32(data).to_le_bytes());
    // ISIZE is the length modulo 2^32, which is what the cast keeps.
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// Compresses `data` into a raw DEFLATE stream.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut writer = BitWriter::new(Vec::with_capacity(data.len() / 3 + 16));
    deflate_into(&mut writer, data);
    writer.finish()
}

fn deflate_into(writer: &mut BitWriter, data: &[u8]) {
    let mut matcher = Matcher::new(data);
    let mut block = Block::new();
    // The block holds the tokens of data[start..pos].
    let mut start = 0;
    let mut pos = 0;
    while pos < data.len() {
        pos = step(&mut matcher, &mut block, data, pos);
        if block.len() >= BLOCK_TOKENS && pos < data.len() {
            write_block(writer, &block, tail(data, start, pos), false);
            block.clear();
            start = pos;
        }
    }
    write_block(writer, &block, tail(data, start, data.len()), true);
}

/// `data[start..end]`, or what of it exists.
fn tail(data: &[u8], start: usize, end: usize) -> &[u8] {
    data.get(start..end).unwrap_or(&[])
}

/// Adds the tokens for the bytes from `pos` to the position it returns, which is past `pos` and at most the length.
/// `pos` is inside `data`.
fn step(matcher: &mut Matcher, block: &mut Block, data: &[u8], pos: usize) -> usize {
    let mut pos = pos;
    let (mut length, mut distance) = matcher.find(pos, MIN_MATCH - 1, MAX_CHAIN);
    if length < MIN_MATCH {
        block.literal(byte_at(data, pos));
        return pos + 1;
    }
    // Lazy matching: a longer match that starts one byte later wins, and this byte goes out as a literal.
    while length < MAX_LAZY {
        let chain = if length >= GOOD_LENGTH { MAX_CHAIN / 4 } else { MAX_CHAIN };
        let (later_length, later_distance) = matcher.find(pos + 1, length, chain);
        if later_length <= length {
            break;
        }
        block.literal(byte_at(data, pos));
        pos += 1;
        length = later_length;
        distance = later_distance;
    }
    block.matched(length, distance);
    // A match found at `pos` ends inside the data, so this sum does too.
    let end = pos + length;
    matcher.insert_until(end);
    end
}

fn byte_at(data: &[u8], pos: usize) -> u8 {
    data.get(pos).copied().unwrap_or(0)
}
