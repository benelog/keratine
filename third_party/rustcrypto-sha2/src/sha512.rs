// Keratine's glue, as in `sha256.rs`: the portable backend alone.
mod soft;

/// As sha2's own `compress` does when no other backend is chosen.
pub(crate) fn compress(state: &mut [u64; 8], blocks: &[[u8; 128]]) {
    soft::compress(state, blocks);
}
