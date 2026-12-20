//! Overwrites secrets with zeros when they are no longer needed.
//!
//! Rattle's std has no volatile write, and an optimizer may drop a store to memory that nothing reads again, which is
//! what a wipe before a value dies is. Each function here stores zeros through the slice it is given, inside a
//! function that is never inlined, and then hands the slice to `black_box`. Rattle's optimizer works within a
//! function, and a store through a parameter is what the caller sees, so the stores stay; what follows the call can't
//! make them dead, since the caller only sees a call. That is how this compiler behaves, not a promise of the
//! language: `tools/constant-time.sh` lists the loop, and `notes/decisions/crypto.md` says why an `asm fn`, which
//! would be one, was not taken.
//!
//! A wipe clears the memory that it is given and nothing else: copies that a move left behind, registers, and the
//! stack of functions that held the secret are not cleared. `notes/decisions/crypto.md` says which secrets are wiped.

use core::hint::black_box;

/// Sets every byte of `bytes` to zero.
#[inline(never)]
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        *byte = 0;
    }
    black_box(bytes);
}

/// Sets every word of `words` to zero.
#[inline(never)]
pub fn wipe_u32(words: &mut [u32]) {
    for word in words.iter_mut() {
        *word = 0;
    }
    black_box(words);
}

/// Sets every word of `words` to zero.
#[inline(never)]
pub fn wipe_u64(words: &mut [u64]) {
    for word in words.iter_mut() {
        *word = 0;
    }
    black_box(words);
}

#[cfg(test)]
mod tests;
