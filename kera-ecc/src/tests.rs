//! RFC 7748 and Wycheproof vectors. The Wycheproof cases are copied from C2SP/wycheproof's testvectors_v1/x25519_test.json
//! and ecdsa_secp256r1_sha256_test.json, with their tcId.

use crate::*;

pub(crate) fn from_hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i + 1 < digits.len() {
        bytes.push(nibble(digits[i]) * 16 + nibble(digits[i + 1]));
        i += 2;
    }
    bytes
}

fn nibble(digit: u8) -> u8 {
    if digit <= b'9' { digit - b'0' } else { digit - b'a' + 10 }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::new();
    for &byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    text
}

fn array(text: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&from_hex(text));
    out
}

// RFC 7748, 5.2: the two X25519 test vectors.
#[test]
fn x25519_rfc7748_vectors() {
    let cases: [(&str, &str, &str); 2] = [
        (
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
            "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
        ),
        (
            "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
            "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
        ),
    ];
    for (scalar, u, out) in cases {
        assert_eq!(hex(&x25519(&array(scalar), &array(u))), out);
    }
}

// RFC 7748, 5.2: k and u start at 9, and each iteration sets k to X25519(k, u) and u to the old k.
#[test]
fn x25519_rfc7748_iterations() {
    let mut k = [0u8; 32];
    k[0] = 9;
    let mut u = k;
    for iteration in 1..=1000 {
        let next = x25519(&k, &u);
        u = k;
        k = next;
        if iteration == 1 {
            assert_eq!(hex(&k), "422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079");
        }
    }
    assert_eq!(hex(&k), "684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51");
}

// RFC 7748, 6.1: Diffie-Hellman between Alice and Bob.
#[test]
fn x25519_rfc7748_diffie_hellman() {
    let alice = array("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let bob = array("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let alice_public = x25519_public_key(&alice);
    let bob_public = x25519_public_key(&bob);
    assert_eq!(hex(&alice_public), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    assert_eq!(hex(&bob_public), "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
    assert_eq!(hex(&x25519_shared_secret(&alice, &bob_public).unwrap()), shared);
    assert_eq!(hex(&x25519_shared_secret(&bob, &alice_public).unwrap()), shared);
}

#[test]
fn x25519_refuses_a_zero_shared_secret() {
    let secret = array("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    assert_eq!(x25519_shared_secret(&secret, &[0; 32]), Err(EccError::WeakSharedSecret));
}
/// Wycheproof, testvectors_v1/x25519_test.json: the private key, the peer's public key and the shared value.
/// An all-zero shared value comes from a point of small order, which `x25519_shared_secret` refuses.
const X25519_WYCHEPROOF: [(&str, &str, &str); 19] = [
    // tcId 1: normal case (valid)
    (
        "c8a9d5a91091ad851c668b0736c1c9a02936c0d3ad62670858088047ba057475",
        "504a36999f489cd2fdbc08baff3d88fa00569ba986cba22548ffde80f9806829",
        "436a2c040cf45fea9b29a0cb81b1f41458f863d0d61b453d0a982720d6d61320",
    ),
    // tcId 2: public key on twist (acceptable)
    (
        "d85d8c061a50804ac488ad774ac716c3f5ba714b2712e048491379a500211958",
        "63aa40c6e38346c5caf23a6df0a5e6c80889a08647e551b3563449befcfc9733",
        "279df67a7c4611db4708a0e8282b195e5ac0ed6f4b2f292c6fbd0acac30d1332",
    ),
    // tcId 32: public key = 0 (acceptable)
    (
        "88227494038f2bb811d47805bcdf04a2ac585ada7f2f23389bfd4658f9ddd45e",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 34: edge case public key (valid)
    (
        "a8386f7f16c50731d64f82e6a170b142a4e34f31fd7768fcb8902925e7d1e25a",
        "0400000000000000000000000000000000000000000000000000000000000000",
        "34b7e4fa53264420d9f943d15513902342b386b172a0b0b7c8b8f2dd3d669f59",
    ),
    // tcId 63: public key with low order (acceptable)
    (
        "e0f978dfcd3a8f1a5093418de54136a584c20b7b349afdf6c0520886f95b1272",
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 66: public key with low order (acceptable)
    (
        "c8d74acde5934e64b9895d5ff7afbffd7f704f7dfccff7ac28fa62a1e6410347",
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b880",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 84: public key == 0 (acceptable)
    (
        "7887889bac4c629a101d3724f2ed8b98d936fde79e1a1f77d86779626bf8f263",
        "0000000000000000000000000000000000000000000000000000000000000080",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 87: non-canonical public key (acceptable)
    (
        "0016b62af5cabde8c40938ebf2108e05d27fa0533ed85d70015ad4ad39762d54",
        "efffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "b4d10e832714972f96bd3382e4d082a21a8333a16315b3ffb536061d2482360d",
    ),
    // tcId 89: non-canonical public key (acceptable)
    (
        "88dd14e2711ebd0b0026c651264ca965e7e3da5082789fbab7e24425e7b4377e",
        "f1ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "6919992d6a591e77b3f2bacbd74caf3aea4be4802b18b2bc07eb09ade3ad6662",
    ),
    // tcId 100: RFC 7748 (valid)
    (
        "a046e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449a44",
        "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
    ),
    // tcId 102: RFC 8037, Section A.6 (valid)
    (
        "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f",
        "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
    ),
    // tcId 104: edge case for shared secret (valid)
    (
        "60a3a4f130b98a5be4b1cedb7cb85584a3520e142d474dc9ccb909a073a9767f",
        "3b18df1e50b899ebd588c3161cbd3bf98ebcc2c1f7df53b811bd0e91b4d5153d",
        "0900000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 106: edge case for shared secret (acceptable)
    (
        "60a3a4f130b98a5be4b1cedb7cb85584a3520e142d474dc9ccb909a073a9767f",
        "4977d0d897e1ba566590f60f2eb0db6f7b24c13d436918ccfd32708dfad7e247",
        "feffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff3f",
    ),
    // tcId 120: special case public key (valid)
    (
        "0840a8af5bc4c48da8850e973d7e14220f45c192cea4020d377eecd25c7c3643",
        "1200000000000000000000000000000000000000000000000000000000000000",
        "77557137a2a2a651c49627a9b239ac1f2bf78b8a3e72168ccecc10a51fc5ae66",
    ),
    // tcId 122: special case public key (valid)
    (
        "b8da2bd2d7cf25a3e54e5f87ee15911effb9ff86baec4076d56c8e953670bf5b",
        "0000000000000000000000000080000000000000000000000000000000000000",
        "4bf6789c7ea036f973cde0af02d6fdb9b64a0b957022111439570fad7d7a453f",
    ),
    // tcId 154: special case public key (acceptable)
    (
        "18630f93598637c35da623a74559cf944374a559114c7937811041fc8605564a",
        "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 165: D = 0 in multiplication by 2 (acceptable)
    (
        "5891c9272cf9a197735b701e5715268d36d7436b7e351a3e997a0862e4807d4d",
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    // tcId 511: private key == -1 (mod order) (valid)
    (
        "a023cdd083ef5bb82f10d62e59e15a6800000000000000000000000000000050",
        "6c05871352a451dbe182ed5e6ba554f2034456ffe041a054ff9cc56b8e946376",
        "6c05871352a451dbe182ed5e6ba554f2034456ffe041a054ff9cc56b8e946376",
    ),
    // tcId 513: special case private key (valid)
    (
        "4855555555555555555555555555555555555555555555555555555555555555",
        "3e3e7708ef72a6dd78d858025089765b1c30a19715ac19e8d917067d208e0666",
        "63ef7d1c586476ec78bb7f747e321e01102166bf967a9ea9ba9741f49d439510",
    ),
];

#[test]
fn x25519_wycheproof() {
    for (private, public, shared) in X25519_WYCHEPROOF {
        let (private, public) = (array(private), array(public));
        assert_eq!(hex(&x25519(&private, &public)), shared);
        let zero = shared.bytes().all(|digit| digit == b'0');
        assert_eq!(x25519_shared_secret(&private, &public).is_err(), zero);
    }
}

struct Signed {
    key: &'static str,
    message: &'static str,
    signature: &'static str,
    valid: bool,
}

/// Wycheproof, testvectors_v1/ecdsa_secp256r1_sha256_test.json: up to three cases of each kind, by result and flags.
const ECDSA_WYCHEPROOF: [Signed; 52] = [
    // tcId 1: pseudorandom signature
    Signed {
        key: concat!(
            "0404aaec73635726f213fb8a9e64da3b8632e41495a944d0045b522eba7240fad587d9315798aaa3a5ba01775787ced0",
            "5eaaf7b4e09fc81d6d1aa546e8365d525d",
        ),
        message: "",
        signature: concat!(
            "3045022100b292a619339f6e567a305c951c0dcbcc42d16e47f219f9e98e76e09d8770b34a02200177e60492c5a8242f",
            "76f07bfe3661bde59ec2a17ce5bd2dab2abebdf89a62e2",
        ),
        valid: true,
    },
    // tcId 2: pseudorandom signature
    Signed {
        key: concat!(
            "0404aaec73635726f213fb8a9e64da3b8632e41495a944d0045b522eba7240fad587d9315798aaa3a5ba01775787ced0",
            "5eaaf7b4e09fc81d6d1aa546e8365d525d",
        ),
        message: "4d7367",
        signature: concat!(
            "30450220530bd6b0c9af2d69ba897f6b5fb59695cfbf33afe66dbadcf5b8d2a2a6538e23022100d85e489cb7a161fd55",
            "ededcedbf4cc0c0987e3e3f0f242cae934c72caa3f43e9",
        ),
        valid: true,
    },
    // tcId 3: pseudorandom signature
    Signed {
        key: concat!(
            "0404aaec73635726f213fb8a9e64da3b8632e41495a944d0045b522eba7240fad587d9315798aaa3a5ba01775787ced0",
            "5eaaf7b4e09fc81d6d1aa546e8365d525d",
        ),
        message: "313233343030",
        signature: concat!(
            "3046022100a8ea150cb80125d7381c4c1f1da8e9de2711f9917060406a73d7904519e51388022100f3ab9fa68bd47973",
            "a73b2d40480c2ba50c22c9d76ec217257288293285449b86",
        ),
        valid: true,
    },
    // tcId 6: Legacy: ASN encoding of s misses leading 0
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304402202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e180220b329f479a2bbd0a5c384",
            "ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 8: length of sequence [r, s] uses long form encoding
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30814502202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 9: length of sequence [r, s] contains a leading 0
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3082004502202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0",
            "a5c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 10: length of sequence [r, s] uses 70 instead of 69
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304602202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 11: length of sequence [r, s] uses 68 instead of 69
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304402202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 12: uint32 overflow in length of sequence [r, s]
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3085010000004502202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479",
            "a2bbd0a5c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 23: appending 0's to sequence [r, s]
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304702202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db0000",
        ),
        valid: false,
    },
    // tcId 24: prepending 0's to sequence [r, s]
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3047000002202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0",
            "a5c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 26: appending null value to sequence [r, s]
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304702202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db0500",
        ),
        valid: false,
    },
    // tcId 48: indefinite length
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "308002202ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db0000",
        ),
        valid: false,
    },
    // tcId 152: replaced r by r + n
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30460221012ba3a8bd6b94d5ed80a6d9d1190a436ebccc0833490686deac8635bcb9bf5369022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 153: replaced r by r - n
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30460221ff2ba3a8bf6b94d5eb80a6d9d1190a436f42fe12d7fad749d4c512a036c0f908c7022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 154: replaced r by r + 256 * n
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3047022201002ba3a7be6b94d6ec80a6d9d1190a432be6dfbb2cb98d6d4d72972df620817f18022100b329f479a2bbd0",
            "a5c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 155: replaced r by -r
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30450220d45c5741946b2a137f59262ee6f5bc91001af27a5e1117a64733950642a3d1e8022100b329f479a2bbd0a5c3",
            "84ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 156: replaced r by n - r
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3046022100d45c5740946b2a147f59262ee6f5bc90bd01ed280528b62b3aed5fc93f06f739022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 157: replaced r by -n - r
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30460221fed45c5742946b2a127f59262ee6f5bc914333f7ccb6f979215379ca434640ac97022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 158: replaced r by r + 2**256
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "30460221012ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 159: replaced r by r + 2**320
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "304e02290100000000000000002ba3a8be6b94d5ec80a6d9d1190a436effe50d85a1eee859b8cc6af9bd5c2e18022100",
            "b329f479a2bbd0a5c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 165: replaced s by s + 2**256
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: concat!(
            "3046022101b329f479a2bbd0a5c384ee1493b1f5186a87139cac5df4087c134b49156847db022100b329f479a2bbd0a5",
            "c384ee1493b1f5186a87139cac5df4087c134b49156847db",
        ),
        valid: false,
    },
    // tcId 168: Signature with special case values r=0 and s=0
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "3006020100020100",
        valid: false,
    },
    // tcId 169: Signature with special case values r=0 and s=1
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "3006020100020101",
        valid: false,
    },
    // tcId 170: Signature with special case values r=0 and s=-1
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "30060201000201ff",
        valid: false,
    },
    // tcId 232: Signature encoding contains incorrect types: r=0, s=0.25
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "3008020100090380fe01",
        valid: false,
    },
    // tcId 233: Signature encoding contains incorrect types: r=0, s=nan
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "3006020100090142",
        valid: false,
    },
    // tcId 234: Signature encoding contains incorrect types: r=0, s=True
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "313233343030",
        signature: "3006020100010101",
        valid: false,
    },
    // tcId 295: Edge case for Shamir multiplication
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "3639383139",
        signature: concat!(
            "3044022064a1aab5000d0e804f3e2fc02bdee9be8ff312334e2ba16d11547c97711c898e02206af015971cc30be6d1a2",
            "06d4e013e0997772a2f91d73286ffd683b9bb2cf4f1b",
        ),
        valid: true,
    },
    // tcId 296: special case hash
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "343236343739373234",
        signature: concat!(
            "3044022016aea964a2f6506d6f78c81c91fc7e8bded7d397738448de1e19a0ec580bf2660220252cd762130c6667cfe8",
            "b7bc47d27d78391e8e80c578d1cd38c3ff033be928e9",
        ),
        valid: true,
    },
    // tcId 297: special case hash
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "37313338363834383931",
        signature: concat!(
            "30450221009cc98be2347d469bf476dfc26b9b733df2d26d6ef524af917c665baccb23c8820220093496459effe2d8d7",
            "0727b82462f61d0ec1b7847929d10ea631dacb16b56c32",
        ),
        valid: true,
    },
    // tcId 298: special case hash
    Signed {
        key: concat!(
            "042927b10512bae3eddcfe467828128bad2903269919f7086069c8c4df6c732838c7787964eaac00e5921fb1498a60f4",
            "606766b3d9685001558d1a974e7341513e",
        ),
        message: "3130333539333331363638",
        signature: concat!(
            "3044022073b3c90ecd390028058164524dde892703dce3dea0d53fa8093999f07ab8aa4302202f67b0b8e20636695bb7",
            "d8bf0a651c802ed25a395387b5f4188c0c4075c88634",
        ),
        valid: true,
    },
    // tcId 350: k*G has a large x-coordinate
    Signed {
        key: concat!(
            "040ad99500288d466940031d72a9f5445a4d43784640855bf0a69874d2de5fe103c5011e6ef2c42dcd50d5d3d29f99ae",
            "6eba2c80c9244f4c5422f0979ff0c3ba5e",
        ),
        message: "313233343030",
        signature: concat!(
            "303502104319055358e8617b0c46353d039cdaab022100ffffffff00000000ffffffffffffffffbce6faada7179e84f3",
            "b9cac2fc63254e",
        ),
        valid: true,
    },
    // tcId 351: r too large
    Signed {
        key: concat!(
            "040ad99500288d466940031d72a9f5445a4d43784640855bf0a69874d2de5fe103c5011e6ef2c42dcd50d5d3d29f99ae",
            "6eba2c80c9244f4c5422f0979ff0c3ba5e",
        ),
        message: "313233343030",
        signature: concat!(
            "3046022100ffffffff00000001000000000000000000000000fffffffffffffffffffffffc022100ffffffff00000000",
            "ffffffffffffffffbce6faada7179e84f3b9cac2fc63254e",
        ),
        valid: false,
    },
    // tcId 352: r,s are large
    Signed {
        key: concat!(
            "04ab05fd9d0de26b9ce6f4819652d9fc69193d0aa398f0fba8013e09c58220455419235271228c786759095d12b75af0",
            "692dd4103f19f6a8c32f49435a1e9b8d45",
        ),
        message: "313233343030",
        signature: concat!(
            "3046022100ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc63254f022100ffffffff00000000",
            "ffffffffffffffffbce6faada7179e84f3b9cac2fc63254e",
        ),
        valid: true,
    },
    // tcId 353: r and s^-1 have a large Hamming weight
    Signed {
        key: concat!(
            "0480984f39a1ff38a86a68aa4201b6be5dfbfecf876219710b07badf6fdd4c6c5611feb97390d9826e7a06dfb41871c9",
            "40d74415ed3cac2089f1445019bb55ed95",
        ),
        message: "313233343030",
        signature: concat!(
            "304502207ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffd022100909135bdb679928617",
            "0f5ead2de4f6511453fe50914f3df2de54a36383df8dd4",
        ),
        valid: true,
    },
    // tcId 355: small r and s
    Signed {
        key: concat!(
            "04a71af64de5126a4a4e02b7922d66ce9415ce88a4c9d25514d91082c8725ac9575d47723c8fbe580bb369fec9c2665d",
            "8e30a435b9932645482e7c9f11e872296b",
        ),
        message: "313233343030",
        signature: "3006020105020101",
        valid: true,
    },
    // tcId 356: small r and s
    Signed {
        key: concat!(
            "046627cec4f0731ea23fc2931f90ebe5b7572f597d20df08fc2b31ee8ef16b15726170ed77d8d0a14fc5c9c3c4c9be7f",
            "0d3ee18f709bb275eaf2073e258fe694a5",
        ),
        message: "313233343030",
        signature: "3006020105020103",
        valid: true,
    },
    // tcId 357: small r and s
    Signed {
        key: concat!(
            "045a7c8825e85691cce1f5e7544c54e73f14afc010cb731343262ca7ec5a77f5bfef6edf62a4497c1bd7b147fb6c3d22",
            "af3c39bfce95f30e13a16d3d7b2812f813",
        ),
        message: "313233343030",
        signature: "3006020105020105",
        valid: true,
    },
    // tcId 363: r is larger than n
    Signed {
        key: concat!(
            "04d03eb09913cc20c6a8d0070f0d8d2a7f63527fafa44117fce6bd1ef2aa4ae3c46d5df3f45ac58fa334c6d102381b31",
            "20b7a2455600dcaff3d1a845514f12bf46",
        ),
        message: "313233343030",
        signature: "3026022100ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632557020107",
        valid: false,
    },
    // tcId 364: s is larger than n
    Signed {
        key: concat!(
            "043a72476291571193b4d109b2c37b59f2807e8fe9cffd804eacded903e77ca0da592dbc74fee0ca7508cc7bc282b0c5",
            "1a143286ff53c60131668e7a0929e4ed04",
        ),
        message: "313233343030",
        signature: "3026020106022100ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc75fbd8",
        valid: false,
    },
    // tcId 377: edge case modular inverse
    Signed {
        key: concat!(
            "0461722eaba731c697c7a9ba4d0afdbb5713d8aa12b0eab601bb33dbaf792c5adc272cd993b2b663aba5b3a26c101182",
            "ff178684945e83879e71598b95fe647dfc",
        ),
        message: "313233343030",
        signature: concat!(
            "30440220555555550000000055555555555555553ef7a8e48d07df81a693439654210c70022002f676969f451a8ccafa",
            "4c4f09791810e6d632dbd60b1d5540f3284fbe1889b0",
        ),
        valid: true,
    },
    // tcId 378: edge case modular inverse
    Signed {
        key: concat!(
            "04c4c91981e720e20d7e478ff19d09b95a98f58c0f469b72801a8ce844a347316594afcd4188182e7779889b3258d036",
            "8ece1e66797fe7c648c6f0b9e26bd71871",
        ),
        message: "313233343030",
        signature: concat!(
            "30440220555555550000000055555555555555553ef7a8e48d07df81a693439654210c7002204e260962e33362ef0046",
            "126d2d5a4edc6947ab20e19b8ec19cf79e5908b6e628",
        ),
        valid: true,
    },
    // tcId 379: edge case modular inverse
    Signed {
        key: concat!(
            "04d58d47bf49bc8f416641f6f760fcbca80aa52a814e56a5fa40bab44fd6f6317216deaa84d45d8e0e29cc9ecf5653f8",
            "ee6444750813becae8deb42b04ba07a634",
        ),
        message: "313233343030",
        signature: concat!(
            "30440220555555550000000055555555555555553ef7a8e48d07df81a693439654210c700220077ed0d8f20f697d8fc5",
            "91ac64dd5219c7932122b4f9b9ec6441e44a0092cf21",
        ),
        valid: true,
    },
    // tcId 392: point at infinity during verify
    Signed {
        key: concat!(
            "04b533d4695dd5b8c5e07757e55e6e516f7e2c88fa0239e23f60e8ec07dd70f2871b134ee58cc583278456863f33c3a8",
            "5d881f7d4a39850143e29d4eaf009afe47",
        ),
        message: "313233343030",
        signature: concat!(
            "304402207fffffff800000007fffffffffffffffde737d56d38bcf4279dce5617e3192a8022055555555000000005555",
            "5555555555553ef7a8e48d07df81a693439654210c70",
        ),
        valid: false,
    },
    // tcId 427: point duplication during verification
    Signed {
        key: concat!(
            "045b812fd521aafa69835a849cce6fbdeb6983b442d2444fe70e134c027fc46963838a40f2a36092e9004e92d8d940cf",
            "5638550ce672ce8b8d4e15eba5499249e9",
        ),
        message: "313233343030",
        signature: concat!(
            "304502206f2347cab7dd76858fe0555ac3bc99048c4aacafdfb6bcbe05ea6c42c4934569022100bb726660235793aa99",
            "57a61e76e00c2c435109cf9a15dd624d53f4301047856b",
        ),
        valid: true,
    },
    // tcId 428: duplication bug
    Signed {
        key: concat!(
            "045b812fd521aafa69835a849cce6fbdeb6983b442d2444fe70e134c027fc469637c75bf0c5c9f6d17ffb16d2726bf30",
            "a9c7aaf31a8d317472b1ea145ab66db616",
        ),
        message: "313233343030",
        signature: concat!(
            "304502206f2347cab7dd76858fe0555ac3bc99048c4aacafdfb6bcbe05ea6c42c4934569022100bb726660235793aa99",
            "57a61e76e00c2c435109cf9a15dd624d53f4301047856b",
        ),
        valid: false,
    },
    // tcId 444: public key shares x-coordinate with generator
    Signed {
        key: concat!(
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e",
            "162bce33576b315ececbb6406837bf51f5",
        ),
        message: "313233343030",
        signature: concat!(
            "3045022100bb5a52f42f9c9261ed4361f59422a1e30036e7c32b270c8807a419feca6050230220249249246db6db6ddb",
            "6db6db6db6db6dad4591868595a8ee6bf5f864ff7be0c2",
        ),
        valid: false,
    },
    // tcId 445: public key shares x-coordinate with generator
    Signed {
        key: concat!(
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e",
            "162bce33576b315ececbb6406837bf51f5",
        ),
        message: "313233343030",
        signature: concat!(
            "3044022044a5ad0ad0636d9f12bc9e0a6bdd5e1cbcb012ea7bf091fcec15b0c43202d52e0220249249246db6db6ddb6d",
            "b6db6db6db6dad4591868595a8ee6bf5f864ff7be0c2",
        ),
        valid: false,
    },
    // tcId 448: x-coordinate of the public key has many trailing 0's
    Signed {
        key: concat!(
            "044f337ccfd67726a805e4f1600ae2849df3807eca117380239fbd816900000000ed9dea124cc8c396416411e988c30f",
            "427eb504af43a3146cd5df7ea60666d685",
        ),
        message: "4d657373616765",
        signature: concat!(
            "3046022100d434e262a49eab7781e353a3565e482550dd0fd5defa013c7f29745eff3569f10221009b0c0a93f267fb60",
            "52fd8077be769c2b98953195d7bc10de844218305c6ba17a",
        ),
        valid: true,
    },
    // tcId 449: x-coordinate of the public key has many trailing 0's
    Signed {
        key: concat!(
            "044f337ccfd67726a805e4f1600ae2849df3807eca117380239fbd816900000000ed9dea124cc8c396416411e988c30f",
            "427eb504af43a3146cd5df7ea60666d685",
        ),
        message: "4d657373616765",
        signature: concat!(
            "304402200fe774355c04d060f76d79fd7a772e421463489221bf0a33add0be9b1979110b0220500dcba1c69a8fbd43fa",
            "4f57f743ce124ca8b91a1f325f3fac6181175df55737",
        ),
        valid: true,
    },
    // tcId 450: x-coordinate of the public key has many trailing 0's
    Signed {
        key: concat!(
            "044f337ccfd67726a805e4f1600ae2849df3807eca117380239fbd816900000000ed9dea124cc8c396416411e988c30f",
            "427eb504af43a3146cd5df7ea60666d685",
        ),
        message: "4d657373616765",
        signature: concat!(
            "3045022100bb40bf217bed3fb3950c7d39f03d36dc8e3b2cd79693f125bfd06595ee1135e30220541bf3532351ebb032",
            "710bdb6a1bf1bfc89a1e291ac692b3fa4780745bb55677",
        ),
        valid: true,
    },
];

#[test]
fn ecdsa_p256_wycheproof() {
    for case in &ECDSA_WYCHEPROOF {
        let key = P256PublicKey::from_sec1(&from_hex(case.key)).unwrap();
        let verdict = key.verify_sha256(&from_hex(case.message), &from_hex(case.signature));
        assert_eq!(verdict.is_ok(), case.valid);
    }
}

#[test]
fn p256_public_key_checks_the_point() {
    let generator = p256::generator_sec1();
    let key = P256PublicKey::from_sec1(&generator).unwrap();
    assert_eq!(key.to_sec1(), generator);
    let mut off_curve = generator.clone();
    off_curve[64] ^= 1;
    assert_eq!(P256PublicKey::from_sec1(&off_curve), Err(EccError::InvalidPublicKey));
    let mut compressed = generator[..33].to_vec();
    compressed[0] = 0x03;
    assert_eq!(P256PublicKey::from_sec1(&compressed), Err(EccError::InvalidPublicKey));
    assert_eq!(P256PublicKey::from_sec1(&[]), Err(EccError::InvalidPublicKey));
    // x = p is out of range even though it reduces to 0.
    let mut too_large = vec![0x04];
    too_large.extend_from_slice(&from_hex("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"));
    too_large.extend_from_slice(&[0; 32]);
    assert_eq!(P256PublicKey::from_sec1(&too_large), Err(EccError::InvalidPublicKey));
}

#[test]
fn ecdsa_refuses_truncated_signatures() {
    let case = &ECDSA_WYCHEPROOF[0];
    let key = P256PublicKey::from_sec1(&from_hex(case.key)).unwrap();
    let signature = from_hex(case.signature);
    let message = from_hex(case.message);
    assert!(key.verify_sha256(&message, &signature).is_ok());
    for length in 0..signature.len() {
        assert!(key.verify_sha256(&message, &signature[..length]).is_err());
    }
    assert!(key.verify_sha256(b"another message", &signature).is_err());
}

// ECDH on P-256: RFC 5903, 8.1 (the IKE group 19 example), and RFC 8448, section 5, whose HelloRetryRequest moves
// the handshake to secp256r1.
#[test]
fn p256_ecdh_rfc5903_vector() {
    let i = array("c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433");
    let r = array("c6ef9c5d78ae012a011164acb397ce2088685d8f06bf9be0b283ab46476bee53");
    let gi = p256_public_key(&i).unwrap();
    assert_eq!(hex(&gi), "04dad0b65394221cf9b051e1feca5787d098dfe637fc90b9ef945d0c377258118\
05271a0461cdb8252d61f1c456fa3e59ab1f45b33accf5f58389e0577b8990bb3");
    let gr = p256_public_key(&r).unwrap();
    assert_eq!(hex(&gr), "04d12dfb5289c8d4f81208b70270398c342296970a0bccb74c736fc7554494bf6\
356fbf3ca366cc23e8157854c13c58d6aac23f046ada30f8353e74f33039872ab");
    let girx = "d6840f6b42f6edafd13116e0e12565202fef8e9ece7dce03812464d04b9442de";
    let shared = p256_shared_secret(&i, &P256PublicKey::from_sec1(&gr).unwrap()).unwrap();
    assert_eq!(hex(&shared), girx);
    let shared = p256_shared_secret(&r, &P256PublicKey::from_sec1(&gi).unwrap()).unwrap();
    assert_eq!(hex(&shared), girx);
}

#[test]
fn p256_ecdh_rfc8448_vector() {
    let client = array("ab5473467e19346ceb0a0414e41da21d4d2445bc3025afe97c4e8dc8d513da39");
    let server = array("8c510601f9765bfb8ed693449a48989859b5cfa879cb9f5443c41c5ff10634ed");
    assert_eq!(hex(&p256_public_key(&client).unwrap()), "04a6da7392ec591e17abfd535964b99894d13befb221b3def2ebe3830eac8f0151812677c4d6d2237e85cf01d6910cfb83954e76ba7352830534159897e8065780");
    assert_eq!(hex(&p256_public_key(&server).unwrap()), "04583e054b7a66672ae020ad9d2686fcc85b5ad41a134a0f03ee72b893052bd85b4c8de6776f5b04ac07d83540eab3e3d9c547bc6528c4317d294686093a6cad7d");
    let server_key = P256PublicKey::from_sec1(&from_hex("04583e054b7a66672ae020ad9d2686fcc85b5ad41a134a0f03ee72b893052bd85b4c8de6776f5b04ac07d83540eab3e3d9c547bc6528c4317d294686093a6cad7d")).unwrap();
    assert_eq!(hex(&p256_shared_secret(&client, &server_key).unwrap()), "c142ce13ca11b5c2233652e63ad3d97844f1621fbfb9de69d547dc8fedeabeb4");
}

#[test]
fn p256_secret_is_valid_takes_one_to_n_minus_one() {
    let mut one = [0u8; 32];
    one[31] = 1;
    let n = array("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    let n_minus_1 = array("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632550");
    let rfc5903 = array("c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433");
    for (secret, valid) in [([0u8; 32], false), (one, true), (rfc5903, true), (n_minus_1, true), (n, false), ([0xff; 32], false)] {
        assert_eq!(p256_secret_is_valid(&secret), valid);
        assert_eq!(p256_public_key(&secret).is_ok(), valid);
    }
}

#[test]
fn p256_ecdh_edges() {
    let generator = p256::generator_sec1();
    let mut one = [0u8; 32];
    one[31] = 1;
    assert_eq!(p256_public_key(&one).unwrap().to_vec(), generator);
    // n - 1 gives -G: the same x, and y negated.
    let n_minus_1 = array("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632550");
    let negated = p256_public_key(&n_minus_1).unwrap();
    assert_eq!(negated[..33].to_vec(), generator[..33].to_vec());
    assert_ne!(negated[33..].to_vec(), generator[33..].to_vec());
    // 2 · G by the ladder is G + G: the shared secret of 2 with G is the x of 2 · G.
    let mut two = [0u8; 32];
    two[31] = 2;
    let doubled = p256_public_key(&two).unwrap();
    let with_generator = p256_shared_secret(&two, &P256PublicKey::from_sec1(&generator).unwrap()).unwrap();
    assert_eq!(with_generator.to_vec(), doubled[1..33].to_vec());
    // Zero, n and anything above are refused.
    assert_eq!(p256_public_key(&[0u8; 32]), Err(EccError::InvalidSecretKey));
    let n = array("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    assert_eq!(p256_public_key(&n), Err(EccError::InvalidSecretKey));
    assert_eq!(p256_public_key(&[0xff; 32]), Err(EccError::InvalidSecretKey));
}
