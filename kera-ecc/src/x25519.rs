//! X25519 (RFC 7748, section 5): the Montgomery ladder on Curve25519's u-coordinate.

use crate::field25519::{conditional_swap, Fe};
use crate::EccError;

/// (486662 - 2) / 4, the constant of the ladder's doubling.
const A24: u64 = 121665;

/// X25519 of a 32-byte scalar and a u-coordinate, as RFC 7748 defines it: the scalar is clamped and the u-coordinate's
/// top bit is ignored.
///
/// Each of the 255 steps does the same field operations, and the conditional swaps use masks, so the time does not
/// depend on the scalar.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;

    let x1 = Fe::from_bytes(u);
    let mut x2 = Fe::ONE;
    let mut z2 = Fe::ZERO;
    let mut x3 = x1;
    let mut z3 = Fe::ONE;
    let mut swap: u64 = 0;
    for t in (0..255).rev() {
        let bit = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= bit;
        conditional_swap(&mut x2, &mut x3, swap);
        conditional_swap(&mut z2, &mut z3, swap);
        swap = bit;

        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let c = x3.add(z3);
        let d = x3.sub(z3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(e.mul_small(A24)));
    }
    kera_wipe::wipe(&mut k);
    conditional_swap(&mut x2, &mut x3, swap);
    conditional_swap(&mut z2, &mut z3, swap);
    x2.mul(z2.invert()).to_bytes()
}

/// The public key of a 32-byte secret: X25519 of it and the base point, whose u-coordinate is 9.
pub fn x25519_public_key(secret: &[u8; 32]) -> [u8; 32] {
    let mut base_point = [0u8; 32];
    base_point[0] = 9;
    x25519(secret, &base_point)
}

/// The shared secret of a key exchange, refused if it is all zeros, as it is when the peer sends a point of small
/// order (RFC 7748, section 6.1; TLS 1.3 requires the check). The check ORs every byte, so it takes the same time
/// whatever the secret.
pub fn x25519_shared_secret(secret: &[u8; 32], peer_public_key: &[u8; 32]) -> Result<[u8; 32], EccError> {
    let shared = x25519(secret, peer_public_key);
    let mut any = 0u8;
    for &byte in &shared {
        any |= byte;
    }
    if any == 0 {
        return Err(EccError::WeakSharedSecret);
    }
    Ok(shared)
}
