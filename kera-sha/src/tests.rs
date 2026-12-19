use crate::*;

#[test]
fn sha256_of_known_inputs() {
    assert_eq!(to_hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(to_hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(
        to_hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn sha256_in_pieces_matches_whole() {
    let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let mut hasher = Sha256::new();
    for piece in data.chunks(37) {
        hasher.update(piece);
    }
    assert_eq!(hasher.finish(), sha256(&data));
}

#[test]
fn sha256_of_a_million_a() {
    let mut hasher = Sha256::new();
    let block = [b'a'; 1000];
    for _ in 0..1000 {
        hasher.update(&block);
    }
    assert_eq!(to_hex(&hasher.finish()), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
}

#[test]
fn sha1_of_known_inputs() {
    assert_eq!(to_hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(to_hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        to_hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );
}

#[test]
fn hmac_sha256_rfc4231() {
    assert_eq!(
        to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Test case 6: a key longer than the block is hashed first.
    let key = [0xaa; 131];
    assert_eq!(
        to_hex(&hmac_sha256(&key, b"Test Using Larger Than Block-Size Key - Hash Key First")),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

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

const ABC_448: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
const ABC_896: &[u8] = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";

// FIPS 180-4's examples, as NIST's "Cryptographic Standards and Guidelines: Examples with Intermediate Values" give them.
#[test]
fn sha512_of_known_inputs() {
    assert_eq!(
        to_hex(&sha512(b"")),
        "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
    );
    assert_eq!(
        to_hex(&sha512(b"abc")),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        to_hex(&sha512(ABC_448)),
        "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c33596fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445"
    );
    assert_eq!(
        to_hex(&sha512(ABC_896)),
        "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
    );
}

#[test]
fn sha384_of_known_inputs() {
    assert_eq!(
        to_hex(&sha384(b"")),
        "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
    );
    assert_eq!(
        to_hex(&sha384(b"abc")),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        to_hex(&sha384(ABC_448)),
        "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b"
    );
    assert_eq!(
        to_hex(&sha384(ABC_896)),
        "09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039"
    );
}

#[test]
fn sha512_and_sha384_of_a_million_a() {
    let block = [b'a'; 1000];
    let mut long = Sha512::new();
    let mut short = Sha384::new();
    for _ in 0..1000 {
        long.update(&block);
        short.update(&block);
    }
    assert_eq!(
        to_hex(&long.finish()),
        "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b"
    );
    assert_eq!(
        to_hex(&short.finish()),
        "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985"
    );
}

#[test]
fn sha512_in_pieces_matches_whole() {
    let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let mut hasher = Sha512::new();
    for piece in data.chunks(111) {
        hasher.update(piece);
    }
    assert_eq!(hasher.finish().to_vec(), sha512(&data).to_vec());
}

// RFC 4231, section 4: test cases 1 to 7, HMAC-SHA-384.
#[test]
fn hmac_sha384_rfc4231() {
    let cases: [(&str, &str, &str); 6] = [
        (
            "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
            "4869205468657265",
            "afd03944d84895626b0825f4ab46907f15f9dadbe4101ec682aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6",
        ),
        (
            "4a656665",
            "7768617420646f2079612077616e7420666f72206e6f7468696e673f",
            "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e8e2240ca5e69e2c78b3239ecfab21649",
        ),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
            "88062608d3e6ad8a0aa2ace014c8a86f0aa635d947ac9febe83ef4e55966144b2a5ab39dc13814b94e3ab6e101a34f27",
        ),
        (
            "0102030405060708090a0b0c0d0e0f10111213141516171819",
            "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd",
            "3e8a69b7783c25851933ab6290af6ca77a9981480850009cc5577c6e1f573b4e6801dd23c4a7d679ccf8a386c674cffb",
        ),
        (
            "",
            "54657374205573696e67204c6172676572205468616e20426c6f636b2d53697a65204b6579202d2048617368204b6579204669727374",
            "4ece084485813e9088d2c63a041bc5b44f9ef1012a2b588f3cd11f05033ac4c60c2ef6ab4030fe8296248df163f44952",
        ),
        (
            "",
            "5468697320697320612074657374207573696e672061206c6172676572207468616e20626c6f636b2d73697a65206b657920616e642061206c6172676572207468616e20626c6f636b2d73697a6520646174612e20546865206b6579206e6565647320746f20626520686173686564206265666f7265206265696e6720757365642062792074686520484d414320616c676f726974686d2e",
            "6617178e941f020d351e2f254e8fd32c602420feb0b8fb9adccebb82461e99c5a678cc31e799176d3860e6110c46523e",
        ),
    ];
    for (key, data, mac) in cases {
        // Test cases 6 and 7 use a 131-byte key of 0xaa, written here as an empty string.
        let key = if key.is_empty() { vec![0xaa; 131] } else { from_hex(key) };
        assert_eq!(to_hex(&hmac_sha384(&key, &from_hex(data))), mac);
    }
    // Test case 5 compares only the first 128 bits.
    let truncated = hmac_sha384(&[0x0c; 20], b"Test With Truncation");
    assert_eq!(to_hex(&truncated[..16]), "3abf34c3503b2a23a46efc619baef897");
}

#[test]
fn hmac_sha384_in_pieces_matches_whole() {
    let mut mac = HmacSha384::new(b"key");
    mac.update(b"what do ya ");
    mac.update(b"want for nothing?");
    assert_eq!(mac.finish().to_vec(), hmac_sha384(b"key", b"what do ya want for nothing?").to_vec());
}

// RFC 5869, appendix A: test cases 1 to 3, HKDF-SHA-256.
#[test]
fn hkdf_sha256_rfc5869() {
    let cases: [(&str, &str, &str, usize, &str, &str); 3] = [
        (
            "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
            "000102030405060708090a0b0c",
            "f0f1f2f3f4f5f6f7f8f9",
            42,
            "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
        ),
        (
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f",
            "606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeaf",
            "b0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
            82,
            "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
            "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87",
        ),
        (
            "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
            "",
            "",
            42,
            "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
        ),
    ];
    for (ikm, salt, info, length, prk, okm) in cases {
        let key = hkdf_sha256_extract(&from_hex(salt), &from_hex(ikm));
        assert_eq!(to_hex(&key), prk);
        assert_eq!(to_hex(&hkdf_sha256_expand(&key, &from_hex(info), length).unwrap()), okm);
    }
}

// Wycheproof's hkdf_sha384_test.json, tcId 70, 71, 73 and 74; 73 and 74 show that an empty salt is 48 zero bytes.
#[test]
fn hkdf_sha384_wycheproof() {
    let cases: [(&str, &str, &str, usize, &str); 4] = [
        (
            "85ba55d5efee8d65e66197a87baea00f10d589670aa73e923cf71c8424bf2149c88366e5b4967586c198e8e540c85940",
            "329975ce0abab183674171fe82098db2b5b5e594160e7f5e94c9c69fcf9a16ff7193a45f572fe7a08eaf2122012abe40",
            "ff957fdd4c71518f",
            48,
            "ae4b400a00bedbbafce33fc4e56a57146ed8c64ae9723d355799232b15d9be71728546d215d8b0e7378a1740a9ef9f3c",
        ),
        (
            "66c33e63e4260280ac52898eff61a515465cb005a4b80ec2a62e3d430b9e9e9381f6e6d9fbb1a2a633e8b75dce8c2929",
            "718c78be3e85766bc454f19becd469bc2eb1d58e606894091700420d9f97bcb03db02c43e742808fc2e2ba88185fdba9",
            "ad03d32ef7b7aaf2",
            88,
            "73991ecc3e8334b0ace9f9cd82d95bb14dc9e060a764015a735fd4439e15b905d6067e797a3c3761f898158168fbfc219395fc90182968ac6362e805100b07a968308c261ef3d3cc1045a246dcf079d903074e24b8802e9c",
        ),
        (
            "b77c1b4a865339d78c8e3ed7454ac6823b678d81126ce613c9e82ffab9e38ea88328d9eab8e88b409c1cedba7a74e8d7",
            "",
            "6a5253cb802bf83c3b3941aabc08d524beedf003",
            32,
            "e376973755ee66c610613b236f3e1f999ed724d5651c79fdbd0389180be39cda",
        ),
        (
            "b77c1b4a865339d78c8e3ed7454ac6823b678d81126ce613c9e82ffab9e38ea88328d9eab8e88b409c1cedba7a74e8d7",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "6a5253cb802bf83c3b3941aabc08d524beedf003",
            32,
            "e376973755ee66c610613b236f3e1f999ed724d5651c79fdbd0389180be39cda",
        ),
    ];
    for (ikm, salt, info, length, okm) in cases {
        let key = hkdf_sha384_extract(&from_hex(salt), &from_hex(ikm));
        assert_eq!(to_hex(&hkdf_sha384_expand(&key, &from_hex(info), length).unwrap()), okm);
    }
}

#[test]
fn hkdf_refuses_too_long_an_output() {
    assert_eq!(hkdf_sha256_expand(&[1; 32], b"", 255 * 32).unwrap().len(), 255 * 32);
    assert!(hkdf_sha256_expand(&[1; 32], b"", 255 * 32 + 1).is_err());
    assert!(hkdf_sha384_expand(&[1; 48], b"", 255 * 48 + 1).is_err());
}

#[test]
fn pbkdf2_matches_known_answers() {
    // RFC 7914, section 11, and the vectors that implementations of PBKDF2-HMAC-SHA256 commonly share.
    let cases: [(&[u8], &[u8], u32, usize, &str); 5] = [
        (b"password", b"salt", 1, 32, "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"),
        (b"password", b"salt", 2, 32, "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"),
        (b"password", b"salt", 4096, 32, "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"),
        (
            b"passwd",
            b"salt",
            1,
            64,
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783",
        ),
        (
            b"passwordPASSWORDpassword",
            b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
            4096,
            40,
            "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1c635518c7dac47e9",
        ),
    ];
    for (password, salt, iterations, length, expected) in cases {
        assert_eq!(to_hex(&pbkdf2_hmac_sha256(password, salt, iterations, length)), expected);
    }
    assert_eq!(pbkdf2_hmac_sha256(b"p", b"s", 0, 7), pbkdf2_hmac_sha256(b"p", b"s", 1, 7));
}
