# Decisions: certificates and TLS

One part of the decisions; `notes/decisions.md` lists the others.
The primitives under these two crates are in `crypto.md`.

## `kera-x509`

`kera-x509` was Keratine's own X.509 crate, and it is gone (#32).
rustls-webpki checks every chain, host and signature since #25, as "rustls-webpki in place of kera-x509" says, and the last thing that `kera-tls` took from the crate, `TrustAnchors`, now lives in `kera-tls` itself.
What this section says of the crate's checker is kept for the reasons behind it; its test chains run through webpki in `kera-webpki-algs/chains`, whose tests keep the OpenSSL script that made them.

`kera_tls::TrustAnchors` reads a PEM bundle, the system's (`SYSTEM_BUNDLE`) or a file's, with rustls-pki-types' PEM reader, `CertificateDer::pem_slice_iter`, and turns each certificate into webpki's `TrustAnchor` with `webpki::anchor_from_trusted_cert`, once, when the bundle is read.
So webpki's parser is the only X.509 parser on a program's path, where the bundle used to go through `kera-x509`'s full parser only for its DER to be handed to webpki.
A `CERTIFICATE` block that webpki can't read is skipped and counted, since a system bundle may hold some; other blocks, such as a private key, and text between blocks are passed over; a text that isn't PEM, a block with no end line or a body that isn't base64, is an error.
Its error is `kera_tls::AnchorsError`, of its own and not a variant of `TlsError`, since reading a file of anchors is no part of a connection: `Io`, `Pem`, and `Certificate` for one given to `add` that webpki can't read.
`TlsConfig::new` takes the anchors as they are, in an `Arc`, and converts nothing.
Rejected: keeping a length limit on the text, as `kera-x509` had at 16 MiB, since the bundle is the program's configuration and not a peer's data, and pki-types bounds a block at 256 MiB.

The rules of the check are webpki's now, and "What changes in kera-tls" lists what a server meets that it didn't.
The crate's checker searched from the leaf through any intermediate whose subject was the issuer wanted, at most eight intermediates deep, over at most 16 certificates from a server and 64 signatures, and matched a host by RFC 6125 against subjectAltName alone.
Rejected there: the common-name fallback, which RFC 6125 discourages and browsers dropped, and which would let `MySQL_Server_..._Certificate` look like a host name; and comparing names by RFC 5280's normalization and not as bytes, since issuers encode a child's issuer name by copying their own subject, and normalization brings Unicode case folding into the trusted path.

Revocation (CRL and OCSP) is left out, as it was: it needs network fetches during a handshake, and a client that ignores a fetch that fails, as most do, gains little.

Many public chains need a P-384 key: `github.com`, `example.com` and `www.rfc-editor.org` failed with "an issuer's key is of an unsupported kind", while `www.google.com`, whose chain is RSA up to a P-256 leaf, passed.
So `kera-ecc` gained ECDSA P-384 verification (issue #9), which `kera-webpki-algs` now gives to webpki, and all four pass the live check.
A P-384 signature still fits DER's short length form: its SEQUENCE holds at most 2 + 49 + 2 + 49 = 102 bytes, and DER forbids the long form below 128, so the reader stays as strict as for P-256 and refuses Wycheproof's long-form cases; only P-521 would need the long form.
P-384 is tested against 60 cases of Wycheproof's `ecdsa_secp384r1_sha384_test.json`, up to three of each kind by result and flags and the cases about lengths in the long form, overflowing lengths, padded integers and non-minimal tags.
All 504 of that file's cases passed once in a scratch program, which isn't kept, since the tests can't read the file.
P-384 ECDH as a key-exchange group was left out: no server met so far asks for it, and a constant-time six-limb field would need its own reading of the disassembly.

The crate's tests use a small PKI made with OpenSSL 3.5 for them (an RSA root with a GeneralizedTime notAfter, a P-256 intermediate signed with RSA-PSS and a path length of 0, leaves signed with ECDSA SHA-256 and SHA-384), pasted in as PEM constants with the script in a comment, and RFC 8448's self-signed RSA certificate.
A second PKI, made the same way, has a P-384 root and intermediate that sign with SHA-384, a P-256 leaf that the intermediate signs with SHA-384, a P-384 leaf that it signs with SHA-256, and a self-signed P-521 root whose key is read as unsupported.
They cover the good chains and each refusal: expired and not yet valid, wrong host, a changed signature and a changed name, an intermediate that isn't a CA, an unknown algorithm (ECDSA with SHA-512), a path too long for pathLenConstraint, a missing intermediate or anchor, and every truncation of a certificate's DER.
`kera-webpki-algs/chains` runs the same chains through webpki, with what each test expects in webpki's terms, so they stay when the crate goes.

## `kera-tls`

`kera-tls` is a TLS 1.3 client over any `Read + Write`: `connect(stream, &config)` runs the handshake and gives a `TlsStream`, which reads and writes application data.
It is a server too since #38, as "The server's side (#38)" below says; what follows here is the client's.
It offers TLS_AES_128_GCM_SHA256, TLS_CHACHA20_POLY1305_SHA256 and TLS_AES_256_GCM_SHA384, in that order, since RFC 8446 makes the first mandatory and `kera-aead` seals it at least as fast as ChaCha20 ("AES-GCM's speed" in `crypto.md`); the groups X25519 and secp256r1, with a share for X25519 only; and the signature schemes ecdsa_secp256r1_sha256, ecdsa_secp384r1_sha384, rsa_pss_rsae_sha256 and rsa_pss_rsae_sha384, plus rsa_pkcs1_sha256 and rsa_pkcs1_sha384, which RFC 8446 lets a client list for certificates and which CertificateVerify may not use.
A TLS 1.3 ECDSA scheme names the curve as well as the hash, so a CertificateVerify whose scheme's curve isn't the leaf key's is refused with illegal_parameter, even where the signature would verify as X.509's ECDSA does.
It sends server_name for a DNS name and never for an address, and uses middlebox compatibility mode: a random 32-byte session id and a ChangeCipherSpec before its second flight.

ALPN (RFC 7301) is offered when `TlsConfig::alpn_protocols` names protocols, and `TlsStream::alpn_protocol` gives the server's choice.
The names are checked before the ClientHello is built, each 1 to 255 bytes, and a configuration that breaks that fails with internal_error before anything but the alert is sent, since a builder that returned a `Result` would burden every caller for a mistake in code.
EncryptedExtensions' answer has to name exactly one protocol, of those offered: an answer to an offer that wasn't made is unsupported_extension, a protocol that wasn't offered illegal_parameter, and a list of any other length or an empty name decode_error.
A server may choose none, and then the stream has `None`; deciding whether to go on is the caller's, as RFC 7301 leaves it.
EncryptedExtensions now refuses an extension that comes twice, with illegal_parameter, as ServerHello already did; the others are still checked for form and ignored, since a server that used server_name sends it back empty.
`TlsStream::buffered` says how much decrypted data hasn't been read, so that a caller that keeps the connection can tell that the server sent more than a response.
The tests check the extension in the ClientHello, names that can't be sent, and each answer and refusal of `read_encrypted_extensions`; the trace replays offer nothing, since RFC 8448's handshake has no ALPN.
On 20 December 2026, `live_check` offered `http/1.1` to `www.google.com` and `github.com`, and both chose it.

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
A `read` that the stream underneath stops with `WouldBlock`, as a non-blocking socket or a read timeout does, returns that error and leaves the stream usable (#45): what came of a record stays in the record layer, and the next `read` goes on from it, and `TlsStream::is_mid_record` says whether part of one is waiting.
Before, any error failed the stream for good, so a reader could not take only what had come; `keratine-client`'s HTTP/2 connection reads that way, so that it holds its lock only while bytes that have come are taken ("Streams from several threads" in `http2.md`).
Any other error still fails the stream, and so does a `WouldBlock` in the handshake or in a write, where a record can't be taken back.
A test replays RFC 8448's trace with `WouldBlock` in the middle of the NewSessionTicket, after it, and in the middle of the data record, and reads the data whole.

Rejected, for the first version: TLS 1.2 and older, whose CBC suites and RSA key exchange are the parts that broke; session resumption and 0-RTT, whose early data can be replayed and which a pooled connection gains little from; client certificates, so a CertificateRequest gets an empty Certificate; and record padding on send.
Server-side TLS was rejected here too, as what a reverse proxy did better; a browser speaks HTTP/2 only over TLS, so a server without a proxy needed it, and #38 added it.
`TlsConfig::insecure_skip_verification` turns off the chain and host checks, but CertificateVerify is still checked against the leaf's key; it exists for tests.

Secrets are the X25519 and P-256 scalars, the key schedule's secrets and the traffic keys.
X25519, P-256 ECDH and the AEADs aim at constant time as their crates describe, SHA-2, HMAC and HKDF use wrapping arithmetic with no branch on their data, which their disassembly confirms ("Constant time and wiping" in `crypto.md`), and Finished is compared by `equal_in_constant_time`.
Not constant time: removing a record's padding, whose length the peer chose and RFC 8446 (5.4) allows to show, and everything about certificates and signatures, which are public.
Secrets are wiped from memory when they are dropped, within the limits that "Constant time and wiping" in `crypto.md` gives.

The tests replay RFC 8448's traces against the client.
Section 3, the simple 1-RTT handshake, is checked step by step (HKDF labels, X25519, every secret of the key schedule, both Finished values, the traffic keys and IVs, and the protection of each record) and then whole: with the trace's ClientHello, randoms and key, fed the server's records, the client writes the trace's records byte for byte, its application data and close_notify included, and reads the server's.
Section 5, the HelloRetryRequest to P-256, is replayed whole in the same way.
Hand-made servers cover the rest: a changed record, a wrong Finished, a forged CertificateVerify, an untrusted, expired or misnamed certificate, a server without TLS 1.3, a retry for a group not offered, a retry with only a cookie, an oversized record, an alert from the server, and messages split across records after a ChangeCipherSpec; each checks the alert that the client sends.
A CertificateVerify by a P-384 leaf, signed with OpenSSL, is accepted under ecdsa_secp384r1_sha384 and refused under ecdsa_secp256r1_sha256.
`bazel run //kera-tls:live_check -- www.google.com 443` fetches a page with the system's bundle, and so do runs that offer each suite alone, and runs against `github.com`, `example.com` and `www.rfc-editor.org`, whose chains need P-384.

## A handshake's cost, and why it is neither cached nor resumed (#48)

Every connection of the client is a full handshake, which til felt: its database, Turso, closes a connection that has rested for 4 to 5 seconds, and a page over a new one took about 45 ms more than the Go version it replaced.
Two remedies were weighed: remembering a chain that was verified, keyed by the Certificate message and the host name, and resuming with a PSK from a NewSessionTicket (RFC 8446, 2.2).
Neither was built.

`TlsStream::handshake_times` gives how long the parts of the handshake took, by the clock as it ran: the key exchange (drawing the scalars, the key share and ECDH), the chain (reading the certificates and webpki's check of path, signatures and name), CertificateVerify, the key schedule (HKDF, both Finished and the traffic keys), and the whole, network included.
It costs a few readings of the clock a handshake, and `live_check` prints it for each of `--connections N`.
On 20 December 2026, with `kera-rsa` as it was before #47 (its `rem` still reduces one bit at a time), the medians of seven connections each were, in ms:

| Host, chain | Key exchange | Chain | CertificateVerify | Key schedule |
|---|---|---|---|---|
| `api.turso.tech`, RSA-2048 throughout | 0.8 | 36.7 | 17.1 | 0.4 |
| `www.google.com`, a P-256 leaf under RSA-2048 and RSA-4096 | 1.1 | 86.5 | 0.9 | 0.4 |
| `github.com`, P-256 and P-384 throughout | 0.6 | 3.3 | 0.9 | 0.3 |

So today RSA is nearly all of a handshake's computation: Turso's 55 ms is two RSA-2048 verifications in the chain and a third in CertificateVerify, about 17 ms each, which is the size of til's 45 ms.
The remedy for that is #47, which makes RSA itself fast and so speeds the first connection and CertificateVerify too, which a cache can't.
Its target, Google's chain in under 5 ms, is 17 times faster than the 86.5 ms here; at that ratio Turso's chain would take about 2 ms and its CertificateVerify 1, and the whole computation about 4 ms, the same as `github.com`'s, whose signatures are ECDSA and already fast, at 5 ms.
That is a few milliseconds against a handshake's round trip of tens to hundreds, so by the issue's own rule neither remedy pays for itself.

Rejected:

- **A cache of verified chains** would save the chain's 2 to 3 ms, after #47.
  It would hold a decision of trust in memory, which has to end with the chain's earliest `notAfter`, a bound of its own and a change of anchors, and be shared by every `TlsConfig`, since `keratine-client` and the drivers make one for each connection; that is code to get wrong, for little.
- **PSK resumption** would save the chain and CertificateVerify, 3 to 4 ms after #47, and no round trip, since `psk_dhe_ke` still needs one and 0-RTT stays rejected for its replays.
  It is the larger change: tickets kept across connections are secrets to wipe and to list in `tools/constant-time.txt`, and the binder, the early secret, a ticket's age and the fallback to a full handshake all need tests against RFC 8448's resumed trace.
  A ticket also links a client's connections to each other, which a full handshake doesn't.

Should #47 fall well short of its target, `live_check api.turso.tech 443 --connections 5` shows it in one command, and the cache is the remedy to take first, being the smaller.
The projection held: with #47, at a load average of 27 to 41, Turso's chain took a median of 1.16 ms and its CertificateVerify 0.61, and Google's chain 2.57, so the computation of Turso's handshake fell from 55 ms to about 2.6, below the 4 projected, and neither remedy is needed; `notes/load.md` ("A TLS client's handshake, by part") has the figures.

One part was taken: `ClientSecrets::generate` computed a P-256 public key on every connection only to check that the scalar was in range, a multiplication that only a HelloRetryRequest for secp256r1 needs.
It now checks the range with `kera_ecc::p256_secret_is_valid`, which compares by masks as the scalar's reader does, and the key exchange went from about 1.5 ms to 0.6.

## The server's side (#38)

`kera-tls` answers a TLS 1.3 handshake as well as making one.
`ServerConnection` is the server's side of one connection as a state machine that holds no stream: `received(bytes)` takes what arrived, in pieces of any size, and handles every record that they make whole; `output()` and `output_sent(count)`, or `take_output()`, give what to send; `read` and `write` move application data once `is_handshaking()` is false.
`keratine-core`'s server parks a connection that waits for bytes and gives its thread away (#39), so nothing in the state machine reads or writes, and nothing in it waits.
`accept(stream, &config)` wraps it over a stream that blocks, as `connect` does for the client, and gives a `ServerStream`, whose `read` keeps a connection usable after a `WouldBlock`, as `TlsStream`'s does since #45, and whose `is_mid_record` says whether part of a record waits.
`record.rs` is split for it: `RecordLayer` frames, protects and reassembles with no stream under it, and `Records` puts it over a stream for the client and `accept`, so both sides share one record layer, one key schedule and one record protection.
The client was not reshaped into a state machine of its own, which the issue left to the work: nothing needs it yet, and #45's `WouldBlock` lets a reader of the client take only what has come.

**Ours, not a port of rustls.**
"rustls → kera-tls: not yet" in `crypto.md` stopped the port at `Arc<dyn Trait>` and named server-side TLS as the reason to try again, so on 20 December 2026 rustls 0.23.49 was compiled again with the compiler bootstrapped on 19 December, unproved, with the shims that #24 used and rustls-webpki 0.103.17, which 0.23 needs.
The dialect has `Arc<dyn T>` now: a small program that keeps an `Arc<dyn Trait>` in a struct and calls it from another thread compiled and ran.
What stopped rustls was its own alias, `pub(crate) type Arc<T> = alloc::sync::Arc<T>`, whose parameter is `Sized`; with `pub(crate) use alloc::sync::Arc` in its place, and one `+ use<'a>` on a returned `impl Iterator`, the next run stopped at 23 errors of the dialect, 12 of them `a type parameter can't be str, a slice or a dyn`, from `subtle`'s `ConstantTimeEq` on slices and from `Borrow<[u8]>` lookups, and the rest from `Deref` on pointers, `AsRef` taken as a path, and `type_name`.
Those look fixable, but they are the first pass of a crate of about 50,000 lines, and behind them are a `CryptoProvider` over the `kera-*` crates to write, rustls-webpki 0.103 beside the 0.104 that #34 took for the keyCertSign check (or rustls 0.24, which is still a development release), a memory-safety proof of the whole port, and a key schedule and record protection to read again in machine code.
Our server is about 1,250 lines on the client's record layer, key schedule and protection, which are tested against RFC 8448 and whose machine code has been read, so it was taken.
What a port would bring is what is left out below, resumption, client certificates and TLS 1.2 above all, and review that ours never had; when those are wanted, the port is the thing to weigh again, starting from the errors above.

**The ClientHello** (RFC 8446, 4.1.2) has to offer TLS 1.3 in supported_versions, or the answer is protocol_version.
The suite is the first of `ServerConfig::cipher_suites`, in the server's order, that the client offers, by default AES-128-GCM, ChaCha20-Poly1305 and AES-256-GCM, as the client's; none in common is handshake_failure.
signature_algorithms has to hold ecdsa_secp256r1_sha256, since the server signs with a P-256 key alone, or the answer is handshake_failure; a ClientHello without signature_algorithms, supported_groups or key_share is missing_extension, as RFC 8446 (9.2) has it for a handshake without a PSK.
The group is the first of `ServerConfig::key_exchange_groups`, X25519 then secp256r1 by default, that the client sent a share in; if it sent none in them, a HelloRetryRequest asks for the first of them that it supports, once, and with none in common the answer is handshake_failure.
The second ClientHello has to be the first but for its key share, which has to be one, in the group asked for, and for the extensions that RFC 8446 lets change (early_data, cookie, pre_shared_key and padding); anything else is illegal_parameter.
server_name's host name is kept for the caller, `ServerConnection::server_name`, and chooses nothing: there is one certificate.
Compression other than null alone, an extension twice, pre_shared_key not last, and two shares in one group are illegal_parameter, and malformed fields decode_error.
A client in middlebox compatibility mode, which a session id shows, gets a ChangeCipherSpec after the server's first handshake message, and may send its own until its Finished; one before the ClientHello or after the Finished is unexpected_message.

**ALPN** (RFC 7301): `ServerConfig::alpn_protocols` lists protocols in the server's order, and the first of them that the client offered is chosen and named in EncryptedExtensions.
A client that offers some and none of them gets no_application_protocol; a client that offers none, or a server with none, gets no extension, and `alpn_protocol()` is `None`.
`alpn_protocols` returns a `Result`, where the client's builder doesn't, since a server's configuration is built once at startup and its errors are all reported there.

**The flight** is ServerHello, then under the server's handshake key EncryptedExtensions, Certificate with the configured chain and no extensions, CertificateVerify, and Finished.
CertificateVerify is ecdsa_secp256r1_sha256 over 64 spaces, "TLS 1.3, server CertificateVerify", a zero byte and the transcript hash (4.4.3), signed by `kera-ecc`'s `P256PrivateKey` (#37).
The server writes under its application key once its Finished has gone, and reads under the client's handshake key until the client's Finished, which is compared in constant time with `equal_in_constant_time`, as the client compares the server's; a wrong one is decrypt_error, sent under the server's application key.
The server sends no application data before the client's Finished: `write` before then is `TlsError::Handshaking`, which sends nothing.
A ClientHello that offers early_data gets a 1-RTT handshake, and the records that the client sends under its early keys before its Finished, which can't be opened, are dropped, up to 64 KiB, until one opens (4.2.10); for that, a record's sequence number now goes up only once it is opened.

**The configuration**, `ServerConfig::from_pem(chain, key)`, reads every `CERTIFICATE` block of the chain and the first private key, PKCS #8 or SEC 1, with pki-types' PEM reader, and fails when it is built: an empty chain, a key that isn't P-256, a first certificate that webpki can't read, a key usage that forbids signatures, a chain too long for a Certificate message, and a key that isn't the first certificate's.
Whether the key is the certificate's is checked by signing a fixed message and verifying it with webpki against the certificate, so the curve and the point are compared as a client will compare them, with no parser of SubjectPublicKeyInfo of our own.
`ServerConfig::new(chain, key)` takes the DER and a `P256PrivateKey` that a caller read otherwise.
Connections share a configuration through an `Arc`.

**After the handshake**, KeyUpdate goes both ways: a client's changes its key and, if it asks, the server's, and `key_update(request_peer)` sends the server's own.
close_notify from the client makes `received_close()` true, and `close()` sends the server's; a client sends no other handshake message after its Finished, since the server asks for no certificate, and one is unexpected_message.
The record limits are the client's: 2^14 + 256 bytes of ciphertext and 2^14 of plaintext, refused with record_overflow as soon as a header says more, before the body is waited for.
Every error that the server detects puts its alert into the output under the keys of the moment, and every call after it gives the error again.

**Limits, and what a caller bounds.**
A ClientHello, and any handshake message from a client, is at most 64 KiB, where the client allows 256 KiB for certificate chains; a ClientHello is a few hundred bytes, and a few kilobytes with post-quantum shares and padding.
A handshake that never ends is the caller's to end: `accept` blocks until the client's Finished, so its stream needs a read timeout, and a caller of `ServerConnection` keeps a deadline of its own.
A flood of handshakes costs the server a key exchange and an ECDSA signature for each ClientHello, a few milliseconds of one core; a caller bounds how many handshakes run at once and how many a peer may start.
Application data that arrives is kept until `read` takes it, so a caller reads before it feeds more.

**Secrets.**
The configuration's key lives as long as the configuration, is wiped when it is dropped, through `P256PrivateKey`'s own `Drop`, and is never printed: `ServerConfig`'s `Debug` shows the public key, and `ServerConfigError` says nothing of a key's PEM but that it isn't PEM.
The DER that pki-types reads out of the PEM is wiped once the key is made, with `zeroize` over `kera-wipe`; the PEM text itself is the caller's.
`ServerSecrets` holds the server random and the two scalars, wiped when the connection is dropped; the shared secret is wiped once it is in a `Secret`, and the schedule's secrets are `Secret`s, as the client's are.
`tools/constant-time.sh` lists the server's functions that touch a secret, and the listing was read on 20 December 2026, function by function: no jump, index or division in them depends on a secret.
`ServerSecrets::generate` branches on the verdicts of the kernel's reads, `key_exchange` on the group, the share's length, the verdicts of the curve functions and the count of draws, `answer`, `post_handshake` and `send_key_update` on `Result`s, lengths and the suite, and `certificate_verify` on lengths around `sign_sha256`; `client_finished` branches after `equal_in_constant_time` only on its verdict.
`ServerConfig::new` and `from_pem` branch on lengths, PEM results, the key's form and webpki's verdict, and pki-types' base64 decoder, in the copy that decodes keys, indexes nothing but the text by position and branches on a character only to tell whitespace, padding and a bad character, which upstream treats as public.
The record nonce's change moved the overflow check of the sequence number after the seal or the open, on the number, which is public.
The configuration's key is wiped in the connection's drop, once the `Arc`'s count reaches zero, and in `ServerConfig::new`'s and `alpn_protocols`' failures, where the key is dropped; the scalars and each `Secret` are wiped as they die or are replaced.
What isn't, as for the rest of the crypto ("Constant time and wiping" in `crypto.md`), are the copies that moves leave: `ServerSecrets` on its way from `generate` into the connection, the key's `Result` in `from_pem` and its copy in `new`, the builders that take the configuration by value, the scalar multiplication's result in `key_exchange`, and `Protection`s in `answer`'s frame; and pki-types' PEM reader leaves the key's base64 text in a buffer that it drops unwiped.

**Left out**: session tickets and resumption, 0-RTT, client certificates, RSA and P-384 server keys, several certificates chosen by server_name, OCSP stapling, and TLS 1.2, which a client without TLS 1.3 would need.
Resumption and tickets need a key for tickets and a store, and a server that serves browsers through HTTP/2 keeps connections long enough that a full handshake per connection is cheap; P-256 certificates serve every browser; and TLS 1.2 would bring back the suites that 1.3 removed.

**Tests.**
RFC 8448's server signs with RSA, so its trace checks the server's side but for CertificateVerify: given the trace's ClientHello, server random and X25519 key, the server writes the trace's ServerHello byte for byte, its flight opens under the trace's server handshake key, its Finished is the one that key's secret gives over its own transcript, its CertificateVerify verifies against its certificate, and it takes a Finished made with the trace's client handshake secret.
This crate's client runs against this server, through a stream that feeds the server at once, over each suite with X25519, over each suite with P-256 through a HelloRetryRequest, with the suite in the server's order, with ALPN chosen in the server's order, not chosen when one side has none, and refused with no_application_protocol, with data both ways, KeyUpdate both ways, and close_notify both ways; and over a pipe between two threads with `accept`.
Hand-made clients cover the refusals, each with its alert: no TLS 1.3, no common suite, group or signature scheme, missing extensions, a malformed ClientHello, records out of place, a record too long, a ClientHello too long, a second ClientHello that differs from the first or brings a share in another group, a message that spans the change of keys, a wrong Finished, and a record under unknown keys without early_data; and one that offers early_data, whose unopened records are dropped.
A `WouldBlock` in the middle of a record, between records, and in the middle of the next leaves `ServerStream` usable, and the configuration's refusals each have a test.

**Against other clients**, on 20 December 2026, with OpenSSL 3.5.5 and curl 8.18.0 on the loopback, `live_server` served a page with a P-256 certificate made by `openssl` for `localhost` and `127.0.0.1`, signed by a CA made the same way; `kera-tls/README.md` has the commands.
`openssl s_client -tls1_3 -alpn h2,http/1.1` reported `ALPN protocol: h2` from a server that prefers it and `http/1.1` from one that offers it alone, `Peer signature type: ecdsa_secp256r1_sha256` and `Verify return code: 0 (ok)`, with X25519 by default and with `-groups P-256`; `curl --tlsv1.3 --cacert` fetched the page over each of the three suites and printed `HTTP/1.1 200`; and `openssl s_client -tls1_2` got protocol_version.
A curl offered `h2` by a server that prefers it speaks HTTP/2, which `live_server`'s page doesn't; `keratine-tls` serves it since #39.

## rustls-webpki in place of kera-x509 (#25)

On 20 December 2026 rustls-webpki 0.103.17 was ported as the Rust dialect, with rustls-pki-types 1.16.0 and untrusted 0.9.0, under `third_party/`, and `kera-tls` checks a server's chain with it.
The same day it was taken again at 0.104.0-alpha.9, for the keyCertSign check, as "rustls-webpki 0.104.0-alpha.9 (#34)" below says.
`third_party/rustls-webpki/README.md` lists every change; each is marked `Keratine:` in place.

### What the port needed

#24 found three changes; proving it took five more, since #24 compiled without proofs.

- `include_bytes!`: `third_party/write-out-bytes.py` writes each one out as a byte string, marked with the file it came from, so the vendored sources stay upstream's otherwise and the script runs again on a new version.
- `const_eval = True` on pki-types and webpki, whose constants call `const fn`s and build ranges.
- pki-types' `PemObjectFilter: PemObject` supertrait was dropped: with the blanket `impl<T: PemObjectFilter> PemObject for T`, the dialect's trait solver went round between the two ("the bounds here lead back to themselves").
- pki-types' PEM reader is generic over a sized reader, where it took `&mut dyn BufRead` and coerced `ReadIter`'s reader to one; the prover can't yet follow a coercion to a `dyn` that borrows from a value whose type may not be `'static`.
- pki-types has two unsafe blocks, which #24's "no unsafe code" missed, since only webpki forbids it.
  `mem::transmute` of `[u16; 8]` to `[u8; 16]` became a loop that copies the bytes.
  `str::from_utf8_unchecked` in `strip_trailing_dot` stays, since it is in a `const fn` and Rattle's `str::from_utf8` isn't one; `third_party/rustls-pki-types/proofs/Lib.antt` proves its `requires`, that UTF-8 without its last byte, a full stop, is still UTF-8, from the library's `took_last`.
- Tests that need what Rattle can't build are off: webpki's that make certificates with rcgen, which builds on ring or aws-lc-rs, and pki-types' one that runs under Valgrind.

All three crates and their tests are proved memory safe, every module, with that one proof by hand.

### Keratine's signature algorithms: `kera-webpki-algs`

webpki takes its signature algorithms as `&dyn pki_types::SignatureVerificationAlgorithm`, so `kera-webpki-algs` implements the trait over `kera-ecc`, `kera-rsa` and `kera-sha`, with the algorithms of `webpki::ring` but Ed25519: ECDSA P-256 and P-384 with SHA-256 or SHA-384, RSA PKCS #1 v1.5 with SHA-256, SHA-384 or SHA-512, with NULL parameters or none, and RSASSA-PSS with SHA-256, SHA-384 or SHA-512.
Like ring's, they take RSA moduli of 2048 to 8192 bits (3072 for `rsa_pkcs1_3072_8192_sha384`) and odd exponents from 3 to 2^33 - 1, and read the key as a PKCS #1 RSAPublicKey whose INTEGERs are positive and minimal, for which `kera-rsa` gained `PublicKey::from_pkcs1_der`; `kera-x509` took any key of 512 bits or more.
`kera-rsa`'s `SignatureHash` gained SHA-512, which webpki's tests and some certificates use.
The crate depends on pki-types and not on webpki, so that webpki's own tests can take it: `src/keratine_alg_tests.rs` runs webpki's `alg_tests.rs`, Chromium's signature vectors that webpki runs against ring and aws-lc-rs, against these algorithms, and all 40 pass with the results that ring gets.

Each algorithm is a function, `ecdsa_p256_sha256()` for ring's `ECDSA_P256_SHA256`, and `all_verification_algs()` gives a new `Vec` of them, because three statics that ring's design uses can't be proved yet:

- a pointer to another crate's static that holds a `dyn`, whose vtable is function pointers ("a pointer to a static ... whose value another crate doesn't show");
- a constant or static that holds pki-types' `AlgorithmIdentifier`, whose private field is a pointer ("a constant or a static with another crate's private field that holds a pointer"), so the algorithms hold the identifiers' bytes and make an `AlgorithmIdentifier` when webpki asks;
- a crate's tests that take a crate that takes it: `rattle_library` builds a crate with its `.tests`, so `kera-webpki-algs`' own tests can't take webpki, and kera-x509's test chains run through webpki in the test crate `kera-webpki-algs/chains` instead.

### Panics on input

A panic aborts the process, and the dialect checks overflow, so the ported code was read for what a peer's certificate can reach.

- Every read of DER goes through untrusted, which bounds its index with `checked_add`, and webpki's path budget (100 signatures, 200,000 path-building calls, 250,000 name-constraint comparisons, and since 0.104 500,000 intermediates examined) counts down with `checked_sub`.
- The `unwrap`s and `unreachable!`s on the path are behind the checks that their comments name: a path's intermediates are indexed below `MAX_SUB_CA_COUNT`, which `push` checks; a time's month comes from two digits checked for range; a DNS name is skipped by a length checked before.
- Arithmetic on time is bounded by four-digit years, and the counters of a DNS name by its length.
- webpki 0.103's `OidDecoder` shifts by 8 bits where an OID's arcs have 7, and its test expects the wrong value (`[0x84, 0x37]` as 999 where it is 487); that can't panic, since the shift drops bits and the add fills the zeroed byte, and it only misnames the EKUs that `KeyPurposeId`'s `Debug` and `RequiredEkuNotFoundContext` list.
  The bug was fixed upstream in rustls/webpki#401, which shifts by 7, and rustls/webpki#478 then made a longer arc than a `usize` saturate rather than wrap; both are on main and in 0.104.0-alpha.9 but not in the 0.103 line, whose 0.103.17 is the latest, so the port took them in place, marked `Keratine:` (#33), until 0.104.0-alpha.9 brought them itself (#34).
  A shift by 7 can't panic either, for the same reason, so the saturation is taken for the value: an arc of 2^133 wraps to 0 with the shift, where it saturates to `usize::MAX`, and `keratine_oid_tests` checks both that and 1.2.840.113549.1.1.11, against upstream's decoder now.
- No `HashMap` is keyed by a peer's data; the one `BTreeMap` holds a CRL's serials, which the application loads.
- `kera-webpki-algs/chains` checks every truncation of a leaf's DER, in a process of its own that a panic would fail.

### What changes in kera-tls

`TlsConfig::new` took `kera_x509::TrustAnchors` at first, and turned each anchor into webpki's `TrustAnchor` once, when the configuration was made; since #32 it takes `kera_tls::TrustAnchors`, which holds them as webpki's already ("`kera-x509`").
The handshake parses the leaf with `EndEntityCert`, checks the chain with `PathBuilder` (`verify_for_usage` before 0.104) for serverAuth at the configuration's time, the host with `verify_is_valid_for_subject_name`, and CertificateVerify with `EndEntityCert::verify_signature` and the algorithm of its scheme; a scheme whose key doesn't fit the leaf's, a curve or an RSA scheme with an ECDSA key, is illegal_parameter.
`TlsError::Certificate` holds webpki's `Error`, mapped to the same alerts as before; `peer_certificates` gives `CertificateDer`s; `keratine-client` reports a bundle it can't read as `ClientError::Io`, since that is no TLS error.

What a server now meets that it didn't:

- nameConstraints are checked, where kera-x509 refused an intermediate that marked them critical;
- RSA keys under 2048 bits are refused, so RFC 8448's 1024-bit trace replays in the tests with `SmallRsa`, an algorithm of the tests' own, and a test checks that the default algorithms refuse it;
- a leaf that is itself an anchor is no longer trusted as it is: webpki checks its signature with the anchor's key, so a pinned self-signed certificate still works if it is valid and its key is one these algorithms take;
- an anchor that says it isn't a CA signs as one, as RFC 5280 treats anchors and webpki does;
- webpki's list of eight distrusted CA keys, the `src/data/distrusted/*.spki.der` that its 0.103.17 added, ends any path through them;
- an EKU list without serverAuth is refused, as before, with webpki's reason;
- since 0.104 (#34), an intermediate whose KeyUsage leaves out keyCertSign is refused with `IssuerNotCertSigner`, as RFC 5280 (4.2.1.3, and 6.1.4 step (n)) asks and OpenSSL, Go and NSS do, where 0.103 ignored KeyUsage and built the path; an anchor is not checked, and a CA with no KeyUsage at all is still taken;
- a leaf whose KeyUsage asserts keyCertSign is refused with `EndEntityCertHasCertSignKeyUsage`;
- a leaf whose KeyUsage leaves out digitalSignature fails CertificateVerify with `KeyUsageMissingDigitalSignature`, which RFC 8446 (4.4.2.2) asks, sent as bad_certificate;
- and the smaller changes of "rustls-webpki 0.104.0-alpha.9 (#34)".

Revocation stays out: webpki checks CRLs that the caller gives, and kera-tls gives none, for the reason "`kera-x509`" gives.

Speed is the same: on www.google.com's chain, a P-256 leaf under an RSA-2048 intermediate under GTS Root R1's RSA-4096 key, kera-x509 and webpki were within the machine's noise of each other, since nearly all of a check is `kera-rsa`'s two verifications, which both use; `notes/load.md` ("Checking a certificate chain: kera-x509 and rustls-webpki") has the runs.
The live check passed against `www.google.com`, `github.com`, `example.com` and `www.rfc-editor.org`, and `keratine-client`'s against `example.com` and `www.google.com`.

### Whether kera-x509 goes

It goes.
Nothing checks a chain, a host or a signature with it any more, and webpki does all that it did, and nameConstraints, CRLs and the review that comes with rustls.
What was left was `TrustAnchors`, which read a PEM bundle for `kera-tls`'s configuration, and `X509Error`, its errors; `keratine-client`, `kera-otlp`, `keratine-mysql` and `keratine-postgres` named the type.
Moving `TrustAnchors` into `kera-tls` over pki-types' PEM reader, and then deleting `kera-x509`, was the next step; it wasn't taken here because `keratine-mysql` and `keratine-postgres` were being rewritten for #27 at the same time, and #32 took it.
`kera-webpki-algs:bench` times webpki alone since then; `notes/load.md` keeps the comparison.
Its test chains already live on in `kera-webpki-algs/chains`, with what each test expects in webpki's terms.

### rustls-webpki 0.104.0-alpha.9 (#34)

On 20 December 2026 webpki was taken again at 0.104.0-alpha.9, of 29 November 2026, in place of 0.103.17.
0.104.0 isn't out, and no date for it has been announced: rustls/webpki#377 has been open since September 2025, and rustls's main pins `=0.104.0-alpha.9`, so 0.104.0 is likely to come with rustls 0.24.
Waiting for it would have cost less, since an alpha's API may change before 0.104.0 and each change means taking the port again.
The user chose the alpha now, because the keyCertSign check (rustls/webpki#510), which the 0.103 line doesn't have and rustls/webpki#579 asks for without an answer, changes which chains `kera-tls` accepts, and that shouldn't wait; 0.104.0 may need the port taken again, as `third_party/rustls-webpki/README.md` ("Taking a new version") says.
pki-types stays at 1.16.0, since 0.104.0-alpha.9 asks for 1.13.

What changed in the port is in that README: the patch to `OidDecoder` went, since 0.104 has its fix; the test modules `ring_algs` and `aws_lc_rs_algs` are off, since they run against the crates rustls-ring and rustls-aws-lc-rs now that webpki has no `ring` or `aws-lc-rs` feature; `Error` implements std's `Error`, since Rattle's core has no `error` module; and `ExtendedKeyUsage::SERVER_AUTH` and `CLIENT_AUTH` are functions, `server_auth()` and `client_auth()`, since the prover refused the constants: "no proof can be generated yet for a constant or a static with another crate's private field that holds a pointer", untrusted's `Input` inside `KeyPurposeId`.
Everything else proved unchanged, every module and the tests.

The API: `EndEntityCert::verify_for_usage(algorithms, anchors, intermediates, time, usage, revocation, verify_path)` became `PathBuilder::new(intermediates, revocation, usage, algorithms, anchors).build(leaf, time)`, whose intermediates are a slice of slices, so that several sources can be searched without copying; `KeyUsage` became `ExtendedKeyUsage`; and the variants with `Context` lost the suffix, as `UnsupportedSignatureAlgorithm(context)`, where 0.103 kept both forms.
`kera-tls`, `kera-webpki-algs/chains` and `kera-webpki-algs/bench` call the new one.

Read against 0.103.17, what a server meets besides the KeyUsage checks listed in "What changes in kera-tls":

- the budget counts the intermediates examined, 500,000 in all, so a server that sends a long list of padding can't make the search cost path-building calls times certificates; and an intermediate's subject is compared before the rest of it is parsed;
- a BIT STRING whose last byte is zero is refused as DER requires, which reaches KeyUsage;
- nameConstraints with neither permitted nor excluded subtrees, or with an empty list of either, are refused as `MalformedNameConstraint`, and a wildcard name is no longer taken as matching a constraint that starts with a dot when its label would have to stand for the dot;
- an empty cRLDistributionPoints is refused, and an extension with bytes after its value is refused as `TrailingData(Extension)` where it was `BadDer`;
- issuerUniqueID and subjectUniqueID are skipped, where 0.103 refused a certificate that had them;
- the distrusted SPKIs are the same eight.

The tests: a third PKI in `kera-webpki-algs/chains`, made with OpenSSL 3.5.5 and kept as hex, has one intermediate key certified twice under one name, with a KeyUsage of `cRLSign` alone and with `keyCertSign` too.
The leaf under it is refused through the first with `IssuerNotCertSigner`, as upstream's `intermediate_without_key_cert_sign_rejected` does with rcgen, and accepted through the second, and through both offered at once, since the refusal ends the path and not the search; `openssl verify` refuses the first with "key usage does not include certificate signing".
With the check turned off in `check_key_usage_cert_sign`, that test alone failed, with `Ok(())` where `IssuerNotCertSigner` was expected.
Two leaves of the same PKI check `EndEntityCertHasCertSignKeyUsage` and `KeyUsageMissingDigitalSignature`, and `kera-tls`'s tests refuse a good CertificateVerify signature by the second with bad_certificate and take the same key's from a leaf that allows digitalSignature; and `test_signature_algorithms`, new in `alg_tests.rs`, checks the identifiers of every algorithm of `kera-webpki-algs`.
The live checks passed again on 20 December 2026: `kera-tls`'s against `www.google.com`, `github.com`, `example.com` and `www.rfc-editor.org`, `keratine-client`'s against `example.com` and `www.google.com`, and `keratine-mysql`'s over TLS 1.3 against MySQL 8.4.11 with the container's CA, whose certificates carry no KeyUsage.
