// The vectors that `kera-sha` passes, from FIPS 180-4's examples, and agreement with `kera-sha` at every length that
// crosses a block's padding.

use crate::*;
use kera_sha::to_hex;

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finish()
}

fn sha384(data: &[u8]) -> [u8; 48] {
    let mut hasher = Sha384::new();
    hasher.update(data);
    hasher.finish()
}

fn sha512(data: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(data);
    hasher.finish()
}

const ABC_448: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
const ABC_896: &[u8] = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";

#[test]
fn sha256_of_known_inputs() {
    assert_eq!(to_hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(to_hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(to_hex(&sha256(ABC_448)), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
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
fn sha512_and_sha384_of_known_inputs() {
    assert_eq!(
        to_hex(&sha512(b"abc")),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        to_hex(&sha512(ABC_896)),
        "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909"
    );
    assert_eq!(
        to_hex(&sha384(b"")),
        "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
    );
    assert_eq!(
        to_hex(&sha384(ABC_448)),
        "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b"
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
fn agrees_with_kera_sha_at_every_length_and_split() {
    let data: Vec<u8> = (0..400u32).map(|i| (i.wrapping_mul(131) % 251) as u8).collect();
    for length in 0..300 {
        let input = &data[..length];
        assert_eq!(sha256(input), kera_sha::sha256(input));
        assert_eq!(sha384(input), kera_sha::sha384(input));
        assert_eq!(sha512(input).to_vec(), kera_sha::sha512(input).to_vec());
        let mut pieces = Sha256::new();
        for piece in input.chunks(1 + length % 70) {
            pieces.update(piece);
        }
        assert_eq!(pieces.finish(), kera_sha::sha256(input));
    }
}
