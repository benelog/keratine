//! HPACK (RFC 7541), the header compression of HTTP/2: a decoder that keeps its dynamic table across the header
//! blocks of one connection, and an encoder.
//!
//! ```ignore
//! let mut encoder = Encoder::new().with_table_size(4096).with_huffman(true);
//! let mut block = Vec::new();
//! encoder.encode(&[Field::new(":method", "GET"), Field::new(":path", "/")], &mut block);
//!
//! let mut decoder = Decoder::new();
//! decoder.set_max_header_list_size(16384);
//! let fields = decoder.decode(&block)?;
//! ```
//!
//! What a peer sends is read by plain Rattle with contracts, which the build proves: `reader.rt` reads integers and
//! string literals, `huffman.rt` decodes Huffman code, `table.rt` holds the static and dynamic tables, and `block.rt`
//! decodes a block's representations. Every function there is total, so no block can panic the program.
//! The encoder is dialect code, since only the program's own fields reach it.

#![targets("x86_64-linux")]

mod block;
mod encode;
mod huffman;
mod reader;
mod table;

use std::fmt;

pub use encode::{Encoder, Indexing};
pub use reader::HpackError;

use table::Table;

/// The size that a dynamic table starts with in HTTP/2, until `SETTINGS_HEADER_TABLE_SIZE` changes it.
pub const DEFAULT_TABLE_SIZE: usize = 4096;

/// The limit on a decoded header list that a `Decoder` starts with: the sum of its fields' sizes, each 32 bytes more
/// than its name and value. HTTP/2 has no limit until `SETTINGS_MAX_HEADER_LIST_SIZE` sets one, but a decoder that
/// had none would let a peer make it hold any amount, since an index of one byte can repeat an entry of 4 KiB.
pub const DEFAULT_MAX_HEADER_LIST_SIZE: usize = 65536;

/// A header field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    /// Never to be put in a dynamic table (RFC 7541, 6.2.3), such as a password or a cookie with little entropy.
    /// An intermediary passes the field on with the same mark.
    pub sensitive: bool,
}

impl Field {
    pub fn new(name: &str, value: &str) -> Field {
        Field { name: name.as_bytes().to_vec(), value: value.as_bytes().to_vec(), sensitive: false }
    }

    /// A field that is never to be indexed.
    pub fn sensitive(name: &str, value: &str) -> Field {
        Field { name: name.as_bytes().to_vec(), value: value.as_bytes().to_vec(), sensitive: true }
    }

    /// The size that the dynamic table and `SETTINGS_MAX_HEADER_LIST_SIZE` count: 32 bytes more than the name and
    /// value.
    pub fn size(&self) -> usize {
        32 + self.name.len() + self.value.len()
    }
}

/// Decodes the header blocks of one direction of one connection, in the order they arrive.
///
/// The dynamic table lasts from block to block, so every block of the connection has to pass through the same
/// decoder. An error leaves the table unknown, and HTTP/2 then ends the connection with `COMPRESSION_ERROR`; the
/// decoder refuses every later block with `HpackError::Failed`.
pub struct Decoder {
    table: Table,
    max_list: usize,
    update_required: bool,
    failed: bool,
}

impl Decoder {
    /// A decoder whose table may hold `DEFAULT_TABLE_SIZE` bytes, as HTTP/2's starts.
    pub fn new() -> Decoder {
        Decoder::with_max_table_size(DEFAULT_TABLE_SIZE)
    }

    /// A decoder whose table may hold `size` bytes, for a connection whose first `SETTINGS_HEADER_TABLE_SIZE`
    /// already applies.
    pub fn with_max_table_size(size: usize) -> Decoder {
        Decoder { table: Table::new(size), max_list: DEFAULT_MAX_HEADER_LIST_SIZE, update_required: false, failed: false }
    }

    /// Sets the most that the peer's encoder may make the table hold, as this side's `SETTINGS_HEADER_TABLE_SIZE`
    /// does once the peer acknowledges it. If the table held more, it shrinks at once, and the next block has to
    /// start with a dynamic table size update.
    pub fn set_max_table_size(&mut self, size: usize) {
        if self.table.set_limit(size) {
            self.update_required = true;
        }
    }

    /// Sets the limit on a decoded header list, as `SETTINGS_MAX_HEADER_LIST_SIZE` does: the sum of the fields'
    /// sizes, each 32 bytes more than its name and value. A block that decodes to more is refused.
    pub fn set_max_header_list_size(&mut self, size: usize) {
        self.max_list = size;
    }

    /// The size of the dynamic table's entries, each 32 bytes more than its name and value.
    pub fn table_size(&self) -> usize {
        self.table.size()
    }

    /// How many entries the dynamic table holds.
    pub fn table_len(&self) -> usize {
        self.table.len()
    }

    /// The name and value of the entry of `index`, which counts the static table's 61 entries from 1 and then the
    /// dynamic table's from the newest.
    pub fn entry(&self, index: usize) -> Option<(&[u8], &[u8])> {
        self.table.get(index as u64).ok()
    }

    /// Decodes one header block, which HTTP/2 carries in a HEADERS or PUSH_PROMISE frame and its CONTINUATION
    /// frames, joined.
    pub fn decode(&mut self, block: &[u8]) -> Result<Vec<Field>, HpackError> {
        if self.failed {
            return Err(HpackError::Failed);
        }
        match block::decode_block(&mut self.table, block, self.max_list, self.update_required) {
            Ok(decoded) => {
                self.update_required = false;
                let mut fields = Vec::with_capacity(decoded.len());
                for (name, value, sensitive) in decoded {
                    fields.push(Field { name, value, sensitive });
                }
                Ok(fields)
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder::new()
    }
}

impl fmt::Display for HpackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for HpackError {}

#[cfg(test)]
mod tests;
