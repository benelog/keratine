//! A stand-in for the `zeroize` crate, over `kera_wipe`, for ported crates that name it.
//!
//! `zeroize` 1.9 wipes with volatile writes behind an inline-assembly barrier, and Rattle has neither, so it doesn't
//! compile (`notes/decisions/crypto.md`, "Porting RustCrypto and rustls"). This crate is Keratine's, not a copy: it
//! has the part of zeroize's API that `rustls-pki-types` uses, the `Zeroize` trait and the `Zeroizing` wrapper, and
//! wipes through `kera_wipe`, whose stores stay because they are made in a function that is never inlined.
//!
//! As with zeroize, a wipe clears the bytes that a value holds now; copies left by moves and reallocations are not
//! reached. Unlike zeroize, a `Vec`'s spare capacity is not wiped, since that needs unsafe code.

use std::ops::{Deref, DerefMut};

/// A value whose secret bytes can be overwritten with zeros.
pub trait Zeroize {
    fn zeroize(&mut self);
}

impl Zeroize for [u8] {
    fn zeroize(&mut self) {
        kera_wipe::wipe(self);
    }
}

impl<const N: usize> Zeroize for [u8; N] {
    fn zeroize(&mut self) {
        kera_wipe::wipe(self);
    }
}

/// Wipes the bytes, then empties the vector.
impl Zeroize for Vec<u8> {
    fn zeroize(&mut self) {
        kera_wipe::wipe(self.as_mut_slice());
        self.clear();
    }
}

impl<T: Zeroize> Zeroize for Option<T> {
    fn zeroize(&mut self) {
        if let Some(value) = self {
            value.zeroize();
        }
    }
}

/// A value that is wiped when it is dropped.
pub struct Zeroizing<T: Zeroize>(T);

impl<T: Zeroize> Zeroizing<T> {
    pub fn new(value: T) -> Zeroizing<T> {
        Zeroizing(value)
    }
}

impl<T: Zeroize> From<T> for Zeroizing<T> {
    fn from(value: T) -> Zeroizing<T> {
        Zeroizing(value)
    }
}

impl<T: Zeroize> Deref for Zeroizing<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> DerefMut for Zeroizing<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Zeroize> Drop for Zeroizing<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::{Zeroize, Zeroizing};

    #[test]
    fn a_vector_is_wiped_and_emptied() {
        let mut secret = vec![1u8, 2, 3];
        secret.zeroize();
        assert!(secret.is_empty());
    }

    #[test]
    fn an_array_is_wiped() {
        let mut secret = [7u8; 4];
        secret.zeroize();
        assert_eq!(secret, [0u8; 4]);
    }

    #[test]
    fn a_wrapped_value_reads_through() {
        let mut secret = Zeroizing::new(vec![5u8, 6]);
        secret.push(7);
        assert_eq!(secret.as_slice(), &[5u8, 6, 7]);
    }
}
