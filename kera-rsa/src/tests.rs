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
