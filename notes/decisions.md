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
This follows Spider Silk's `silk-json`.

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
  Without TLS, the key comes from `server_public_key`, or from the server when `allow_public_key_retrieval` is set, which trusts the network, as Connector/J's option of the same name does.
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

## TLS: the primitives first, then `kera-tls`

A TLS 1.3 client, for MySQL on an untrusted network and for outgoing HTTPS.
Its primitives are crates of their own, so that a program takes only what it needs, and issue #8 has the plan.
The first phase, the primitives, exists:

- `kera-sha` has SHA-384 and SHA-512 (one compression function), HMAC-SHA-384, and HKDF-Extract and HKDF-Expand over SHA-256 and SHA-384.
- `kera-aead` has AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, each a key type with `seal` and `open`.
- `kera-ecc` has X25519 and ECDSA P-256 verification.
- `kera-rsa` verifies RSASSA-PSS and RSASSA-PKCS1-v1_5 signatures with SHA-256 and SHA-384.

Still to come are `kera-x509` for certificates and `kera-tls` for the handshake, the key schedule and the record layer.
HKDF-Expand-Label belongs to `kera-tls`, since its label format is TLS's own.

Each crate is tested against the vectors of its specification (FIPS 180-4 and 197, the GCM specification, RFC 4231, 5869, 7748 and 8439) and against Wycheproof cases copied into the tests as hexadecimal constants, with the file and the tcId, since a test can't fetch them and Rattle has no `include_bytes!`.
Every crate is proved memory safe, with no module left out.

`seal` returns a `Result`, where the plan had a plain `Vec`, because a plaintext longer than one nonce may cover would wrap the block counter, and a panic would abort the process.
`open` checks the tag before it decrypts, and returns no plaintext when the tag is wrong.

The ciphers and X25519 handle secrets, so they have to run in constant time, which Rattle can't prove; that is a tested goal, not a claim.
AES uses no table: its S-box is the inverse in GF(2^8), computed as x^254 by multiplications that pick their terms with masks, on eight bytes packed in a `u64`, then the affine map.
GHASH multiplies with masks over the 128 bits, Poly1305 uses fixed 26-bit limbs and picks its last reduction by a mask, X25519 is a Montgomery ladder with swaps by masks over 51-bit limbs, and tags are compared by OR-ing the XOR of every byte.
Rust's dialect checks every `+` and `*` for overflow, and each check is a conditional jump on the operands, which here are secret.
Such a jump never fires, but it is still a branch on a secret, so the limb arithmetic of Poly1305 and of X25519's field uses `wrapping_*`, with comments that bound each sum.
The check was by reading the disassembly of the test harnesses that `bazel test` builds, function by function, with `nm` for the addresses and `objdump -d` for the code.
In `aes::multiply`, `aes::sub_bytes8`, `gcm::multiply`, `poly1305::block`, `chacha20::quarter_round`, `field25519`'s operations, `conditional_swap` and the ladder, the only conditional jumps left are the stack check, loop counters, and bounds and index arithmetic over public counts.
The u128 product, `core::ops::mul::impl-Mul-for-u128::mul`, does all three of its partial products whatever the values, and `wrapping_mul` on `u128` compiles inline with no check.
That holds for this compiler and these builds; another optimizer could change it, so the check has to be repeated when the compiler changes.
A test of timing was left out, since on a shared machine it would fail at random or prove nothing.

Rejected: bitsliced AES, which is faster but whose S-box circuit of more than a hundred gates is hard to check by eye; tables, which leak through the cache.
The price is speed: in the test harness, AES-128-GCM seals about 1.7 MB a second, ChaCha20-Poly1305 about 44.
If AES's speed matters to MySQL over TLS, a bitsliced AES and a GHASH by constant-time multiplication of 64-bit halves are the next step, or Rattle's `asm fn` with AES-NI and PCLMULQDQ.
`TLS_CHACHA20_POLY1305_SHA256` is the faster suite until then.

ECDSA verification and the RSA signatures work on public values only, the key, the hash and the signature, so they branch freely.
ECDSA reads uncompressed SEC1 points, checks that they lie on the curve, and reads DER signatures strictly: shortest lengths, positive minimal integers, nothing left over.
PKCS #1 v1.5 builds the one encoding a message has and compares it whole, so it refuses a DigestInfo without its NULL, which Wycheproof calls acceptable.
PSS takes the salt as long as the hash, as TLS 1.3 requires.
