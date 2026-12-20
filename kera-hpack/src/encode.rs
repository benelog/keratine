//! Encoding header blocks (RFC 7541, 6).
//!
//! A decoder has to read every representation, and an encoder chooses among them. This one uses an index where an
//! entry matches, the static table's first, a dynamic table only if it is given a size, and Huffman code only if it is
//! asked to and the code is no longer than the bytes. It is dialect code: only the program's own fields reach it.

use crate::huffman::{CODES, LENGTHS};
use crate::table::{Table, STATIC_LENGTH};
use crate::{Field, DEFAULT_TABLE_SIZE};

/// How a literal field may touch the decoder's dynamic table (RFC 7541, 6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indexing {
    /// Added to the dynamic table, if the encoder has one (6.2.1).
    Incremental,
    /// Not added (6.2.2).
    Without,
    /// Not added, here or by any intermediary, and never sent as an index (6.2.3).
    Never,
}

/// Encodes the header blocks of one direction of one connection, in the order they are sent.
pub struct Encoder {
    /// Its limit is the peer's `SETTINGS_HEADER_TABLE_SIZE`, and its capacity the size this encoder uses.
    table: Table,
    /// The size that `with_table_size` asked for, which the peer's limit may lower.
    preferred: usize,
    huffman: bool,
    /// The smallest and the last capacity set since the last block, which the next block has to signal (4.2).
    pending: Option<(usize, usize)>,
}

impl Encoder {
    /// An encoder with no dynamic table and no Huffman code: every field is an index of the static table or a
    /// literal.
    pub fn new() -> Encoder {
        let mut table = Table::new(DEFAULT_TABLE_SIZE);
        // A capacity of 0 is within any limit.
        let _ = table.set_capacity(0);
        Encoder { table, preferred: 0, huffman: false, pending: None }
    }

    /// Uses a dynamic table of `size` bytes, or of the peer's limit if that is less. A decoder starts with a table of
    /// its limit, and an encoder whose table is smaller only evicts sooner, so this needs no update.
    pub fn with_table_size(mut self, size: usize) -> Encoder {
        self.preferred = size;
        let capacity = size.min(self.table.limit());
        let _ = self.table.set_capacity(capacity as u64);
        self
    }

    /// Codes strings with Huffman code where that is no longer than the bytes.
    pub fn with_huffman(mut self, huffman: bool) -> Encoder {
        self.huffman = huffman;
        self
    }

    /// Takes the peer's `SETTINGS_HEADER_TABLE_SIZE`. The table grows to the size this encoder asked for, or shrinks
    /// to the new limit, and the next block starts with the update that says so.
    pub fn set_max_table_size(&mut self, limit: usize) {
        self.table.set_limit(limit);
        let capacity = self.preferred.min(self.table.limit());
        let _ = self.table.set_capacity(capacity as u64);
        self.pending = Some(match self.pending {
            Some((smallest, _)) => (smallest.min(capacity), capacity),
            None => (capacity, capacity),
        });
    }

    /// The size of the dynamic table's entries.
    pub fn table_size(&self) -> usize {
        self.table.size()
    }

    /// Appends one header block that carries `fields`, each with incremental indexing, or never indexed if it is
    /// sensitive.
    pub fn encode(&mut self, fields: &[Field], out: &mut Vec<u8>) {
        self.start(out);
        for field in fields {
            let indexing = if field.sensitive { Indexing::Never } else { Indexing::Incremental };
            self.encode_field(&field.name, &field.value, indexing, out);
        }
    }

    /// Appends one field. A block's first call also writes the table size updates that are due, so a block may be
    /// written a field at a time.
    pub fn encode_field(&mut self, name: &[u8], value: &[u8], indexing: Indexing, out: &mut Vec<u8>) {
        self.start(out);
        if indexing != Indexing::Never {
            if let Some(index) = self.find(name, Some(value)) {
                put_integer(out, 0x80, 0x7f, index);
                return;
            }
        }
        let name_index = self.find(name, None).unwrap_or(0);
        let indexing =
            if indexing == Indexing::Incremental && self.table.capacity() == 0 { Indexing::Without } else { indexing };
        let (flags, max) = match indexing {
            Indexing::Incremental => (0x40, 0x3f),
            Indexing::Without => (0x00, 0x0f),
            Indexing::Never => (0x10, 0x0f),
        };
        put_integer(out, flags, max, name_index);
        if name_index == 0 {
            self.put_string(name, out);
        }
        self.put_string(value, out);
        if indexing == Indexing::Incremental {
            self.table.insert(name.to_vec(), value.to_vec());
        }
    }

    /// Writes the table size updates that are due: the smallest capacity since the last block, if the capacity went
    /// lower than where it ended, and then the last.
    fn start(&mut self, out: &mut Vec<u8>) {
        if let Some((smallest, last)) = self.pending.take() {
            if smallest < last {
                put_integer(out, 0x20, 0x1f, smallest as u64);
            }
            put_integer(out, 0x20, 0x1f, last as u64);
        }
    }

    /// The lowest index whose entry has `name`, and `value` if it is given.
    fn find(&self, name: &[u8], value: Option<&[u8]>) -> Option<u64> {
        let last = STATIC_LENGTH + self.table.len() as u64;
        for index in 1..=last {
            if let Ok((entry_name, entry_value)) = self.table.get(index) {
                if entry_name == name && value.map_or(true, |value| entry_value == value) {
                    return Some(index);
                }
            }
        }
        None
    }

    fn put_string(&self, text: &[u8], out: &mut Vec<u8>) {
        if self.huffman {
            let length = huffman_length(text);
            if length <= text.len() {
                put_integer(out, 0x80, 0x7f, length as u64);
                put_huffman(text, out);
                return;
            }
        }
        put_integer(out, 0x00, 0x7f, text.len() as u64);
        out.extend_from_slice(text);
    }
}

impl Default for Encoder {
    fn default() -> Encoder {
        Encoder::new()
    }
}

/// Appends `value` as an integer (RFC 7541, 5.1) whose prefix is the bits of `max`, 2^N - 1, in a byte whose other
/// bits are `flags`.
pub(crate) fn put_integer(out: &mut Vec<u8>, flags: u8, max: u8, value: u64) {
    if value < max as u64 {
        out.push(flags | value as u8);
        return;
    }
    out.push(flags | max);
    let mut rest = value - max as u64;
    while rest >= 128 {
        out.push((rest % 128) as u8 | 0x80);
        rest /= 128;
    }
    out.push(rest as u8);
}

/// How many bytes `text` takes Huffman-coded.
pub(crate) fn huffman_length(text: &[u8]) -> usize {
    let mut bits: usize = 0;
    for &byte in text {
        bits += LENGTHS[byte as usize] as usize;
    }
    (bits + 7) / 8
}

/// Appends `text` Huffman-coded, padded with the first bits of EOS (RFC 7541, 5.2).
pub(crate) fn put_huffman(text: &[u8], out: &mut Vec<u8>) {
    // Fewer than 8 bits are held between bytes, and a code has at most 30, so `pending` stays below 2^37.
    let mut pending: u64 = 0;
    let mut held: u32 = 0;
    for &byte in text {
        let length = LENGTHS[byte as usize] as u32;
        pending = (pending << length) | CODES[byte as usize] as u64;
        held += length;
        while held >= 8 {
            held -= 8;
            out.push((pending >> held) as u8);
        }
        pending &= (1 << held) - 1;
    }
    if held > 0 {
        out.push(((pending << (8 - held)) | ((1 << (8 - held)) - 1)) as u8);
    }
}
