/// Writes bits into bytes from the least significant bit up, as DEFLATE packs them.
pub struct BitWriter {
    out: Vec<u8>,
    /// The bits not yet in `out`; the first one written is the lowest.
    pending: u64,
    /// How many bits `pending` holds, always below 32 between calls.
    count: u32,
}

impl BitWriter {
    /// A writer that appends to `out`.
    pub fn new(out: Vec<u8>) -> BitWriter {
        BitWriter { out, pending: 0, count: 0 }
    }

    /// Appends the low `count` bits of `value`, lowest first. A `count` over 32 is taken as 32.
    pub fn put(&mut self, value: u32, count: u32) {
        let count = if count > 32 { 32 } else { count };
        let mask = (1u64 << count) - 1;
        // self.count is below 32 and count at most 32, so the shift is below 32 and the sum below 64.
        self.pending |= (value as u64 & mask) << self.count;
        self.count += count;
        if self.count >= 32 {
            self.out.extend_from_slice(&(self.pending as u32).to_le_bytes());
            self.pending >>= 32;
            self.count -= 32;
        }
    }

    /// How many bits of the last byte are in use, 0 to 7.
    pub fn bits_in_last_byte(&self) -> u32 {
        self.count & 7
    }

    /// Fills the last byte with zero bits and moves every whole byte to the output.
    pub fn align(&mut self) {
        while self.count > 0 {
            self.out.push(self.pending as u8);
            self.pending >>= 8;
            self.count = self.count.saturating_sub(8);
        }
        self.pending = 0;
    }

    /// Appends whole bytes, after aligning.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.align();
        self.out.extend_from_slice(bytes);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}
