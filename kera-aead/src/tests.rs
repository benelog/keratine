//! FIPS 197, the GCM specification, RFC 8439 and Wycheproof vectors. The Wycheproof cases are copied from
//! C2SP/wycheproof's testvectors_v1/aes_gcm_test.json and chacha20_poly1305_test.json, with their tcId.

use crate::*;

fn from_hex(text: &str) -> Vec<u8> {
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

fn array<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0u8; N];
    out.copy_from_slice(&from_hex(text));
    out
}

// FIPS 197, appendix B and appendix C.1 and C.3.
#[test]
fn aes_block_fips197() {
    let aes = aes::Aes::new_128(&array("2b7e151628aed2a6abf7158809cf4f3c"));
    assert_eq!(hex(&aes.encrypt_block(&array("3243f6a8885a308d313198a2e0370734"))), "3925841d02dc09fbdc118597196a0b32");
    let aes = aes::Aes::new_128(&array("000102030405060708090a0b0c0d0e0f"));
    assert_eq!(hex(&aes.encrypt_block(&array("00112233445566778899aabbccddeeff"))), "69c4e0d86a7b0430d8cdb78070b4c55a");
    let aes = aes::Aes::new_256(&array("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"));
    assert_eq!(hex(&aes.encrypt_block(&array("00112233445566778899aabbccddeeff"))), "8ea2b7ca516745bfeafc49904b496089");
}

#[test]
fn aes_sbox_matches_fips197_entries() {
    // A few entries of FIPS 197's figure 7, eight at a time.
    let input = u64::from_le_bytes([0x00, 0x01, 0x53, 0x10, 0xff, 0x7c, 0xc9, 0x80]);
    let output = aes::sub_bytes8(input).to_le_bytes();
    assert_eq!(hex(&output), "637ced ca16 10dd cd".replace(' ', ""));
}

struct Case {
    key: &'static str,
    nonce: &'static str,
    aad: &'static str,
    plaintext: &'static str,
    sealed: &'static str,
    valid: bool,
}

/// Seals and opens each case with the cipher that fits it, and checks that a forged one fails to open.
fn check(cases: &[Case], chacha: bool) {
    for case in cases {
        let key = from_hex(case.key);
        let nonce: [u8; 12] = array(case.nonce);
        let aad = from_hex(case.aad);
        let plaintext = from_hex(case.plaintext);
        let sealed = from_hex(case.sealed);
        let (made, opened) = if chacha {
            let cipher = ChaCha20Poly1305::from_slice(&key).unwrap();
            (cipher.seal(&nonce, &aad, &plaintext).unwrap(), cipher.open(&nonce, &aad, &sealed))
        } else if key.len() == 16 {
            let cipher = Aes128Gcm::from_slice(&key).unwrap();
            (cipher.seal(&nonce, &aad, &plaintext).unwrap(), cipher.open(&nonce, &aad, &sealed))
        } else {
            let cipher = Aes256Gcm::from_slice(&key).unwrap();
            (cipher.seal(&nonce, &aad, &plaintext).unwrap(), cipher.open(&nonce, &aad, &sealed))
        };
        if case.valid {
            assert_eq!(hex(&made), case.sealed);
            assert_eq!(hex(&opened.unwrap()), case.plaintext);
        } else {
            assert!(hex(&made) != case.sealed);
            assert_eq!(opened, Err(AeadError::Forged));
        }
    }
}

/// The test cases of "The Galois/Counter Mode of Operation (GCM)" by McGrew and Viega, numbered as there:
/// 1 to 4 for AES-128 and 13 to 16 for AES-256, all with 96-bit IVs.
const GCM_SPEC: [Case; 8] = [
    // Test case 1
    Case {
        key: "00000000000000000000000000000000",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "",
        sealed: "58e2fccefa7e3061367f1d57a4e7455a",
        valid: true,
    },
    // Test case 2
    Case {
        key: "00000000000000000000000000000000",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "00000000000000000000000000000000",
        sealed: "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
        valid: true,
    },
    // Test case 3
    Case {
        key: "feffe9928665731c6d6a8f9467308308",
        nonce: "cafebabefacedbaddecaf888",
        aad: "",
        plaintext: concat!(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525",
            "b16aedf5aa0de657ba637b391aafd255",
        ),
        sealed: concat!(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa05",
            "1ba30b396a0aac973d58e091473f59854d5c2af327cd64a62cf35abd2ba6fab4",
        ),
        valid: true,
    },
    // Test case 4
    Case {
        key: "feffe9928665731c6d6a8f9467308308",
        nonce: "cafebabefacedbaddecaf888",
        aad: "feedfacedeadbeeffeedfacedeadbeefabaddad2",
        plaintext: concat!(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525",
            "b16aedf5aa0de657ba637b39",
        ),
        sealed: concat!(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa05",
            "1ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47",
        ),
        valid: true,
    },
    // Test case 13
    Case {
        key: "0000000000000000000000000000000000000000000000000000000000000000",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "",
        sealed: "530f8afbc74536b9a963b4f1c4cb738b",
        valid: true,
    },
    // Test case 14
    Case {
        key: "0000000000000000000000000000000000000000000000000000000000000000",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "00000000000000000000000000000000",
        sealed: "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919",
        valid: true,
    },
    // Test case 15
    Case {
        key: "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308",
        nonce: "cafebabefacedbaddecaf888",
        aad: "",
        plaintext: concat!(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525",
            "b16aedf5aa0de657ba637b391aafd255",
        ),
        sealed: concat!(
            "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838",
            "c5f61e6393ba7a0abcc9f662898015adb094dac5d93471bdec1a502270e3cc6c",
        ),
        valid: true,
    },
    // Test case 16
    Case {
        key: "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308",
        nonce: "cafebabefacedbaddecaf888",
        aad: "feedfacedeadbeeffeedfacedeadbeefabaddad2",
        plaintext: concat!(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525",
            "b16aedf5aa0de657ba637b39",
        ),
        sealed: concat!(
            "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838",
            "c5f61e6393ba7a0abcc9f66276fc6ece0f4e1768cddf8853bb2d551b",
        ),
        valid: true,
    },
];

#[test]
fn gcm_spec_test_cases() {
    check(&GCM_SPEC, false);
}

/// Wycheproof, testvectors_v1/aes_gcm_test.json.
const GCM_WYCHEPROOF: [Case; 14] = [
    // tcId 1: Ktv
    Case {
        key: "5b9604fe14eadba931b0ccf34843dab9",
        nonce: "028318abc1824029138141a2",
        aad: "",
        plaintext: "001d0c231287c1182784554ca3a21908",
        sealed: "26073cc1d851beff176384dc9896d5ff0a3ea7a5487cb5f7d70fb6c58d038554",
        valid: true,
    },
    // tcId 4: Pseudorandom
    Case {
        key: "bedcfb5a011ebc84600fcb296c15af0d",
        nonce: "438a547a94ea88dce46c6c85",
        aad: "",
        plaintext: "",
        sealed: "960247ba5cde02e41a313c4c0136edc3",
        valid: true,
    },
    // tcId 11: Pseudorandom
    Case {
        key: "28ff3def08179311e2734c6d1c4e2871",
        nonce: "32bcb9b569e3b852d37c766a",
        aad: "c3",
        plaintext: "dfc61a20df8505b53e3cd59f25770d5018add3d6",
        sealed: "f58d453212c2c8a436e9283672f579f1191229785901131d0760c8715901d881fdfd3bc0",
        valid: true,
    },
    // tcId 21: Pseudorandom
    Case {
        key: "8aeaa2591a452e626b9a6468b623bdfc",
        nonce: "b90f446f68aea588d843d01a",
        aad: "",
        plaintext: concat!(
            "f0721c3b68d905092cada6d568df3a2da39573c7bb0e9a4ed159a2634237f9e788488c06fe8a7e1e01d1a1c985543ecf",
            "90f3d32e57d33c3df6c165b7edc6fbcf8bf2d043d1b7c0060309a29565a004ea3214d4e4f7dedeac2d74576c019b5fa0",
            "00d025917af6f86310942102a34d92781972d4f1f57bbdd6f9b08cc979a358aacf6cb62334bfc916c249f18bcee644a8",
            "907ef576b41437098bdf0069767fb5ed1c0f1385e5895e4a5d70f5941a93014333436a7af465ec1038fdfa006410a087",
            "1225d64848e6c59ac23f176df663ee2171c9eaec0477f9ebd280880d9f2967a2e791cc998f6b23518ca97bbc6405d6ce",
            "d3373ebf3d208c2a909274460a614a",
        ),
        sealed: concat!(
            "7bb36313569ff8b5c58e41b17a78fa5d780073bee20b55f004532288e7f0a9475076364d8922d389ecd189f597a8a677",
            "cb2484513ed7afe2d0691717cd0ac0e27bf7e2257dd7e4ffc0bbf59e92d258e1116fac9bfc84a2df728bdd7ab221754d",
            "d341f7229e030dce06474d00f99a5e457943bd9e8f345bcbb5407690d072dfb0113b64bc0e658eeb7226409a5898dd27",
            "d995a0be021f351091f9b907ae3a9625f240dee2bf4bb15eb4f30f4abf1ff25ca5536def969d2588188fecacfc7dc75f",
            "5c676ca7851f9e805f498372c6b98f5c7d12403723619f80ce5badfe5844643d5631d4998ee0426a2b29159cae2590dc",
            "81646c78be5c9e8ffe056aa0d3552efc62295c70d140dbc354fdbc8003eb41",
        ),
        valid: true,
    },
    // tcId 39: special case
    Case {
        key: "00112233445566778899aabbccddeeff",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "ebd4a3e10cf6d41c50aeae007563b072",
        sealed: "f62d84d649e56bc8cfedc5d74a51e2f7ffffffffffffffffffffffffffffffff",
        valid: true,
    },
    // tcId 40: special case
    Case {
        key: "00112233445566778899aabbccddeeff",
        nonce: "ffffffffffffffffffffffff",
        aad: "",
        plaintext: "d593c4d8224f1b100c35e4f6c4006543",
        sealed: "431f31e6840931fd95f94bf88296ff6900000000000000000000000000000000",
        valid: true,
    },
    // tcId 41: Flipped bit 0 in tag
    Case {
        key: "000102030405060708090a0b0c0d0e0f",
        nonce: "505152535455565758595a5b",
        aad: "",
        plaintext: "202122232425262728292a2b2c2d2e2f",
        sealed: "eb156d081ed6b6b55f4612f021d87b39d9847dbc326a06e988c77ad3863e6083",
        valid: false,
    },
    // tcId 59: Flipped bit 127 in tag
    Case {
        key: "000102030405060708090a0b0c0d0e0f",
        nonce: "505152535455565758595a5b",
        aad: "",
        plaintext: "202122232425262728292a2b2c2d2e2f",
        sealed: "eb156d081ed6b6b55f4612f021d87b39d8847dbc326a06e988c77ad3863e6003",
        valid: false,
    },
    // tcId 64: Tag changed to all zero
    Case {
        key: "000102030405060708090a0b0c0d0e0f",
        nonce: "505152535455565758595a5b",
        aad: "",
        plaintext: "202122232425262728292a2b2c2d2e2f",
        sealed: "eb156d081ed6b6b55f4612f021d87b3900000000000000000000000000000000",
        valid: false,
    },
    // tcId 91: Ktv
    Case {
        key: "92ace3e348cd821092cd921aa3546374299ab46209691bc28b8752d17f123c20",
        nonce: "00112233445566778899aabb",
        aad: "00000000ffffffff",
        plaintext: "00010203040506070809",
        sealed: "e27abdd2d2a53d2f136b9a4a2579529301bcfb71c78d4060f52c",
        valid: true,
    },
    // tcId 93: Pseudorandom
    Case {
        key: "80ba3192c803ce965ea371d5ff073cf0f43b6a2ab576b208426e11409c09b9b0",
        nonce: "4da5bf8dfd5852c1ea12379d",
        aad: "",
        plaintext: "",
        sealed: "4771a7c404a472966cea8f73c8bfe17a",
        valid: true,
    },
    // tcId 128: special case
    Case {
        key: "00112233445566778899aabbccddeeff102132435465768798a9bacbdcedfe0f",
        nonce: "000000000000000000000000",
        aad: "",
        plaintext: "561008fa07a68f5c61285cd013464eaf",
        sealed: "23293e9b07ca7d1b0cae7cc489a973b3ffffffffffffffffffffffffffffffff",
        valid: true,
    },
    // tcId 148: Flipped bit 127 in tag
    Case {
        key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        nonce: "505152535455565758595a5b",
        aad: "",
        plaintext: "202122232425262728292a2b2c2d2e2f",
        sealed: "b2061457c0759fc1749f174ee1ccadfa9ce8fef6d8ab1bf1bf887232eab5905d",
        valid: false,
    },
    // tcId 153: Tag changed to all zero
    Case {
        key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        nonce: "505152535455565758595a5b",
        aad: "",
        plaintext: "202122232425262728292a2b2c2d2e2f",
        sealed: "b2061457c0759fc1749f174ee1ccadfa00000000000000000000000000000000",
        valid: false,
    },
];

#[test]
fn gcm_wycheproof() {
    check(&GCM_WYCHEPROOF, false);
}

/// Wycheproof, testvectors_v1/chacha20_poly1305_test.json.
const CHACHA_WYCHEPROOF: [Case; 13] = [
    // tcId 1: RFC 7539
    Case {
        key: "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
        nonce: "070000004041424344454647",
        aad: "50515253c0c1c2c3c4c5c6c7",
        plaintext: concat!(
            "4c616469657320616e642047656e746c656d656e206f662074686520636c617373206f66202739393a20496620492063",
            "6f756c64206f6666657220796f75206f6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73",
            "637265656e20776f756c642062652069742e",
        ),
        sealed: concat!(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b",
            "1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc",
            "3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd0600691",
        ),
        valid: true,
    },
    // tcId 2: Pseudorandom
    Case {
        key: "80ba3192c803ce965ea371d5ff073cf0f43b6a2ab576b208426e11409c09b9b0",
        nonce: "4da5bf8dfd5852c1ea12379d",
        aad: "",
        plaintext: "",
        sealed: "76acb342cf3166a5b63c0c0ea1383c8d",
        valid: true,
    },
    // tcId 5: Pseudorandom
    Case {
        key: "46f0254965f769d52bdb4a70b443199f8ef207520d1220c55e4b70f0fda620ee",
        nonce: "ab0dca716ee051d2782f4403",
        aad: "91ca6c592cbcca53",
        plaintext: "51",
        sealed: "c4168310ca45b1f7c66cad4e99e43f72b9",
        valid: true,
    },
    // tcId 34: Pseudorandom
    Case {
        key: "59d4eafb4de0cfc7d3db99a8f54b15d7b39f0acc8da69763b019c1699f87674a",
        nonce: "2fcb1b38a99e71b84740ad9b",
        aad: "",
        plaintext: "549b365af913f3b081131ccb6b825588",
        sealed: "e9110e9f56ab3ca483500ceabab67a13836ccabf15a6a22a51c1071cfa68fa0c",
        valid: true,
    },
    // tcId 122: EdgeCaseCiphertext
    Case {
        key: "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
        nonce: "000102030405060708090a0b",
        aad: "00000000000000000000000000000000",
        plaintext: "65b63bf074b7283992e24b1ac0df0d22b555dbe2254d94a43f1de748d3cc6f0d",
        sealed: "000000000000000000000000000000000000000000000000000000000000000039f4fce3026d83789ffd1ee6f2cd7c4f",
        valid: true,
    },
    // tcId 146: Flipped bit 0 in tag expected tag:f4409bb729039d0814ac514054323f44
    Case {
        key: "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f",
        nonce: "000102030405060708090a0b",
        aad: "000102",
        plaintext: "",
        sealed: "f5409bb729039d0814ac514054323f44",
        valid: false,
    },
    // tcId 185: tag change to all 1 expected tag:29914007a6119dd3f109bba21ce9a7d6
    Case {
        key: "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f",
        nonce: "000102030405060708090a0b",
        aad: "000102",
        plaintext: "000102030405060708090a0b0c0d0e0f",
        sealed: "d03bcb3ca52d48d1d203b1e7b1a5995affffffffffffffffffffffffffffffff",
        valid: false,
    },
    // tcId 206: edge case for poly1305 key:ffffffefeb344f6bc37ba77ea2ee06dfe8c7f4ae10810422124fc5e1bd7fe301
    Case {
        key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        nonce: "000102030405060710abb165",
        aad: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffff",
        ),
        plaintext: concat!(
            "dc8ce708bf26aab862d97e1b42f31ef38c382cf07174142ea564920612997b1c2e38aca2438b588d5459493e97e7fa33",
            "0ff9bc3b9458297ba0967d86ed090b435103478f2869b93ee29c837e95fb6b9903f3b735b7345428eb93b3db1d9b5187",
            "cebb889aa177d83e4f63fc9a5c0596eed939883d06aacdfdea44fdecdf5cb7fc",
        ),
        sealed: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffc296436246c3a7c4b3ba09ab2a6a0889",
        ),
        valid: true,
    },
    // tcId 211: edge case for poly1305 key:0000003059ffce96438a246ff9536787d92bc40eafa0241a2972780ef6ca1ef8
    Case {
        key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        nonce: "000102030405060726c6961b",
        aad: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffff",
        ),
        plaintext: concat!(
            "e97244259af5a379238da0cad2a5f493655ec0e5024fd553bbb3deb66a94036d106c3d513407b2dd1cc5936c4c9c1e4f",
            "4b37b54dec261c601dc99e90680e23e2dc5c9a8d503d8bea49a8cdca3706bfd2a3daa0afb19a70fd3d355fc37c13f3f9",
            "e5c8d0864a5f80a780b36d4698ec2ce9ccc27b97ecbe672e41628ebd773acb81",
        ),
        sealed: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff3c94b9fe60bdb35c6b7b73b765083492",
        ),
        valid: true,
    },
    // tcId 216: edge case for poly1305 key:feffff1ff6b87403fd6435b09775bc92491a0ae62c5842a30e3b82710cc2dad1
    Case {
        key: "9de836aa579585081f330a7c4036e20e38ef15eff3945184d231867f505fffdf",
        nonce: "00000000101112130bc672c3",
        aad: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffff",
        ),
        plaintext: concat!(
            "3619cb470af86dceceb6940f2d9abb34c9a9131476053387445ffebbe240d4f9818377855652f46a8219c7f71c3554f8",
            "acef8258de4b7d17c0f3d353ac981cc6a13287be1e6b41dc6d133df4ababebdf43d665ce7a4a5c982a0b139cb8202eeb",
            "c74173e3224a440e4c37d2b595f384290e939ba016df0d49b36cdb4bd91c39",
        ),
        sealed: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff133fe62391744d11ce44594b96c53baf",
        ),
        valid: true,
    },
    // tcId 221: edge case for poly1305 key:00000090e6e328c242cde5c83e3d8262d467f2bcd53d3755c781f3c6a2cb0648
    Case {
        key: "9de836aa579585081f330a7c4036e20e38ef15eff3945184d231867f505fffdf",
        nonce: "00000000101112130552a411",
        aad: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffff",
        ),
        plaintext: concat!(
            "eaccaa778935ef249e0900149dd889462d2a061486ba102b8caebe465f3959fb3119ebb5689676ffdd6d851a26739e77",
            "2b54a2f5f473ea9c7e58ccbc4cfc953e8c420b2175d9dd519265630bb79bd87a601b113231a8b16ce54c331347ec04c2",
            "b1c9160f38207aa46e96feb06dee883eb422fa14908df300bb1a1ef758c408",
        ),
        sealed: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff177a77fce114a4349c4f8d5ec825d06f",
        ),
        valid: true,
    },
    // tcId 226: edge case for tag
    Case {
        key: "404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f",
        nonce: "000102030405060708090a0b",
        aad: "ffffffffffffffffffffffffffffffff415771fda4fbcc55c377f73203e60226",
        plaintext: concat!(
            "e48caf8a76183327c9561a4651c07c822ccd1642c06607d0d4bc0afb4de15915dbfa3b0b422e77e15c64bf6247031f15",
            "fdb643117809821870000adf83834da5",
        ),
        sealed: concat!(
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "ffffffffffffffffffffffffffffffff000102030405060708090a0b0c0d0e0f",
        ),
        valid: true,
    },
    // tcId 233: Intermediate sum of poly1305 after processing112 bytes is 0x0.
    Case {
        key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        nonce: "000102030405060710abb165",
        aad: "ffffffff",
        plaintext: concat!(
            "c68ce708bf26aab862d97e1b42f31ef37bb66f8090c149e452ec7f20327eb2ea2e38aca2438b588d5459493e97e7fa33",
            "0ff9bc23c897df6b00af86931d6c81555103478f2869b93ee29c837e95fb6b9903f3b72debfba2384baa48ceedfedb91",
        ),
        sealed: concat!(
            "e5ffffffffffffffffffffffffffffff0871bc8f1e4aa235087712d9df183609ffffffffffffffffffffffffffffffff",
            "ffffffe7a33009ef5fc604ea0f9a75e9ffffffffffffffffffffffffffffffffffffffe7a33009ef5fc604ea0f9a75e9",
            "3572162777262c518eef573b720e8e64",
        ),
        valid: true,
    },
];

#[test]
fn chacha20_poly1305_wycheproof() {
    check(&CHACHA_WYCHEPROOF, true);
}

// RFC 8439, 2.3.2: the block function.
#[test]
fn chacha20_block_rfc8439() {
    let key: [u8; 32] = array("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let nonce: [u8; 12] = array("000000090000004a00000000");
    assert_eq!(hex(&chacha20::block(&key, 1, &nonce)), concat!(
        "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4ed2826446079faa0914c2d705d98b02a2",
        "b5129cd1de164eb9cbd083e8a2503c4e",
    ));
}

// RFC 8439, 2.4.2: encryption from counter 1.
#[test]
fn chacha20_encryption_rfc8439() {
    let key: [u8; 32] = array("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let nonce: [u8; 12] = array("000000000000004a00000000");
    let mut data = from_hex(concat!(
        "4c616469657320616e642047656e746c656d656e206f662074686520636c617373206f66202739393a20496620492063",
        "6f756c64206f6666657220796f75206f6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73",
        "637265656e20776f756c642062652069742e",
    ));
    chacha20::apply_key_stream(&key, 1, &nonce, &mut data);
    assert_eq!(hex(&data), concat!(
        "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0bf91b65c5524733ab8f593dabcd62b357",
        "1639d624e65152ab8f530c359f0861d807ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736",
        "5af90bbf74a35be6b40b8eedf2785e42874d",
    ));
}

// RFC 8439, 2.5.2: Poly1305 over a 34-byte message, which ends in a partial block.
#[test]
fn poly1305_rfc8439() {
    let key: [u8; 32] = array("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    let mut mac = poly1305::Poly1305::new(&key);
    mac.update(&from_hex("43727970746f6772617068696320466f72756d2052657365617263682047726f7570"));
    assert_eq!(hex(&mac.finish()), "a8061dc1305136c6c22b8baf0c0127a9");
}

// RFC 8439, 2.8.2: the AEAD.
#[test]
fn chacha20_poly1305_seal_rfc8439() {
    let cipher = ChaCha20Poly1305::new(&array("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f"));
    let nonce: [u8; 12] = array("070000004041424344454647");
    let sealed = cipher.seal(&nonce, &from_hex("50515253c0c1c2c3c4c5c6c7"), &from_hex(concat!(
        "4c616469657320616e642047656e746c656d656e206f662074686520636c617373206f66202739393a20496620492063",
        "6f756c64206f6666657220796f75206f6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73",
        "637265656e20776f756c642062652069742e",
    ))).unwrap();
    assert_eq!(hex(&sealed), concat!(
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b",
        "1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc",
        "3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd0600691",
    ));
}

// RFC 8439, appendix A.5: opening a message, and refusing it once a byte of the ciphertext or the tag is changed.
#[test]
fn chacha20_poly1305_open_rfc8439() {
    let cipher = ChaCha20Poly1305::new(&array("1c9240a5eb55d38af333888604f6b5f0473917c1402b80099dca5cbc207075c0"));
    let nonce: [u8; 12] = array("000000000102030405060708");
    let aad = from_hex("f33388860000000000004e91");
    let mut sealed = from_hex(concat!(
        "64a0861575861af460f062c79be643bd5e805cfd345cf389f108670ac76c8cb24c6cfc18755d43eea09ee94e382d26b0",
        "bdb7b73c321b0100d4f03b7f355894cf332f830e710b97ce98c8a84abd0b948114ad176e008d33bd60f982b1ff37c855",
        "9797a06ef4f0ef61c186324e2b3506383606907b6a7c02b0f9f6157b53c867e4b9166c767b804d46a59b5216cde7a4e9",
        "9040c5a40433225ee282a1b0a06c523eaf4534d7f83fa1155b0047718cbc546a0d072b04b3564eea1b422273f548271a",
        "0bb2316053fa76991955ebd63159434ecebb4e466dae5a1073a6727627097a1049e617d91d361094fa68f0ff77987130",
        "305beaba2eda04df997b714d6c6f2c29a6ad5cb4022b02709beead9d67890cbb22392336fea1851f38",
    ));
    assert_eq!(hex(&cipher.open(&nonce, &aad, &sealed).unwrap()), concat!(
        "496e7465726e65742d4472616674732061726520647261667420646f63756d656e74732076616c696420666f72206120",
        "6d6178696d756d206f6620736978206d6f6e74687320616e64206d617920626520757064617465642c207265706c6163",
        "65642c206f72206f62736f6c65746564206279206f7468657220646f63756d656e747320617420616e792074696d652e",
        "20497420697320696e617070726f70726961746520746f2075736520496e7465726e65742d4472616674732061732072",
        "65666572656e6365206d6174657269616c206f7220746f2063697465207468656d206f74686572207468616e20617320",
        "2fe2809c776f726b20696e2070726f67726573732e2fe2809d",
    ));
    sealed[0] ^= 1;
    assert_eq!(cipher.open(&nonce, &aad, &sealed), Err(AeadError::Forged));
    sealed[0] ^= 1;
    let last = sealed.len() - 1;
    sealed[last] ^= 0x80;
    assert_eq!(cipher.open(&nonce, &aad, &sealed), Err(AeadError::Forged));
}

#[test]
fn open_refuses_what_is_shorter_than_a_tag() {
    let nonce = [0u8; 12];
    assert_eq!(Aes128Gcm::new(&[0; 16]).open(&nonce, b"", &[0; 15]), Err(AeadError::Forged));
    assert_eq!(Aes256Gcm::new(&[0; 32]).open(&nonce, b"", &[]), Err(AeadError::Forged));
    assert_eq!(ChaCha20Poly1305::new(&[0; 32]).open(&nonce, b"", &[0; 15]), Err(AeadError::Forged));
}

#[test]
fn open_refuses_another_nonce_or_associated_data() {
    let cipher = Aes128Gcm::new(&[7; 16]);
    let sealed = cipher.seal(&[1; 12], b"header", b"some plaintext").unwrap();
    assert_eq!(cipher.open(&[1; 12], b"header", &sealed).unwrap(), b"some plaintext".to_vec());
    assert_eq!(cipher.open(&[2; 12], b"header", &sealed), Err(AeadError::Forged));
    assert_eq!(cipher.open(&[1; 12], b"headex", &sealed), Err(AeadError::Forged));
}

#[test]
fn keys_of_the_wrong_length_are_refused() {
    assert!(Aes128Gcm::from_slice(&[0; 32]).is_err());
    assert!(Aes256Gcm::from_slice(&[0; 16]).is_err());
    assert!(ChaCha20Poly1305::from_slice(&[0; 31]).is_err());
}

#[test]
fn round_trips_across_block_boundaries() {
    let aes = Aes256Gcm::new(&[3; 32]);
    let chacha = ChaCha20Poly1305::new(&[3; 32]);
    for length in [0usize, 1, 15, 16, 17, 63, 64, 65, 200] {
        let plaintext: Vec<u8> = (0..length).map(|i| (i * 7) as u8).collect();
        let sealed = aes.seal(&[9; 12], b"aad", &plaintext).unwrap();
        assert_eq!(sealed.len(), length + TAG_LENGTH);
        assert_eq!(aes.open(&[9; 12], b"aad", &sealed).unwrap(), plaintext);
        let sealed = chacha.seal(&[9; 12], b"aad", &plaintext).unwrap();
        assert_eq!(chacha.open(&[9; 12], b"aad", &sealed).unwrap(), plaintext);
    }
}

/// A pseudorandom sequence for the tests that compare two ways of computing one thing.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn block(&mut self) -> [u8; 16] {
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&self.next().to_le_bytes());
        block[8..].copy_from_slice(&self.next().to_le_bytes());
        block
    }
}

#[test]
fn bitsliced_aes_matches_the_byte_wise_one() {
    let mut sequence = Sequence(0x0123_4567_89ab_cdef);
    for round in 0..8 {
        let aes = if round % 2 == 0 {
            aes::Aes::new_128(&sequence.block())
        } else {
            let mut key = [0u8; 32];
            key[..16].copy_from_slice(&sequence.block());
            key[16..].copy_from_slice(&sequence.block());
            aes::Aes::new_256(&key)
        };
        let bitsliced = bitsliced::Bitsliced::new(&aes);
        let mut blocks = [sequence.block(), sequence.block(), sequence.block(), sequence.block()];
        if round == 2 {
            blocks = [[0; 16], [0xff; 16], [0; 16], [0x80; 16]];
        }
        let words = bitsliced.encrypt4(&blocks);
        for i in 0..4 {
            let mut got = [0u8; 16];
            got[..8].copy_from_slice(&words[2 * i].to_le_bytes());
            got[8..].copy_from_slice(&words[2 * i + 1].to_le_bytes());
            assert_eq!(got, aes.encrypt_block(&blocks[i]));
        }
    }
}

#[test]
fn sixteen_counter_blocks_at_once_match_four_at_a_time() {
    let mut sequence = Sequence(0x0f1e_2d3c_4b5a_6978);
    for round in 0..4 {
        let aes = if round % 2 == 0 {
            aes::Aes::new_128(&sequence.block())
        } else {
            let mut key = [0u8; 32];
            key[..16].copy_from_slice(&sequence.block());
            key[16..].copy_from_slice(&sequence.block());
            aes::Aes::new_256(&key)
        };
        let bitsliced = bitsliced::Bitsliced::new(&aes);
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&sequence.block()[..12]);
        let counters = bitsliced::Counters::new(&nonce);
        // The last start wraps the 32-bit counter in the middle of a batch.
        let first = [2u32, 0x1234_5678, 0xffff_fff8, 0xffff_fffe][round];
        let wide = bitsliced.encrypt_counters16(&counters, first);
        for lane in 0..4 {
            assert_eq!(wide[lane], bitsliced.encrypt_counters(&counters, first.wrapping_add(4 * lane as u32)));
        }
        let mut block = [0u8; 16];
        block[..12].copy_from_slice(&nonce);
        block[12..].copy_from_slice(&first.to_be_bytes());
        let expected = aes.encrypt_block(&block);
        let mut got = [0u8; 16];
        got[..8].copy_from_slice(&wide[0][0].to_le_bytes());
        got[8..].copy_from_slice(&wide[0][1].to_le_bytes());
        assert_eq!(got, expected);
    }
}

/// GCM's multiplication bit by bit, as SP 800-38D's algorithm 1 gives it.
fn multiply_bit_by_bit(x: u128, y: u128) -> u128 {
    let mut product = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            product ^= v;
        }
        let low = v & 1;
        v >>= 1;
        if low == 1 {
            v ^= 0xe1u128 << 120;
        }
    }
    product
}

#[test]
fn ghash_multiplication_matches_the_bit_by_bit_one() {
    let mut sequence = Sequence(0xfedc_ba98_7654_3210);
    let edges = [0u128, 1, 1 << 127, 1 << 64, (1 << 64) - 1, u128::MAX];
    for &x in edges.iter() {
        for &y in edges.iter() {
            assert_eq!(gcm::HashKey::new(y).multiply(x), multiply_bit_by_bit(x, y));
        }
    }
    for _ in 0..500 {
        let x = u128::from_le_bytes(sequence.block());
        let y = u128::from_le_bytes(sequence.block());
        assert_eq!(gcm::HashKey::new(y).multiply(x), multiply_bit_by_bit(x, y));
    }
}

#[test]
fn ghash_of_four_blocks_at_once_is_four_steps() {
    let mut sequence = Sequence(0x1357_9bdf_2468_ace0);
    for _ in 0..50 {
        let key = gcm::HashKey::new(u128::from_le_bytes(sequence.block()));
        let hash = u128::from_le_bytes(sequence.block());
        let blocks = [
            u128::from_le_bytes(sequence.block()),
            u128::from_le_bytes(sequence.block()),
            u128::from_le_bytes(sequence.block()),
            u128::from_le_bytes(sequence.block()),
        ];
        let mut stepped = hash;
        for block in blocks {
            stepped = key.multiply(stepped ^ block);
        }
        assert_eq!(key.multiply4(hash, blocks), stepped);
    }
}

#[test]
fn gcm_key_stream_is_counter_mode_across_batches() {
    let key = [7u8; 16];
    let nonce = [5u8; 12];
    let aes = aes::Aes::new_128(&key);
    let sealed = Aes128Gcm::new(&key).seal(&nonce, b"", &[0u8; 1000]).unwrap();
    for (index, chunk) in sealed[..1000].chunks(16).enumerate() {
        let mut counter = [0u8; 16];
        counter[..12].copy_from_slice(&nonce);
        counter[12..].copy_from_slice(&(index as u32 + 2).to_be_bytes());
        assert_eq!(chunk, &aes.encrypt_block(&counter)[..chunk.len()]);
    }
}
