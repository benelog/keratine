//! Keratine's signature algorithms for rustls-webpki: `pki_types::SignatureVerificationAlgorithm` over `kera_ecc`
//! and `kera_rsa`, in place of the `ring` and `aws-lc-rs` ones that webpki has built in.
//!
//! Each algorithm is a function named after the static that ring's gets in rustls, in lower case, such as
//! `ecdsa_p256_sha256()` for `rustls_ring::ECDSA_P256_SHA256` (`webpki::ring::ECDSA_P256_SHA256` before webpki 0.104),
//! and does what ring's does:
//!
//! - ECDSA on P-256 and P-384 with SHA-256 or SHA-384, the signature in ASN.1 DER and the key an uncompressed point;
//! - RSA PKCS #1 v1.5 with SHA-256, SHA-384 or SHA-512, with the algorithm's NULL parameters or without them, for
//!   keys of 2048 to 8192 bits, and with SHA-384 for keys of 3072 to 8192 bits;
//! - RSASSA-PSS with SHA-256, SHA-384 or SHA-512, MGF1 over the same hash and a salt as long as the hash, for
//!   rsaEncryption keys of 2048 to 8192 bits.
//!
//! An RSA key is the PKCS #1 RSAPublicKey that a SubjectPublicKeyInfo's BIT STRING holds, with positive, minimal
//! INTEGERs, and an odd public exponent from 3 to 2^33 - 1, as ring requires. Ed25519, P-521 and ECDSA with SHA-512
//! are not here, since kera-ecc has none of them.
//!
//! `all_verification_algs()` lists them all, for `webpki::PathBuilder`; a TLS client picks one
//! by the signature scheme for CertificateVerify. Everything here works on public values, so nothing needs constant
//! time.
//!
//! The crate depends on std, the other `kera_*` crates and `pki_types`, which defines the trait; it doesn't depend on
//! webpki, so webpki's own tests can take it, and run its `alg_tests.rs` against these algorithms. The test
//! chains of kera-x509, the crate that webpki replaced, go through webpki with them in `chains/`.

use std::fmt;

use kera_ecc::{P256PublicKey, P384PublicKey};
use kera_rsa::SignatureHash;
use pki_types::{AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm};

/// The hash that an ECDSA signature covers. The curve is the key's.
#[derive(Clone, Copy, Debug)]
enum EcdsaHash {
    Sha256,
    Sha384,
}

/// How one algorithm checks a signature.
#[derive(Clone, Copy, Debug)]
enum Check {
    EcdsaP256(EcdsaHash),
    EcdsaP384(EcdsaHash),
    /// PKCS #1 v1.5, for moduli of at least this many bits and at most 8192.
    RsaPkcs1(SignatureHash, usize),
    /// RSASSA-PSS, for moduli of 2048 to 8192 bits.
    RsaPss(SignatureHash),
}

/// A signature algorithm as webpki sees it: the identifiers that it is chosen by, as the DER that pki_types'
/// `alg_id` has for them, and its check.
///
/// The identifiers are bytes, not `AlgorithmIdentifier`s, which are made when webpki asks: the prover can't yet
/// follow a static that holds another crate's private field with a pointer in it, as an `AlgorithmIdentifier` does.
struct KeratineAlgorithm {
    name: &'static str,
    public_key_alg_id: &'static [u8],
    signature_alg_id: &'static [u8],
    check: Check,
}

impl fmt::Debug for KeratineAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "kera_webpki_algs::{}", self.name)
    }
}

impl SignatureVerificationAlgorithm for KeratineAlgorithm {
    fn verify_signature(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), InvalidSignature> {
        match self.check {
            Check::EcdsaP256(hash) => {
                let key = P256PublicKey::from_sec1(public_key).map_err(|_| InvalidSignature)?;
                key.verify_prehashed(&ecdsa_digest(hash, message), signature).map_err(|_| InvalidSignature)
            }
            Check::EcdsaP384(hash) => {
                let key = P384PublicKey::from_sec1(public_key).map_err(|_| InvalidSignature)?;
                key.verify_prehashed(&ecdsa_digest(hash, message), signature).map_err(|_| InvalidSignature)
            }
            Check::RsaPkcs1(hash, min_bits) => {
                let key = rsa_key(public_key, min_bits)?;
                kera_rsa::verify_pkcs1v15(&key, hash, message, signature).map_err(|_| InvalidSignature)
            }
            Check::RsaPss(hash) => {
                let key = rsa_key(public_key, 2048)?;
                kera_rsa::verify_pss(&key, hash, message, signature).map_err(|_| InvalidSignature)
            }
        }
    }

    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        AlgorithmIdentifier::from_slice(self.public_key_alg_id)
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        AlgorithmIdentifier::from_slice(self.signature_alg_id)
    }
}

fn ecdsa_digest(hash: EcdsaHash, message: &[u8]) -> Vec<u8> {
    match hash {
        EcdsaHash::Sha256 => kera_sha::sha256(message).to_vec(),
        EcdsaHash::Sha384 => kera_sha::sha384(message).to_vec(),
    }
}

/// The largest modulus and public exponent that ring takes, in bits.
const MAX_RSA_BITS: usize = 8192;
const MAX_EXPONENT_BITS: usize = 33;

/// Reads an RSAPublicKey whose modulus has `min_bits` to 8192 bits and whose exponent is odd, from 3 to 2^33 - 1.
fn rsa_key(der: &[u8], min_bits: usize) -> Result<kera_rsa::PublicKey, InvalidSignature> {
    let key = kera_rsa::PublicKey::from_pkcs1_der(der).map_err(|_| InvalidSignature)?;
    let bits = key.modulus().bits();
    if bits < min_bits || bits > MAX_RSA_BITS {
        return Err(InvalidSignature);
    }
    let exponent = key.exponent();
    if !exponent.bit(0) || exponent.bits() < 2 || exponent.bits() > MAX_EXPONENT_BITS {
        return Err(InvalidSignature);
    }
    Ok(key)
}

// AlgorithmIdentifiers' contents, the same bytes as those of pki_types::alg_id.

/// id-ecPublicKey with the P-256 curve (RFC 5480, 2.1.1).
const ECDSA_P256: &[u8] = &[
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
];

/// id-ecPublicKey with the P-384 curve.
const ECDSA_P384: &[u8] = &[
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22,
];

/// ecdsa-with-SHA256 (RFC 5758, 3.2).
const ECDSA_SHA256: &[u8] = &[
    0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];

/// ecdsa-with-SHA384.
const ECDSA_SHA384: &[u8] = &[
    0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03,
];

/// rsaEncryption with NULL parameters (RFC 3279, 2.3.1).
const RSA_ENCRYPTION: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
];

/// sha256WithRSAEncryption with NULL parameters (RFC 4055, 5).
const RSA_PKCS1_SHA256: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
];

/// sha384WithRSAEncryption with NULL parameters.
const RSA_PKCS1_SHA384: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c, 0x05, 0x00,
];

/// sha512WithRSAEncryption with NULL parameters.
const RSA_PKCS1_SHA512: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d, 0x05, 0x00,
];

/// sha256WithRSAEncryption without parameters, which some encoders write.
const RSA_PKCS1_SHA256_ABSENT_PARAMS: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b,
];

/// sha384WithRSAEncryption without parameters.
const RSA_PKCS1_SHA384_ABSENT_PARAMS: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c,
];

/// sha512WithRSAEncryption without parameters.
const RSA_PKCS1_SHA512_ABSENT_PARAMS: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d,
];

/// RSASSA-PSS with SHA-256, MGF1 over SHA-256 and a 32-byte salt (RFC 4055, 3.1).
const RSA_PSS_SHA256: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a, 0x30, 0x34, 0xa0, 0x0f, 0x30, 0x0d, 0x06, 0x09,
    0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0xa1, 0x1c, 0x30, 0x1a, 0x06, 0x09, 0x2a, 0x86,
    0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
    0x01, 0x05, 0x00, 0xa2, 0x03, 0x02, 0x01, 0x20,
];

/// RSASSA-PSS with SHA-384, MGF1 over SHA-384 and a 48-byte salt.
const RSA_PSS_SHA384: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a, 0x30, 0x34, 0xa0, 0x0f, 0x30, 0x0d, 0x06, 0x09,
    0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0xa1, 0x1c, 0x30, 0x1a, 0x06, 0x09, 0x2a, 0x86,
    0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
    0x02, 0x05, 0x00, 0xa2, 0x03, 0x02, 0x01, 0x30,
];

/// RSASSA-PSS with SHA-512, MGF1 over SHA-512 and a 64-byte salt.
const RSA_PSS_SHA512: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a, 0x30, 0x34, 0xa0, 0x0f, 0x30, 0x0d, 0x06, 0x09,
    0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0xa1, 0x1c, 0x30, 0x1a, 0x06, 0x09, 0x2a, 0x86,
    0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
    0x03, 0x05, 0x00, 0xa2, 0x03, 0x02, 0x01, 0x40,
];

static ECDSA_P256_SHA256: KeratineAlgorithm = KeratineAlgorithm {
    name: "ECDSA_P256_SHA256",
    public_key_alg_id: ECDSA_P256,
    signature_alg_id: ECDSA_SHA256,
    check: Check::EcdsaP256(EcdsaHash::Sha256),
};

static ECDSA_P256_SHA384: KeratineAlgorithm = KeratineAlgorithm {
    name: "ECDSA_P256_SHA384",
    public_key_alg_id: ECDSA_P256,
    signature_alg_id: ECDSA_SHA384,
    check: Check::EcdsaP256(EcdsaHash::Sha384),
};

static ECDSA_P384_SHA256: KeratineAlgorithm = KeratineAlgorithm {
    name: "ECDSA_P384_SHA256",
    public_key_alg_id: ECDSA_P384,
    signature_alg_id: ECDSA_SHA256,
    check: Check::EcdsaP384(EcdsaHash::Sha256),
};

static ECDSA_P384_SHA384: KeratineAlgorithm = KeratineAlgorithm {
    name: "ECDSA_P384_SHA384",
    public_key_alg_id: ECDSA_P384,
    signature_alg_id: ECDSA_SHA384,
    check: Check::EcdsaP384(EcdsaHash::Sha384),
};

static RSA_PKCS1_2048_8192_SHA256: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA256",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA256,
    check: Check::RsaPkcs1(SignatureHash::Sha256, 2048),
};

static RSA_PKCS1_2048_8192_SHA384: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA384",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA384,
    check: Check::RsaPkcs1(SignatureHash::Sha384, 2048),
};

static RSA_PKCS1_2048_8192_SHA512: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA512",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA512,
    check: Check::RsaPkcs1(SignatureHash::Sha512, 2048),
};

static RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA256_ABSENT_PARAMS,
    check: Check::RsaPkcs1(SignatureHash::Sha256, 2048),
};

static RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA384_ABSENT_PARAMS,
    check: Check::RsaPkcs1(SignatureHash::Sha384, 2048),
};

static RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA512_ABSENT_PARAMS,
    check: Check::RsaPkcs1(SignatureHash::Sha512, 2048),
};

static RSA_PKCS1_3072_8192_SHA384: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PKCS1_3072_8192_SHA384",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PKCS1_SHA384,
    check: Check::RsaPkcs1(SignatureHash::Sha384, 3072),
};

static RSA_PSS_2048_8192_SHA256_LEGACY_KEY: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PSS_2048_8192_SHA256_LEGACY_KEY",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PSS_SHA256,
    check: Check::RsaPss(SignatureHash::Sha256),
};

static RSA_PSS_2048_8192_SHA384_LEGACY_KEY: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PSS_2048_8192_SHA384_LEGACY_KEY",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PSS_SHA384,
    check: Check::RsaPss(SignatureHash::Sha384),
};

static RSA_PSS_2048_8192_SHA512_LEGACY_KEY: KeratineAlgorithm = KeratineAlgorithm {
    name: "RSA_PSS_2048_8192_SHA512_LEGACY_KEY",
    public_key_alg_id: RSA_ENCRYPTION,
    signature_alg_id: RSA_PSS_SHA512,
    check: Check::RsaPss(SignatureHash::Sha512),
};

/// Every algorithm here, in the order of webpki's own `ALL_VERIFICATION_ALGS` with ring.
///
/// It is a new list at each call, since a static of `dyn` pointers is another thing that the prover can't yet follow
/// from another crate; webpki takes it as a slice.
pub fn all_verification_algs() -> Vec<&'static dyn SignatureVerificationAlgorithm> {
    vec![
        ecdsa_p256_sha256(),
        ecdsa_p256_sha384(),
        ecdsa_p384_sha256(),
        ecdsa_p384_sha384(),
        rsa_pkcs1_2048_8192_sha256(),
        rsa_pkcs1_2048_8192_sha384(),
        rsa_pkcs1_2048_8192_sha512(),
        rsa_pkcs1_2048_8192_sha256_absent_params(),
        rsa_pkcs1_2048_8192_sha384_absent_params(),
        rsa_pkcs1_2048_8192_sha512_absent_params(),
        rsa_pkcs1_3072_8192_sha384(),
        rsa_pss_2048_8192_sha256_legacy_key(),
        rsa_pss_2048_8192_sha384_legacy_key(),
        rsa_pss_2048_8192_sha512_legacy_key(),
    ]
}

/// ECDSA signatures using the P-256 curve and SHA-256.
pub fn ecdsa_p256_sha256() -> &'static dyn SignatureVerificationAlgorithm {
    &ECDSA_P256_SHA256
}

/// ECDSA signatures using the P-256 curve and SHA-384, a pairing that ring deprecates as nonsensical but still has.
pub fn ecdsa_p256_sha384() -> &'static dyn SignatureVerificationAlgorithm {
    &ECDSA_P256_SHA384
}

/// ECDSA signatures using the P-384 curve and SHA-256, a pairing that ring deprecates as nonsensical but still has.
pub fn ecdsa_p384_sha256() -> &'static dyn SignatureVerificationAlgorithm {
    &ECDSA_P384_SHA256
}

/// ECDSA signatures using the P-384 curve and SHA-384.
pub fn ecdsa_p384_sha384() -> &'static dyn SignatureVerificationAlgorithm {
    &ECDSA_P384_SHA384
}

/// RSA PKCS #1 v1.5 signatures using SHA-256, for keys of 2048 to 8192 bits.
pub fn rsa_pkcs1_2048_8192_sha256() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA256
}

/// RSA PKCS #1 v1.5 signatures using SHA-384, for keys of 2048 to 8192 bits.
pub fn rsa_pkcs1_2048_8192_sha384() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA384
}

/// RSA PKCS #1 v1.5 signatures using SHA-512, for keys of 2048 to 8192 bits.
pub fn rsa_pkcs1_2048_8192_sha512() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA512
}

/// RSA PKCS #1 v1.5 signatures using SHA-256, for keys of 2048 to 8192 bits, named without the NULL parameters.
pub fn rsa_pkcs1_2048_8192_sha256_absent_params() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS
}

/// RSA PKCS #1 v1.5 signatures using SHA-384, for keys of 2048 to 8192 bits, named without the NULL parameters.
pub fn rsa_pkcs1_2048_8192_sha384_absent_params() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS
}

/// RSA PKCS #1 v1.5 signatures using SHA-512, for keys of 2048 to 8192 bits, named without the NULL parameters.
pub fn rsa_pkcs1_2048_8192_sha512_absent_params() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS
}

/// RSA PKCS #1 v1.5 signatures using SHA-384, for keys of 3072 to 8192 bits.
pub fn rsa_pkcs1_3072_8192_sha384() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PKCS1_3072_8192_SHA384
}

/// RSASSA-PSS signatures using SHA-256, for rsaEncryption keys of 2048 to 8192 bits (RFC 4055, 1.2).
pub fn rsa_pss_2048_8192_sha256_legacy_key() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PSS_2048_8192_SHA256_LEGACY_KEY
}

/// RSASSA-PSS signatures using SHA-384, for rsaEncryption keys of 2048 to 8192 bits (RFC 4055, 1.2).
pub fn rsa_pss_2048_8192_sha384_legacy_key() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PSS_2048_8192_SHA384_LEGACY_KEY
}

/// RSASSA-PSS signatures using SHA-512, for rsaEncryption keys of 2048 to 8192 bits (RFC 4055, 1.2).
pub fn rsa_pss_2048_8192_sha512_legacy_key() -> &'static dyn SignatureVerificationAlgorithm {
    &RSA_PSS_2048_8192_SHA512_LEGACY_KEY
}
