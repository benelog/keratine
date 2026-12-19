# Decisions

## Rattle's Rust dialect first, contracts where they pay

Every crate starts as `.rs` files in Rattle's Rust dialect.
The dialect turns overflow and out-of-bounds indexing into run-time checks, and Rattle proves the result memory safe with no contracts and no handwritten proofs.
Contracts cost proofs, and a web framework is mostly plumbing whose spec would restate its code.
They go where a precise claim says something a reader can't see at a glance: the HTTP request parser (that it consumes exactly one request, and never reads past the buffer it was given), percent decoding, and the MySQL packet reader.

## Results instead of panics

Rattle has no unwinding, so a panic aborts the process.
In a server that means one bad request kills every request in flight.
So every method that reads request input returns a `Result`: `path_param`, `param_i64`, `body_json`, `body_as`.
`HttpError` converts from any `std::error::Error` with `?`, as a 500 whose message is logged and not sent.
The only `assert!`s are in route registration, which runs at startup, where failing fast is right.

## Standalone `kera-*` crates

SHA, RSA, JSON and, later, TLS are general, and a program that isn't a web app should be able to take them alone.
They depend on nothing but std and each other, and they are named `kera-*` instead of `keratine-*` to say that they are not part of the framework.

## SQLite through C, MySQL in Rattle

SQLite is a storage engine, not a protocol, so the only way to use it is its C library, linked from the amalgamation.
A C shim passes handles as integers and copies text into Rattle slices, so the Rattle side has no raw pointers, and the trusted surface is the shim plus SQLite itself.
A verified program lists `keratine_sqlite` in its `axioms`, and `example-todo` does.
Its `rattle_test` lists `todo` as well: the test harness is a crate of its own, and Rattle's rules want every crate that brings C, through an `extern` block or `cc_deps`, named in the axioms.

The axioms say that each C function is safe at any arguments, which is stronger than what the shim gives: a handle has to be one that SQLite made and that is still open, used by one thread at a time.
Checking every handle against a table in C was rejected, since it would add a lock and global state to a shim meant to do one SQLite call each, to guard calls that only one private module makes.
Writing the handle's life into `requires` clauses was rejected for now: `ffi.rs` is in the dialect, which takes no contracts, and a verdict with axioms refuses an import whose header has a type with ghost parameters, which such a clause would need.

MySQL is a network protocol, and its client side is small: a handshake, two authentication plugins, the text protocol and prepared statements.
Written in Rattle, the code that parses what a server sends is inside what Rattle proves.
Wrapping libmysqlclient was rejected: it brings OpenSSL, zlib and zstd, a CMake build, GPL licensing, and global and thread-local state that Rattle's FFI contracts can't describe.

## MySQL details

- Parameters always go through server-side prepared statements, so a parameter never becomes SQL text.
  The statement is closed after each use; a per-connection cache is a later optimization.
- Multi-statements are off for the connection, and `execute_batch` turns them on for its one call with `COM_SET_OPTION`.
  Stacked queries are then impossible in `query` and `execute`, even with SQL built by concatenation.
- `caching_sha2_password`'s full authentication needs TLS or the server's RSA key.
  Over TLS the password goes as it is, NUL-terminated, inside the encrypted connection, as MySQL's own client sends it.
  Without TLS, the key comes from `server_public_key`, or from the server when `allow_public_key_retrieval` is set, which trusts the network, as Connector/J's option of the same name does.
- TLS is off by default, as it was before it existed, and `tls=preferred` or `tls=required` turns it on.
  MySQL's default is preferred, but its generated certificates name no host, so a default that checks certificates would break every container, and one that doesn't would protect nothing.
  Both modes check the chain, against `tls_ca` or the system's bundle, and the host name unless `tls_verify_host=false`; there is no mode that encrypts without checking, as MySQL's `REQUIRED` does, since anyone on the path could then read the password.
  `preferred` uses TLS if the server's greeting offers it; once SSLRequest is sent, a failed handshake fails the connection, with no fallback to plain TCP.
- DECIMAL, dates and times come back as text, so no precision is lost to a float or a time zone.
  A BIGINT UNSIGNED above `i64::MAX` comes back as text too.

## The server

A fixed set of worker threads each accepts a connection and serves its requests in turn.
That is the simplest model that the std of Rattle supports today: there is no `epoll` wrapper, and `async` I/O would need a runtime.
A kept-alive connection holds its worker until it idles out, so `workers` bounds concurrent connections, not requests.

So a client that stalls holds a worker too, and the timeouts bound the whole of each part, not each read.
The first version had only a timeout per read, of 30 seconds: half a request held a worker for 30 seconds, and a byte every 29 seconds would have held it for days.
Now the head has `head_timeout` (10 seconds) to arrive in all, the body `body_timeout` (60 seconds), and a request that runs out gets a 408.
That still lets as many stalled clients as there are workers stop the server for `head_timeout`, which `notes/load.md` measured.
Only a server that doesn't spend a thread on a waiting connection ends that, which needs readiness I/O that Rattle's std doesn't have yet; until then a proxy in front, which buffers whole requests, is the remedy.

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, and a missing `Host` in HTTP/1.1.

## What is proved about HTTP

Everything that looks at a request's bytes or writes a response's head is plain Rattle with contracts, in `keratine-core/src/wire.rt`, `head.rt` and `percent.rt`, and the build proves each contract against the definitions in `keratine-core/specs/`.
`server.rs` stays in the dialect and only moves bytes between the socket and those functions.
Every function there is `#[total]`: it ends and never panics, whatever the bytes, so no request can abort the server through the parser.

What each contract says, in the words of `specs/`:

- **A head is framed at its first empty line.**
  `Inbox::take_head` returns `Some(head)` only if the bytes it held were `head` followed by what it keeps, and `head` ends in CR LF CR LF with no CR LF CR LF earlier (`IsHead`).
  It returns `None` only if there is no CR LF CR LF in what it holds, and then it keeps everything.
  The search starts where the last one stopped, which the ghost invariant `Clear` makes sound, so a head that arrives a byte at a time is still searched in linear time.
- **A body takes exactly its bytes.**
  `Inbox::take` returns exactly `count` bytes from the front, or nothing.
- **A chunked body is the chunks' data.**
  Each `Data` step took a size line, the data and a CR LF, and nothing else, and the body grew by exactly that data (`ChunkLine`).
  The size line has one to fifteen hexadecimal digits whose value is the data's length, then nothing or an extension after `;`, and no CR, LF or NUL but its CR LF.
  The `Last` step took a size line of 0 and a trailer section: lines with no CR, LF or NUL, then an empty line (`Section`).
  Every other step took nothing, and the body never grows past its limit.
- **An accepted head has no ambiguity.**
  If `parse_head` accepts a head, no LF in it is followed by a space or a tab (`unfolded`), the method is a token, the target starts with `/`, every field's name is a token and its value has no CR, LF or NUL (`AllFields`).
  Every `Content-Length` field gives the same decimal length, and that is the length that `parse_head` returns (`OneLength`); there is no length unless there is such a field.
  No accepted head has both `Content-Length` and `Transfer-Encoding` (`lengths_and_codings`), a chunked one has no length, and an HTTP/1.1 one has a `Host`.
- **No value can add a header to a response.**
  `head_bytes` writes a status line and fields as lines that are not empty and have no CR, LF or NUL, each ended by CR LF, and then an empty line (`Section`).
  A line that has one is left out, so a header value taken from a request can't end its line early, add a header, or end the head and start a body.
- **Percent decoding undoes percent encoding.**
  `percent_encode` and `percent_decode` each return what their twin in `specs/Percent.antt` gives, and `round_trip`'s contract is that decoding what `percent_encode` wrote gives back the text, with or without `+` as a space.

What these claims assume:

- They are about the bytes that the functions are given.
  That `server.rs` passes them what the socket delivered, in order, and serves the request that `parse_head` returned, is plain dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `parse_head` doesn't claim that it accepts every valid head, only what an accepted one is like; tests check that it accepts the usual ones.
  Nor does it claim anything of `Connection` or `Expect`, which only decide whether to keep the connection open or to send `100 Continue`.
- The strings turn into Rust `String`s in `server.rs`, which refuses a name, a value or a target that isn't UTF-8.
- Rattle's own trust base applies: its prover, AnTT, the backend and the library's contracts, as `rattle/docs/THREAT_MODEL.md` describes.

Rejected: proving the request parser equal to a twin of the whole grammar, as `zlib` does for DEFLATE.
The claims above are the ones that stop smuggling and injection, and each is short enough to read in one place; a twin of RFC 9112 would be longer than the parser, and a reader would have to trust it instead.

## TLS: the primitives, then `kera-x509` and `kera-tls`

A TLS 1.3 client, for MySQL on an untrusted network and for outgoing HTTPS.
Its primitives are crates of their own, so that a program takes only what it needs, and issue #8 has the plan.
The first phase, the primitives:

- `kera-sha` has SHA-384 and SHA-512 (one compression function), HMAC-SHA-384, and HKDF-Extract and HKDF-Expand over SHA-256 and SHA-384.
- `kera-aead` has AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, each a key type with `seal` and `open`.
- `kera-ecc` has X25519, ECDH on P-256, and ECDSA P-256 verification.
- `kera-rsa` verifies RSASSA-PSS and RSASSA-PKCS1-v1_5 signatures with SHA-256 and SHA-384.

The second phase is `kera-x509` for certificates and `kera-tls` for the handshake, the key schedule and the record layer, and TLS in the MySQL driver.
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

#### AES-GCM's speed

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

ECDSA verification and the RSA signatures work on public values only, the key, the hash and the signature, so they branch freely.
ECDSA reads uncompressed SEC1 points, checks that they lie on the curve, and reads DER signatures strictly: shortest lengths, positive minimal integers, nothing left over.
PKCS #1 v1.5 builds the one encoding a message has and compares it whole, so it refuses a DigestInfo without its NULL, which Wycheproof calls acceptable.
PSS takes the salt as long as the hash, as TLS 1.3 requires.

### Constant time and wiping

Every function that touches a secret has had its machine code read, in the test harnesses: SHA-1, SHA-256, SHA-384 and SHA-512 with their block buffers and padding, HMAC and HKDF, the AEADs, X25519 and P-256 ECDH, and `kera-tls`'s key schedule, key exchange and record protection.
`tools/constant-time.sh` lists their conditional jumps, calls and indexed accesses, `tools/constant-time.txt` is the listing as it was last read, and `tools/README.md` says how to read it and how to run the check again after a compiler change, so that only what changed has to be read.
In SHA-2, HMAC and HKDF, which use wrapping arithmetic, the only conditional jumps are the stack check, loop counters, overflow and bounds checks of public indices (multiplications such as `i * 4`, unrolled with a constant `i`, that the compiler didn't fold), the lengths of keys and messages, and the allocator's paths on a buffer's size.
Their only indexed accesses are the message schedule and the round constants by the round's counter, and the allocator's tables by size class, so nothing there had to change.
In `kera-tls`, the key schedule branches on the hash's kind, on lengths and on `Result`s; removing a record's padding branches on the plaintext's last bytes, as RFC 8446 (5.4) allows.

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
- In `kera-ecc`, the clamped copy of an X25519 scalar and the limbs of a P-256 scalar, after the ladder.
- In `kera-tls`, the X25519 and P-256 scalars in `ClientSecrets`, the shared secret, every secret of the key schedule from the early secret to the application traffic secrets, kept in a `Secret` that wipes itself, the traffic keys and IVs as they are expanded, and each direction's IV.

What isn't:

- Copies that a move leaves behind: moving a value copies its bytes, and only the place where it is dropped is wiped, so `Sha256::finish(self)` leaves a copy of the hasher in its caller's frame.
  A `Vec` moves only its pointer, which is why `Secret` holds one.
- Registers and stack slots of the computations, such as the ladders' points, the AES and ChaCha20 states, GHASH's accumulator, and values returned by value, such as a digest or the shared secret before `kera-tls` wraps it.
  Later calls reuse that stack, but nothing clears it on purpose.
- What a caller holds: a key passed to `Aes128Gcm::new` or `hmac_sha256` is the caller's to wipe, and plaintexts aren't wiped.
- Memory that a `Vec` gave back as it grew; the secrets are made at their full length, so theirs don't grow.

### `kera-x509`

`kera-x509` reads a certificate's DER into what server authentication needs: names as their encoded bytes, validity as Unix seconds, the key (RSA, or P-256), basicConstraints, keyUsage, extKeyUsage and subjectAltName's dNSNames and iPAddresses.
It knows RSA PKCS #1 v1.5 and RSASSA-PSS with SHA-256 or SHA-384, and ECDSA with SHA-256 or SHA-384 by a P-256 key; any other algorithm or key is read and then refused when a signature by it is checked, so a bundle's anchors with other keys are kept and do no harm.
The DER reader is strict: one-byte tags, definite lengths in their shortest form, nothing left over, and a certificate of at most 64 KiB.
The parser doesn't recurse; the path search recurses at most eight intermediates deep, takes at most 16 certificates from a server, and checks at most 64 signatures, so a server that sends many certificates with the same names can't make it slow.

The search goes from the leaf through any intermediate whose subject is the issuer wanted, so the order the server sends and an extra or cross-signed certificate don't matter, and it stops at the first anchor whose subject matches and whose key verifies.
Each certificate on the path has to be within its dates and have no critical extension that the crate doesn't read; each intermediate has to be a CA by basicConstraints, have keyCertSign if it has keyUsage, and allow the intermediates below it by its pathLenConstraint.
An anchor is a name and a key, as RFC 5280 treats it: its dates and its own signature aren't checked, but one that says it isn't a CA signs nothing.
A leaf that is itself an anchor, byte for byte, is trusted as it is, which is how a test or a private server pins one self-signed certificate.

Host names follow RFC 6125: a dNSName matches exactly, ignoring ASCII case and a trailing dot, or by a wildcard that is the whole leftmost label and stands for one label, with at least two labels after it.
An IP address matches only an iPAddress, and the subject's common name is never used.
Rejected: the common-name fallback, which RFC 6125 discourages and browsers dropped, and which would let `MySQL_Server_..._Certificate` look like a host name.
Names are compared as bytes, not by RFC 5280's normalization, since issuers encode a child's issuer name by copying their own subject, and normalization brings Unicode case folding into the trusted path.
Revocation (CRL and OCSP) was left out: it needs network fetches during a handshake, and a client that ignores a fetch that fails, as most do, gains little; nameConstraints and certificate policies were left out too, so an intermediate with critical nameConstraints is refused rather than half-checked.

Many public chains need a P-384 key, which `kera-ecc` doesn't have: `github.com`, `example.com` and `www.rfc-editor.org` fail with "an issuer's key is of an unsupported kind", while `www.google.com`, whose chain is RSA up to a P-256 leaf, passes.
P-384 verification is the next step for outgoing HTTPS; it needs a six-limb field and a longer DER signature form in `kera-ecc`.

The tests use a small PKI made with OpenSSL 3.5 for them (an RSA root with a GeneralizedTime notAfter, a P-256 intermediate signed with RSA-PSS and a path length of 0, leaves signed with ECDSA SHA-256 and SHA-384), pasted in as PEM constants with the script in a comment, and RFC 8448's self-signed RSA certificate.
They cover the good chains and each refusal: expired and not yet valid, wrong host, a changed signature and a changed name, an intermediate that isn't a CA, an unknown algorithm (ECDSA with SHA-512), a path too long for pathLenConstraint, a missing intermediate or anchor, and every truncation of a certificate's DER.

### `kera-tls`

`kera-tls` is a TLS 1.3 client over any `Read + Write`: `connect(stream, &config)` runs the handshake and gives a `TlsStream`, which reads and writes application data.
It offers TLS_AES_128_GCM_SHA256, TLS_CHACHA20_POLY1305_SHA256 and TLS_AES_256_GCM_SHA384, in that order, since RFC 8446 makes the first mandatory and `kera-aead` seals it at least as fast as ChaCha20 ("AES-GCM's speed"); the groups X25519 and secp256r1, with a share for X25519 only; and the signature schemes ecdsa_secp256r1_sha256, rsa_pss_rsae_sha256 and rsa_pss_rsae_sha384, plus rsa_pkcs1_sha256 and rsa_pkcs1_sha384, which RFC 8446 lets a client list for certificates and which CertificateVerify may not use.
It sends server_name for a DNS name and never for an address, and uses middlebox compatibility mode: a random 32-byte session id and a ChangeCipherSpec before its second flight.

A HelloRetryRequest may ask for secp256r1's share, for a cookie, or both; one that asks for a group that wasn't offered, or for X25519 again, is refused with illegal_parameter.
Sending only an X25519 share costs a round trip with a server that wants P-256, and MySQL 8.4 is one: its OpenSSL setup offers P-256 and not X25519, and refuses a client that offers only X25519 with handshake_failure.
Sending both shares at once was rejected for now, since it would add a P-256 scalar multiplication to every connection, including the many to servers that take X25519, to save a round trip on a connection that a pool keeps.
So `kera-ecc` gained ECDH on P-256 in this phase: field arithmetic modulo p in four 64-bit limbs whose carries and reductions are taken by masks, the complete addition formulas of Renes, Costello and Batina (2016, Algorithm 4), which need no case for infinity or for doubling, and a Montgomery ladder with swaps by masks.
It is tested against RFC 5903's group-19 example and RFC 8448's HelloRetryRequest trace; the formulas were first checked in Python against affine arithmetic.
The disassembly of `kera_ecc_test`'s harness was read as for phase 1: in `p256_ecdh`'s `mul`, `select`, `add_limbs`, `subtract_limbs`, `conditional_swap` and `point_add` the only conditional jump is the stack check; `ladder` adds its loop counter and the bounds check of `scalar[i / 64]`, `invert` the bits of its public exponent, and `scalar` and `multiply` the verdicts on a scalar out of range and on a Z of zero.

The transcript is kept as the bytes of every handshake message and hashed when a hash is needed, five or six times in a handshake of a few kilobytes; a running hash would need hashers that can be cloned and would complicate the HelloRetryRequest rewrite to message_hash.
Messages may span records and records may hold several messages, but none may span a change of keys.
A record of more than 2^14 + 256 bytes, or a plaintext of more than 2^14 + 1, is refused with record_overflow; padding is removed by scanning from the end; a handshake message is at most 256 KiB.
Every error that this client detects sends its alert, under the keys of the moment, before the error is returned: a certificate error maps to certificate_expired, unknown_ca, unsupported_certificate, certificate_unknown or bad_certificate.
After the handshake, NewSessionTicket is read and ignored, KeyUpdate changes the server's key and, if asked, the client's, and close_notify ends `read` with 0.
A stream that ends without close_notify is an error of kind `UnexpectedEof`, since the data could have been cut; `www.google.com` closes that way after `Connection: close`, so an HTTP client has to rely on the response's own length.
`close` sends close_notify; dropping a `TlsStream` sends nothing, since a write in `drop` could block.

Rejected, for the first version: TLS 1.2 and older, whose CBC suites and RSA key exchange are the parts that broke; session resumption and 0-RTT, whose early data can be replayed and which a pooled connection gains little from; client certificates, so a CertificateRequest gets an empty Certificate; record padding on send; and server-side TLS, which a reverse proxy does better for now.
`TlsConfig::insecure_skip_verification` turns off the chain and host checks, but CertificateVerify is still checked against the leaf's key; it exists for tests.

Secrets are the X25519 and P-256 scalars, the key schedule's secrets and the traffic keys.
X25519, P-256 ECDH and the AEADs aim at constant time as their crates describe, SHA-2, HMAC and HKDF use wrapping arithmetic with no branch on their data, which their disassembly confirms ("Constant time and wiping"), and Finished is compared by `equal_in_constant_time`.
Not constant time: removing a record's padding, whose length the peer chose and RFC 8446 (5.4) allows to show, and everything about certificates and signatures, which are public.
Secrets are wiped from memory when they are dropped, within the limits that "Constant time and wiping" gives.

The tests replay RFC 8448's traces against the client.
Section 3, the simple 1-RTT handshake, is checked step by step (HKDF labels, X25519, every secret of the key schedule, both Finished values, the traffic keys and IVs, and the protection of each record) and then whole: with the trace's ClientHello, randoms and key, fed the server's records, the client writes the trace's records byte for byte, its application data and close_notify included, and reads the server's.
Section 5, the HelloRetryRequest to P-256, is replayed whole in the same way.
Hand-made servers cover the rest: a changed record, a wrong Finished, a forged CertificateVerify, an untrusted, expired or misnamed certificate, a server without TLS 1.3, a retry for a group not offered, a retry with only a cookie, an oversized record, an alert from the server, and messages split across records after a ChangeCipherSpec; each checks the alert that the client sends.
`bazel run //kera-tls:live_check -- www.google.com 443` fetches a page with the system's bundle, and so do runs that offer each suite alone.
