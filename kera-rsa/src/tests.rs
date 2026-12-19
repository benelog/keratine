use crate::*;

const PEM: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC2WSPRJpCDBj/2s9Mpw6GtOTdO
LKeVq+0sI+ZW6IIfGMqGwTSvvSZARTeWtFBYZ3Dk3zHdKBvxoJqPHstnLZ6JRvYL
0rRLRLLVKesjLIFN6x0vS0pAeEEh1GZ26gScyy2dMeSQL4JGB3v2uI/EyQlZzFUx
n2u8BKTQeeiKUhSZOQIDAQAB
-----END PUBLIC KEY-----
";

const MODULUS: &str = "b65923d1269083063ff6b3d329c3a1ad39374e2ca795abed2c23e656e8821f18ca86c134afbd2640453796b450586770e4df31dd281bf1a09a8f1ecb672d9e8946f60bd2b44b44b2d529eb232c814deb1d2f4b4a40784121d46676ea049ccb2d9d31e4902f8246077bf6b88fc4c90959cc55319f6bbc04a4d079e88a52149939";

/// The private exponent of the test key, which only these tests use, to undo an encryption.
const PRIVATE: &str = "2bfeadc9948861546cb25508a996edb7218ada6da3b154ddd03c892286ce7e3a3902f232880416ea82c8baaf9e82f5d22326469d9943c4b47f15f0d41a7cc336eb046f70133f5b4c043cd35c018a054162acfc6cb89fb27fde0de4fb01022191f4d461d722bff2b0170ce609cbb033092248561ea6a3e8db21300d25680ffd41";

fn from_hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    let start = digits.len() % 2;
    if start == 1 {
        bytes.push(nibble(digits[0]));
    }
    let mut i = start;
    while i < digits.len() {
        bytes.push(nibble(digits[i]) * 16 + nibble(digits[i + 1]));
        i += 2;
    }
    bytes
}

fn nibble(digit: u8) -> u8 {
    if digit <= b'9' { digit - b'0' } else { digit - b'a' + 10 }
}

fn number(hex: &str) -> BigUint {
    BigUint::from_be_bytes(&from_hex(hex))
}

#[test]
fn reads_a_pem_public_key() {
    let key = PublicKey::from_pem(PEM).unwrap();
    assert!(*key.modulus() == number(MODULUS));
    assert!(*key.exponent() == BigUint::from_u64(65537));
    assert_eq!(key.size(), 128);
}

#[test]
fn refuses_a_private_key_block() {
    assert!(PublicKey::from_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n").is_err());
}

#[test]
fn arithmetic_on_small_numbers() {
    let a = BigUint::from_u64(0xffff_ffff_ffff);
    let b = BigUint::from_u64(0x1_0000_0001);
    assert!(a.mul(&b).rem(&BigUint::from_u64(1_000_000_007)) == BigUint::from_u64(((0xffff_ffff_ffffu128 * 0x1_0000_0001u128) % 1_000_000_007) as u64));
    assert!(BigUint::from_u64(4).mod_pow(&BigUint::from_u64(13), &BigUint::from_u64(497)) == BigUint::from_u64(445));
    assert_eq!(BigUint::from_u64(0x0102).to_be_bytes(), vec![1, 2]);
    assert!(BigUint::from_be_bytes(&[0, 0, 7]) == BigUint::from_u64(7));
}

/// Undoes an encryption with the private exponent and checks OAEP's structure on the way back.
fn decrypt(ciphertext: &[u8], hash: OaepHash) -> Vec<u8> {
    let key = PublicKey::from_pem(PEM).unwrap();
    let encoded = BigUint::from_be_bytes(ciphertext).mod_pow(&number(PRIVATE), key.modulus()).to_be_bytes_padded(key.size()).unwrap();
    let length = hash.length();
    assert_eq!(encoded[0], 0);
    let masked_seed = &encoded[1..1 + length];
    let masked_block = &encoded[1 + length..];
    let seed_mask = crate::oaep::mgf1(hash, masked_block, length);
    let seed: Vec<u8> = (0..length).map(|i| masked_seed[i] ^ seed_mask[i]).collect();
    let block_mask = crate::oaep::mgf1(hash, &seed, masked_block.len());
    let block: Vec<u8> = (0..masked_block.len()).map(|i| masked_block[i] ^ block_mask[i]).collect();
    let empty_label = match hash {
        OaepHash::Sha1 => kera_sha::sha1(b"").to_vec(),
        OaepHash::Sha256 => kera_sha::sha256(b"").to_vec(),
    };
    assert!(block[..length] == empty_label[..]);
    let mut at = length;
    while block[at] == 0 {
        at += 1;
    }
    assert_eq!(block[at], 1);
    block[at + 1..].to_vec()
}

#[test]
fn oaep_round_trip_with_sha1() {
    let key = PublicKey::from_pem(PEM).unwrap();
    let ciphertext = encrypt_oaep(&key, OaepHash::Sha1, b"", b"secret\0", &[7u8; 20]).unwrap();
    assert_eq!(ciphertext.len(), 128);
    assert_eq!(decrypt(&ciphertext, OaepHash::Sha1), b"secret\0".to_vec());
}

#[test]
fn oaep_round_trip_with_sha256_and_random_seed() {
    let key = PublicKey::from_pem(PEM).unwrap();
    let ciphertext = encrypt_oaep_random(&key, OaepHash::Sha256, b"", b"hello").unwrap();
    assert_eq!(decrypt(&ciphertext, OaepHash::Sha256), b"hello".to_vec());
}

#[test]
fn oaep_refuses_a_long_message() {
    let key = PublicKey::from_pem(PEM).unwrap();
    assert!(encrypt_oaep(&key, OaepHash::Sha1, b"", &[0u8; 87], &[0u8; 20]).is_err());
    assert!(encrypt_oaep(&key, OaepHash::Sha1, b"", &[0u8; 86], &[0u8; 20]).is_ok());
}

/// Public keys from Wycheproof's RSA signature files: modulus and exponent, in hexadecimal.
const WYCHEPROOF_KEYS: [(&str, &str); 4] = [
    (
        concat!(
            "a2b451a07d0aa5f96e455671513550514a8a5b462ebef717094fa1fee82224e637f9746d3f7cafd31878d80325b6ef5a",
            "1700f65903b469429e89d6eac8845097b5ab393189db92512ed8a7711a1253facd20f79c15e8247f3d3e42e46e48c98e",
            "254a2fe9765313a03eff8f17e1a029397a1fa26a8dce26f490ed81299615d9814c22da610428e09c7d9658594266f5c0",
            "21d0fceca08d945a12be82de4d1ece6b4c03145b5d3495d4ed5411eb878daf05fd7afc3e09ada0f1126422f590975a19",
            "69816f48698bcbba1b4d9cae79d460d8f9f85e7975005d9bc22c4e5ac0f7c1a45d12569a62807d3b9a02e5a530e77306",
            "6f453d1f5b4c2e9cf7820283f742b9d5",
        ),
        "010001",
    ),
    (
        concat!(
            "cda6fa5ca76bfe0492ec57e0a3bfff7272dc8d1e25ad1fb338aa050f02c104e63133d6b5b7c4985ebbae9ac036a5b9c0",
            "3074d60aec8e25baf392a0c430ff05b88e948805d3dd74511d8885250a7b574215ada015c559076686e253ccc96c0815",
            "b1291ee787cc3363b4f77d930eb998d7c582b24cea9ce21de9722791989863a27ebc80a00de5bd2f9228775e5a4ceb05",
            "4d58c9be36a054336971a13642dd9510dd696aa268db3aab2299d5d88f8e562434d1427094d3df8e72d1ef69b4ed34d1",
            "2bac375223b2a25cf227f735f816e85e17239304769a6082154cd15899fc1eaefb69b748a3e5ed24d38372597de3e4e2",
            "a27b951d6ac7db182d6809d8ff511b7f",
        ),
        "010001",
    ),
    (
        concat!(
            "90a5d7aba2c8dc828e616fc1fc45c7c52130c8589dcbe2913da187572f6c23217b89a5186b6f90cbe053abfb0885a91f",
            "141dbe106ce6ad303904a5941df26ced10478cb56a7bd6cf1313c4966d9cf7c4509d9dc63566aa323e110af219f3398c",
            "04e79bb486de8703793473136f5c9051af24bd2c0208ea1bf9321a3e8f24af00aaca1216842eab248d58cf46ac786c49",
            "fd3ca8557e9b53993a4b9718cdc5c474bf1cfe58c07ad97b2c5acb7d86accc0fc7bed147adb2e77b8697d80150948117",
            "714b806ff76f9d88147d84e93987b724bf4870429e85a7a7b51486a78d8a88f1688f60e215d43d06221e2b993b5c12a6",
            "07b80e9e0122472b29945f76b55737c1",
        ),
        "03",
    ),
    (
        concat!(
            "92bf17cdbffb42fa9957ce37826bb451708e7cdec8752b809c81a8d16fe5fe4dab6a9db6d11dbb12086645db7546642b",
            "322e8331dd7f29eff68bf40b24f80884f5152b1fda9b9f7ae2fce2721cdee0fc48f85a6e8e64f767ed9727fd2dc59796",
            "7e276a5e2e768528afdd9df4b6ddda4c174300e4da3c19a3c32299e1e7857934c14dd6203d8c2671289bc39271159715",
            "5364a59046b2b9f1905fe717ca7efebb4c1969b804118effa240c11ebf97cd68c2aa19c787b3be21e68c0e397c7f04c6",
            "ef98950e27e0e19a40da92a3ea10800fe9252b77026d14c2fa1eb4ac102491e5773279f07d856d446f45169b09bf60b8",
            "a2695f5e4864eaaf9590aec8c7c2f86d",
        ),
        "03",
    ),
];

enum Scheme {
    Pss,
    Pkcs1,
}

struct Signed {
    key: usize,
    scheme: Scheme,
    hash: SignatureHash,
    message: &'static str,
    signature: &'static str,
    valid: bool,
}

/// Up to three cases of each kind, by result and flags, from each of Wycheproof's testvectors_v1/
/// rsa_pss_2048_sha256_mgf1_32_test.json, rsa_pss_2048_sha384_mgf1_48_test.json, rsa_signature_2048_sha256_test.json and
/// rsa_signature_2048_sha384_test.json. The cases that Wycheproof calls acceptable, a DigestInfo without its NULL,
/// are refused here.
const WYCHEPROOF_SIGNATURES: [Signed; 89] = [
    // rsa_pss_2048_sha256_mgf1_32 tcId 1: valid signature
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "",
        signature: concat!(
            "4f01e0c12b08625ecac89a69231906edf826380f37c959a96690d046316d68ffce9d5c471694fcebfc6b455348646892",
            "56e4fc81c78e583f675d0c94b449647451e81beff01a11a516d5e5ce3f1a910437cb8a3a5096b19fb15f4524a35b23d8",
            "9cdba12cf5b71aac1047b28c562df7c5542c34ce23a182cf7e0e231934b17294799d44877a1d68ef1b8f073619b7618e",
            "6b7c22db20030d98cf591ffc3d4da5f58613ecd5ecfc3b40a1d02f40891ca43695cd4c088b05a8054c89c595a47e2748",
            "16f35384226f74459ee63e25a1bfc03c360490552ec38343f8ace502f065303b00bc0ec320711b211fde92e57feb9013",
            "c3609342495ec0d7cabdec21e54acc38",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 2: valid signature
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "0000000000000000000000000000000000000000",
        signature: concat!(
            "0658c68fe0895646056d9bca422a64fe48813b4e14f0c8c4122e56d345b6813dc6286ffde014617e351c7af0a0d2c0f2",
            "85def79cb734e1e055a25fa6fddc1c07da17b4b235c637413b1849c24311fa72331f4c0458c364a4916de8619b884d7e",
            "37288fad12926fc091f4851686a04fd0a504dbce3db370663a6ea6128fea86c2ca94c63e0d34d7f2c845b5d71d9a5e54",
            "4451f524a451acb85c49bba7864e0a34a48613a819caf3dfd0d510c940f1df21c3373915be1f3509a557fa4d5a4e9f27",
            "3e85467961133e2482c0907386454228fb0246638616fc31bbb6fa7c2361b8035994eec69a923f4c0bb0ba8696dfe8b1",
            "400c2398d7b343fdf498b1116c8de602",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 3: valid signature
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "54657374",
        signature: concat!(
            "401eb03cdb47ca88033e3030f6bdecbac8f5c8fc1dd6a13d23d379ed9a2b309891d13d74fea9d21d159b9e6d8f37efa2",
            "489962e24555f56dd434ff1d31ce4f9f5abd3f22cbea8b691d6a11e44efb83e2bca155e6a164325e0fde2a8865afd5c9",
            "f51161a9d615f62af7ec2e31b3e5ab649c164490d31d88cfae35b84aea7925690f929a144b6d2f48e8fb894a52deecd1",
            "b9a6496990c4ecf1588699a42cacd10c53af350514e4291ea9a058e77f101e32c1c0cefa61d945f7bc931f8bd19e7ba3",
            "169358a60e5a8b0123bc3199b9fdcafe8e519c41ba675491a27b85e44ef2d77277c10fe107293c8290186913bc9a99b6",
            "40d8da041b64f31eab1d35920985f4a5",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 8: special case for hash
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "343236343739373234",
        signature: concat!(
            "3a52bec84b5b41e09358a7fe24bb7ae0cb39364374c911e0d3f011f2c4c79667f43eb700fcb33e44533654b3efdb37e6",
            "27eaf1352d21a187a70a86b79b2c34ae3eef944e3e61d361c3baa446dd465f2ddc0b2ae7bc8beec1761922fb5d7aa6cc",
            "4fab9d1a0835f15cd71ccb3fcb57c578a46a7197dab478b7d1ed7c6235dea3b117472c334c3a18fb8a574922f511d7eb",
            "f030201dd7457a3860a6af6252ddaf90d07d90aca03f7037223400c066db1d7feb91d84815af2430190a2170ac7eeff8",
            "98ebd5c4c7e9bed19aa86293aa257a9ad0a5146be80e7ce6081c8906d269d06bf037e34ee18aba113dcfc98eca70abed",
            "7249dc9a49f971648e58d7db2282ed6a",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 9: special case for hash
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "37313338363834383931",
        signature: concat!(
            "0b47d3bfedac89323cef0d273035674b937f4106355c0baabf6664a57b3064a789592ec5ec4a63997b6f3dd81b0514a7",
            "8b8824edb2b0ffaf45f8ae6432ce3521bf77e01912df0da5d6fad9f554a3d69b402866526e6914b5c78af847233d3482",
            "598143dd6fc65a81df92cfe119f38b0d4f9d1a51a99aa569e42cdec9b42a0598f5f0bbaa1bcd44c19c7614202e0aebaa",
            "efff7f3d197635e490bba81927ce491a5810952593f8fd57a80f60bc3c0b2a7b10a0f9dd4930db8172bcb1642f6d0333",
            "2a7d90ce1edc1f8054b5bd4f4760996bcd565bddd2c6dc8f54fc6da5e6fe80a2248f920216b1bb836d7885a023d92eda",
            "d5d20b0e47cf5beb2cbb1393c624eb3a",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 10: special case for hash
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "3130333539333331363638",
        signature: concat!(
            "20c9d447ee65a4cf7883ab724df0c454814029c8178ddd25eaafab34344d6e06877d5a7121af22c7e5333e2d4f2bdf42",
            "450b7b735c335ebdfb461f7b20dbb77c68c449b7826ad14668e2103b636b300a675a9b3b1aca936420cf3fd8deb2ac8a",
            "ec6528409f6419d8d5ac9ec2757ad4781e9cbda98912f4304710d3a89053ebfa7a84353c86b0c48eea5a541af4644ffa",
            "21b766e738f0d94cc796004b625f244f63c41666b2213317f778f0d9d7d09a1003cbe1b2bfef585f1580f941398059a0",
            "9ec07ae35bb690728ce85c2e192d423a71b513008c29582b37df1f83e40a699c88048aadd81211322b3c9bb449addb03",
            "7c553551d7835e90d53f1a1883766d5b",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 62: first byte of m_hash modified
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "67d1d1c0a398148625317c3f5e44b738bdf461c27a59594b39ebb2aebef233c7809379e54411411b82d2e7ac88f989b5",
            "8373d532c758baea121878ce9759441738d121881c1fa2d04421f02dd565b12770d844611ed1873a0b64d822709a6b78",
            "d6d3892b294404bce6711001d6c3a54546c76a1d17819674b0be904497a233b466fe4becc832dee740f9ab79e5b9f5db",
            "0b0f9aac0084ba05cebf42303b5ca2ad95e3d61b29ed6475545c02e93e7b0e118af92f5cddb1faeb2cbc23c9e69c120e",
            "29df7fe31991e887b3b29e77688c60e80be65cccf3d7861a7a14c39e6a6e5645568e2cc5e4a17b75db1dd415aadb45e1",
            "12a9b582b2ff6e82a43d7a7347b7b56d",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 63: first byte of m_hash modified
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "842348f2b2cdd4c72cda7dbec0fb8b114e419cbfc1ee1b7ce5d70ec56a833c4ebc8c114dc3c92164b13f4692f236d6b8",
            "8e5618b23af9fa979fe9b5d8eb228b1efd0da8e47b4c4042965c8b9f08eb9f6fdf7e472c88f532d4d851623b4bf99e02",
            "1e82ef313c7d93179af810b70aaf929a395ece713d5fec3339e394210b56f1edf26dedfb04083bd24eb0d3ca117761f3",
            "8319c3b97a9453993dafd3d2dd8c01cd63117f8fda46f52565e4d7de9f718f1f23254c4f9ee77ad1414af4d4dcf959a8",
            "9bef438329516cc9b79149db058d206e6d7c0133e7c870335f0490b8c569d787443c4a84ff665dbc6f4353dec66f9c48",
            "8a3f91071ce19553a7c156025f1f81b2",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 64: last byte of m_hash modified
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "77c9dd7786f0b5cbe76f20abf24361f8979d3a6c6c122e798eda906b0b9700cd2dd26e5286ddd39d07b7c24379cb40f8",
            "350354a36b0759bfade61d3d770702b58218c5dc64ddd0d5fce405a16fbc4de3a5fbe7737032605c06ac82e174619c30",
            "04d24bbf22bd1ab3e4d432b4ae36c23573cbad845c16a1842e5de1a3bfa2f12d3496a3114fda830dd6061cf538a4571f",
            "e088cc03dd7e8762fb08b84501843f5f0362a4fb097d6fe9b96970c0c505d2f6a59754c42684908627fa8c734ecd587c",
            "161de7b7bdd69924c0b4d06cb7db2a70dd9257876d1da1ed8cc00fa68279525c346b7256c916ccf1df9386ff9d1eb27f",
            "0a5d83a00a2738fa2dbfaa500baea789",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 73: salt is all 0
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "1591ae743c58ceb723a76f502e21ff6a65c24cabf5f527bab5a6f2a69f20c776fd2251e43ad22e09b1486ceb1935b2dc",
            "2ade95e233f296cc0e5a8af8109659be76b6bfdf37e14837fd6c34bfed1f19ec9d21f974b984fe4d4773896ebcc7fb86",
            "2fd641cd0d77178485c70c2d68b4d9be1d863f6f254b77991fc9053f5d5415d1aa74ba9067e2e6607fb651638c9cc043",
            "0a40c9b691977b557a31d95a290a95b56ef2ec8e4313686a9c5ef48235912b210fdd2c50aafac28131104c795c42ae75",
            "810b0284b2d257e81ecac4240622ebc261ab8bceeeebe80f1cfa70f18d782aebb97d803ea3a895be541be6941df103ea",
            "aabd870848bfaf58cdaf6cecdd5a10bf",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 74: salt is all 1
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "6f2f650ac10d5aa2c16703f657233da8c035da67a6e9e950dfd0391399da3a86ca7837dd7cf23e864d9cfca1fe77dae4",
            "5a01ba21d23dd918ca7bba094aae376100198f59834396ec942fcffdd7d6a44953f69bc60291b1eed5921a0434d8b895",
            "3beb9d1e1b15fdca7090fa5c646847c0b759e94f056911ad188d4b0cc399c8c345757d5022f1a38926de0cbda8648a7a",
            "ffd9f031262b1079a3681d58249186fec4f6e98bf151c9b680a46b88dada9b42cca365cf908ed0501cd21e02a5bc4c06",
            "75f23ece50987b703499eeb94b6c40b5cdf22299776fe30800f887a1dfff18cd8a7da8c2388060dcb78c925c54b4e620",
            "cd3fe7546accfb3bbae9de08ba886009",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha256_mgf1_32 tcId 108: PKCS #1 v1.5 signature with SHA-256
    Signed {
        key: 0,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "1758eb94588e6fc4f50c1be1afcaa41027869f304cad513b1fb12c2f446d63cdc05c4830a7e3e630da7b2da4f7867cc1",
            "73bf6420f9732277282596de41ded32e21d0cc31441174da8765f57419c7764ea758f55bc17646eb100c435d1ac0eed6",
            "fc7ba6de5f832094ee2f479979765e05ac9976788db3c241a9e32a0da864f0019a87646ba623d63f4411af5dee1be9ec",
            "488c7e3e1b231479de70b9ac5f78a17b1f4120aece45f26c07e7bb345fdfeb05e14bcaacc614672a465fc523624cb19f",
            "66f9c6c3f642b832ca44cb25176d679f0e05606c3fed022cac24c2bf960a406d48818e3eb7ed53b0446032469047dfed",
            "95fc18088c92d91d93722c47f88163a8",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 1: valid signature
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "",
        signature: concat!(
            "0e899239050ab21c102394e6d22090f51a225112a73257413b7fbc9dc5c479aa21537cbe2b126b69b7857d97c58b5425",
            "cbd67b41e8b17c37d6df0bb0d73bd468103ac09a11ee5edaa42dad5080765b539921c031994cd02b367b586477ddf45a",
            "280499cc31d5f2853874836c0ed0c220cd388e698d94f10d20f696030af751ba9ebe44a19341a9f539ceebee0c0da6ec",
            "6333da9c7bfd44b6e48ef29bc07c43e9f0d829a888b6b19dd282dbe29e93d80c46a6fd0416c912967319b5c967c85002",
            "654f75ea03f5ad1e3c7e5c696c01d0bbfbfbe22d3a5ead904c8d810b655443da34d76e2f71ff58401bc0d93adcd38175",
            "c94a2ae6a2b4b8066b53a9fc38fa5740",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 2: valid signature
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "0000000000000000000000000000000000000000",
        signature: concat!(
            "9b45517f6149764531b362d7c6b6261b77fc37ae0b97bc392ba27ecb9bbb0d2db931cd7118c86727202333558fcdbf84",
            "464595b31b28a526bf7df2582f40035ab5e1c3896337ac20f137568a52f0b64bc544531f00791a4593ed2182b82bd713",
            "66cbfb6cdc107c79fca7c3aae679e98e75b40b2034d9375ebf750b3153a97d829bfd5aa39c29246bae601c1312382755",
            "03faa532f0ee75492b7d7b5b4f55d7be619f269d80a3feb414aeb1f36487b0e46b870d4756f98cfa50d6834a7cdcb238",
            "90821416cf0c8e82f688aa8e46ef8e3179e5ecd3cf157a8caaa70b0f4074294746e41b906d0ce85e6f2485cacb71bd63",
            "bb365eed5e91c9af4589d74b3f9487c6",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 3: valid signature
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "54657374",
        signature: concat!(
            "1ad8f3e3e3327398960ed19275c2cdf187001516a6116b7ba2ce301ac4952f1d180e08731eeb14e5e94d49ec6c79a31c",
            "ae6d256e32f01980cdbfcb34feeda260048c371358cbb70a73b5da7aa245a83372d543383a0eeb58e7602144f70e7858",
            "dcfd04592b2bfc5b83ed58170bf692d00e546d8a734a726df499816d6e2829fc7028850a2732a1261f2b8448b3020d29",
            "b27ed1fab22c932ddf85ea7ca9bab730653cd59505e0bfc1344a46e6f9dfe6e68f98ae2cad303367f598b8845801c8b2",
            "74117d28f8393504b7a32c9ffc64bd42c2759f64157c3f8033e67e5285e94ff992692424869ed0d24a9d003670532002",
            "da0c2f9df524b1bc3b23b9a78f5b53ef",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 8: special case for hash
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "31373530353531383135",
        signature: concat!(
            "8bb2f8775cef8652a9bd5f287327a971f4a705a913dc7eb7d80ae418679270a8ebfb4a3ec56b575cd9800d238f7d0400",
            "9b1f27ba522f11b21d1f92e6d94cd7549a7bf9463d4c15fed8277b4c1c63235e91ac7ab45c8c7efe85802fbf6db3ec4b",
            "32fef606bd43f4411cfa272e321c580c976b0b9f996cc874450d0e8dd8d4ba1ff71478816b313d86266d21a621d35bab",
            "d3f970bff8117c6ea6d1922b5bb6f0b0928d0fcfd42e5066ccd8932c85dc3e674bad74b31ce69eda6037f4a0df98c882",
            "613fc12da9bfe29e22b4deddb87deae2b7d8c7ca42f14c746521da7c6171f20b091e5ffa2493ff9ecf3e4e30c188778b",
            "285bf1f2d4b10c537e371ef91f282520",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 9: special case for hash
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "3130333633303731",
        signature: concat!(
            "71ee3cb4d03d59e51a043a226a4ee748f8d18fdcc0ecca2b1ec2dc06dfb1c733cfc6872a4e821d4ffe2bff7c1d774dd9",
            "2f9e68d5d51ad20caa1190cd2c961f97d9d436ca7c7d86673b819c03ee5cc8a8a9f0e751df0fdd4c44d936eea42ec38d",
            "f87bb675f7bc49bb70c7aa18784f8e5b8820390ac721c92bbb749e5964b86e73d834c073b9ad28642755effb33d78cf6",
            "240a777819574e4ee97d3b396674feaefcb1a67a3ec78aef914e51fc75014ed84441de04fc8f14a3a72c6bb03343b268",
            "8594aa53566fd55f993cb761d5d6dbdfb6c44381c72e4bec68ebacf9a5a49044e9796aba31bc1e45592b810f729abe30",
            "795fe5573ea654b3823a7b000d616382",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 10: special case for hash
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "32333632343231333231",
        signature: concat!(
            "bc3a0af4e86072ce7cc60fa295e227fd124677b036eb6698c578db7eabe7623c9c0c8cade95a39fa6a446a62767f16b2",
            "f00618615e5868d6235d2aea6cd89d202edf3b81a1acf688556944656fe15500039726cb799ee907cb9fee429caf734c",
            "a515e79e50543decd6e06737934f402cb8c6bde0d6c52886bc40f7e13394e179aa82bfd61de5ef71d2c5b98507d7ecbe",
            "6857d84861d3ff0166efbeb3f38599767de29002d34afdda00fd4e166e14a62e24efdf706795800178f075ade2485606",
            "15cd4523672af092373dd3aa9e146cf4df09108d9954acf11f97eb414c8018554cf3749aebd652fd0620b1bb385a12d9",
            "845dc77ad577c025f32501284827ab66",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 94: first byte of m_hash modified
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "243c6bba129527fcd13b07b335a5203cb3d54965f0ff9ff6bcb24d9b410f360abb6ac198d434da1e8071b18920540af6",
            "ee6ba3107557cb8c01ac00dd929c201b62f89401131d3db209e8c238a9458f160d966343afe088a2e35d034d91992505",
            "326ddf2d882cb1b26791fa13fd8756ff55efbb3ae800da65a7cf78ad88bce6a83c3f42de3da0738e0cb18ac979ef11d7",
            "98e73b5e8a49dcf88a112115e319750ac828287b1e500512c0997fe094aa0309671291b0767cceab19340d2ba225887c",
            "afb8f4a772ffa82222228c220bf8a6e1f4ea44ffaeab73315e880a4696a7d11c763e4b9d6c71aca3aecc27bde372c444",
            "071c3df971e2b22f9e7c937d57ae6ad5",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 95: first byte of m_hash modified
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "7c0f2dd6a8193ab8a1c8c1c19f414f7565c26ce261a63d584be5acba8b63083a10dccefbeb312e961d1acc422bf75c4c",
            "ea57a75dbb8eec33ba38709668fff61e8f9a8d37e8593c9931fb2271a5dfa168828d71268bd446f65e5abb7643a58ea6",
            "ce97c464bacd035c183c374e61be750420cc1446a4f7ad509f82833d1bc2d44db57be7b632db3fd009145d02341de6b4",
            "bb89b7dcf42a225db864c3224cb78e0487ef53f16f5c69b27d0a49f7d76c197be58306435879915d856b548ecf6c3666",
            "6007f8032c4670096afe9c08fa760d49247db1cc0c91404ef2a4a90416ea67a11405ad3b1fc85a380b676d27106371f9",
            "dc98a4977c7de40c2238a9adee94b5fe",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 96: last byte of m_hash modified
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "9c93f785b188cd2b0fdffda97a0f4ae789b70b37821c5d1dae0715be170657607d3d7cde3c79e615eef1d7af141a7485",
            "33647339e9ade4b72d22f511de414e812821eacb905a4a33cdb37bfa89f6435145f91411359db90202fb64734f5331f2",
            "dd2494ccc57f39f990ffebbc7b3c963e3b3065d7c4ac077ee2da7adc4bee6f7c1a41df59da99d857d299fe13b862756d",
            "fc886a043fb958bc601329853b4501efcee5ca32f6dc71b0b29982a7485bb8e82f4e8e3a7dd28c27fed9a245f4ba1161",
            "4a4f3410397617d6760ae52a4cd6cf7f9e382ff05752d1681649e86d19cbf231f3ce7060890a3be4dc9d8e63087934f9",
            "4aea8d2bb0c6ed60571136496886de10",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 106: salt is all 0
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "581afeec7d9ea6dc2999a2e3039fb2e7ebcb15a416129077ce1ec60e0f0d0dd9d81562d58e79be65d5227671c06ee1f0",
            "65767fea6ffa543a68c7864f330f852e60c923b97433a416711a068236486f6e3005a456305a36e7160ab194b25de507",
            "61353e9f8e824e55bef6fcf3a455fae37a309af15ec9f094bb4cd51475449829d7363f573494e027f0f61c54073ec72d",
            "ee7ff5f5b1ee952001eef2bc241c5fdb9977ee9b4a8e046d5e215db5148e442610744023ea1439021befd095b22b41bd",
            "129e17bb3e529e9d3e85ecc47f6c7c9f1bc4a41ad8001a0afb38186eb849c79e024f2f28933ef48325ebe25fbca14f01",
            "cbee722e5ae9a2ad2a8ffc9492f86d53",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 107: salt is all 1
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "1053d3c5833e6c78a00146d55cae8129b8fade750343b5ebd526b51b44449cf3367dd8032c3d3d5c09a6b20b89977367",
            "238c0bc65a7d6ce5972e13feb1aa72a54258acd2ca207dbace39b9831158ea4151986932055f780ca0b2374a3d1d2f32",
            "e2838c0739a37ce247eb9f164732ad3df98aff545cd9c4a570b82e18d1d4819135011cd7082e2716ebbc1fe927fc9e57",
            "5733a38a74a0a632212a7595bb7dd92afb24dfe06722a20d8efbe8e4fc5030730abbd7a2fc22f907db7e7a1de84e62eb",
            "93fa3fc728392f2ebd615b5bb3c239ce58e89489679ced182f8e95dd4ef159b2d6f9ae4e095cc9e02e33bdb640d0d485",
            "3f380a7bb9a011e784cd334aec42ce3a",
        ),
        valid: true,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 140: PKCS #1 v1.5 signature with SHA-256
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "521e5af2451d73b61b7af2d81eb427bba3911a3f2e61105bf38e15c74196c8e66d52239936aa1a7823606fdb4d243b32",
            "dca2c4a95cb3b302fd34a9c0879711095b4d1e75c59d005836c2b9a05ec1daa63148841b285c10bb70f4683994fb0a59",
            "8b927415ab2004dbdd6405d57804ea142f21600d5bf5487f3f7419ee2c2790a122199cff03be53847cbda28161f37810",
            "f046df1c54ffa9e3070ebd1f8b08b3293c6a160ef6593ab497415c2a086cd5242f3509b375f70e12435b01c21bfee65f",
            "2156448831050eec3da4df7ddb04acdfd89a5cbd5f9afa75a8e3871378933c1483c28c1bf405c42625b673bd0de4737c",
            "a144285af3981fcaa7302534e8c36e9e",
        ),
        valid: false,
    },
    // rsa_pss_2048_sha384_mgf1_48 tcId 141: PKCS #1 v1.5 signature with SHA-384
    Signed {
        key: 1,
        scheme: Scheme::Pss,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "682272b36ee1a6c7d4d73f0f3f153d8e84e2fa4ac812581fdda214a7b45d6ff7b7b3db0c89da96ce2e651fcfe2559676",
            "1982799289b9fd2d69cf122e08404c9db0bdf6f8240b1545e76302a5a401ad56522e0a6158157dc1f9445f8cafc161b2",
            "5423d35671d9ef714c5d33f7fc155424ab2ac34e0cc93bf2ce385721dacdc6251c7e3a5618bdffc8ef3f278477083a96",
            "de83303b9d286e64d8297ef0948b996616d34036bdee5538ca0c06fa08c72f03739fbc578814b402671f5d625dc9050d",
            "61b389d1f0a32011ac0dbb53b9c2980d315bc16e2272206a1a955ee870df725e78a7c6e9f793f5428af92c670df8e3bb",
            "0d567699714b04fede399f49fe19d0e7",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 1
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "",
        signature: concat!(
            "840f5dac53106dd1f9c57219224cf51289290c42f20466875ba8e830ac5690e541536fcc8ab03b731f82bf66d83f194e",
            "7e180b3963ec7a2f3f7904a7ce49aed47da4d4b79421eaf937d301b3e696169297b797c32c076a12be4de0b58e003c51",
            "23051a84a10c62f8dac2f42a8640008eb3c7cccd6760ff5b51b689763922582845f048fb8150e5a7a6ca2eccc7bdc853",
            "49ad5b26c52137a79fa3fe5c29ab5cd7615013219c1941b6708e9c3c23feff5febaf0c8ebca5750b54e3e6e99a3e876b",
            "396f27860b7f3ec4e9191703c6332d944f6f69751167680c79c4f6b57f1cc8755d24b6ec158ccdbacdb23107a33cb6b3",
            "32516c13274d1f9dccc21dced869e486",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha256 tcId 2
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "0000000000000000000000000000000000000000",
        signature: concat!(
            "8a1b220cb2ab415dc760eb7f5bb10335a3cca269d7dbbf7d0962ba79f9cf7b43a5fc09c99a1584f07403473d6c189a83",
            "6897a5b6f8ea9fa22d601e6ba5f7411fe27c638b81b1a22363583a80fce8c7df3e40fb51bd0e60d0a6653f79f3bcb7ec",
            "3e9dc14cfb5b31ab1735bca692d50ac03f979dda92747c6430f8045efa3513ba6e0ce3e9e35570e1c30c8ebe589b4419",
            "2e1344ca83dfa576fc6fdc7bf1cd7cee875b001c8c02ce8d602769e4bd9d241c4857182a0089a8b67644e73eef105c55",
            "0efa47a40874289395ac0c4e02fd4ba98e130a4c2d1b95521c6af4a002ac3bdc6e52122ae4c08cc3da1c896e059acbdd",
            "ec574ac0432f6103dd97273d8803c102",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha256 tcId 3
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "54657374",
        signature: concat!(
            "264491e844c119f14e425c03282139a558dcdaeb82a4628173cd407fd319f9076eaebc0dd87a1c22e4d17839096886d5",
            "8a9d5b7f7aeb63efec56c45ac7bead4203b6886e1faa90e028ec0ae094d46bf3f97efdd19045cfbc25a1abda2432639f",
            "9876405c0d68f8edbf047c12a454f7681d5d5a2b54bd3723d193dbad4338baad753264006e2d08931c4b8bb79aa1c9ca",
            "d10eb6605f87c5831f6e2b08e002f9c6f21141f5841d92727dd3e1d99c36bc560da3c9067df99fcaf818941f72588be3",
            "3032bad22caf6704223bb114d575b6d02d9d222b580005d930e8f40cce9f672eebb634a20177d84351627964b83f2053",
            "d736a84ab1a005f63bd5ba943de6205c",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha256 tcId 8: Missing NULL in the ASN encoding (acceptable)
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "095dad1fd82bcd36652a381b7f4dd656bd89b40aa58b56da4f6aa8247874b935e65d2b86752d537df7103884d39dd9ad",
            "3d65f87404526b09094c5615c6249979b0dc58d2199ae8696a5b76b4bb03eaf08c2ab6aec686c6b1b289c9b44f648bd3",
            "0cb1ac6a64a73d68e59cd05e7aa1b780f4bfd7b83dfe3b884ec11821a93dc5bbb47a00eea4557b6b96b5656276001f1f",
            "295ddbbbc511a99b9a665b9c2674c8af0d812286d0be3ce74817ba2cad283757de35dfb149f2835f60cb03ff155524a5",
            "7f78b148feceb84cd20b0ae22e3e48f433fbd9bfd60be8afec93165ee0310be961d3695f309d031320c830aa6ba08b5a",
            "51d943797097c57630be391bd23736cc",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 9: length of digestInfo uses long form encoding
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "8a0e82d4f334aca72a718b6f8f643f69c6048d619d5eba71263a5d2d3ac7a7af133b780c7595ca2c982c006e861948f5",
            "43cd0210c758691f9626842c25de2843ea314ca8eff285d47e0cffa54180af416004017034962a80a5959c3d3f1bfc15",
            "4a4824462a93c014f6dfe920824f414a6e30e0e5944d480b99949ec7bf64c4a7461575933b17d7d6b0178b5192392ace",
            "3ed8469e8ac1dacae51ad5d3ad73dcb213e056d04596e64d8c0703def3110c7cecc93ba8ac8059f0f3d66b89d8712c62",
            "b41d407e4b4a104f4569558b0290c213cad6d0653898b9df8f4a453ab07d13bfb7598d505abbd0c4987e4f1ac66e1a52",
            "3e113e370ab7cf990f0cc63f50f4f0a4",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 10: length of digestInfo contains a leading 0
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "8d9c25235cdcdcc7ca2558c0be14f83afeb303f00c13106ac5affc952af527a0585cf4801104a7d019fa2e63fd0b923c",
            "061a24b8be7c3105443c8eedf4a033d3de802adfd80f872d3c505f41e3feb116f5d5f31f04df3e448bc7e7cbc2343f7d",
            "d4f4c3d2670ed3d3c66f91d626bb12a2001160a123d03b77d2a6ec53445db517147171e3ba3cd7dde902c486c74e8d8d",
            "33d4f7699791179d1df4fac78cda67da9138c18f2cc8863018e1739fb309408c62051b715096512602c5c4c7e7c39428",
            "2593ec087832fd48b4f353d8046600e4152c2092632a79bf05497a13840e171047d79c23a76896235e9d5f0f56a78d3f",
            "e472fded2899e228f714690b40b66ee7",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 11: length of digestInfo uses 50 instead of 49
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "9947c137ebf7013ea9e41f1ce93fd29022e340e6ade56c1119cd826430acf9833bbc1ed05c1899757a79d3104c9b4133",
            "ff0aef7e1cbeaafc2ada2422bdf9e29926626527f947124d5549d9f4fddb809f84923aa335d331c392a5ae5e29cb0f50",
            "3e230ce7bff114206d5dfd51b812f9ed5448d9100125a8cc2324e560c69f4a492988045c97ab90a2806df900c3b95ab9",
            "5bd634dd0a50edc5312eeef6463bc4b62e54261cc67e9cb9caa9a0a7550183c9e03f26bd5c8718dd77f54290b3a27a05",
            "4d7d3e39e8cb45529d585ac0e507b8688219d2b8032268020b68d2284f9f743debab5cd47fb3fbd77fdfe3a9d7984b11",
            "a37cce190ac89a472578a3332b150f5d",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 12: length of digestInfo uses 48 instead of 49
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "259cc7e43882850415f4d7f2321fde08212490f6e9929c37c6a60cf686eec1dee385fc513f5e4105f19f2d63565b2d37",
            "62080634306b4ca87f857912bc062f31de6cccae9b48213c1b661ec9874d426d74e4c23c0ca53abc8f7bfdfb9d32dc6b",
            "5559f6aec33a5b9445ec4490302af6893890f57969de00287203d8df9a511b678caee2a7d666d9fca912826216ae3c62",
            "a37f12dac1412100c966ec7c8ff347eb79566784ef86943e999d0d1aa46fc9e5b90e9b91f4d16bfc2d5b9ffd4515f1d2",
            "3cd0ce9612d19c28079702e1bc96b98cd86a5708b9000a5d61777a92d7d033557492f9ab1a4aee6719dbb14e6c3b4998",
            "480a8d49013898a5418bc8c63c41c5f1",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 13: uint32 overflow in length of digestInfo
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "129990973396b70468d380897ccbe6930a485460bfc199c7c8efeedf81c7fc6a98f47c0afc29546c92d3ac2d93d8b1c6",
            "909642757fa52de1375867a197dac0ee58c5b62f12182a5b4e703ca981ad344411e2dc3aa6c456dc69651cde35bfe136",
            "ca323753137b4a28571eccf8d1f0cc4cb4977238dc33827f1bf670d938f5b902e6389c10b564608b396feb0cdca57f5b",
            "c3ad6bbb2cd324d531b0c5538de37482a09ce103ef6399cdfb404021c836151c81adf6f852f9a96919e4e78ce76aec77",
            "a48bc5eb224a3fc404373e28f07a1488ce2fb3181075b852a87941bd11735b3cd6f5bc0b660031fbf7671d3bb4f8c9f6",
            "53b8c36e89320f7532ac0fab23dfadb0",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 24: appending 0's to digestInfo
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "0e6eb88e130cf0d79056bdcb87f016f99edd9f35519c44bb509a38cd346d996e3d9b7b21a40fc976a935f2904a6423dc",
            "0f251d8a89c4e1424d3312b1e7e0c14f057fa3a45841dcda2bfcf107c2103c0475cbb34d4c769e98b08cbd35964aefc3",
            "a8dc4178725c16ed7da6b438107da2488af8fd5cb2c15a8849a531e1a955c40cd6c147956fc3e8a15a1082e9e9a7878e",
            "fab929c50d52fd6c14cad0987f667221a0c8ab29a682de04e437b20c82e9a759291dabd22fb38e86121b71b3ab473ea0",
            "977441db6b137d01b63e328412996ccb8dc27e57c8cd6cbeb31e321160df29ea3151f34ba36846495b6e4bb766f0bcdb",
            "a00062265ad7d01847e22c06a463dfeb",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 25: prepending 0's to digestInfo
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "8083dde7cef1b018fab0e9aa58744a665c24dad0791dfa6e8fe3e95b320a94038926f6cbaaf19562fc53f3a69e0aca0d",
            "9780af9eb9267f19a081343294356fba81518fdb961574a7ef38625c201036ae954238b889c8eeb3677f7f9df07badd5",
            "f27ceb0ccbeaebedc41b977609f8b964f028454b4406e22e0034c3655ab499d01d1b6be0c19bfc9e4ee2e209dc033ba1",
            "a66b50ffececa532c2c806cd2ed2586325d5bbc57f42840d8df88636b488ea363bb7f3ec35d65a635befe9d96ce2cb8c",
            "4b7b0f90ae3eea677debde8c6b2f63a0bd6b694922ffcdbf8e54864f4a90202eff266678490e53923dc48d70e9fbb756",
            "536fe6196553c8492fb5ecbd0a5e66d1",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 27: appending null value to digestInfo
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "19ba81c3e688c41625d6714da91efb9bfc95a634409325f1cfab3dba44b807fe063740fae7604a839efce051d254af50",
            "efe044bec96280a831ae8e4e93a0d0611e0a43de6aeafeb3eebbe0d6ec74e84fdfbae3ac8cadf657fa342921274be801",
            "d05e553f589e8f48d2af38b79404d965e0a4def7c0975d6d9b5351ea82451b6bc26db3fc64729325b059f45089c90f5c",
            "8792933487d4c5317b62a02b9367a99e8d5c4148faa1781ae21200f1c39be49353d0976502ff19e08f374ee685d58f14",
            "dacf613fbb3a56ae3f1bff1afc060ba36aac11e2d038272c01c430bd463fcf55b311024cd7ce10bf59c32ba3d9943f75",
            "f8f76870bf0a8dc3e786e0718df3c01b",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 50: indefinite length
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "054582c86eb3bac23c330ebe275884ec6c740b477ff69795681bbd88d9da5369ee5d15fa2dd64910947cc4b3a7135207",
            "16ac747834058f50852233fff1465b4c582ddfa2411ee43d26abe6a26aedd5bb79384b44a45d24b1a374cc9d193c3686",
            "fcf7290569173b07b5a698ca75653eb83ce3feecc40767680f6253fbd0d7151b42c82ed7126e6a2d73cd1c6437829493",
            "2eb790f5997746af7cf87dc5292058c2ae575f5929426fefe7d78867b725fdf6cf2e40c052b69fd8104fec8c01756173",
            "7e02651aee89c11327f866875dba4cc6a6e69a5f2ab612b4e72671c8206d22c2a9d69dbf1dd29eaf06745bf2267ec2cd",
            "89552338136a8981da13b4223d79abe1",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 215: The algorithm encoded in the padding is MD5 instead of SHA-256.
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "16b5347808defc31a231c28edac36a3f1789d4c549e8f5c71e2fcf5d5304ba437b4c7c0eb7ffbd80f5c5b2277bf24412",
            "b39ee3e74c368517717c438bb88b80b12ad14f7295ecf8841947e5e7457e66d2f869c30d28e9ac2019d7e5eca6229812",
            "b649c8b6b4ccd4e17b254e7ab496aa5325525e7974be348dcd53c652e6315e670236bbbef2f501e246631b735c50e388",
            "ea3af8bb0030fb7fba9743eb70fc6687cfdb92d46a4537ce88dba96ef52744e22fb7257af1538e3ffc4e2d9ac9101d6f",
            "71bc2f5aab71ddcc73a6c635500fa0a9174d25ebcc85dcd7dd85a7d2e8d3138effd171176bbdf23296ba3df630ee4218",
            "5720ec141ceeaed1681a6ad0c156e099",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 216: The message is hashed with MD5 instead of SHA-256.
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "9492ac64c45a6ee14fa5996c865c18a0310bad275a26be5f4df7eed2f49bb3fb76b222c9f7e92d413d00fcc9cd6dbe59",
            "0a48c1250ec6807ef5d231585c202934182266f9bf931be91bafa1ea47d0d6dfbd39b5516585142cb52daee704a6c36f",
            "5a216b5e42a20b8deaa3e6d8b26e97cee7ff4cbe4b72980edf50283a48034b1b0deb36730439509424d7a5229a5dbe08",
            "005f372057b7bc6c45d7633d509d833b90be33e706b023027165e2be40a165240f28f7708cea38ee9fb87aeb8ffbe536",
            "37d6f652755f312038f6dfaf5db3b89df86a7031f4d92d1a1b1886fc9594b8e2c29135aab5e6a66ba428552559ab9cda",
            "9d915de834505297471145e0a64fed3d",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 217: The message is hashed with SHA-1 instead of SHA-256.
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "3ec58a94c9495ecec016babf77fa114d78097e484840d82c3cfe7de98d2ee21b499992bfe3a778161e781f89d20745bf",
            "d1ea6037c2e7fd67c3f95479315dda5b87fb53badf0b813f28410de6e79a11b351b1668586500917feb44aae0fc18ba6",
            "de2bdfb6444d89b9b8b67490c1f2b81e3081e5c5c7c39f4f8f9bca2ae2a9246465610a9e6a5a67162a3a40857fea59e1",
            "28f21903afa9143bff67df9679918a0f5c7288af9154f096c03a13601db5724356131051ce39037c6b870bfca5198cb9",
            "385137b7cf5383630b459cc6132b7ac611d13712f91b2911b9f8526e02a8c61acb7d184a7c6d86d6246cdc6bd13174b6",
            "969e5033bb90c4abaa907968edeec362",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 236: The message is not hashed.
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "891f1354e36c2b7faca0981c64f249f73940ae03da86f0a413a971031b00c2bed14489345225fea317d9d551cced9c6c",
            "6f6f7134cb6bdca1b0319d931a1d7a1e24a744eb98fcb0d3254660066f688531fde00822917d07deb9d78aa337bdc2ca",
            "3a4a050d8debb6c1283cb90e6991429887311f72b95bf3b18d1c5cd68f65f8ed934d9e516e2a8503613fc4dc2e786c36",
            "d77ea2d5dff75c26dced572298f27de39459c55c6bec73295f20cf1c6e876b345c6fbb2ff23adf52d9d4ece53877a2bd",
            "6e7cf3a4eae08b1b3ce8dc0468614e119ffb7547f1a765d9d9b5d9d8624ecf3b836dce490c8a36a6a60e689c0bdcbdf7",
            "74eb60fc552bc3e27fc9abeb2c905ddb",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 237: The message is not hashed.
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "a0bdd0081c1e7680839c646417b69a6fee16c94cf7746ac21ab410ef83a78a53f5b0a51afaa2e4a1ee9b44970dc3e822",
            "9712aadcd4cb2b92684e2592379b581b2aadfb3c4781f543d8b80625a07507c2ddf47937a27e05044c36c70ef091cfa1",
            "fa9f2fc552a9ee1eec07dfec597de11ca1a67ba4829a0f620828cdd424a079258dcdb39986157dd48d2ca214f10333c6",
            "c2b73593c3c72c0b22a4d374899e949313523ab9f2218a03d5f06ff0dde49e8778a076e3f9938be7179ae90b4b068b04",
            "fa507a842c7966d739def7a22ed70901d5e8c79b8df7498fb684fdfcee8c49627a38608434eabc03eed78d935d34830f",
            "c3248c90d62d743fcb1f633914f7ccb5",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 238: using PKCS#1 encryption padding: 0002ff...00<hash>
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "7553fa477296a68ef8423d82af68103581e3a1681deeb91ad5e8f167d3bbeea5de1867969a44a6501b4e447f82be2868",
            "7706e2fca1862b5dd1e0fb91b146f8e9c4a0a9f2f5ddf4da77bbacba56fa219a9eddd7dc234db9f75773218d1317ef5e",
            "4e52ce2eef80f870d39b59fa3c1bf28f67e4df9ba4e1d12d198904a0cda309b3cf2abe2d765fe366bd75652661ec8307",
            "72102aeb5adf84680457fcb56a8d271604a24090a1f301b00ed67332a721b40e873c8dd3ce9206712ecf39e475a007d5",
            "9c9cba314f7dcdd75b094da28789893da64628c8ff0d5c892b7e39d5c7655ef911d0dc39d7af59a55e5ada631b1cf3e6",
            "353e0f4a555e4558dc4b9a3c8baac281",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 239: using PKCS#1 encryption padding: 0002ff...00<message>
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "04af34eeec248962a71ff3889be80c5018cf7e6e378824a5eca2fe80584fa4aa78ba70ec3e76bd07769bbe7bad19eae8",
            "50d5635d3ef2d9eeb31255be6efda3d2dba7695b97ae34650ff78fd0fa687ef1b914688bcd48639fd2079129f6300228",
            "b5795c9eca2e1a3d2618c6213ebe0e17cc40199bcc2c7473761e08847f0b6e20d37baf3b1ec6357257d63abeb3bbc77f",
            "86805e9a43d243b7cb172ed5a3bbb2a9d0f5c107e5930d12ede27d5a66a9160791dfec3de2b13f9f37a12f19d0e78659",
            "55c29e5850a8482a4e8f54c8886fc2c05444c30d02d802de075290bc045234c1ca700891f7371f7d02e633989433c37b",
            "8e6afc2f7432c82f4b6e953b93210432",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 240: invalid PKCS#1 signature padding: 0001ff...ee00
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "4b140acb262c451b0761236b926afa2829e8a095828f7dcf196eaf7fa46fdcf7fbcaf194aa3000ae8d3dc7dacc269525",
            "02b1558a67fb692da5fcc7dbf48cbc5260e2b2a7041fdf7bf46f531d4ef48998dfcb65e182065535aaf182ae6abf6e81",
            "9e7d96ec86178137a3c14383f89438ab35f0dc7698e1811c415e163f8bac5435dddba5db55aa6b393d538d31b34332fc",
            "c34ef8e6eb059d4cc453297d6895ba480593a5536a4e553a55417295b6f6798734df67e739e54d3092de4f476cc0f65a",
            "ac6950631081df1116097a7f6a9d00a1afbe0ce6b2bd32ef22acc95219f05df9fb7e9a8b391e6277cffeda298bf09473",
            "0f5663172183dc5842056de36137ee90",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 243: PKCS#1 padding too short: 000001ff...
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "3ca3dec31913ad3cc2f3bb5b9ebd5d1e4bf137df6e5ae55fc5220c2b6ff150c8e0fdd6e4a07dd955f67e65546550c6a9",
            "fb89b7edff36dd8dec900aa6ff41e691f42000cf1e49acef9f491edd5a3bed1fccc3a36d48c0615679e6f166d3fb957d",
            "04e5a8198dc1d6d9df9605bdb827c7d29fbe40f80ad44fcc63cf9f93a7038941065e9a000450a769c4f3daedfd5c16bd",
            "79e4b9311f4e8e75a36c7a4b6044ab219f42feff6ec4c06aac0df4ea9152b47834c344c3d7c6e9fbb234d0cbc0b40721",
            "11b55bfe4187599400ac34c1a24861ffcc556c21a7e5b93160f46c0fbd0616dfe6b244dc68693081a59047e11b80438c",
            "3517031754ef72e4ea9fa3fc86ae1bfd",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 244: the signature is not reduced
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "ba0d3d34d59915be6351725300fff4617210fa767b6c48522900ce2e2c8f88b3f855bc9de7609603f2f405a81d3d6c1b",
            "8ac05a79fd278bb9c6af6dc90a6323c5d77c0562cded072bb63e9ce533d9ca497479ecf7d75e6b6a4d4a86418909b865",
            "21c5d6c7d5d634352d2ed6b15b16873f26b918e31b81e9363ad0ab373e7ac982e6aa3eccaa4cb6dbc1a807b73082dfac",
            "6a5d7b2abbb0a8d3f12f3c8aac976fe66b44350a2b7a8840f53bcd1fe76d9a0bdec6c6eacfc2081b58c3e818f2e40bb8",
            "d07b360c5fce83ece59267d39141c87807fdbee5b4ed5fc86e51111a57020211a593e4d91a6dd0ebde6317ebc12f52f4",
            "05415527e7df07ba8af42ecbefc41d7d",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 245: the signature is not reduced
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "cbaa8c11633469333a628d32e51af55ab1e1e55f0ba468446f532b1766924a05b9d0b5702493b949535330caae75d6d8",
            "74b5bd24addc6515b1fc81a6c62f6ae3cd09fdbb1fa3c609600d668e2c1b711bc8509171a99ac6284e4f27cb638a7cfc",
            "46ab9054b296c0d3edbe5f7b199f977fcc3be1065bdab6d2976453a3be3e714dbd61c56fcf0472bcda6a08a05511aa0e",
            "19896adea8b76e8c9cf397f97e470cc722557c0c02dbc7595bf9a6bbed8ef1035c4808b673b5583caa82bab3f9a6cb08",
            "e8690f2d820e724e17e1799eebce40990663d9e1404a9deed8731d808dcbe4ca5ad828a1386a8f4a4745d77777bae65c",
            "db393763d8c176151574b03f3b3b38a8",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 246: the signature is 2 bytes too long
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "51a07d0aa5f96e455671513550514a8a5b462ebef717094fa1fee82224e637f9746d3f7cafd31878d80325b6ef5a1700",
            "f65903b469429e89d6eac8845097b5ab393189db92512ed8a7711a1253facd20f79c15e8247f3d3e42e46e48c98e254a",
            "2fe9765313a03eff8f17e1a029397a1fa26a8dce26f490ed81299615d9814c22da610428e09c7d9658594266f5c021d0",
            "fceca08d945a12be82de4d1ece6b4c03145b5d3495d4ed5411eb878daf05fd7afc3e09ada0f1126422f590975a196981",
            "6f48698bcbba1b4d9cae79d460d8f9f85e7975005d9bc22c4e5ac0f7c1a45d12569a62807d3b9a02e5a530e773066f45",
            "3d1f5b4c2e9cf7820283f742b9d50000",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 247: the signature is empty
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: "",
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 248: the signature has value 0
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000000",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 249: the signature has value 1
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000001",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 255: RSASSA-PSS signature
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "5e91b5dcbf02d6f19621d41a83dc8f15ea83c0edb83765ef029b0acac2e1ec8918b1d2afe1fadf11c48d27594cb9c01f",
            "ed79d90e5d5a8085c438450111aa7d9fa39c2345b14fc3c2cb34128f86db5eb00bdf8dfe38d61f29a41fe31342e7aaef",
            "cb4b122eb5d63c2f5c263c8df8450e9428ffef974d535818d51dc03a7d60c8b2d16c999ae46d73ab40515fe601d9b89b",
            "1d09c6d60cd51639a97c1d211e097609ba5e8c319c6fbd21b34a634ec8fb8971c5aae21c70b847a4539cc10dc314ddd8",
            "a9629e8a0e51c66c0cb61fd1f7228c01c6769190abe9bac9a3897800050014358594e0fb20dbb458b12aa1346826cc9f",
            "7e9c5352b073d62853dafe77c848cb1f",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 256: RSASSA-PSS signature
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "57e8cc1dc00c07383d89a79b5c8e4f5bde2a2ba55a3c7201b3291c4d805b1b2eb36f8f326b542342da180abe508669bb",
            "6cc2dd54e327bc70c1e317ba93a0fd21e7fce22a0c597c7420d1d5602ac43d9348ba3eba561f250e301ab955b0dc33e4",
            "abde32946b9b3e86c8bf07a44646ca595960bb988fef04b2824967e9da8b0264f1da0659373935313a574b5380f0b54c",
            "e1bc0dde423bd3a54f6ae5fafa772a55c1c44eb6edffecf13e6e5e1edaf87a79e338577304141fbc44f0e9eeb286f553",
            "f879addd6e12e436fa3af51ad53a72f2679f0ed102d504ee08706fe111eaee49d880d1a0b91924b3b79968ed0f9bff44",
            "6dac199ee89b158c074927d27b864498",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 257: RSASSA-PSS signature
    Signed {
        key: 0,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "313233343030",
        signature: concat!(
            "68caf07e71ee654ffabf07d342fc4059deb4f7e5970746c423b1e8f668d5332275cc35eb61270aebd27855b1e80d59de",
            "f47fe8882867fd33c2308c91976baa0b1df952caa78db4828ab81e79949bf145cbdfd1c4987ed036f81e8442081016f2",
            "0fa4b587574884ca6f6045959ce3501ae7c02b1902ec1d241ef28dee356c0d30d28a950f1fbc683ee7d9aad26b048c13",
            "426fe3975d5638afeb5b9c1a99d162d3a5810e8b074d7a2eae2be52b577151f76e1f734b0a956ef4f22be64dc20a81ad",
            "1316e4f79dff5fc41fc08a20bc612283a88415d41595bfea66d59de7ac12e230f72244ad9905aef0ead3fa41ed70bf42",
            "18863d5f041292f2d14ce0a7271c6d36",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha256 tcId 258: small signature
    Signed {
        key: 2,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "33363730",
        signature: concat!(
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000000000000000000000000000989e7ff72e67e680bd21d5f966e4ad8a48c3592dbac",
            "c4a2f035b4ef4d17a2f25f8a9fef7e78eb99d76d68629ed02d67c43c4b7ec8c3badc32e3d0a524c326537739b0fde156",
            "723b27c23ae2b09895e470c64d700f5c",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha256 tcId 259: signature is close to n
    Signed {
        key: 3,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha256,
        message: "32353934",
        signature: concat!(
            "92bf17cdbffb42fa9957ce37826bb451708e7cdec8752b809c81a8d16fe5fe4dab6a9db6d11dbb12086645db7546642b",
            "322e8331dd7f29eff68bf40b24f80884f5152b1fda9b9f7ae2fce2721cdee0fc48f85a6e8e64f767ed9727fd2dc59796",
            "7e276a5e2e768528afdd9df4b6ddda4c174300e4da3c19a3c32299e1e7857934c14dd6203d8c2671289bc39271159715",
            "5364a59046b2b9f1905fe717ca7efebb4c1969b804118effa240b8bf4bb1a6d0616fd5be2f081dc9ef741a9a4ae72744",
            "18b791432de470c4556463108388e8e8ed5dcebf3558e4650c2ac97c86fa682176f09b5dd8cfbf15d19c3fe4f961f460",
            "7c12cb3dfad9b6a0e59c92faa1fc8622",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha384 tcId 1
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "",
        signature: concat!(
            "c5b6f5fd8ea320880e9e27b0026b1d63bcd1152c72855853294b7683a759dee042be8bb0c350b0c31aea76e1ba2c6d79",
            "920c3e21b6e97b6cf46fabf92a701a7555540dd7c325e7c657fd9a079bc5a58923d2ccaef51014acd6fc6e5296960362",
            "a94688f2cb2675d5062c5101c3875399b95143511e6ea156ebbdd32c9ef8b061dc66e2c912bf2ae37e3ddcfd5f32a724",
            "12db8ba7a1ce3b44ea4c6e2a858b3f3cb198cf41914e4970b03edb1bf81f8abea6371b469d2e80883d7760c0707dac80",
            "8fb55e588b285153b8ee5c32ffe90197991a567499d5ed62a6b810581901cf8abf086ddf84c10b03ad6845c977ec72d0",
            "2028308cbd19daea2668865f00a23ab5",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha384 tcId 2
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "0000000000000000000000000000000000000000",
        signature: concat!(
            "0e8742af2a1d82e99038a99a09bc182e21317b690004fcf8fac5a4b39c6c4c6f32ee0395a42b8aee31a7af7cc0b02050",
            "87b4cbe18e791c1d5454faa5dc220d3b21e44822d39beefa5e90654fae46205631c4691d3e78221f48edc14e342ad42d",
            "beccfede07420b9352af9e0a009c49cac2b4564732d94495457dcbd2f67fb60fd77080631cf38b784a3373b66cc2d1ae",
            "971a7422562c2df5f2476983263f6559a8fed69c2c76806f8553b5f1f2239677f1a4a3f5f55a00f8391174fabd285250",
            "3c9dc130ba219d145709a4f045bf62b2278d1c9c5c2e7a81f47769b2a11b18bb8648a32eb984ff7aeed9c0ee1023886e",
            "6a402812ae6552b03419b4da25cbf3bb",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha384 tcId 3
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "54657374",
        signature: concat!(
            "943aaab06755ab012b4e062210ac3e2c1a455ca30f1c65beee0f7d54384e4e0d4e390208332690fef5ba0cfceffbfe28",
            "e6b05a1ecd8bca3a50f9542f17c39d28195a50203c7885195c7e84da26436bc9fe7fa98a5070e0a1b6f51d8ac7d2734f",
            "db5e0b32da0df6c6c98311bc4d458b4e970412c67732effe67e083123bfc69ed164090be3d41a37bde52119da16a4fc7",
            "fba5d8d3ab905bca7b1bccf4699a8abea19d0ba0659fb6c94b4ec6d06fd086958f443a74a783b7440f6060f01cb9dee8",
            "9f32c2f6fee61e3d61548fb6b3a0f6b649cd8bd5d5a5bbc016f4c737889c79d45c41b5406129066e259dfa06fa2ec05c",
            "f9330dec66ed4cf89b80b0f5dcd22c4f",
        ),
        valid: true,
    },
    // rsa_signature_2048_sha384 tcId 8: Missing NULL in the ASN encoding (acceptable)
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "127eca0852f26d216ffd2779159e3e3b742a830e3d4f29e9aebf4d8bbd45eda195002aac8ae5d10cebbf849b026caa37",
            "e988a7d5c6e3c0bf4f6da974b31a8139a85cbe62e0aed71b9c50a5e3bbfee50cc465d9a5173a33cc2952893e89815b3d",
            "68a2269c78dd91d3b8a9d9fb74bed451481267b797b28460358adaa90b82304a6182a5d79e113808adf31100d0bd9436",
            "08a3a58c2561468aa379127cf8891ba61c2de46e66a9e4d86da3c007cebbc2ca0b8bb66f29b2205a3a45ca7303c0db32",
            "efc1e0e254e0735953a91f4927901cd78ab0ed2d047c822dafd5bdaf34cbbcc227e7711267785b68c2f9ba47ba108ff7",
            "633d6de61d453acf48fad092b28cb70e",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 9: length of digestInfo uses long form encoding
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "3c1d887865eccd6eb7d794756f93819c8126fb018d483b6cea67e10364d2455505e228c95106d493538c60d1203ca317",
            "aef7926e09e088a39e198915fcaaf316346db4ce62908464838efb7bca14041ce4477fd55422b94396dd79883f9024d4",
            "6b8f9838ca7b5851e2d935329365c917ca03e1c44443a9602ae1cfb95ef89d9c7315f7e0b287a39d8133243c75ec0303",
            "339d88e937504b118ecedef756f746c6a8b244d86ad9e02d02b24ee5e616455deea86beb334af9e294289cee20a7a135",
            "448739dcd48400da80f15e060c312d4b981d63dba827ddb2751a89bc421ca600dbd5cc8915a1da43baa34d09e668d2cf",
            "5847cd55b705d5e7fb7d355c42c88d4a",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 10: length of digestInfo contains a leading 0
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "4b09bdf2e03a21c695d457aaff214b4736034dca0fb9cf76763d623d16f49f2735fe831f9990f9b84171ebc39f5d5331",
            "30a9b8b04adf332078b48a7aef60355683bafff862da9e30852e1e3a323bc09838679b687a6615df4b9a71dce533aec6",
            "93345c1ceefdba7246eeb49b64848359b060fd08be04d4446241573d3445abd6bfdea24d490a14690e50920948998cff",
            "f43ba080dc20691841a739f6f134285eeb6c87f4e1b670f2556b83b99ff76d873033fcc3953cdc9857a7352d3766217d",
            "987b03fa8fe6f90a4b7cf8bd55ab44d800a0c245ab25e91b54c0dcde0b3adf40e3f2bc8776f501fd419713a5445ddc0c",
            "d0e9c414ff30f8987071857050a12837",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 11: length of digestInfo uses 66 instead of 65
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "8f9c83a3a017383a5cab106589fe076c15802729be880120b956dd69d36b822022f58f6486cbc9009fceadb83b92883b",
            "281e3bd998115e522a1a3199b5773845aeb54331bed863baca87d6de45f387629bf6f328e8f3b0698fe2e96e4faa95d6",
            "1d7afe105c15f6c3d11ab561bdefdeca453f87e75945ab1746fcc559fedad0be2a494b7b9b9c0089e131f86eb6a0a422",
            "da225390ada5559bc64d1990f94ffbe77d00aa19cf1a1676a2362596b32187229180e5e8944173606f54a627ae4457e7",
            "48c481c3cbfa7416f381157684eabf87490ea96a8a032b1c0c316f99eb18b9c30192094fc8606bb86bf5445c10fc5e90",
            "25737fd52b779a008ae60e504b92c3c2",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 12: length of digestInfo uses 64 instead of 65
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "3adba4b8e5c7ab81ff38544b299ee14cdbdc7d44aa4592fd32295a0e20ebf23d20cde4d26e752e3fc02a67bbd3b7fe92",
            "7d2388d27f8d9d399ebdbceca97df4b5f1a4d5cc27fa5af84a8e39a32511f36707e8b23b6e38cec3526a15e557719aba",
            "13237620222b205992907f1e0b7a52cefcdd63d7f9d951ba528e707d179be671728708c1730096743494fb0bfe319fea",
            "4b8f02595c70dd831690c3e692c7b4f18f77e20e063d9d634b966cf14f4d110af8d7db642ad1f952c498d78f27838b84",
            "bfe0a9f89fea32cc243ac65e0cef7be743330a19c51a13a747e81d341d17a9204d167cb4006210cd8c7d6cb43d347cf8",
            "0351041f98efe1379cfba9654d4a3e54",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 13: uint32 overflow in length of digestInfo
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "28a0905a6461f258c617cbd3cfa963ab3b137fc270296a7b5541c0e01aaa856a348383617dc987011ea42b58e19c4926",
            "8b1f527ca54acce5e928ff5f122d0366f2e6f656765a73aa7ded1f2d0053015fc6e2d68155c6cd8819e7a6e51c485fc0",
            "a620f1c2c2973b21ad463603dee7954fb8fe83ad4ec7d4d860309d498e8d8c3f429df3defa7ec5ded39fee1d5a9aa75a",
            "e8ec9dd4b66e52f711e2bed712c43b5fd06e0fdbfbcfac5878d989102dae62307dabd0214f184fe768583e06311d8e8b",
            "30738703e11d52919fc72625e418749043df757d01b405cbb01eb2458c09d21b2c472015aec4fba7f88146cd72a2d0a3",
            "d80ae1adcb5c29416f538ead8249fb87",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 24: appending 0's to digestInfo
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "1d37a4d8669859074eb9ab3a3a9040745e78fd131d024f80d2e4fc2ee894a4be034ce39a3ad6999b4e980a7fc34dbacb",
            "d8b1ad980dcf2b7286aff77fc420d875156adaba3929fcf316b7957d18b99eaa1427ce7b5c31b59430f253ceaaa806cc",
            "e501bbf6ead832eec64dd97c13313fda9815a77335d394d7474714b7365e1020e1534a3468b6d611bbb67046c265f96d",
            "57cfed5bd4cb4302462474986352063a6437fd9581ee000f936cd0a706e0c9de243ee2bcbbbb033ea3cbf5a54613a741",
            "d0977d4e81d6faaf4342e8591c61b218856e631377b1cec9b3e7dbce72a812ba55294f32ff65ffad2b0407643ed6eca2",
            "8fdc2c4e6da9bc5d4793bafebc5b666c",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 25: prepending 0's to digestInfo
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "56888249daacbc6a72ae53fc99d3fc1dafb2d011ea1132aa60078556bcde81c31d1f3af3c5f500280c910547453f6486",
            "bd11c1a4b5ca0504e6bfec394070eb4c2cef1c847ab3ca3c9f79f3861ee1f54519e9b25a3512ce3d545a418785e98b86",
            "10ff0611b8dca271ebff0ad91010d4d34edb2aa824d6703d0701159845b30f369a8097d9fb0f904870573c87dc5e84a6",
            "b575c751565852c3d95d3b6caf751bad936829e02a19ec359070b3caa82004af31eb7f7ab10ab99b2c6207ed6fafe5dc",
            "790809bdb40ef02239e70c5881e2a0827ac5c2064a6e0ef1b794e2a252ffbb6ad9edbdc87254dab94509f4c0e7690099",
            "f206ba530ff6bb8206b7a7462e633ec0",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 27: appending null value to digestInfo
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "6c5d69cbf6b8b72811a52d3d81e8727106cbe69527f19819c183a5988bf054cdf4093f8f09ba3494bfdb014b835026a8",
            "6fbe5334699ac38d92595766e0007e94a51b2bbcdeca8f4ba0b07fc336b9e67c55ed9660d764ea90cdda765640d1ad7a",
            "267859f617b17f813edbf29e78f3eb1cecab99032c76f465fc72333066c1ca265a36f142f956702739fd5b4c5ef27057",
            "b6d0ed624282a3690dde409160235834f6ff0f71e17728e74cea66ce41fa60cf990f46444947849f20530ccf6daaa0f5",
            "0304453b59860133994d8bd835e76deef7743ffeaa61775c0cbe462dfc533ebaed072c99d116f55f473fcfe34506f470",
            "0f512ccf29b582b6c71809ced31349eb",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 50: indefinite length
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "5407f8d7fdbad61526ee472638d55f324f991314cbbcbc9050ad1421c8c86aaa40e597ad11fc8e70af0a62a8218bacfc",
            "e4818929184fd16dbf9023425fdba9c3c3ee85f46a59b2b7c7757b4fc565519c091b81f3c79ba113c6d76faabf28bef3",
            "216cfab8d1187c6fb097acae283119aa57c35fc3d771db3482e52e6c58fda3475082a414d8d332808e089f1ec5aa516e",
            "e80795c9ea2235341543f802687394afe89f34467d3cd1dc14204c293734beca19fb4008d1d44983ce039752a0625687",
            "fde6d68c30a94d12e2ff2f7b26261044cd1c2a3b5d5fd3bdf53dc2a0ff2377a9d3122a9434713e18303844fb5dd7989c",
            "e034c0e2ba69cb758b371fb4404c0e42",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 216: The algorithm encoded in the padding is MD5 instead of SHA-384.
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "6f3ddf150253e805519b99c3e41ebafbcc81d39b328ba9dd388107ef1e7136c6242cccf61d3ecc213345fd8b216c3cbc",
            "1ae77cd8747d75c60cc648622d25a35538558296f3ad3df183ef41c3c80c4d5659186f9a34830ca2b4db950051a99b7d",
            "23018ae6492ed396eb85b665456b482e81b3f60ff565b3b01f51268c0b4eb8c455627e618ee559a74678d0338cb25411",
            "fa0f1123fa9ab38f666068c092c168b33a971664a6ed4359c1e1e2d8c777217d510fca6367cc06b8677e02bb6574a218",
            "ee48aeacea51405531d81758df68d2eb7ab640fdced07029437a611c1a05ee3d2defe2bc2d35e06226c16141fdba4810",
            "b14733e8c7aca430bca49257f86c9f54",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 217: The message is hashed with MD5 instead of SHA-384.
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "ad4148c33d3e46dbe71be2268485d23c763e5943aad735c421100db1311e0836234f1f19619a17aaa1122ff94769e5f7",
            "e93453c183d97f4f3e5ea35dc180061ced95bf6b9818d427886ff1c1743ba6c73d61b967f99d54b566e8f56bf5437184",
            "a15d62549c0cdde5dc903c200027299049deab8fe68510ced79915f3ecce5da54571f2ffc2d24ce44c679394cc0810b7",
            "858fbabf75416c6495460b9fe331cdd0bf007ca138c78589664350d18e58e3460d015cb2202cb4f2f342ea1ca81b534e",
            "0084a94918a62e058d2d195285c34b269be0705338ef98696ad53d4751efefb6937c99da703cbd2c097428a0e2d0c9cc",
            "5d1cb897aa817fde9af8b72295ad0625",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 218: The message is hashed with SHA-1 instead of SHA-384.
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "a0c87a80a092bff005fcd88ac0ecc25ec92ecfda79e6562b3a76d484ff4ea8bb36a842f214448fe5c8b72dc5190e1d60",
            "9cb1ae1a951599d55d52ecd8e05a5cd05bc4b5c0af4a521f0955e6b7b2b83a86c4e48f65921eb7568f5198ec25bcec50",
            "954b1ab5437b2738d8486641cdadb606d418100d99e0f06b65ce24720eee65cf4776197b718a8da721692f2fb6114ba2",
            "fca8080005bc9848ea0cfc3ad18648abd013fdc67edaf941933697993e377f9493affac7204e0515d8ad1511df09f43d",
            "239c2036fa626ef7c15a44b6c693ea86c2b71e28d3dec6abe30bd8bc40fa641c81a6d60447b18544cab2cb7eb154097c",
            "b0113e33b91cfe94560bb0ef03baeca4",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 236: The message is not hashed.
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "4a2bd5ed1e053d5421808f7d2636779c7c1e6e1d94c47ae2520332113333f0c3f229554db384561cc4be4615d2f9b36d",
            "7a1cfebb85333c0a070a8379293d5e46af0d5c34d71b4cecfee2a190a9bad3baac34aaa8881d048cd2e9b8a74c67a5be",
            "02fc27368e5417b4fb6d928254d645bdc95577fb1ba79bc169a9e24466427db64406a98a8589e3e164a5889d205ab861",
            "acd9ea5551cdc06515813e4455d202b08b829463dda47a55729961dfd2130ee03c4ca92a8579b30478c2b479646c242a",
            "7e9ff0547c7e774a29469eaa49157d53425e0afe0dca68c88cc71aad8a8a00bbfe8f39c36fa3ecc168f605d7333626b0",
            "afeaa7465d78862d4d44ad64a4f7a0cb",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 237: The message is not hashed.
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "5e47e74f1eaa0c542173139c91fc3684c52a3e0624ebffab2ed2bc007a3c7fea826b4400a9145c7893573d73340789f3",
            "2c3f6770e1b646e814846690a941846578afd0455e9f016631475149bab5a150469acadc1d0486da5fd766a75f2b6be6",
            "e7ee56bd350913acdc08e06806a3db60ecb9c1caf58db36b92f13b3ebad4c67f7be7f16156520691dcc37b10c9c3d021",
            "5f3e2c0558cfb8d4944e936816d38ea6e3829b736b68cc6156e86f505236f366b5928572826be1bf0b42885f1ea822eb",
            "cf79b7008d14b23a1f76a2730848c077fddc5b8982ceee4768ba7733864a4cc0525640f1fda07c6cfd92c7f32715a6ed",
            "bfc4366e2b62673fea9116a18e600458",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 238: using PKCS#1 encryption padding: 0002ff...00<hash>
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "c1d45424fc88ebc3de2cb0f6fef91042822f857835b014e6362b986496d1d0dbf3ef50d71ee2dff5567027dd00fad1e8",
            "26216bb34c95954ba3a9ee3fe646f9f690484c2586b96946efff54d6591024d251cfed885d6e8d36baa14757d7621e75",
            "ad521adea55a217ba7e6ea0a8294651d688ed395920975d52f607d542126db2283f00d9ebf48e395bb83901350843cd7",
            "812072b67472d16cbdc2cef414ed57e33bc725d53c5d78bb3282116bd3ee672842191e9a5794d78d4f2bb9cf600d6ef8",
            "f3d538881c9efb80c7f4318f62c091b0a3d13f485923bd0561bacfd7e08f75c26a60c8116b37524f4e4b40cf488035a7",
            "96bd19d3ae5cba8bcee923e021a78183",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 239: using PKCS#1 encryption padding: 0002ff...00<message>
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "20835e06ad227e3e7868ba812b0361062e5e7204e2a0febf12eb0efcc5cec87328a0c0c39539c177f3f81e50f8f731c6",
            "651c03d865cb1ae667c2083132841ea3bd9749a54fed4a9d04b9f4a36ecc11c31202b79f5c7e2bbe0499eadbbc7781e2",
            "2c6b182d5eedca6591af8e4a7665883666e30a927959ce67a149a7d03c7a863c16eaa980e7ffacf844daf83b5958c50c",
            "502d742e638f97067be25eb0c0c1f26ae9da1e65924bbc3a963dfcaae959300bae2240881d9f528d14a9f025a7feeadd",
            "e1301096479d8ef77bf722dda463ff63dbdb4d7e5fefb4a0428544e2a8e9b1622b9971f71671cf32b0c066a26372c462",
            "94a66796d80a498282f6da546ab095e6",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 240: invalid PKCS#1 signature padding: 0001ff...ee00
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "b386c91fe71bfe594a2de2b2a0db0eb097178076afca8fec5913337edee509eb6b470eab1e4553b3b346d85c8f2fb31b",
            "6afc301d4a545cd3fa2b7c4157d501207518728819579b51d15d59318e8eeac0b903cf3e770660dd7350336ea6431057",
            "ff68e47c9cd471d616f25043d099c8a1aa11a9588e5b9275e3b1b93c71746307c277b74dc429d9ca2ec87145636778a9",
            "5707296d980cd8c430e5cf1faea6b62a66b2362c9aa74d6391ba7bfca88aac9747cb4b29df1ea6bb22e5cff500c746e2",
            "6a95ba0b442b468d1663bbcbd9d0162aabe84c02d002e760e77f766938880776e903ab5e09844829296515d89bc68f8c",
            "3ccc748c35dd285676c13877f44f2ece",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 243: PKCS#1 padding too short: 000001ff...
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "bbde1e1373cb938add41e6ceeee683908f3c575c6a15e38481ce6e83a5d95fa3d2a4b0b6e95e1abf165cdfd5ba308497",
            "640f58cc4642298100e9ff639951446951e67aec55ab8e7b9f05abd8870ed3bba86ab875e03d935803d13236fd668870",
            "69a72d14375a4f17e9fc274cbeedfdfa7c8b77c0b62fc570dc5bd30dd6f9f23f309ca58e004495472f2c4e5095202c47",
            "f24ee8a10474144e1d101ae173c387dc92647a93618d779ff040ae424d75b22262146f457e704240cdad3bff67d086d8",
            "2b4dba7f8308e1e392691065b28be33e52dcc20787997817104d2d23bb67469d21d5e3cb84c035a1d75e6b699cfe363d",
            "b10d52b9c0b4c82573cb1de5a5cd6cfe",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 244: the signature is not reduced
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "35c96d10164da4cc67c396efe2d53d00f7bf8768edbf77d3164c19b6b71e74dde8e7b1c2419f2f2cea13ba9018fb5036",
            "49f74f9d764822e85d61b2f2393f52563f527efdf7e8899704eb87caae7d049867dbaa771d6e85288026b359792d69c8",
            "054cf23df9a622d50154b18b0aceecfc70ad759af7661e10b7aa7eb3736629c79b3abaf626a3bcf881679ee2d155259c",
            "2bdbf9f9d3c8c298419b2026d7692e76f43caad926c98fe3eca5dcd298558527a870fec81ce89390d9f14ccc12b639de",
            "8d5fc1241455c26e9e35b289b1d9806b487f5472990c80ec2fe230410adb910d74117e329b79e2675e7c9ec08bdcc89d",
            "afd20bb6dc12e0170ba1a922fd6aec66",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 245: the signature is not reduced
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "0f1ccf5adadfab5ac12f1fb2ff14b0016170187075320b5887a723aa75625628eb8a90c44e72f589dcffe006880f56a6",
            "8e58847f17dfb820fc6fd65f0746052c4545fccc017f66636fe827b01f58ef6bffce2026b11ce448db982c561bc97763",
            "7d42bade3e0d532643dac706b5ae2bea2ddd1038a9ab59dc405fe8ba733168a3d8feda63fe7b2f5b17b685dec3f33fe4",
            "374cee723d7ca1ce49cab5337220aa43803de29f9929005b63e1df89971d533844e22cec5bf44275390ec7174afdd639",
            "0deadbf5a3457d03d404f14bd0aaf62454eec5e4bcd2a27f6766b7826cfe2159e25f0f8ddd811a160e6b85e4f1ddc65d",
            "88eb940439261d2c464378494f354fe7",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 246: the signature is 2 bytes too long
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "fa5ca76bfe0492ec57e0a3bfff7272dc8d1e25ad1fb338aa050f02c104e63133d6b5b7c4985ebbae9ac036a5b9c03074",
            "d60aec8e25baf392a0c430ff05b88e948805d3dd74511d8885250a7b574215ada015c559076686e253ccc96c0815b129",
            "1ee787cc3363b4f77d930eb998d7c582b24cea9ce21de9722791989863a27ebc80a00de5bd2f9228775e5a4ceb054d58",
            "c9be36a054336971a13642dd9510dd696aa268db3aab2299d5d88f8e562434d1427094d3df8e72d1ef69b4ed34d12bac",
            "375223b2a25cf227f735f816e85e17239304769a6082154cd15899fc1eaefb69b748a3e5ed24d38372597de3e4e2a27b",
            "951d6ac7db182d6809d8ff511b7f0000",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 247: the signature is empty
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: "",
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 248: the signature has value 0
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000000",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 249: the signature has value 1
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "00000000000000000000000000000001",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 255: RSASSA-PSS signature
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "69a1af712699465ff84ed85dbb35323df339f7627310b2b3cf2b8b9fd4fa5cb0f536680d7bf905347a642c1960c3e174",
            "95770bf939b7b3d426ed2209b5e47a6029af076a8e95f9a7fc959041d2e221d433f3836e37b6075a8388a2a6aed17855",
            "28cc79348d4dead276988f7f49d827c0ebbbfe7aae9d946f16c7a3598da587710a8d9fc72ca537534959c76a35c91ea9",
            "0989dd0fce6bbb0d0f8c439188e51e0c82debfab4ac1dd7df3c3e48627039a9d3829a7f08432da36b6ca6d9ba0f9a15f",
            "6a61afa09c1ad305c3182e0a88e128192d8d064af7037950574cfd21b1ddb5f562ceecefed4e62c6d12f82135aab2c0a",
            "6dba9a181945f56943b4a81faa42fff0",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 256: RSASSA-PSS signature
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "8c8001352b612c2a8ce94e15aabcf7e077a4135a6cb9f128870ce3f7ed11b74df002a93e9c7929b504f9c33d6bb1c819",
            "3dfaab4a808057380c3a142cdad876290bd68472ab37133d50d3805b6037c855d145d75151c42b6fe5121ccb44c7a624",
            "e897b298694566698f49289ae0ea09795450ab9d17dd30170b27fa65d54ca4a07835b3d772dc27ca21e8049dc5751522",
            "530169aed63009013091fa7621583d6487029c45eaffcf0c9e7e9fea1cee27da0f623b3e4cb8f73db62ef1a818244a4d",
            "00165e4328cb2b1af117eb8daa5cd808fe06e6e2058b7db69569e7db51b072381fa6acb7683e4ad9164b2e29bb3c72e9",
            "9e0f585787a77c69f8a58084eec664e9",
        ),
        valid: false,
    },
    // rsa_signature_2048_sha384 tcId 257: RSASSA-PSS signature
    Signed {
        key: 1,
        scheme: Scheme::Pkcs1,
        hash: SignatureHash::Sha384,
        message: "313233343030",
        signature: concat!(
            "5bec85b7d892bd8bf5452d477c53eab4c930828493ee9092e4abf42f905580413a6ad458f82e78a839a47016b2c61318",
            "99abffa563f54d49b07c3f56ba5e4975d216be7a591c6466e472ae46edf2a15c72b649f7089f4f1147cdfbdd1334b073",
            "03320a95c6bf8426cb9e6452d3f8695b4e376058db6805a7ad304462ede8d89543a5360749e83ff7cdaa6379941d28a4",
            "4a60bc36353cf8ed7cf1e3db091d136372d489602ebb1c4a41a6a15663a809e2fd3905a6e62f49a4df64594e0b13737d",
            "e6c7e38bc16b349c9a71fa9d8c519b6aed9cbad2984e13a0d75a6d24854823e6c8d64d891cbd64cfbbbab9157f4a015b",
            "cf9b6bd1465e5badfc462e51fdaaf698",
        ),
        valid: false,
    },
];

#[test]
fn signatures_wycheproof() {
    for case in &WYCHEPROOF_SIGNATURES {
        let (modulus, exponent) = WYCHEPROOF_KEYS[case.key];
        let key = PublicKey::new(number(modulus), number(exponent)).unwrap();
        let message = from_hex(case.message);
        let signature = from_hex(case.signature);
        let verdict = match case.scheme {
            Scheme::Pss => verify_pss(&key, case.hash, &message, &signature),
            Scheme::Pkcs1 => verify_pkcs1v15(&key, case.hash, &message, &signature),
        };
        assert_eq!(verdict.is_ok(), case.valid);
    }
}

#[test]
fn signatures_need_the_right_scheme_and_hash() {
    let case = &WYCHEPROOF_SIGNATURES[0];
    let (modulus, exponent) = WYCHEPROOF_KEYS[case.key];
    let key = PublicKey::new(number(modulus), number(exponent)).unwrap();
    let message = from_hex(case.message);
    let signature = from_hex(case.signature);
    assert!(verify_pss(&key, SignatureHash::Sha256, &message, &signature).is_ok());
    assert!(verify_pss(&key, SignatureHash::Sha384, &message, &signature).is_err());
    assert!(verify_pkcs1v15(&key, SignatureHash::Sha256, &message, &signature).is_err());
    assert!(verify_pss(&key, SignatureHash::Sha256, b"another message", &signature).is_err());
    for length in [0, 1, signature.len() - 1] {
        assert!(verify_pss(&key, SignatureHash::Sha256, &message, &signature[..length]).is_err());
    }
}

#[test]
fn base64_round_trips() {
    // RFC 4648, section 10.
    for (plain, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
        assert_eq!(encode_base64(plain.as_bytes()), encoded);
        assert_eq!(decode_base64(encoded).unwrap(), plain.as_bytes().to_vec());
    }
    let all: Vec<u8> = (0..=255u8).collect();
    assert_eq!(decode_base64(&encode_base64(&all)).unwrap(), all);
}
