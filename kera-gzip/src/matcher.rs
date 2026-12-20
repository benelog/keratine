//! LZ77 matching with hash chains, after zlib's `longest_match`.

use crate::symbols::{MAX_DISTANCE, MAX_MATCH, MIN_MATCH};

/// No position: it is never below a position, which ends a chain.
const NONE: usize = usize::MAX;
/// A search stops at a match this long.
const NICE_LENGTH: usize = 128;
/// A match of the minimum length this far back costs more than its three literals.
const TOO_FAR: usize = 4096;

pub struct Matcher<'a> {
    data: &'a [u8],
    /// For each hash, the last position inserted that has it. It has `mask + 1` entries.
    head: Vec<usize>,
    /// For each position, modulo the table's size, the one before it with the same hash. It has `mask + 1` entries.
    previous: Vec<usize>,
    /// The table's size less one; the size is a power of two, 256 to 32768, and covers the data or the whole window.
    mask: usize,
    /// What turns 32 bits into a hash below the table's size: 17 to 24.
    shift: u32,
    /// The first position that is not in the chains.
    next: usize,
}

impl<'a> Matcher<'a> {
    pub fn new(data: &'a [u8]) -> Matcher<'a> {
        // Short data gets small tables, since filling them costs more than compressing it.
        let mut bits = 8;
        while bits < 15 && (1usize << bits) < data.len() {
            bits += 1;
        }
        let size = 1usize << bits;
        Matcher { data, head: vec![NONE; size], previous: vec![NONE; size], mask: size - 1, shift: 32 - bits, next: 0 }
    }

    /// The hash of the three bytes at `pos`, below the table's size. `pos + 2` is inside the data.
    fn hash(&self, pos: usize) -> usize {
        let bytes = self.data[pos] as u32 | (self.data[pos + 1] as u32) << 8 | (self.data[pos + 2] as u32) << 16;
        // The shift is 17 to 24, so what is left is below the table's size.
        (bytes.wrapping_mul(0x9e37_79b1) >> self.shift) as usize
    }

    /// Puts every position before `end` into the chains, except the last two of the data, which have no three bytes.
    pub fn insert_until(&mut self, end: usize) {
        let end = end.min(self.data.len().saturating_sub(MIN_MATCH - 1));
        while self.next < end {
            let pos = self.next;
            let hash = self.hash(pos);
            self.previous[pos & self.mask] = self.head[hash];
            self.head[hash] = pos;
            self.next = pos + 1;
        }
    }

    /// The longest match for the bytes at `pos` that is longer than `floor`, as its length and distance, or (0, 0).
    /// It looks at `chain` earlier positions at most, and puts `pos` into the chains.
    pub fn find(&mut self, pos: usize, floor: usize, chain: usize) -> (usize, usize) {
        let data = self.data;
        if pos >= data.len() {
            return (0, 0);
        }
        let max = (data.len() - pos).min(MAX_MATCH);
        if max < MIN_MATCH || floor >= max {
            return (0, 0);
        }
        // The candidates are the positions before `pos` with its hash, nearest first.
        self.insert_until(pos);
        let mut candidate = self.head[self.hash(pos)];
        self.insert_until(pos + 1);

        let mut best = floor;
        let mut distance = 0;
        let mut chain = chain;
        while chain > 0 && candidate < pos && pos - candidate <= MAX_DISTANCE {
            // best is below max here, and pos + max is inside the data; candidate is before pos.
            if data[candidate + best] == data[pos + best] {
                let length = common_length(data, candidate, pos, max);
                if length > best {
                    best = length;
                    distance = pos - candidate;
                    if length >= NICE_LENGTH || length >= max {
                        break;
                    }
                }
            }
            // A slot of `previous` holds its position's link until a position one table further on is inserted, and
            // none is before `pos`. The slot of `pos` itself was just written, for a candidate at the full distance;
            // its link is then not further back, which ends the search here, as does NONE.
            let further = self.previous[candidate & self.mask];
            if further >= candidate {
                break;
            }
            candidate = further;
            chain -= 1;
        }
        if distance == 0 || (best == MIN_MATCH && distance > TOO_FAR) {
            return (0, 0);
        }
        (best, distance)
    }
}

/// How many bytes at `a` and at `b` are the same, up to `max`. `a` is before `b`, and `b + max` is inside the data.
fn common_length(data: &[u8], a: usize, b: usize, max: usize) -> usize {
    let mut length = 0;
    while length < max && data[a + length] == data[b + length] {
        length += 1;
    }
    length
}
