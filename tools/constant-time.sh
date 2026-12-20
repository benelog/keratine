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

# X25519 and ECDH on P-256; ECDSA verification works on public values and is left out.
list "$bin/kera-ecc/kera_ecc_test_harness" \
    '^kera_ecc::(field25519|x25519)::' \
    '^kera_ecc::p256_ecdh::'

# TLS: the key schedule and the record protection; drawing the scalars, and the handshake, which holds them and the
# schedule; the key exchange, the new key share after a HelloRetryRequest, and Finished both ways, with the comparison
# of the server's; KeyUpdate; the drops that wipe a connection's secrets and IVs; and the forms of HKDF and of
# ChaCha20-Poly1305's key that this harness links. Generic functions show once for each stream type.
list "$bin/kera-tls/kera_tls_test_harness" \
    '^kera_tls::schedule::' \
    '^kera_tls::cipher::impl-Protection::' \
    '^kera_tls::handshake::impl-ClientSecrets::generate$' \
    '^kera_tls::stream::connect$' \
    '^kera_tls::handshake::handshake$' \
    '^kera_tls::handshake::impl-Client-a::(shared_secret|key_exchange)$' \
    '^kera_tls::handshake::impl-Client-a::retry$' \
    '^kera_tls::handshake::impl-Client-a::(read_server_finished|send_client_finished)$' \
    '^kera_tls::stream::impl-TlsStream-S::post_handshake$' \
    '^kera_tls::(record::Records|stream::TlsStream)::impl-Drop::drop$' \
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
