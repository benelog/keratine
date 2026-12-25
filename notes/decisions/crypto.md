# Decisions: the crypto under TLS

One part of the decisions; `notes/decisions.md` lists the others.

## TLS: the primitives, then `kera-x509` and `kera-tls`

A TLS 1.3 client, for MySQL on an untrusted network and for outgoing HTTPS.
Its primitives are crates of their own, so that a program takes only what it needs, and issue #8 has the plan.
The first phase, the primitives:

- `kera-sha` has SHA-384 and SHA-512 (one compression function), HMAC-SHA-384, and HKDF-Extract and HKDF-Expand over SHA-256 and SHA-384.
- `kera-aead` has AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, each a key type with `seal` and `open`.
- `kera-ecc` has X25519, ECDH on P-256, and ECDSA P-256 verification; ECDSA P-384 verification came later, for `kera-x509` (see `certificates.md`).
- `kera-rsa` verifies RSASSA-PSS and RSASSA-PKCS1-v1_5 signatures with SHA-256 and SHA-384.

The second phase is `kera-x509` for certificates and `kera-tls` for the handshake, the key schedule and the record layer, and TLS in the MySQL driver; `certificates.md` and `tls.md` have what was decided there.
HKDF-Expand-Label belongs to `kera-tls`, since its label format is TLS's own.

Each crate is tested against the vectors of its specification (FIPS 180-4 and 197, the GCM specification, RFC 4231, 5869, 7748 and 8439) and against Wycheproof cases copied into the tests as hexadecimal constants, with the file and the tcId, since a test can't fetch them and Rattle has no `include_bytes!`.
Every crate is proved memory safe, with no module left out.

`seal` returns a `Result`, where the plan had a plain `Vec`, because a plaintext longer than one nonce may cover would wrap the block counter, and a panic would abort the process.
`open` checks the tag before it decrypts, and returns no plaintext when the tag is wrong.

The ciphers and X25519 handle secrets, so they have to run in constant time, which Rattle can't prove; that is a tested goal, not a claim.
AES uses no table: it is bitsliced, and its S-box is a circuit of logic gates on whole words, as "AES-GCM's speed" below says.
GHASH multiplies 64-bit halves with integer multiplications whose carries can't reach the bits that are kept, Poly1305 uses fixed 26-bit limbs and picks its last reduction by a mask, X25519 is a Montgomery ladder with swaps by masks over 51-bit limbs, and tags are compared by OR-ing the XOR of every byte.
Rust's dialect checks every `+` and `*` for overflow, and each check is a conditional jump on the operands, which here are secret.
Such a jump never fires, but it is still a branch on a secret, so the limb arithmetic of Poly1305 and of X25519's field uses `wrapping_*`, with comments that bound each sum.
The check was by reading the disassembly of the test harnesses that `bazel test` builds, function by function, with `nm` for the addresses and `objdump -d` for the code; `tools/constant-time.sh` now makes that listing, as "Constant time and wiping" below says.
In `poly1305::block`, `chacha20::quarter_round`, `field25519`'s operations, `conditional_swap` and the ladder, the only conditional jumps left are the stack check, loop counters, and bounds and index arithmetic over public counts.
The u128 product, `core::ops::mul::impl-Mul-for-u128::mul`, does all three of its partial products whatever the values, and `wrapping_mul` on `u128` compiles inline with no check.
That holds for this compiler and these builds; another optimizer could change it, so the check has to be repeated when the compiler changes.
A test of timing was left out, since on a shared machine it would fail at random or prove nothing.

ECDSA verification and the RSA signatures work on public values only, the key, the hash and the signature, so they branch freely.
ECDSA reads uncompressed SEC1 points, checks that they lie on the curve, and reads DER signatures strictly: shortest lengths, positive minimal integers, nothing left over.
P-256 and P-384 share one implementation over a field of `L` 64-bit limbs, by const generics: Montgomery arithmetic in `montgomery.rs`, and the Jacobian formulas and Shamir's trick in `ecdsa.rs`, with four limbs for P-256 and six for P-384, so that each curve adds only its constants and its key type.
Rejected: a copy of the P-256 code with six limbs, which would have doubled the code that a reader checks for the same formulas.
PKCS #1 v1.5 builds the one encoding a message has and compares it whole, so it refuses a DigestInfo without its NULL, which Wycheproof calls acceptable.
PSS takes the salt as long as the hash, as TLS 1.3 requires.

### AES-GCM's speed

The first AES computed its S-box as x^254 in GF(2^8), eight bytes at a time, and GHASH multiplied bit by bit; in the test harness AES-128-GCM sealed about 1.7 MB a second against ChaCha20-Poly1305's 44, so `kera-tls` preferred ChaCha20.
Now AES is bitsliced as BearSSL's `aes_ct64` is: four blocks spread over eight `u64`s so that word `i` holds bit `i` of every byte, the S-box as Boyar and Peralta's circuit of 113 XORs, ANDs and NOTs, and ShiftRows and MixColumns as shifts and rotations (`kera-aead/src/bitsliced.rs`).
The key stream runs the same rounds on `Simd<u64, 4>`, sixteen blocks for the work of four, and interleaves the nonce once per message, so that only the counter is spread into each batch.
GHASH is BearSSL's `ghash_ctmul64`: each operand split into four parts whose bits are four apart, so that an integer `imul` gives a carry-less product, Karatsuba's three products for each half of the 128-bit product, the high half from bit-reversed operands, and four blocks multiplied by H^4 to H and summed before one reduction.
The byte-wise AES of the first version stays for the key expansion and as the tests' reference: the bitsliced rounds are checked against it on random blocks for both key sizes, the sixteen-block path against the four-block one across a wrap of the counter, and GHASH against the bit-by-bit product, besides every vector of the specifications and Wycheproof.

Its constant time was checked as the rest was, with `tools/constant-time.sh` on the test harness and by hand on the O3 benchmark: `sub_bytes`, `sub_bytes_wide`, `mix_round`, `mix_round_wide`, `ortho`, `products` and `reduce` have no jump but the stack check and no indexed access, and the functions around them jump and index only on loop counters, lengths and the round number.

`kera-aead/bench` measures it, as `notes/load.md` records: in a build like the test harness's AES-128-GCM seals about 1.45 times as fast as ChaCha20-Poly1305, and 25 to 38 times as fast as before; with `o3 = True` the two are even, within a few percent either way.
Rattle's dev build compiles each small function as a call and keeps vectors in pairs of 128-bit registers, so ShiftRows and the rotations are written out in macros, which made the dev build about 40% faster.
At O3 the rounds take a little under half the time, by the difference between AES-128 and AES-256, and GHASH most of the rest; its 96 multiplications a block bound it.

Rejected:
- `asm fn` with AES-NI and PCLMULQDQ, which would be fastest: Rattle's assembly logic has neither (its README says "There is no AES, SHA or ADX", and its mnemonics have no carry-less multiplication), and a program with foreign code can't have an `asm fn` anyway, as "Constant time and wiping" says.
- AES with byte shuffles (`swizzle_dyn`, which can compile to `pshufb`), not tried: each table's constants would have to be derived and checked, and the bitsliced circuit, which the tests check against the byte-wise AES, already reached the goal.
- The bitsliced rounds on `u64` alone: in a dev build they did about as well, 1.35 to 1.5 times ChaCha20-Poly1305, but at O3 only about 0.55 times, against even with the vectors.
- Fixslicing (Adomnicai and Peyrin, 2020), which would drop ShiftRows from three rounds in four: about a tenth faster, for round keys and MixColumns in four variants that would need their own derivation and tests.
- Tables, which leak through the cache.

### Constant time and wiping

Every function that touches a secret has had its machine code read, in the test harnesses: SHA-1, SHA-256, SHA-384 and SHA-512 with their block buffers and padding, HMAC and HKDF, the AEADs, X25519 and P-256 ECDH, ECDSA signing on P-256 and the reading of its key, and in `kera-tls` the drawing of the scalars, the handshake, the key schedule, the key exchange, the key share after a HelloRetryRequest, Finished both ways, KeyUpdate, the record protection and the drops that wipe a connection.
`tools/constant-time.sh` lists their conditional jumps, calls and indexed accesses, `tools/constant-time.txt` is the listing as it was last read, and `tools/README.md` says how to read it and how to run the check again after a compiler change, so that only what changed has to be read.
In SHA-2, HMAC and HKDF, which use wrapping arithmetic, the only conditional jumps are the stack check, loop counters, overflow and bounds checks of public indices (multiplications such as `i * 4`, unrolled with a constant `i`, that the compiler didn't fold), the lengths of keys and messages, and the allocator's paths on a buffer's size.
Their only indexed accesses are the message schedule and the round constants by the round's counter, and the allocator's tables by size class, so nothing there had to change.
In `kera-tls`, the key schedule branches on the hash's kind, on lengths and on `Result`s; removing a record's padding branches on the plaintext's last bytes, as RFC 8446 (5.4) allows.

On 20 December 2026 (#41) the listing was found stale: on unchanged sources it differed from `tools/constant-time.txt` in ten `kera-tls` functions, `Protection`'s `seal`, `open`, `new` and `next_nonce`, `shared_secret`, `key_exchange`, `Schedule`'s `handshake` and `master`, `expand_label`, and `finished_data`, which had been inlined before.
They had grown when `TlsError::Certificate` came to hold webpki's error, which widened every `Result` they pass on; read again with `--full`, each branches only where it did before, on `Result`s, the suite, lengths and the sequence number, and wipes what it did.
The same reading added what no pattern had matched: `ClientSecrets::generate` and `connect`, `handshake`, `retry`, `read_server_finished`, `send_client_finished`, `TlsStream::post_handshake`, the drops of `Records` and `TlsStream`, and the copies of `equal_in_constant_time`, HKDF and `ChaCha20Poly1305::from_slice` that the TLS harness links.
`read_server_finished` compares the server's Finished by a call to `equal_in_constant_time`, which is not inlined, ORs the XOR of every byte with no early exit, and branches only on the two lengths; the one branch after the call is on its verdict.
`retry` branches on `p256_public_key`'s verdict on a scalar, and `generate` on `p256_secret_is_valid`'s since #48, which is public in the sense of "What a reader checks": a scalar out of range is drawn again.
Every function passed, and one was fixed: `generate` returned on a failed read of `/dev/urandom` without wiping the X25519 scalar or a P-256 candidate, so it now reads them into the `ClientSecrets` whose `Drop` wipes them.
`generate` and `connect` weren't in the harness at all, since the tests gave fixed secrets, so two tests now call them.
The record layer and `TlsStream`'s `read` and `receive` are not listed: they move plaintext by copy and branch only on content types, lengths, the alert's byte and `Result`s, never index by it, and hold no key.
When `Records` gained the flag that keeps part of a record across a `WouldBlock` (#45), every function already listed came out the same, byte for byte; the listing grew by one more copy of the generic functions, for the stream of the test that replays RFC 8448 with pauses, whose `handshake`, `retry`, `key_exchange`, `read_server_finished`, `send_client_finished`, `post_handshake` and `TlsStream`'s drop match an existing copy, and whose `Records` drop adds only the drops of that stream's own vectors to the same branches on the protection's tag and suite.
When the client's handshake came to time its parts and `generate` to check its P-256 scalar with `kera_ecc::p256_secret_is_valid` in place of `p256_public_key` (#48), the listing was read again and every function passed: the new jumps and calls are the readings of the clock, the additions of `Duration`s with their overflow checks on those readings, and `Result` tags, and `generate`'s one branch on the scalar is the in-range verdict of `scalar`, masks and `subtract_limbs` inlined into it, after which the accepted scalar's limbs are wiped.
`p256_secret_is_valid` has no symbol of its own, since it is inlined into `generate` and into its test, so its code is read in `generate`'s listing; `body_of`, no longer inlined into `read_server_finished`, branches only on a message's length and type byte.
When the client became a state machine (#206), the listing was read again on 25 December 2026, and every function passed; the names above that it took the place of are `connect`, `handshake`, `Records`' drop and `TlsStream::post_handshake`.
In their place are `Client`'s `begin`, `message` and `read_server_hello`, `ClientConnection`'s `new`, `with_secrets`, `fail`, `close`, `handshake_message`, `post_handshake`, `send_key_update` and `key_update`, and the drops of `Client` and `ClientConnection`, each once, since they no longer depend on the stream's type.
They branch on which message is awaited, a message's type and length, the group and the suite, options and `Result`s, flags of the connection and the clock's readings, and have no indexed access and no division.
`shared_secret` came out with the same instructions, `key_exchange` gained the drop of a schedule that was there before, and `read_server_finished` still compares by the call to `equal_in_constant_time` and branches on its verdict.
`generate` draws into a box now, and its one branch on a scalar is still the in-range verdict.
The 186 other functions of the listing are the same.

Rattle's std has no volatile write, and an optimizer may drop a store that nothing reads again, which is what a wipe before a value dies is.
`kera-wipe`'s `wipe`, `wipe_u32` and `wipe_u64` store zeros through the slice they are given, in a function marked `#[inline(never)]`, and then pass the slice to `black_box`.
Rattle's optimizer works within a function and removes assignments that nothing needs, but not calls, and inside `wipe` the stores through its parameter are what its caller sees, so they stay; the caller sees only a call, so what follows it can't make them dead.
In the harnesses every `Drop` that wipes calls `kera_wipe::wipe`, whose machine code is the loop of stores, and `tools/constant-time.sh` lists both, so a compiler that inlined it or dropped the stores would show in the diff.
That rests on how this compiler optimizes, not on the language's semantics, in which the stores are dead.
It is a crate of its own because `kera-sha`, `kera-aead`, `kera-ecc` and `kera-tls` all need it, and a wipe is no part of any of them.

Rejected: an `asm fn` for the wipe, which is what the issue asked to try.
It works: a loop of `mov` of zero, with the contract that every element is zero afterwards, proved against the code for elements of any size by a proof adapted from Rattle's `tests/programs/assembly`, is never inlined, and showed in every `Drop` as a call to its `asm-code`.
But Rattle refuses a verdict for a program that has both an `asm fn` and foreign code: `example-todo`, which links SQLite and reaches `kera-sha` and `kera-tls` through the MySQL driver, failed with "a proved program with foreign code can't have `kera_wipe::wipe`, since it is an `asm fn`".
A wipe in the crypto crates would cost every application that uses SQLite its verdict, so the plain function was taken; when Rattle allows `asm fn`s beside foreign code, the `asm fn` is the better wipe.

What is wiped:

- In `kera-sha`, the state and the block buffer of every hasher, the message schedule after each block, HMAC's outer pad and the pads and key copy that `new` makes, and HKDF-Expand's intermediate blocks.
- In `kera-aead`, AES's round keys and the words of their expansion, GHASH's key H, ChaCha20-Poly1305's key, the first block of ChaCha20 that gives the one-time key, and Poly1305's one-time key and block buffer.
- In `kera-ecc`, the clamped copy of an X25519 scalar and the limbs of a P-256 scalar, after the ladder; for a signature, the private key's scalar when the key is dropped, the scalar that the DER readers copy out, RFC 6979's K and V, and each nonce, its inverse, its bytes, the scalar's limbs and the sum e + r·d once s is made ("ECDSA signing on P-256 (#37)").
- In `kera-tls`, the X25519 and P-256 scalars in `ClientSecrets`, the shared secret, every secret of the key schedule from the early secret to the application traffic secrets, kept in a `Secret` that wipes itself, the traffic keys and IVs as they are expanded, and each direction's IV.

What isn't:

- Copies that a move leaves behind: moving a value copies its bytes, and only the place where it is dropped is wiped, so `Sha256::finish(self)` leaves a copy of the hasher in its caller's frame.
  A `Vec` moves only its pointer, which is why `Secret` holds one.
  A `kera-tls` `Protection` holds its AEAD's expanded key inline, 1,768 bytes with AES-GCM's round keys and powers of H, and moves through two or three stack slots between `Protection::new` and the record layer that keeps it, in `key_exchange`, `send_client_finished`, `send_key_update` and `post_handshake`, and moving a `ClientConnection`, a `TlsStream` or a `ServerConnection` copies the keys that it holds; those copies aren't wiped either.
- Finished's verify_data, the server's as computed and the client's as sent: each is an HMAC over a transcript that is over, which goes to the peer under the handshake key and opens nothing later.
- Registers and stack slots of the computations, such as the ladders' points, the AES and ChaCha20 states, GHASH's accumulator, and values returned by value, such as a digest or the shared secret before `kera-tls` wraps it.
  Later calls reuse that stack, but nothing clears it on purpose.
- What a caller holds: a key passed to `Aes128Gcm::new` or `hmac_sha256` is the caller's to wipe, and plaintexts aren't wiped.
- Memory that a `Vec` gave back as it grew; the secrets are made at their full length, so theirs don't grow.

## Porting RustCrypto and rustls (#24)

Keratine's crypto and TLS were written from scratch, so on 20 December 2026 RustCrypto's crates, rustls-webpki and rustls were tried as the Rust dialect, which keeps the verdict, unlike a crate compiled by rustc and linked as foreign code.
Each was compiled from its crates.io source with the compiler bootstrapped on 19 December, unproved first, until the first error that a port would have to change code for; apart from sha2's, the sources and those runs are not kept, and the versions are those of that day.

- **`sha2` 0.11.3 → kera-sha: its compression functions are ported, the crate is not.**
  `third_party/rustcrypto-sha2` holds sha2's `consts.rs` and its portable backends unchanged, but for `load_rk` in `soft/unroll.rs`: sha2 asserts `R < len` in a `const` block, which the dialect refuses as a constant that depends on a generic parameter, and reads the constant through a raw pointer, with `read_volatile` off x86, which Rattle's library doesn't have; it indexes instead.
  The other backend, `soft/compact.rs`, compiled unchanged, but sha2 picks it only by a `--cfg` that a Rattle build can't set.
  The hashers around the compression functions, the block buffer and the padding, are Keratine's: sha2's come from `digest`, `block-buffer` and `hybrid-array`, which size arrays with `typenum`, and `typenum` 1.20.1 doesn't compile, since its signed and unsigned integers compute their constants from their generic parameters (`const I8: i8 = -((U::U8 - 1) as i8) - 1`, 15 such constants).
  sha2's other backends need `core::arch`, `asm!` and `cpufeatures`, which the dialect has none of.
  It is proved memory safe, passes the FIPS 180-4 vectors that kera-sha passes, and agrees with kera-sha at every length up to 300 bytes, whole and in pieces.
  `tools/constant-time.sh` lists it: the compression functions jump only on the count of blocks and index nothing, and the hashers jump only on lengths and bounds of constant indices.
  `bench` hashes 64 MiB with each: sha2's unrolled rounds were about as fast as kera-sha for SHA-256 and 1.1 times as fast for SHA-512 in a build like the test harness's, and 1.2 and 1.4 times as fast with `o3 = True`; `notes/load.md` ("Hashing: kera-sha and RustCrypto's sha2") has the rates.
  Rattle's dev build doesn't inline sha2's `#[inline(always)]` scheduled rounds, which stay a call each, and still kept pace.
  Keep kera-sha: the gain is in speed, which the hashes don't limit here, and kera-sha also wipes its state and buffer when they are dropped, which the port's hashers, Keratine's own, don't; its unrolled rounds are the thing to borrow if hashing ever shows in a profile.
- **AES-GCM and ChaCha20-Poly1305 → kera-aead: blocked by `typenum`.**
  `aes-gcm` 0.11.1 and `chacha20poly1305` 0.11.0 build on `aead`, `cipher` and `universal-hash`, which take their sizes from `crypto-common` and so from `hybrid-array` and `typenum`; `aes`, `polyval`, `poly1305` and `chacha20` choose their backends with `cpufeatures`.
  Their portable backends could be taken alone, as sha2's were, but then the modes, the tag and the API around them would be Keratine's again, and kera-aead's bitsliced AES and GHASH are already BearSSL's constant-time designs.
  Keep kera-aead.
- **P-256, P-384 and X25519 → kera-ecc: blocked.**
  `p256` and `p384` 0.14.0 build on `elliptic-curve` 0.14.3, which requires `hybrid-array`; `x25519-dalek` 3.0.0 builds on `curve25519-dalek` 5.1.0, which requires `curve25519-dalek-derive`, a procedural macro, and `cpufeatures`.
  `p384` adds P-384 field arithmetic from `fiat-crypto`, generated and proved by Coq, which is plain Rust and the best candidate to take alone if P-384 ECDH or P-521 is wanted.
  Keep kera-ecc.
- **RSA → kera-rsa: blocked.**
  `rsa` 0.10.0 requires `crypto-common`, `digest` and `sha2`'s API, so `hybrid-array` and `typenum` again, besides `crypto-bigint` and `crypto-primes`.
  Keep kera-rsa.
- **zeroize → kera-wipe: blocked by the language.**
  `zeroize` 1.9.2 wipes with volatile writes behind an inline-assembly optimization barrier; Rattle's library has neither `ptr::write_volatile` nor `ptr::read_volatile`, and the dialect has no `asm!`, so kera-wipe's wipe in a function that is never inlined is still what this compiler allows.
  For a port that names `zeroize`, a shim with its `Zeroize` trait and `Zeroizing` wrapper over kera-wipe compiled in place of it, as rustls-pki-types and rustls use them.
  Keep kera-wipe.
- **rustls-webpki → kera-x509: it compiles.**
  `rustls-webpki` 0.103.17 has no unsafe code, and with `rustls-pki-types` 1.16.0 and `untrusted` 0.9.0 it compiled in the dialect, with `alloc` and `std`, after three changes: its and pki-types' 27 `include_bytes!` of DER files written out as byte arrays, which a script does, two lines of pki-types (a match arm that binds `&&str` where the dialect wants `*s`, and a `R: BufRead + ?Sized` parameter given a `dyn BufRead`, which the dialect refuses, written as `&mut dyn BufRead`), and the zeroize shim.
  It brings what kera-x509 lacks, nameConstraints, CRLs and years of fuzzing, and its signature algorithms are a trait, so kera-ecc and kera-rsa can supply them.
  It wasn't proved or run against certificates here; porting it, and proving it, is #25, which "rustls-webpki in place of kera-x509" in `certificates.md` describes.
- **rustls → kera-tls: not yet.**
  `rustls` 0.23.49 forbids unsafe code and its build script does nothing without the `read_buf` feature, but with the shims above, `subtle` 2.6.1 with `core_hint_black_box` (its default reads through `read_volatile`), and `once_cell` 1.21.3 with its two `clone_from` overrides removed (the dialect makes a provided method final), it stopped at `Arc<dyn Trait>`: its verifiers, certificate resolvers, session stores, signing keys and time provider are `Arc<dyn …>` in ten fields, and the dialect has `Box<dyn T>` alone.
  That is its plug-in design throughout, not a few lines, so kera-tls stays until the dialect has `Arc<dyn T>`; then server-side TLS and resumption are the reason to try again.
  Tried again for #38 with the same compiler, the refusal was rustls' own alias `type Arc<T> = alloc::sync::Arc<T>`, whose parameter is `Sized`, and not the dialect, which has `Arc<dyn T>`; past it, the port stopped at 23 other errors, and the server was written on kera-tls instead, as "The server's side (#38)" in `tls.md` says.

What a port gains is review that ours never had; what it costs is that a port is unproved code in our tree that has to follow upstream, and that every crate here was written for rustc's optimizer and `core::arch`, so its portable path is the one fewest people use.
`log`: a port that calls `log::debug!` would need a `log` shim, which #24's comment of 20 December describes; none of the crates tried here needed one, since rustls' `logging` feature is optional.

## ECDSA signing on P-256 (#37)

A TLS 1.3 server proves that it owns its certificate by signing the handshake in CertificateVerify (RFC 8446, 4.4.3), so server-side TLS needs a signer; this is the first of three steps to HTTPS in the server, before the server handshake (#38) and HTTPS itself (#39).
`kera-ecc`'s `P256PrivateKey` signs with ECDSA on P-256 and SHA-256, `ecdsa_secp256r1_sha256`, since every public CA issues P-256 certificates and the curve's secret arithmetic was already here for ECDH.
`sign_sha256(message)` and `sign_prehashed(&digest)` return a `P256Signature`, whose `to_der()` is the `Ecdsa-Sig-Value` that TLS and X.509 carry and whose `to_bytes()` is the fixed `r || s` of JWS.
Signing can't fail on any input, so it returns the signature and not a `Result`: a zero r or s, and a k·G that the ladder reports as the point at infinity, which can't happen for a k in range, each take the next nonce.

The arithmetic is FIPS 186-5's (6.4.1): e is the hash read as a number modulo n, R = k·G, r is R's x modulo n, and s = k⁻¹(e + r·d) modulo n.
k·G is `p256_ecdh.rs`'s ladder over its complete addition formulas, and arithmetic modulo n is that file's Montgomery product and masked addition with n's constants in place of p's: `mul` and `add` there became `montgomery_mul` and `add_mod` with the modulus as a parameter, so the field and the order share one product.
`ecdsa.rs`'s `Modulus` was not reused, since it branches on its values, which verification's are public and a signer's are not.
k⁻¹ is k^(n - 2), by Fermat's little theorem, whose exponent is public, so its bits steer the loop and k doesn't; a Euclidean inverse would branch on k.

**The nonce** is RFC 6979's (3.2), an HMAC-DRBG over `kera-sha`'s HMAC-SHA-256 whose seed is the private scalar and the hash.
With a 256-bit order and SHA-256, one block of HMAC output is a whole candidate, bits2int takes it as it is, and bits2octets is the hash modulo n; a candidate out of [1, n - 1], which comes about once in 2^32, and a candidate that gave a zero r or s, are followed by RFC 6979's update of K and V and the next block.
No random bytes are mixed in (RFC 6979, 3.6).
A deterministic nonce makes no signature depend on the quality of `/dev/urandom` at that moment, where a nonce that repeats or leaks a few bits gives the key away, and it is what RFC 6979's vectors test.
What the random bytes would add is a defence against faults induced while signing, which needs an attacker at the machine, and two signatures of one message that differ; CertificateVerify's content holds the client's random, so a TLS server never signs the same message twice anyway.
They would also give `kera-ecc` a source of randomness, which it doesn't have, and signatures that no vector can pin.

**Reading the key.**
rustls-pki-types reads PEM into `PrivateKeyDer`, and `P256PrivateKey::from_pkcs8_der` and `from_sec1_der` take the DER of its `Pkcs8` and `Sec1` forms, so `kera-ecc` stays a crate of std, `kera-sha` and `kera-wipe`, and its tests take pki-types as a `test_deps` to read OpenSSL's PEM as a caller would.
`der.rs` reads PKCS #8 (RFC 5958) and SEC 1's `ECPrivateKey` (RFC 5915) strictly, with DER's shortest lengths, nothing left over, the algorithm id-ecPublicKey and the curve named as secp256r1, and a scalar of exactly 32 bytes, as RFC 5915 gives it.
A key for another curve or algorithm, such as a P-384 or Ed25519 key, is `UnsupportedKey`, DER that isn't such a key is `InvalidPrivateKey`, and a scalar that is zero or not below n is `InvalidSecretKey`.
SEC 1 standing alone has to name its curve, as RFC 5915 says its implementations always do, since nothing else says which curve it is; inside PKCS #8 the algorithm names it and OpenSSL leaves it out.
A public key in the DER, which OpenSSL always writes, has to be the one that the scalar makes, and a key whose two halves disagree is `InvalidPrivateKey`.
The key gives its public key, for a caller to compare with its certificate's, has no `Debug` but one that prints the public key, and is not `Clone`, so that its scalar has one place to be wiped from.

**Constant time.**
The secrets are d, k, RFC 6979's K and V, k⁻¹, and everything computed from them before r and s.
`tools/constant-time.sh` lists `p256_sign`'s functions, the key's, the DER readers', `montgomery`'s conversions between bytes and limbs, and the HMAC and SHA-256 under the nonces as the kera-ecc harness links them, and the listing was read on 20 December 2026, function by function.
No conditional jump, indexed access or division depends on a secret.
`sign` branches on the tag of `multiply_base`'s `Result` and on whether r or s is zero, all public; `Nonces::next` branches on whether it has started and on `scalar`'s verdict, which is computed by masks; `invert_n` branches and indexes on the bits of n - 2 by its counter; `montgomery_mul`, now with the modulus as a parameter, has no jump but the stack check; and the DER readers branch on tags, lengths, versions and object identifiers, and move the scalar in four registers without comparing it.
`montgomery::from_be_slice`, `write_be` and `to_be_bytes`, which the secret scalar of ECDH already passed through, were not listed before, since `p256_ecdh`'s pattern doesn't match them; they are now, and branch and index only on lengths and constant offsets.
The HMAC and SHA-256 in this harness are the same, line for line, as the kera-sha harness's, which were read before.
`mul_n`, `reduce_n`, `add_mod`, `mask`, `is_zero` and the drops of the key, the nonces and the scalar read from DER are inlined everywhere and have no symbol, so they were read in their callers.

**What is wiped**: the key's scalar when it is dropped, the scalar that the DER readers copy out, RFC 6979's K and V when the nonces are dropped, and in `sign` each nonce's limbs and bytes, its Montgomery form and inverse, the sum e + r·d, and the scalar's limbs and Montgomery form once s is made.
As for the rest of the crypto, what a move or a register leaves behind isn't: the reading of the machine code found copies of the scalar in the frames of the DER readers and of `from_parts`, the sum e + r·d before its reduction in `sign`'s, and the copies of `HmacSha256` that hold K's outer pad in `hmac`'s.

**Tests.**
RFC 6979's A.2.5 is the source of truth: the key's public key, k for "sample" and "test" with SHA-256, and r and s, which the signer gives to the byte, in DER and as 64 bytes.
Every signature made in the tests is checked by `P256PublicKey::verify_sha256`, signing the same message twice gives the same bytes, and a hash above n is reduced.
Two keys made by OpenSSL 3.5.5 for the tests, one PKCS #8 from `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` and one SEC 1 from `openssl ecparam -name prime256v1 -genkey -noout`, are read from their PEM through pki-types, give the public keys that `openssl pkey -pubout` prints, and sign "Keratine signs with P-256" to the bytes that OpenSSL's own RFC 6979 signer gives, through Python's `cryptography` 46.0.5 with `ECDSA(SHA256(), deterministic_signing=True)`, which also gives A.2.5's r and s.
The PKCS #8 key's signature was checked with OpenSSL by hand, which printed `Verified OK`, and `Verification failure` once a byte was added to the message:

```sh
printf 'Keratine signs with P-256' > message.txt
echo 304402206944a3315ec42fcbbdb9666d80267cb11fcf1f9361f629603ca0ce730126afee0220295eba12fb6c2ab15a32347292e2ca1573e4eef212f92fa0c128b5882d0f17cb | xxd -r -p > signature.der
openssl pkey -in pkcs8.pem -pubout -out public.pem
openssl dgst -sha256 -verify public.pem -signature signature.der message.txt
```

The SEC 1 key's signature was checked the same way.
Keys for P-384 and Ed25519, both forms cut at every length, a byte left over, a public key that doesn't match, a SEC 1 key without its curve, a version other than 1, a 31-byte scalar, a long-form length where the short one would do, and scalars of 0 and n are refused.
Wycheproof's ECDSA vectors are for verifying, and stay with verification.

**Left out**: P-384 keys, which no step to HTTPS needs; Ed25519, which no public CA issues; making keys, which `openssl` does; and RSA keys.
Signing with RSA needs the private exponent in constant time, with CRT and blinding against faults and timing, and `kera-rsa`'s `BigUint` was written for public values and branches on them, so an RSA signer means a constant-time big-number arithmetic of its own; P-256 certificates serve every browser, so RSA keys wait until a user needs one.

## RSA's products reduced by limbs (#47)

`kera-rsa`'s first `BigUint::rem` shifted the dividend in one bit at a time and compared and subtracted at each bit, and `mod_pow` called it after every product, so one RSA-2048 verification took about 17 ms and an RSA-4096 one about 67 (`notes/load.md`, "A TLS client's handshake, by part").
That was enough for one MySQL login and too slow for TLS, where til's database presents a chain that costs three RSA-2048 verifications a handshake.

`mod_pow` now works in Montgomery form when the modulus is odd, which every RSA modulus is.
A number `a` stands for `a * R mod m`, with R = 2^(32k) for a modulus of `k` limbs, and a product of two such numbers is reduced by adding the multiple of the modulus that clears its low limb, `k` times, with no division; the code interleaves the multiplication and the reduction a limb at a time (CIOS, in Koç, Acar and Kaliski's terms), in a buffer of `k + 2` limbs that is reused for every product.
Entering the form is a product by `R^2 mod m` and leaving it a product by 1, so a verification with e = 65537, whose 17 bits are read from the top, is 17 squarings, 2 products by the base, those two, and the two divisions that compute `R mod m` and `R^2 mod m`.
`-m^-1 mod 2^32` comes from Newton's iteration on the low limb, as `kera-ecc`'s `Modulus::new` computes it for 64 bits.
An even modulus, which `PublicKey` doesn't refuse but no RSA key has, still squares and multiplies with `rem` after each product.

`rem` is now Knuth's algorithm D (The Art of Computer Programming, volume 2, 4.3.1): it shifts both numbers until the divisor's top bit is set, estimates each limb of the quotient from the top two limbs of the window and corrects it by the third, subtracts, and in the rare case that the estimate was still one too large adds the divisor back.
It serves `R^2 mod m`, the reduction of the base, and the even case, and a divisor of one limb takes a plain loop of 64-bit remainders.

The limbs stay `u32`, with `u64` products, as `mul` has them.
With them a check of `www.google.com`'s chain, one RSA-2048 and one RSA-4096 verification and an ECDSA one, took about 2.5 ms of CPU against 82 before, well under the issue's 5 ms, so `u64` limbs with `u128` products, which would quarter the number of limb products but need `wrapping_mul` to avoid the checked `u128` multiplication's call, were not tried; they are the next step if RSA ever matters again.

Rejected:

- **Barrett reduction** needs a constant of `k + 1` limbs computed once a key, and two products of that size for each reduction, where Montgomery's is one; it would also have to be kept beside the key, or computed for each verification like Montgomery's `R^2 mod m`.
- **Knuth's algorithm D for every product** reduces without a change of form, but each product still pays a division of `2k` limbs by `k`, with its estimate and correction for each limb; Montgomery's reduction is a multiplication by a limb, and `mod_pow` is the only caller that matters.
- **Keeping a key's Montgomery constants in `PublicKey`** would save the two divisions, a small part of a verification, at the cost of a field that every way of building a key has to fill.

The bit-by-bit `rem` is kept, under `#[cfg(test)]`, as `rem_by_bits`, with `mod_pow_by_bits` beside it, and `reduction_tests.rs` holds `rem` and `mod_pow` to them: on random operands of up to 330 bytes over moduli of up to 160, on 3,000 pairs made of the limbs where an estimate goes wrong (0, 1, 2^31 - 1, 2^31, 2^32 - 2, 2^32 - 1), on three dividends that a model of algorithm D in Python found to need the add-back step, and on the edges: a dividend shorter than the modulus, equal to it, twice it, its square, of all ones, and moduli of one limb, of 1, of 2^32 - 1 and 2^32, of all ones and of 2048 and 4096 bits.
Removing the add-back step, the estimate's correction by the third limb, or Montgomery's last subtraction each failed these tests, and the last also failed the vectors for OAEP, PSS and PKCS #1 v1.5, which stay as they were.

The arithmetic is still for public values alone, a key, a signature and a message masked by OAEP's seed, as `lib.rs` says: it branches on its operands, both in the estimate's corrections and in Montgomery's last subtraction, and its time depends on them.
`rem` and `mod_pow` still assert that the modulus isn't zero, and no certificate reaches that assert, since `PublicKey::new` refuses a modulus below 512 bits; the new code adds no assert, and its sums are bounded in comments so that no checked operation can fail.
The crate is still proved memory safe as a whole, with nothing left out, and the new code needed no change for it.
