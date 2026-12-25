#!/bin/sh
# Builds the test harnesses of the crates that handle secrets, and lists for each function that touches a secret the
# conditional jumps, calls and indexed accesses that a reader has to check (tools/branches.py).
#
#   tools/constant-time.sh > /tmp/listing.txt
#   diff tools/constant-time.txt /tmp/listing.txt
#
# tools/constant-time.txt is the listing that was last read and found to branch and index only on public values;
# a difference after a compiler change or an edit is what has to be read again. tools/README.md says more.
set -eu
cd "$(dirname "$0")/.."
bazel build //kera-sha:kera_sha_test //kera-aead:kera_aead_test //kera-ecc:kera_ecc_test //kera-tls:kera_tls_test \
    //third_party/rustcrypto-sha2:rustcrypto_sha2_test >&2
bin=$(bazel info bazel-bin 2>/dev/null)
list() {
    python3 tools/branches.py "$@"
    echo
}

# SHA-1, SHA-2, HMAC and HKDF: the compression functions, the block buffers and padding, and what HMAC and HKDF do
# around them.
list "$bin/kera-sha/kera_sha_test_harness" \
    '^kera_sha::(sha1|sha256)::impl-Compress-for-State::compress$' \
    '^kera_sha::sha512::impl-Core::(compress|update|finish)$' \
    '^kera_sha::(blocks|sha512)::word_at$' \
    '^kera_sha::blocks::impl-Blocks::(update|finish)$' \
    '^kera_sha::(sha1|sha256|sha512)::impl-Sha(1|256|384|512)::(new|update|finish)$' \
    '^kera_sha::(sha1|sha256|sha384|sha512)$' \
    '^kera_sha::hmac::' \
    '^kera_sha::hkdf::' \
    '^kera_wipe::wipe'

# The AEADs: AES and GHASH, ChaCha20 and Poly1305, and the tag comparison.
list "$bin/kera-aead/kera_aead_test_harness" \
    '^kera_aead::(aes|bitsliced|gcm|chacha20|poly1305|chacha20poly1305)::' \
    '^kera_aead::equal_in_constant_time$'

# X25519 and ECDH on P-256; ECDSA signing on P-256, with its nonces, its private key, the DER readers that copy the
# scalar out of a key, the conversions between bytes and limbs that the scalars pass through, and the HMAC and SHA-256
# of the nonces, as this harness links them; ECDSA verification works on public values and is left out. The drops that
# wipe the nonces' state, a key and a scalar read from DER are inlined into their callers, as calls to
# `kera_wipe::wipe`.
list "$bin/kera-ecc/kera_ecc_test_harness" \
    '^kera_ecc::(field25519|x25519)::' \
    '^kera_ecc::p256_ecdh::' \
    '^kera_ecc::montgomery::(from_be_bytes|from_be_slice|to_be_bytes|write_be)$' \
    '^kera_ecc::p256_sign::(sign|invert_n|hmac)$' \
    '^kera_ecc::p256_sign::impl-Nonces::' \
    '^kera_ecc::p256_sign::impl-P256PrivateKey::' \
    '^kera_ecc::p256_sign::impl-fmt-Debug-for-P256PrivateKey::fmt$' \
    '^kera_ecc::der::(parse_pkcs8|parse_sec1|parse_ec_private_key|element|optional|bit_string_point)$' \
    '^kera_sha::hmac::impl-HmacSha256::' \
    '^kera_sha::(blocks|sha256)::' \
    '^kera_sha::sha256$' \
    '^kera_wipe::wipe'

# TLS: the key schedule and the record protection; drawing the scalars, and the handshake, which holds them and the
# schedule; the key exchange, the new key share after a HelloRetryRequest, and Finished both ways, with the comparison
# of the server's; KeyUpdate; the drops that wipe a connection's secrets and IVs; and the forms of HKDF and of
# ChaCha20-Poly1305's key that this harness links. The client's are of its state machine (#206), which knows no stream, so
# each shows once; a drop that is inlined into its caller shows there, as calls to `kera_wipe::wipe`.
# The server (#38): its scalars, its key exchange and schedule, CertificateVerify, which signs with the configuration's
# key, the client's Finished, KeyUpdate both ways, the configuration's reading and check of the key, the wipe of the
# key's DER, and the connection's drop, where the drops of the scalars, the secrets and, through the `Arc`, the
# configuration's key are inlined; `alpn_protocols`, whose error drops the configuration and so wipes the key; and
# pki-types' base64 decoder, which has two copies under one name: the longer, whose one index is the position in the
# text, decodes the key's PEM, and the shorter, which also indexes a table by the character, is `decode_public`, for
# certificates.
list "$bin/kera-tls/kera_tls_test_harness" \
    '^kera_tls::schedule::' \
    '^kera_tls::cipher::impl-Protection::' \
    '^kera_tls::handshake::impl-ClientSecrets::generate$' \
    '^kera_tls::handshake::impl-Client::(begin|message|read_server_hello|keys)$' \
    '^kera_tls::handshake::impl-Client::(shared_secret|key_exchange|retry)$' \
    '^kera_tls::handshake::impl-Client::(read_server_finished|send_client_finished)$' \
    '^kera_tls::client::impl-ClientConnection::(new|with_secrets|fail|close|handshake_message)$' \
    '^kera_tls::client::impl-ClientConnection::(post_handshake|send_key_update|key_update)$' \
    '^kera_tls::(handshake::(Client|ClientSecrets|Keys|Established)|schedule::Schedule|cipher::Protection)::impl-Drop::drop$' \
    '^kera_tls::(record::RecordLayer|client::ClientConnection|stream::TlsStream|server::ServerConnection)::impl-Drop::drop$' \
    '^kera_tls::server::impl-ServerSecrets::generate$' \
    '^kera_tls::server::impl-ServerConnection::(new|with_secrets|key_exchange|answer|certificate_verify)$' \
    '^kera_tls::server::impl-ServerConnection::(client_finished|post_handshake|send_key_update)$' \
    '^kera_tls::server_config::impl-ServerConfig::(new|from_pem|alpn_protocols)$' \
    '^pki_types::base64::decode$' \
    '^pki_types::impl-zeroize-Zeroize-for-PrivateKeyDer-static::zeroize$' \
    '^kera_aead::equal_in_constant_time$' \
    '^kera_aead::chacha20poly1305::impl-ChaCha20Poly1305::from_slice$' \
    '^kera_sha::hkdf::'

# RustCrypto's sha2, its portable backend as ported for #24 (notes/decisions/crypto.md, "Porting RustCrypto and rustls"), and
# the hashers around it.
list "$bin/third_party/rustcrypto-sha2/rustcrypto_sha2_test_harness" \
    '^rustcrypto_sha2::sha(256|512)::soft::' \
    '^rustcrypto_sha2::sha(256|512)::compress$' \
    '^rustcrypto_sha2::(compress256|compress512)$' \
    '^rustcrypto_sha2::impl-Sha(256|384|512)::'
