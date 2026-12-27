# Hashes, MACs, ciphers and curves

This file covers `kera-sha`, `kera-rsa`, `kera-aead`, `kera-ecc` and `kera-wipe`.
They are the primitives under `kera-tls` and the database drivers, and any Rattle program can take each one alone.

Contents: [Labels](#labels) · [What holds for all of them](#what-holds-for-all-of-them) · [kera-sha](#kera-sha) · [kera-aead](#kera-aead) · [kera-ecc](#kera-ecc) · [kera-rsa](#kera-rsa) · [kera-wipe](#kera-wipe) · [Errors](#errors) · [What is not here](#what-is-not-here)

## Labels

| Crate | Add to `deps` | In code | Brings along |
|---|---|---|---|
| `kera-sha` | `@keratine//kera-sha:kera_sha` | `kera_sha` | `kera_wipe` |
| `kera-aead` | `@keratine//kera-aead:kera_aead` | `kera_aead` | `kera_wipe` |
| `kera-ecc` | `@keratine//kera-ecc:kera_ecc` | `kera_ecc` | `kera_sha`, `kera_wipe` |
| `kera-rsa` | `@keratine//kera-rsa:kera_rsa` | `kera_rsa` | `kera_sha` |
| `kera-wipe` | `@keratine//kera-wipe:kera_wipe` | `kera_wipe` | nothing |

```starlark
rattle_binary(
    name = "app",
    deps = [
        "@keratine//kera-aead:kera_aead",
        "@keratine//kera-sha:kera_sha",
        "@rattle//library/std",
    ],
)
```

A crate's own dependencies come with its label.
List a label only for a crate that the code names in a `use`, so a program that calls `kera_wipe::wipe` itself lists `kera_wipe` too.

## What holds for all of them

- **The names are Keratine's own.**
  They are not RustCrypto's, ring's or OpenSSL's: a hasher ends with `finish`, not `finalize`, an AEAD has `seal` and `open`, not `encrypt` and `decrypt`, and there is no `Digest`, `Mac` or `Aead` trait to be generic over.
- **Keys, nonces and scalars are the caller's.**
  No crate makes a key or a nonce.
  The one source of random bytes is `kera_rsa::random_bytes(length)`, which reads `/dev/urandom`; a program without `kera-rsa` reads that file itself, as `kera-tls` does.
- **Sizes are in the types.**
  Keys, nonces and scalars are `&[u8; N]`, so a slice goes through `<[u8; 32]>::try_from(slice)`, or an AEAD's `from_slice`.
- **What reads input returns a `Result`.**
  A panic aborts a Rattle process, so match the error or pass it on with `?`; `unwrap()` is for tests.
- **Constant time is tested, not proved.**
  Rattle proves memory safety, not timing.
  The hashes, HMAC, HKDF, the AEADs, X25519 and P-256 ECDH are written with no branch and no index on a secret, and their machine code was read for that.
  RSA and ECDSA verification work on public values and branch freely.
- **A type wipes what it holds, and the caller wipes what it passed.**
  A hasher's state, HMAC's pads and an AEAD's expanded key are zeroed on drop.
  The key array handed to `Aes256Gcm::new` or `hmac_sha256`, a shared secret and a plaintext stay the caller's to wipe, with `kera_wipe`.

## kera-sha

SHA-1, SHA-256, SHA-384, SHA-512, HMAC-SHA-256, HMAC-SHA-384, HKDF over either, and PBKDF2-HMAC-SHA-256.

```rust
use kera_sha::{hmac_sha256, sha256, to_hex, Sha256};

let digest: [u8; 32] = sha256(b"abc");                     // also sha1 -> [u8; 20], sha384 -> [u8; 48], sha512 -> [u8; 64]
println!("{}", to_hex(&digest));                           // lowercase, two digits a byte

let mut hasher = Sha256::new();                            // Sha1, Sha384 and Sha512 have the same three methods
hasher.update(b"a");
hasher.update(b"bc");
let same: [u8; 32] = hasher.finish();                      // takes the hasher

let mac: [u8; 32] = hmac_sha256(b"Jefe", b"what do ya want for nothing?");   // key first, then the message
```

HMAC is also incremental, and HKDF is its two steps:

```rust
use kera_sha::{hkdf_sha256_expand, hkdf_sha256_extract, pbkdf2_hmac_sha256, HmacSha256};

let mut mac = HmacSha256::new(key);                        // HmacSha384::new for SHA-384
mac.update(header);
mac.update(body);
let tag: [u8; 32] = mac.finish();

let prk: [u8; 32] = hkdf_sha256_extract(salt, input_key);  // salt first; an empty salt stands for zeros
let okm: Vec<u8> = hkdf_sha256_expand(&prk, b"context", 42)?;   // Err(HkdfError) past 255 * 32 bytes

let salted: Vec<u8> = pbkdf2_hmac_sha256(password, salt, 4096, 32);   // password, salt, iterations, length
```

- `hmac_sha384`, `hkdf_sha384_extract` and `hkdf_sha384_expand` are the SHA-384 forms, with 48-byte outputs and a limit of 255 * 48.
- The hashers have `Default` but no `Clone`, so a running hash can't be forked; hash the prefix again, or keep the bytes.
- There is no `verify` for a MAC.
  Compare two tags with `kera_aead::equal_in_constant_time(&expected, &given)`, not with `==`, which stops at the first byte that differs.
- `pbkdf2_hmac_sha256` runs `iterations` HMACs for each 32 bytes, so bound a count that came from the network before calling it; 0 is read as 1.
- `to_hex` has no inverse here, and there is no HMAC over SHA-1 or SHA-512.
- SHA-1 is for protocols that still name it; use SHA-256 in a new design.

## kera-aead

AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, each a key type with the same four functions.

```rust
use kera_aead::{AeadError, Aes256Gcm, NONCE_LENGTH, TAG_LENGTH};

let cipher = Aes256Gcm::new(&key);                         // key: [u8; 32]; Aes256Gcm::from_slice(&bytes)? for a slice
let nonce = [0u8; NONCE_LENGTH];                           // 12 bytes, never twice under one key
let sealed: Vec<u8> = cipher.seal(&nonce, aad, plaintext)?;       // ciphertext, then the 16-byte tag
assert_eq!(sealed.len(), plaintext.len() + TAG_LENGTH);

match cipher.open(&nonce, aad, &sealed) {                  // nonce, associated data, then the data
    Ok(plaintext) => use_it(plaintext),
    Err(AeadError::Forged) => refuse(),                    // no plaintext comes back when the tag is wrong
    Err(other) => return Err(other),
}
```

| Type | Key | Nonce | Tag |
|---|---|---|---|
| `Aes128Gcm` | `&[u8; 16]` | `&[u8; 12]` | 16 bytes, appended |
| `Aes256Gcm` | `&[u8; 32]` | `&[u8; 12]` | 16 bytes, appended |
| `ChaCha20Poly1305` | `&[u8; 32]` | `&[u8; 12]` | 16 bytes, appended |

- `new` takes an array and can't fail; `from_slice` returns `Err(AeadError::KeyLength)` for a wrong length.
- `seal` returns a `Result` too: a plaintext longer than one nonce may cover is `AeadError::TooLong`, about 64 GiB for GCM and 256 GiB for ChaCha20.
- The tag is always at the end of the sealed bytes; there is no detached tag and no in-place form, so `seal` and `open` each allocate a `Vec`.
- Nothing makes or counts nonces.
  Use a counter per key, as TLS does, or 12 random bytes if a key seals few messages.
- The key types are `Clone` and wipe their expanded key on drop; the `[u8; 32]` passed in is the caller's.
- `equal_in_constant_time(a, b)` compares two byte strings in time that depends only on their lengths, for any tag, MAC or token.

## kera-ecc

X25519 and P-256 ECDH, ECDSA signature verification on P-256 and P-384, and ECDSA signing on P-256 with SHA-256.

```rust
use kera_ecc::{x25519_public_key, x25519_shared_secret, EccError};

let public: [u8; 32] = x25519_public_key(&secret);         // secret: [u8; 32] of random bytes; clamped inside
let shared: [u8; 32] = x25519_shared_secret(&secret, &peer_public)?;   // Err(WeakSharedSecret) if all zeros
```

```rust
use kera_ecc::{p256_public_key, p256_secret_is_valid, p256_shared_secret, P256PublicKey};

let usable: bool = p256_secret_is_valid(&secret);           // in [1, n - 1], with no multiplication
let public: [u8; 65] = p256_public_key(&secret)?;          // 04 || x || y; Err(InvalidSecretKey) for 0 or >= n
let peer = P256PublicKey::from_sec1(&peer_bytes)?;         // checks that the point is on the curve
let shared: [u8; 32] = p256_shared_secret(&secret, &peer)?;     // the x-coordinate
```

```rust
use kera_ecc::{P256PublicKey, P384PublicKey};

let key = P256PublicKey::from_sec1(&point)?;               // 65 bytes, uncompressed
key.verify_sha256(message, der_signature)?;                // ECDSA with SHA-256, signature as DER
key.verify_prehashed(&digest, der_signature)?;             // over a hash already made
key.verify_components(&digest, &r, &s)?;                   // r and s as [u8; 32], big-endian

let key = P384PublicKey::from_sec1(&point)?;               // 97 bytes
key.verify_sha384(message, der_signature)?;                // verify_prehashed and verify_components as above, 48 bytes
```

- Verification returns `Result<(), EccError>`, not a `bool`: `Ok(())` is the only pass, so don't drop the result.
- `x25519(scalar, u)` is the bare function of RFC 7748 and accepts a point of small order; a key exchange calls `x25519_shared_secret`, which refuses the all-zero result.
- A P-256 secret is 32 big-endian bytes in [1, n - 1].
  A random draw is out of range about once in 2^32, so draw again while `p256_secret_is_valid` says no, as `kera-tls` does; it compares and doesn't multiply, so it is cheap where the public key isn't needed yet.
- Only uncompressed SEC1 points are read; a compressed one (33 or 49 bytes) is `InvalidPublicKey`.
  A key from a certificate's SubjectPublicKeyInfo is the BIT STRING's contents, not the whole DER.
- A DER signature is read strictly: shortest lengths, positive minimal integers, nothing left over.
  A raw `r || s` signature, as JWS's ES256 has, goes to `verify_components`.
- A shared secret is not a key.
  Pass it through `hkdf_sha256_extract` and `hkdf_sha256_expand`, then wipe it.

```rust
use kera_ecc::{P256PrivateKey, P256Signature};

let key = P256PrivateKey::from_pkcs8_der(der)?;            // PEM's PRIVATE KEY; from_sec1_der for EC PRIVATE KEY
let key = P256PrivateKey::from_bytes(&scalar)?;            // or the scalar, 32 big-endian bytes in [1, n - 1]
key.public_key();                                          // &P256PublicKey, to compare with the certificate's
let signature: P256Signature = key.sign_sha256(message);   // ecdsa_secp256r1_sha256, as TLS 1.3 signs
let signature = key.sign_prehashed(&digest);               // over a SHA-256 hash, &[u8; 32]
signature.to_der();                                        // Vec<u8>, the Ecdsa-Sig-Value of TLS and X.509
signature.to_bytes();                                      // [u8; 64], r || s, as JWS's ES256
```

- Reading PEM is rustls-pki-types' work: `PrivateKeyDer::from_pem_slice(pem)` gives `Pkcs8(k)`, passed on as `k.secret_pkcs8_der()`, or `Sec1(k)`, as `k.secret_sec1_der()`.
  A key for another curve or algorithm is `UnsupportedKey`, DER that isn't such a key, or whose public key doesn't match its scalar, is `InvalidPrivateKey`, and a scalar of 0 or n and above is `InvalidSecretKey`.
- Signing can't fail, so it returns the signature, not a `Result`.
  The nonce is RFC 6979's, so the same key and message always give the same signature, and no random number is drawn.
- The key wipes its scalar on drop, is not `Clone`, and its `Debug` prints the public key alone.
- Making a key is `openssl`'s work: `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out key.pem`.
- There is no P-384 or P-521 ECDH, no Ed25519, and no signing but ECDSA on P-256 with SHA-256.

## kera-rsa

The public half of RSA: OAEP encryption, PSS and PKCS #1 v1.5 signature verification, the PEM and DER of a public key, and base64.

```rust
use kera_rsa::{encrypt_oaep_random, verify_pkcs1v15, verify_pss, OaepHash, PublicKey, SignatureHash};

let key = PublicKey::from_pem(pem_text)?;                  // BEGIN PUBLIC KEY or BEGIN RSA PUBLIC KEY
let ciphertext = encrypt_oaep_random(&key, OaepHash::Sha256, b"", secret)?;   // key, hash, label, message

verify_pss(&key, SignatureHash::Sha256, message, signature)?;       // key, hash, message, signature
verify_pkcs1v15(&key, SignatureHash::Sha384, message, signature)?;  // Sha256, Sha384 or Sha512
```

- **Reading a key.**
  `from_pem(&str)` takes either PEM block, `from_der(&[u8])` a SubjectPublicKeyInfo or a bare PKCS #1 RSAPublicKey, and `from_pkcs1_der(&[u8])` the RSAPublicKey alone with strict INTEGERs.
  `PublicKey::new(modulus, exponent)` builds one from two `BigUint`s.
  A modulus under 512 bits is refused, and nothing here refuses one under 2048, so check `key.modulus().bits()` where that matters.
- **OAEP.**
  `OaepHash` is `Sha1` or `Sha256`, used for the label and for MGF1 alike.
  The message holds at most `key.size() - 2 * hash.length() - 2` bytes, 190 for a 2048-bit key with SHA-256, and the ciphertext is `key.size()` bytes.
  `encrypt_oaep(key, hash, label, message, seed)` takes the seed from the caller and is for test vectors; a seed reused makes two ciphertexts comparable.
- **Signatures.**
  Both verifiers hash the message themselves and return `Result<(), RsaError>`.
  PSS is the TLS 1.3 form only: MGF1 over the same hash, and a salt as long as the hash.
  PKCS #1 v1.5 accepts only the DigestInfo with NULL parameters.
- **base64.**
  `decode_base64(&str) -> Result<Vec<u8>, RsaError>` is the standard alphabet and skips whitespace; `encode_base64(&[u8]) -> String` pads and breaks no lines.
  There is no URL-safe alphabet, so a JWT's parts need `-` and `_` replaced first.
- **`BigUint`** has what the public operation needs: `from_be_bytes`, `to_be_bytes`, `to_be_bytes_padded`, `bits`, `compare`, `mul`, `rem` and `mod_pow`.
  `rem` and `mod_pow` assert that the modulus isn't zero, and a failed assert aborts the process, so never pass a modulus read from input without checking `is_zero()`.
- There is no private key, so no decryption and no signing, and the arithmetic is not constant time.

## kera-wipe

Zeros that the optimizer keeps.

```rust
use kera_wipe::{wipe, wipe_u32, wipe_u64};

struct SessionKey {
    bytes: [u8; 32],
}

impl Drop for SessionKey {
    fn drop(&mut self) {
        wipe(&mut self.bytes);                             // &mut [u8]; wipe_u32 and wipe_u64 for words
    }
}
```

- A plain loop of zero stores before a value dies is a dead store, which an optimizer may remove; these functions are never inlined, so the stores stay.
- A wipe clears the slice it is given and nothing else.
  A move copies a value's bytes, so a copy left in a caller's frame, a register or a `Vec` that grew and moved is not cleared.
  Keep a secret in one place, on the heap or in a struct that is passed by reference, and wipe it in `Drop`.
- A type with `Drop` can't be `Copy`, and its fields can't be moved out, so read a wiped struct's secret through a method that lends it.

## Errors

| Crate | Type | Shape |
|---|---|---|
| `kera_sha` | `HkdfError` | a unit struct: too much output asked of HKDF-Expand |
| `kera_aead` | `AeadError` | `Forged`, `TooLong`, `KeyLength` |
| `kera_ecc` | `EccError` | `InvalidPublicKey`, `BadSignature`, `WeakSharedSecret`, `InvalidSecretKey`, `InvalidPrivateKey`, `UnsupportedKey` |
| `kera_rsa` | `RsaError` | a message, read with `message()` |

All four implement `std::error::Error` and `Display`, so `?` carries them into any error type with a `From` for them, and `map_err(|e| e.to_string())` turns one into a message.
Don't tell a caller on the network why a tag or a signature failed; one answer for every failure is the safe one.

## What is not here

- Signing other than ECDSA on P-256 with SHA-256, private-key RSA, and key generation.
- Ed25519, P-521, P-384 ECDH, SHA-3, BLAKE, MD5, AES-CBC, AES-CTR and bare ChaCha20.
- Password hashing other than PBKDF2-HMAC-SHA-256: no bcrypt, scrypt or Argon2.
- A random number generator beyond `kera_rsa::random_bytes`.

When a task needs one of these, say that the crates don't have it.
Don't build it from the private modules, which are not `pub`, and don't write a cipher by hand in an application.
