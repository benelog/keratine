// Keratine's glue: sha2's `src/sha256.rs` picks a backend by target and CPU features, with `core::arch`, `asm!` and
// `cpufeatures`, which the dialect has none of; this keeps only its portable one.
mod soft;

/// As sha2's own `compress` does when no other backend is chosen.
pub(crate) fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    soft::compress(state, blocks);
}
