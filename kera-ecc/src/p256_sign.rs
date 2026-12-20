//! ECDSA signing on P-256 with SHA-256 (FIPS 186-5, 6.4.1), the `ecdsa_secp256r1_sha256` of TLS 1.3, with the
//! nonce of RFC 6979 (3.2), and the private key that signs.
//!
//! The private scalar d, the nonce k, its inverse, and everything computed from them before r and s are secret, so
//! this is written as `p256_ecdh.rs` is, and reuses its arithmetic:
//!
//! - k·G is `p256_ecdh.rs`'s ladder, with complete addition formulas and swaps by masks;
//! - arithmetic modulo the group's order n is the same Montgomery product and masked addition as the field's, with
//!   n's constants in place of p's; `ecdsa.rs`'s `Modulus`, which branches, is not used on a secret;
//! - k⁻¹ is k^(n - 2), by Fermat's little theorem, whose exponent is public;
//! - the nonce's range is checked by masks, and only that verdict is a branch, which is taken again with a chance of
//!   about 2^-32 for each nonce.
//!
//! The branches that remain are on public values: whether r or s came out zero, which FIPS 186-5 answers with a new
//! nonce, and the loop counters. Constant time is a goal that is tested, not proved, as for X25519 and ECDH.
//!
//! The nonce is RFC 6979's alone, with no random bytes mixed in (3.6): see `notes/decisions/crypto.md`.

use std::fmt;

use kera_sha::{sha256, HmacSha256};

use crate::der::{encode_signature, parse_pkcs8, parse_sec1, KeyParts, KeyRefusal};
use crate::montgomery::{from_be_bytes, is_zero, to_be_bytes, Limbs};
use crate::p256::P256PublicKey;
use crate::p256_ecdh::{add_mod, mask, montgomery_mul, multiply_base, p256_public_key, scalar, select, subtract_limbs, N};
use crate::EccError;

/// `-n^-1 mod 2^64`, for the Montgomery product modulo n.
const N_NEGATED_INVERSE: u64 = 0xccd1_c8aa_ee00_bc4f;

/// `R² mod n`, with R = 2^256: the Montgomery product of a number with it is the number in Montgomery form.
const N_R_SQUARED: Limbs = [0x8324_4c95_be79_eea2, 0x4699_799c_49bd_6fa6, 0x2845_b239_2b6b_ec59, 0x66e1_2d94_f3d9_5620];

/// One, as the Montgomery product's second operand takes a number out of Montgomery form.
const ONE: Limbs = [1, 0, 0, 0];

/// `n - 2`, the exponent that inverts modulo n.
const N_MINUS_TWO: Limbs = [0xf3b9_cac2_fc63_254f, 0xbce6_faad_a717_9e84, 0xffff_ffff_ffff_ffff, 0xffff_ffff_0000_0000];

/// The Montgomery product `a · b · R^-1 mod n`, for `a` and `b` below n.
fn mul_n(a: &Limbs, b: &Limbs) -> Limbs {
    montgomery_mul(a, b, &N, N_NEGATED_INVERSE)
}

/// `a mod n`, for any `a` below 2^256, which is below 2n, so one subtraction, kept or not by a mask, is enough.
fn reduce_n(a: &Limbs) -> Limbs {
    let (reduced, borrow) = subtract_limbs(a, &N);
    select(mask(borrow), a, &reduced)
}

/// `a^(n - 2)`, the inverse of `a` modulo the prime n, with `a` and the result in Montgomery form. The exponent is
/// public, so its bits may steer the loop; the multiplications are the same whatever `a` is.
fn invert_n(a: &Limbs) -> Limbs {
    let mut result = mul_n(&N_R_SQUARED, &ONE);
    for i in (0..256).rev() {
        result = mul_n(&result, &result);
        if (N_MINUS_TWO[i / 64] >> (i % 64)) & 1 == 1 {
            result = mul_n(&result, a);
        }
    }
    result
}

/// HMAC-SHA-256 under `key` of the parts, one after the other.
fn hmac(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    for part in parts {
        mac.update(part);
    }
    mac.finish()
}

/// The nonces of RFC 6979, 3.2, for a 256-bit order and SHA-256: an HMAC-DRBG whose seed is the private key and the
/// message's hash. Its state K and V is secret, and is wiped when it is dropped.
struct Nonces {
    k: [u8; 32],
    v: [u8; 32],
    /// Whether a nonce has been given, so that the next one starts with step h.3's update of K and V.
    started: bool,
}

impl Nonces {
    /// Steps b to g: `secret` is int2octets(x), and `hash` is bits2octets(h1), the hash read as a number modulo n,
    /// which for a 256-bit hash and a 256-bit order is the hash as it is unless it is n or above.
    fn new(secret: &[u8; 32], hash: &[u8; 32]) -> Nonces {
        let mut nonces = Nonces { k: [0; 32], v: [1; 32], started: false };
        nonces.k = hmac(&nonces.k, &[&nonces.v[..], &[0u8][..], &secret[..], &hash[..]]);
        nonces.v = hmac(&nonces.k, &[&nonces.v[..]]);
        nonces.k = hmac(&nonces.k, &[&nonces.v[..], &[1u8][..], &secret[..], &hash[..]]);
        nonces.v = hmac(&nonces.k, &[&nonces.v[..]]);
        nonces
    }

    /// Step h: the next k in [1, n - 1]. With a 256-bit order, one block of HMAC output is the whole candidate, and
    /// bits2int takes it as it is; a candidate out of range, or one that the caller turns down because r or s came
    /// out zero, is followed by K = HMAC_K(V || 0x00) and V = HMAC_K(V) before the next.
    fn next(&mut self) -> Limbs {
        loop {
            if self.started {
                self.k = hmac(&self.k, &[&self.v[..], &[0u8][..]]);
                self.v = hmac(&self.k, &[&self.v[..]]);
            }
            self.started = true;
            self.v = hmac(&self.k, &[&self.v[..]]);
            if let Ok(k) = scalar(&self.v) {
                return k;
            }
        }
    }
}

impl Drop for Nonces {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.k);
        kera_wipe::wipe(&mut self.v);
    }
}

/// The ECDSA signature (r, s) of a 32-byte hash by the scalar `secret`, which is in [1, n - 1], with the nonce of
/// RFC 6979. FIPS 186-5, 6.4.1: e is the hash as a number, which for SHA-256 and a 256-bit n is all of it, reduced
/// modulo n; R = k·G; r = R's x modulo n; s = k⁻¹(e + r·d) modulo n; a zero r or s takes the next nonce.
fn sign(secret: &[u8; 32], digest: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let e = reduce_n(&from_be_bytes(digest));
    let mut nonces = Nonces::new(secret, &to_be_bytes(&e));
    let mut d = from_be_bytes(secret);
    let mut d_montgomery = mul_n(&d, &N_R_SQUARED);
    let e_montgomery = mul_n(&e, &N_R_SQUARED);
    loop {
        let mut k = nonces.next();
        let mut k_bytes = to_be_bytes(&k);
        let point = multiply_base(&k_bytes);
        kera_wipe::wipe(&mut k_bytes);
        // k is in [1, n - 1], so k·G is never the point at infinity, and an `Err` would be a bug; it is taken as a zero
        // r is, by the next nonce, so that no input reaches a panic.
        let x = match point {
            Ok((x, _)) => x,
            Err(_) => {
                kera_wipe::wipe_u64(&mut k);
                continue;
            }
        };
        // R's x is below p, which is below 2n.
        let r = reduce_n(&from_be_bytes(&x));
        let mut k_montgomery = mul_n(&k, &N_R_SQUARED);
        let mut k_inverse = invert_n(&k_montgomery);
        let mut sum = add_mod(&e_montgomery, &mul_n(&mul_n(&r, &N_R_SQUARED), &d_montgomery), &N);
        let s = mul_n(&mul_n(&k_inverse, &sum), &ONE);
        kera_wipe::wipe_u64(&mut k);
        kera_wipe::wipe_u64(&mut k_montgomery);
        kera_wipe::wipe_u64(&mut k_inverse);
        kera_wipe::wipe_u64(&mut sum);
        // r and s are the signature, which is public: these branches tell nothing.
        if is_zero(&r) || is_zero(&s) {
            continue;
        }
        kera_wipe::wipe_u64(&mut d);
        kera_wipe::wipe_u64(&mut d_montgomery);
        return (to_be_bytes(&r), to_be_bytes(&s));
    }
}

/// An ECDSA signature on P-256: r and s, each in [1, n - 1].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P256Signature {
    r: [u8; 32],
    s: [u8; 32],
}

impl P256Signature {
    /// r, as 32 big-endian bytes.
    pub fn r(&self) -> &[u8; 32] {
        &self.r
    }

    /// s, as 32 big-endian bytes.
    pub fn s(&self) -> &[u8; 32] {
        &self.s
    }

    /// The DER `Ecdsa-Sig-Value`, `SEQUENCE { r INTEGER, s INTEGER }` (RFC 3279, 2.2.3), which TLS's CertificateVerify
    /// and X.509 carry, and which `P256PublicKey::verify_sha256` reads.
    pub fn to_der(&self) -> Vec<u8> {
        encode_signature(&self.r, &self.s)
    }

    /// The fixed 64 bytes `r || s`, as JWS's ES256 (RFC 7518, 3.4) and `P256PublicKey::verify_components` take them.
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&self.r);
        out[32..].copy_from_slice(&self.s);
        out
    }
}

/// A P-256 private key, which signs with ECDSA and SHA-256.
///
/// Its scalar is wiped when it is dropped, with `kera_wipe`, and its `Debug` prints the public key alone. It is not
/// `Clone`, so that the scalar has one place to be wiped from.
pub struct P256PrivateKey {
    secret: [u8; 32],
    public: P256PublicKey,
}

impl P256PrivateKey {
    /// The key whose scalar is `secret`, 32 big-endian bytes, which has to be in [1, n - 1].
    pub fn from_bytes(secret: &[u8; 32]) -> Result<P256PrivateKey, EccError> {
        let public = P256PublicKey::from_sec1(&p256_public_key(secret)?)?;
        Ok(P256PrivateKey { secret: *secret, public })
    }

    /// Reads a PKCS #8 `PrivateKeyInfo` (RFC 5958), the DER of PEM's `PRIVATE KEY`, which
    /// `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` writes, and which rustls-pki-types gives as
    /// `PrivateKeyDer::Pkcs8`.
    ///
    /// A key for another algorithm or curve is `UnsupportedKey`, DER that isn't such a key, or whose public key
    /// doesn't match its scalar, is `InvalidPrivateKey`, and a scalar that is zero or not below n is
    /// `InvalidSecretKey`.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<P256PrivateKey, EccError> {
        P256PrivateKey::from_parts(parse_pkcs8(der))
    }

    /// Reads a SEC 1 `ECPrivateKey` (RFC 5915), the DER of PEM's `EC PRIVATE KEY`, which `openssl ecparam -genkey`
    /// writes, and which rustls-pki-types gives as `PrivateKeyDer::Sec1`. Its curve has to be named in it, as
    /// secp256r1. It is refused as `from_pkcs8_der` says.
    pub fn from_sec1_der(der: &[u8]) -> Result<P256PrivateKey, EccError> {
        P256PrivateKey::from_parts(parse_sec1(der))
    }

    fn from_parts(parts: Result<KeyParts<'_>, KeyRefusal>) -> Result<P256PrivateKey, EccError> {
        let parts = match parts {
            Ok(parts) => parts,
            Err(KeyRefusal::Malformed) => return Err(EccError::InvalidPrivateKey),
            Err(KeyRefusal::Unsupported) => return Err(EccError::UnsupportedKey),
        };
        let key = P256PrivateKey::from_bytes(&parts.scalar)?;
        if let Some(public) = parts.public {
            if public != key.public.to_sec1().as_slice() {
                return Err(EccError::InvalidPrivateKey);
            }
        }
        Ok(key)
    }

    /// The public key, for a caller to check against the certificate that it is to go with.
    pub fn public_key(&self) -> &P256PublicKey {
        &self.public
    }

    /// Signs `message` with SHA-256: `ecdsa_secp256r1_sha256`, as TLS 1.3's CertificateVerify signs its content.
    /// The same key and message always give the same signature, by RFC 6979.
    pub fn sign_sha256(&self, message: &[u8]) -> P256Signature {
        self.sign_prehashed(&sha256(message))
    }

    /// Signs a SHA-256 hash that the caller has computed.
    pub fn sign_prehashed(&self, digest: &[u8; 32]) -> P256Signature {
        let (r, s) = sign(&self.secret, digest);
        P256Signature { r, s }
    }
}

impl Drop for P256PrivateKey {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.secret);
    }
}

impl fmt::Debug for P256PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("P256PrivateKey").field("public", &self.public).finish()
    }
}

#[cfg(test)]
pub(crate) fn nonce_for_test(secret: &[u8; 32], digest: &[u8; 32]) -> [u8; 32] {
    let e = reduce_n(&from_be_bytes(digest));
    let mut nonces = Nonces::new(secret, &to_be_bytes(&e));
    to_be_bytes(&nonces.next())
}

#[cfg(test)]
pub(crate) fn order_constants_for_test() -> (Limbs, Limbs) {
    // R mod n by the product with R², and n - 2's inverse check by k · k⁻¹ = 1 for k = 2.
    let r_mod_n = mul_n(&N_R_SQUARED, &ONE);
    let two = mul_n(&[2, 0, 0, 0], &N_R_SQUARED);
    let product = mul_n(&mul_n(&two, &invert_n(&two)), &ONE);
    (r_mod_n, product)
}
