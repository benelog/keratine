//! ECDSA signing on P-256: RFC 6979's vectors, keys that OpenSSL 3.5.5 made on 20 December 2026 for these tests alone,
//! read from PEM by rustls-pki-types as a caller reads them, and keys that are refused.

use pki_types::pem::PemObject;
use pki_types::PrivateKeyDer;

use crate::der::{encode_signature, parse_signature};
use crate::p256_sign::{nonce_for_test, order_constants_for_test};
use crate::tests::from_hex;
use crate::*;

fn array(text: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&from_hex(text));
    out
}

/// RFC 6979, A.2.5: the P-256 key pair.
const RFC6979_X: &str = "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721";
const RFC6979_UX: &str = "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6";
const RFC6979_UY: &str = "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299";

/// RFC 6979, A.2.5: the message, then k, r and s, "With SHA-256".
const RFC6979_SHA256: [(&str, &str, &str, &str); 2] = [
    (
        "sample",
        "a6e3c57dd01abe90086538398355dd4c3b17aa873382b0f24d6129493d8aad60",
        "efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716",
        "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
    ),
    (
        "test",
        "d16b6ae827f17175e040871a1c7ec3500192c4c92677336ec2537acaee0008e0",
        "f1abb023518351cd71d881567b1ea663ed3efcf6c5132b354f28d3b0b7d38367",
        "019f4113742a2b14bd25926b49c649155f267e60d3814b4c0cc84250e46f0083",
    ),
];

#[test]
fn order_constants() {
    // R mod n is 2^256 - n.
    let (r_mod_n, product) = order_constants_for_test();
    assert_eq!(r_mod_n, [0x0c46_353d_039c_daaf, 0x4319_0552_58e8_617b, 0, 0x0000_0000_ffff_ffff]);
    // 2 · 2⁻¹ = 1 modulo n.
    assert_eq!(product, [1, 0, 0, 0]);
}

#[test]
fn rfc6979_public_key() {
    let key = P256PrivateKey::from_bytes(&array(RFC6979_X)).unwrap();
    let mut expected = vec![0x04];
    expected.extend_from_slice(&from_hex(RFC6979_UX));
    expected.extend_from_slice(&from_hex(RFC6979_UY));
    assert_eq!(key.public_key().to_sec1(), expected);
}

#[test]
fn rfc6979_nonces() {
    for (message, k, _, _) in RFC6979_SHA256 {
        let digest = kera_sha::sha256(message.as_bytes());
        assert_eq!(nonce_for_test(&array(RFC6979_X), &digest).to_vec(), from_hex(k));
    }
}

#[test]
fn rfc6979_signatures() {
    let key = P256PrivateKey::from_bytes(&array(RFC6979_X)).unwrap();
    for (message, _, r, s) in RFC6979_SHA256 {
        let signature = key.sign_sha256(message.as_bytes());
        assert_eq!(signature.r().to_vec(), from_hex(r));
        assert_eq!(signature.s().to_vec(), from_hex(s));
        let mut fixed = from_hex(r);
        fixed.extend_from_slice(&from_hex(s));
        assert_eq!(signature.to_bytes().to_vec(), fixed);
        key.public_key().verify_sha256(message.as_bytes(), &signature.to_der()).unwrap();
        key.public_key().verify_components(&kera_sha::sha256(message.as_bytes()), signature.r(), signature.s()).unwrap();
        assert_eq!(key.public_key().verify_sha256(b"another message", &signature.to_der()), Err(EccError::BadSignature));
    }
}

#[test]
fn rfc6979_der() {
    // "sample": r's top bit is set, so its INTEGER takes a zero byte in front; so does s's.
    let key = P256PrivateKey::from_bytes(&array(RFC6979_X)).unwrap();
    let sample = key.sign_sha256(b"sample").to_der();
    let mut expected = from_hex("3046022100");
    expected.extend_from_slice(&from_hex(RFC6979_SHA256[0].2));
    expected.extend_from_slice(&from_hex("022100"));
    expected.extend_from_slice(&from_hex(RFC6979_SHA256[0].3));
    assert_eq!(sample, expected);
    // "test": s starts with 0x01, so its INTEGER is 32 bytes as it is.
    let test = key.sign_sha256(b"test").to_der();
    let mut expected = from_hex("3045022100");
    expected.extend_from_slice(&from_hex(RFC6979_SHA256[1].2));
    expected.extend_from_slice(&from_hex("0220"));
    expected.extend_from_slice(&from_hex(RFC6979_SHA256[1].3));
    assert_eq!(test, expected);
}

#[test]
fn der_drops_leading_zeros() {
    let mut r = [0u8; 32];
    r[31] = 0x80;
    let mut s = [0u8; 32];
    s[2] = 0x7f;
    let der = encode_signature(&r, &s);
    let mut expected = from_hex("302402020080021e7f");
    expected.extend_from_slice(&[0u8; 29]);
    assert_eq!(der, expected);
    let (r_read, s_read) = parse_signature(&der, 32).unwrap();
    assert_eq!(r_read, r.to_vec());
    assert_eq!(s_read, s.to_vec());
}

#[test]
fn signatures_verify() {
    for i in 0u8..8 {
        let secret = kera_sha::sha256(&[i]);
        let key = P256PrivateKey::from_bytes(&secret).unwrap();
        let mut message = Vec::new();
        for length in [0usize, 1, 55, 64, 200] {
            message.resize(length, i.wrapping_mul(31));
            let signature = key.sign_sha256(&message);
            key.public_key().verify_sha256(&message, &signature.to_der()).unwrap();
            // The same key and message give the same signature.
            assert_eq!(key.sign_sha256(&message), signature);
        }
    }
}

#[test]
fn a_hash_above_n_is_reduced() {
    // The hash is read as a number modulo n, as e is in FIPS 186-5 and bits2octets is in RFC 6979.
    let key = P256PrivateKey::from_bytes(&array(RFC6979_X)).unwrap();
    let digest = [0xff; 32];
    let signature = key.sign_prehashed(&digest);
    key.public_key().verify_prehashed(&digest, &signature.to_der()).unwrap();
}

#[test]
fn secret_scalars_out_of_range_are_refused() {
    assert_eq!(P256PrivateKey::from_bytes(&[0; 32]).err(), Some(EccError::InvalidSecretKey));
    let n = array("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    assert_eq!(P256PrivateKey::from_bytes(&n).err(), Some(EccError::InvalidSecretKey));
    let mut n_minus_one = n;
    n_minus_one[31] -= 1;
    P256PrivateKey::from_bytes(&n_minus_one).unwrap();
}

#[test]
fn debug_prints_the_public_key_alone() {
    let key = P256PrivateKey::from_bytes(&array(RFC6979_X)).unwrap();
    let text = format!("{:?}", key);
    assert!(text.starts_with("P256PrivateKey { public: P256PublicKey { x: [96, 254, 212,"));
    // The scalar's first bytes, as Debug would print them.
    assert!(!text.contains("201, 175, 169, 216"));
}

/// `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256`, PKCS #8.
const OPENSSL_PKCS8: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgFrfwoduFMWpBAYiK
nQ7FVuqOm+jA7YsG9gLsc5jbXLWhRANCAAQx0EZStSiOP/suI4EfSIH/8aUbnWXA
fdW+B59fJTBnWRBws1sMpsnGdd/UPjfAgoqcseA9JFaXGnXkt9hZfXjV
-----END PRIVATE KEY-----
";

/// Its public key, as `openssl pkey -pubout` gives it.
const OPENSSL_PKCS8_PUBLIC: &str = "0431d04652b5288e3ffb2e23811f4881fff1a51b9d65c07dd5be079f5f253067591070b35b0ca6c9c675dfd43e37c0828a9cb1e03d2456971a75e4b7d8597d78d5";

/// `openssl ecparam -name prime256v1 -genkey -noout`, SEC 1.
const OPENSSL_SEC1: &str = "-----BEGIN EC PRIVATE KEY-----
MHcCAQEEIPj1pWgY0CiWOYBs3ejY6MOHDnpnwPTsZ8fo1BVEKlxRoAoGCCqGSM49
AwEHoUQDQgAE5sLDG1MfIdqgjlYLJYY9sZXgKcpW/BoRJNVeOKp902RAJsrE/KQs
G/gHzR0w4pN3bWLSLdyqL1c/RMCnNqc+rA==
-----END EC PRIVATE KEY-----
";

const OPENSSL_SEC1_PUBLIC: &str = "04e6c2c31b531f21daa08e560b25863db195e029ca56fc1a1124d55e38aa7dd3644026cac4fca42c1bf807cd1d30e293776d62d22ddcaa2f573f44c0a736a73eac";

/// The message that the two keys sign, and the signatures that OpenSSL 3.5.5's own RFC 6979 signer gives for it
/// (Python's `cryptography` 46.0.5, `ECDSA(SHA256(), deterministic_signing=True)`). Both were also checked with
/// `openssl dgst -sha256 -verify`, as `notes/decisions/crypto.md` says.
const OPENSSL_MESSAGE: &[u8] = b"Keratine signs with P-256";
const OPENSSL_PKCS8_SIGNATURE: &str = "304402206944a3315ec42fcbbdb9666d80267cb11fcf1f9361f629603ca0ce730126afee0220295eba12fb6c2ab15a32347292e2ca1573e4eef212f92fa0c128b5882d0f17cb";
const OPENSSL_SEC1_SIGNATURE: &str = "3045022100be029d4ca41cc9db2f0d60b3cce00bed2a9f4114646265f94c2b6b074d95488802200b824c2817543ab870c4309cd697317de2fcde6d424401fdd2570d4ddfa5169e";

/// Reads a PEM private key as a caller does: rustls-pki-types gives its form, and kera-ecc reads that form.
fn read_pem(pem: &str) -> Result<P256PrivateKey, EccError> {
    match PrivateKeyDer::from_pem_slice(pem.as_bytes()).unwrap() {
        PrivateKeyDer::Pkcs8(key) => P256PrivateKey::from_pkcs8_der(key.secret_pkcs8_der()),
        PrivateKeyDer::Sec1(key) => P256PrivateKey::from_sec1_der(key.secret_sec1_der()),
        _ => Err(EccError::UnsupportedKey),
    }
}

#[test]
fn reads_an_openssl_pkcs8_key() {
    let key = read_pem(OPENSSL_PKCS8).unwrap();
    assert_eq!(key.public_key().to_sec1(), from_hex(OPENSSL_PKCS8_PUBLIC));
    let signature = key.sign_sha256(OPENSSL_MESSAGE);
    assert_eq!(signature.to_der(), from_hex(OPENSSL_PKCS8_SIGNATURE));
    key.public_key().verify_sha256(OPENSSL_MESSAGE, &signature.to_der()).unwrap();
}

#[test]
fn reads_an_openssl_sec1_key() {
    let key = read_pem(OPENSSL_SEC1).unwrap();
    assert_eq!(key.public_key().to_sec1(), from_hex(OPENSSL_SEC1_PUBLIC));
    let signature = key.sign_sha256(OPENSSL_MESSAGE);
    assert_eq!(signature.to_der(), from_hex(OPENSSL_SEC1_SIGNATURE));
    key.public_key().verify_sha256(OPENSSL_MESSAGE, &signature.to_der()).unwrap();
}

/// `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-384`.
const OPENSSL_P384_PKCS8: &str = "-----BEGIN PRIVATE KEY-----
MIG2AgEAMBAGByqGSM49AgEGBSuBBAAiBIGeMIGbAgEBBDBG2htBvTP/+Xc7+iZt
TPSSneMfC0Jvvbn5RCJVQM4rgOZuJMOBQUGPXD5FO5YRj7ChZANiAARBrp0q0STW
Fzs2vy/g7jeqDfHOBmOOiKLiYI6+ppdVvkleyn76Ls5RNA/BtzauAAHLutJcMxlj
6PVFKAX27NZ+SWiYma60B0oYpH4oIWt7Acav3jWdC/Q11TNg5RA3dQU=
-----END PRIVATE KEY-----
";

/// `openssl genpkey -algorithm ED25519`.
const OPENSSL_ED25519_PKCS8: &str = "-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIPC0Kft6FHWJsvs+cKmeBe09V53AgnNndOX1U617feMi
-----END PRIVATE KEY-----
";

/// `openssl ecparam -name secp384r1 -genkey -noout -outform DER`, SEC 1.
const OPENSSL_P384_SEC1: &str = "3081a402010104303dc7e51267243e3f468cd8b8b73845e7e2fd7d35883f6ceac75884c4f8cb0cf9cf5277614e29a0f55634d4f0372db7e8a00706052b81040022a16403620004509df45b038a35abd308442910a2a26f05043cb8b23dd9f3d75e1bfc16bd48da8386cd4336869c251c85f6a9fd45b0f40dd825f6a2fd98c6ad984e3e554f4a57e99b211c79952613e84ab21914d20f49f1928842329ce7715c428fc50b510445";

#[test]
fn keys_for_other_curves_and_algorithms_are_refused() {
    assert_eq!(read_pem(OPENSSL_P384_PKCS8).err(), Some(EccError::UnsupportedKey));
    assert_eq!(read_pem(OPENSSL_ED25519_PKCS8).err(), Some(EccError::UnsupportedKey));
    assert_eq!(P256PrivateKey::from_sec1_der(&from_hex(OPENSSL_P384_SEC1)).err(), Some(EccError::UnsupportedKey));
}

/// The DER of a PEM key, as pki-types reads it.
fn der_of(pem: &str) -> Vec<u8> {
    PrivateKeyDer::from_pem_slice(pem.as_bytes()).unwrap().secret_der().to_vec()
}

/// A SEC 1 key with the curve named and no public key, for the scalar given in hex.
fn sec1_of_scalar(scalar: &str) -> Vec<u8> {
    let mut der = from_hex("3031020101");
    der.extend_from_slice(&from_hex("0420"));
    der.extend_from_slice(&from_hex(scalar));
    der.extend_from_slice(&from_hex("a00a06082a8648ce3d030107"));
    der
}

#[test]
fn sec1_scalars_are_checked() {
    let one = "0000000000000000000000000000000000000000000000000000000000000001";
    let key = P256PrivateKey::from_sec1_der(&sec1_of_scalar(one)).unwrap();
    assert_eq!(key.public_key().to_sec1(), crate::p256::generator_sec1());
    let zero = "0000000000000000000000000000000000000000000000000000000000000000";
    assert_eq!(P256PrivateKey::from_sec1_der(&sec1_of_scalar(zero)).err(), Some(EccError::InvalidSecretKey));
    let n = "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551";
    assert_eq!(P256PrivateKey::from_sec1_der(&sec1_of_scalar(n)).err(), Some(EccError::InvalidSecretKey));
}

#[test]
fn malformed_keys_are_refused() {
    let sec1 = der_of(OPENSSL_SEC1);
    let pkcs8 = der_of(OPENSSL_PKCS8);
    P256PrivateKey::from_sec1_der(&sec1).unwrap();
    P256PrivateKey::from_pkcs8_der(&pkcs8).unwrap();
    let invalid = Some(EccError::InvalidPrivateKey);

    // Each form read as the other.
    assert_eq!(P256PrivateKey::from_pkcs8_der(&sec1).err(), invalid);
    assert_eq!(P256PrivateKey::from_sec1_der(&pkcs8).err(), invalid);
    // Every prefix, and a byte left over.
    for length in 0..sec1.len() {
        assert_eq!(P256PrivateKey::from_sec1_der(&sec1[..length]).err(), invalid);
    }
    for length in 0..pkcs8.len() {
        assert_eq!(P256PrivateKey::from_pkcs8_der(&pkcs8[..length]).err(), invalid);
    }
    let mut longer = pkcs8.clone();
    longer.push(0);
    assert_eq!(P256PrivateKey::from_pkcs8_der(&longer).err(), invalid);

    // A public key that isn't the scalar's: the last byte of the SEC 1 key is its point's.
    let mut other_point = sec1.clone();
    let last = other_point.len() - 1;
    other_point[last] ^= 1;
    assert_eq!(P256PrivateKey::from_sec1_der(&other_point).err(), invalid);
    let mut other_point = pkcs8.clone();
    let last = other_point.len() - 1;
    other_point[last] ^= 1;
    assert_eq!(P256PrivateKey::from_pkcs8_der(&other_point).err(), invalid);

    // SEC 1 alone without its curve: the [0] element, at bytes 39 to 50, taken out, and the lengths made to match.
    let mut no_curve = sec1[..39].to_vec();
    no_curve.extend_from_slice(&sec1[51..]);
    no_curve[1] -= 12;
    assert_eq!(P256PrivateKey::from_sec1_der(&no_curve).err(), invalid);
    // Without its public key it is read.
    let mut no_public = sec1[..51].to_vec();
    no_public[1] = 49;
    P256PrivateKey::from_sec1_der(&no_public).unwrap();

    // Version 2 of SEC 1.
    let mut version = sec1.clone();
    version[4] = 2;
    assert_eq!(P256PrivateKey::from_sec1_der(&version).err(), invalid);
    // A scalar of 31 bytes.
    let mut short = from_hex("3030020101041f");
    short.extend_from_slice(&sec1[8..39]);
    short.extend_from_slice(&from_hex("a00a06082a8648ce3d030107"));
    assert_eq!(P256PrivateKey::from_sec1_der(&short).err(), invalid);
    // A length in the long form where the short one would do.
    let mut long_form = from_hex("308177");
    long_form.extend_from_slice(&sec1[2..]);
    assert_eq!(P256PrivateKey::from_sec1_der(&long_form).err(), invalid);
}
