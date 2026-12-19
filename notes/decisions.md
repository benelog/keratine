# Decisions

## Rattle's Rust dialect first, contracts where they pay

Every crate starts as `.rs` files in Rattle's Rust dialect.
The dialect turns overflow and out-of-bounds indexing into run-time checks, and Rattle proves the result memory safe with no contracts and no handwritten proofs.
Contracts cost proofs, and a web framework is mostly plumbing whose spec would restate its code.
They go where a precise claim says something a reader can't see at a glance: the HTTP request parser (that it consumes exactly one request, and never reads past the buffer it was given), percent decoding, and the MySQL packet reader ("What is proved about MySQL").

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
  Each connection keeps the statements it prepared, by their SQL text, so a statement used again skips COM_STMT_PREPARE and its round trip.
  It keeps at most `statement_cache` of them (64 by default), and no more than the server's `max_prepared_stmt_count`, which it reads when it connects; the one used longest ago is closed to make room, and all are closed when the connection is dropped.
  The map's hasher has a random key, since an application may build SQL from input and a fixed seed would let a client fill one bucket.
  If the server says a kept statement is gone (error 1243, or 1615 to prepare again), the driver prepares it again and retries, which is safe because the execution failed; if the server is full (1461), it closes every statement it keeps and tries once more.
  `statement_cache=0` closes each statement after its one use, as the driver did before.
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

## What is proved about MySQL

Everything that looks at the bytes a MySQL server sends is plain Rattle with contracts, in `keratine-mysql/src/frame.rt`, `fields.rt`, `rows.rt` and `replies.rt`, and the build proves each contract against the definitions in `keratine-mysql/specs/`.
`packet.rs` stays in the dialect and only moves bytes between the socket (or TLS) and an `Inbox`, and `connection.rs` decides what to send and turns the values that `rows.rt` splits out into `Value`s.
Every function in those four modules is `#[total]`: it ends and never panics, whatever the bytes, so no server and nothing on the network between can abort the program there.
This matters most when TLS is off, since then anyone on the path can write those bytes.

What each contract says, in the words of `specs/`:

- **A packet is its frames, and nothing more.**
  `Inbox::take_packet` returns a payload only if the bytes it held were `bytes` followed by what it keeps, and `bytes` are frames numbered from the sequence number it was given, each a 3-byte length, that number and exactly that many bytes, where every frame but the last carries 0xffffff bytes and the last fewer, and the payload is their bodies joined (`Packet`).
  It moves the sequence number past those frames, counting modulo 256.
  When it returns nothing, or refuses a frame that has another number, it keeps every byte and the number as they were.
  `frame::frame`, which frames what the driver sends, gives exactly such bytes for its payload, so a payload of 0xffffff bytes is followed by an empty frame.
- **A field takes exactly its bytes.**
  Each read of `Reader`, whose contracts see it as the bytes not yet read, takes a front of what is left and leaves the rest: `take` takes `count` bytes or refuses, and nothing is read past the end of the payload.
  A 2-, 3-, 4- or 8-byte integer is that many bytes, the lowest first (`Int`).
  A length-encoded integer is one byte below 0xfb, or 0xfc, 0xfd or 0xfe and then two, three or eight bytes (`LenInt`); 0xfb is NULL where a text row allows it, and 0xff is refused.
  A length-encoded string is such an integer and then exactly that many bytes (`LenBytes`); a length past the end of the payload is refused.
- **A row has one value per column, or is refused.**
  `text_row` returns exactly as many cells as the result has columns, and the payload is exactly those cells one after another, each 0xfb for NULL or a length-encoded string, with nothing left over (`TextRow`).
  `binary_row` returns one cell per column type, and the payload is 0x00, a NULL bitmap of `(columns + 9) / 8` bytes, and then exactly the values that aren't NULL, each as its column's type says: the fixed size of the integer and float types, a length byte and that many bytes for dates and times, or a length-encoded string (`BinaryValues`).
  A row with a byte too many or too few is refused, where the old reader ignored what was left.

What these claims assume:

- They are about the bytes that the functions are given.
  That `packet.rs` passes `Inbox` what the transport delivered, in order, and hands each payload to the parser that the protocol's state calls for, is dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `binary_row` doesn't claim which cells are NULL: that a cell is `None` exactly when its bit in the bitmap is set is tested, not proved.
  Nor do the contracts say anything of the values' meaning: turning a cell into an integer, a float, a date's text or a string is `connection.rs`, in the dialect, from cells whose sizes the contracts fixed.
- `replies.rt` (the greeting, OK, ERR, EOF, column definitions, the reply to COM_STMT_PREPARE and a switch of plugin) claims only that it is total; each field it reads is read through `Reader`, so the field claims above hold for it.
- None of this makes a server honest: a server, or anyone on a network without TLS, can still send wrong values in well-formed packets.
- Rattle's own trust base applies, as for HTTP.

Rejected: reading a packet with `read_exact` on the socket and the framing beside the IO, as before, which left the length, the sequence number and the continuation to dialect code that no contract stated.
A take that returns nothing until a whole packet has arrived lets the framing be a pure function of the bytes; `packet.rs` reads at least 16 KiB at a time, and more when more is waiting, so a packet of many frames isn't taken apart again for every read.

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
It offers TLS_CHACHA20_POLY1305_SHA256, TLS_AES_128_GCM_SHA256 and TLS_AES_256_GCM_SHA384, in that order, since `kera-aead`'s ChaCha20 is much the faster; the groups X25519 and secp256r1, with a share for X25519 only; and the signature schemes ecdsa_secp256r1_sha256, rsa_pss_rsae_sha256 and rsa_pss_rsae_sha384, plus rsa_pkcs1_sha256 and rsa_pkcs1_sha384, which RFC 8446 lets a client list for certificates and which CertificateVerify may not use.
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
X25519, P-256 ECDH and the AEADs aim at constant time as their crates describe, SHA-2, HMAC and HKDF use wrapping arithmetic with no branch written on their data (their disassembly wasn't read in this phase), and Finished is compared by `equal_in_constant_time`.
Not constant time: removing a record's padding, whose length the peer chose and RFC 8446 (5.4) allows to show, and everything about certificates and signatures, which are public.
Secrets are not wiped from memory when they are dropped.

The tests replay RFC 8448's traces against the client.
Section 3, the simple 1-RTT handshake, is checked step by step (HKDF labels, X25519, every secret of the key schedule, both Finished values, the traffic keys and IVs, and the protection of each record) and then whole: with the trace's ClientHello, randoms and key, fed the server's records, the client writes the trace's records byte for byte, its application data and close_notify included, and reads the server's.
Section 5, the HelloRetryRequest to P-256, is replayed whole in the same way.
Hand-made servers cover the rest: a changed record, a wrong Finished, a forged CertificateVerify, an untrusted, expired or misnamed certificate, a server without TLS 1.3, a retry for a group not offered, a retry with only a cookie, an oversized record, an alert from the server, and messages split across records after a ChangeCipherSpec; each checks the alert that the client sends.
`bazel run //kera-tls:live_check -- www.google.com 443` fetches a page with the system's bundle, and so do runs that offer each suite alone.
