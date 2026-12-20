// Keratine's file, not webpki's: it runs webpki's `alg_tests.rs`, the signature tests that ring_algs.rs and
// aws_lc_rs_algs.rs run against their algorithms, against kera_webpki_algs. It follows ring_algs.rs's `tests` module
// with `alloc` on, and lists the algorithms that ring's list has, except Ed25519, which kera-ecc lacks.

use core::fmt;

use crate::error::{Error, UnsupportedSignatureAlgorithmContext, UnsupportedSignatureAlgorithmForPublicKeyContext};
use pki_types::{AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm};

/// One of kera_webpki_algs' algorithms. alg_tests.rs wants them in a static, and the prover can't yet follow a
/// pointer to another crate's `dyn` from one, so the static holds these, which call the algorithm when they are used.
#[derive(Clone, Copy)]
enum Kera {
    EcdsaP256Sha256,
    EcdsaP256Sha384,
    EcdsaP384Sha256,
    EcdsaP384Sha384,
    RsaPkcs1Sha256,
    RsaPkcs1Sha384,
    RsaPkcs1Sha512,
    RsaPkcs1Sha256AbsentParams,
    RsaPkcs1Sha384AbsentParams,
    RsaPkcs1Sha512AbsentParams,
    RsaPkcs1_3072Sha384,
    RsaPssSha256,
    RsaPssSha384,
    RsaPssSha512,
}

impl Kera {
    fn algorithm(self) -> &'static dyn SignatureVerificationAlgorithm {
        match self {
            Kera::EcdsaP256Sha256 => kera_webpki_algs::ecdsa_p256_sha256(),
            Kera::EcdsaP256Sha384 => kera_webpki_algs::ecdsa_p256_sha384(),
            Kera::EcdsaP384Sha256 => kera_webpki_algs::ecdsa_p384_sha256(),
            Kera::EcdsaP384Sha384 => kera_webpki_algs::ecdsa_p384_sha384(),
            Kera::RsaPkcs1Sha256 => kera_webpki_algs::rsa_pkcs1_2048_8192_sha256(),
            Kera::RsaPkcs1Sha384 => kera_webpki_algs::rsa_pkcs1_2048_8192_sha384(),
            Kera::RsaPkcs1Sha512 => kera_webpki_algs::rsa_pkcs1_2048_8192_sha512(),
            Kera::RsaPkcs1Sha256AbsentParams => kera_webpki_algs::rsa_pkcs1_2048_8192_sha256_absent_params(),
            Kera::RsaPkcs1Sha384AbsentParams => kera_webpki_algs::rsa_pkcs1_2048_8192_sha384_absent_params(),
            Kera::RsaPkcs1Sha512AbsentParams => kera_webpki_algs::rsa_pkcs1_2048_8192_sha512_absent_params(),
            Kera::RsaPkcs1_3072Sha384 => kera_webpki_algs::rsa_pkcs1_3072_8192_sha384(),
            Kera::RsaPssSha256 => kera_webpki_algs::rsa_pss_2048_8192_sha256_legacy_key(),
            Kera::RsaPssSha384 => kera_webpki_algs::rsa_pss_2048_8192_sha384_legacy_key(),
            Kera::RsaPssSha512 => kera_webpki_algs::rsa_pss_2048_8192_sha512_legacy_key(),
        }
    }
}

impl fmt::Debug for Kera {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.algorithm())
    }
}

impl SignatureVerificationAlgorithm for Kera {
    fn verify_signature(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), InvalidSignature> {
        self.algorithm().verify_signature(public_key, message, signature)
    }

    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        self.algorithm().public_key_alg_id()
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        self.algorithm().signature_alg_id()
    }
}

// The names that ring_algs.rs gives ring's algorithms, which alg_tests.rs's `test_signature_algorithms` takes.
static ECDSA_P256_SHA256: &dyn SignatureVerificationAlgorithm = &Kera::EcdsaP256Sha256;
static ECDSA_P256_SHA384: &dyn SignatureVerificationAlgorithm = &Kera::EcdsaP256Sha384;
static ECDSA_P384_SHA256: &dyn SignatureVerificationAlgorithm = &Kera::EcdsaP384Sha256;
static ECDSA_P384_SHA384: &dyn SignatureVerificationAlgorithm = &Kera::EcdsaP384Sha384;
static RSA_PKCS1_2048_8192_SHA256: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha256;
static RSA_PKCS1_2048_8192_SHA384: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha384;
static RSA_PKCS1_2048_8192_SHA512: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha512;
static RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha256AbsentParams;
static RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha384AbsentParams;
static RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1Sha512AbsentParams;
static RSA_PKCS1_3072_8192_SHA384: &dyn SignatureVerificationAlgorithm = &Kera::RsaPkcs1_3072Sha384;
static RSA_PSS_2048_8192_SHA256_LEGACY_KEY: &dyn SignatureVerificationAlgorithm = &Kera::RsaPssSha256;
static RSA_PSS_2048_8192_SHA384_LEGACY_KEY: &dyn SignatureVerificationAlgorithm = &Kera::RsaPssSha384;
static RSA_PSS_2048_8192_SHA512_LEGACY_KEY: &dyn SignatureVerificationAlgorithm = &Kera::RsaPssSha512;

static SUPPORTED_ALGORITHMS_IN_TESTS: &[&dyn SignatureVerificationAlgorithm] = &[
    // Reasonable algorithms.
    &Kera::EcdsaP256Sha256,
    &Kera::EcdsaP384Sha384,
    &Kera::RsaPkcs1Sha256,
    &Kera::RsaPkcs1Sha384,
    &Kera::RsaPkcs1Sha512,
    &Kera::RsaPkcs1_3072Sha384,
    &Kera::RsaPssSha256,
    &Kera::RsaPssSha384,
    &Kera::RsaPssSha512,
    // Algorithms deprecated because they are nonsensical combinations.
    &Kera::EcdsaP256Sha384, // Truncates digest.
    &Kera::EcdsaP384Sha256, // Digest is unnecessarily short.
];

// kera-ecc reads uncompressed points only, as ring does.
const OK_IF_POINT_COMPRESSION_SUPPORTED: Result<(), Error> = Err(Error::InvalidSignatureForPublicKey);

#[path = "alg_tests.rs"]
mod alg_tests;

fn maybe_rsa() -> Result<(), Error> {
    Ok(())
}

fn unsupported_for_rsa(sig_alg_id: &[u8], public_key_alg_id: &[u8]) -> Error {
    Error::UnsupportedSignatureAlgorithmForPublicKey(UnsupportedSignatureAlgorithmForPublicKeyContext {
        signature_algorithm_id: sig_alg_id.to_vec(),
        public_key_algorithm_id: public_key_alg_id.to_vec(),
    })
}

fn invalid_rsa_signature() -> Error {
    Error::InvalidSignatureForPublicKey
}

fn unsupported_for_ecdsa(sig_alg_id: &[u8], _public_key_alg_id: &[u8]) -> Error {
    unsupported(sig_alg_id)
}

fn unsupported(sig_alg_id: &[u8]) -> Error {
    Error::UnsupportedSignatureAlgorithm(UnsupportedSignatureAlgorithmContext {
        signature_algorithm_id: sig_alg_id.to_vec(),
        supported_algorithms: SUPPORTED_ALGORITHMS_IN_TESTS.iter().map(|&alg| alg.signature_alg_id()).collect(),
    })
}
