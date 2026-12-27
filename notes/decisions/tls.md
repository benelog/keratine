# Decisions: TLS

One part of the decisions; `notes/decisions.md` lists the others.
The primitives under `kera-tls` are in `crypto.md`.

## `kera-tls`

`kera-tls` is a TLS 1.3 client over any `Read + Write`: `connect(stream, &config)` runs the handshake and gives a `TlsStream`, which reads and writes application data.
Under it is `ClientConnection`, a state machine with no stream, since #206, as "The client as a state machine (#206)" below says.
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
Once the read keys are there, an alert that comes unprotected is an error, whatever it says, in the client and in the server, during the handshake and after it (#103).
Anyone on the path can write one, and a close_notify that was believed ended `read` with 0, so `keratine-client` gave a body that only the end frames, cut short, as whole.
close_notify, user_canceled and a malformed alert are refused with unexpected_message, and any other is `AlertReceived` with its description, which a peer that failed before it had its own keys may well have sent, so the text helps and the connection is over either way.
Refusing them all with one text was left out for that reason, and dropping them unread, which would keep a forged one from ending the connection, buys little, since whoever can write one can write a record that doesn't open, or a TCP reset.
Before the keys, an alert is taken as it was, since nothing protects it.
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
`record.rs` is split for it: `RecordLayer` frames, protects and reassembles with no stream under it, and each side's connection holds one, so both sides share one record layer, one key schedule and one record protection.
The client was not reshaped into a state machine of its own then, since nothing needed it; #206 did it, for clients that wait in a future.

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
This crate's client runs against this server, through a stream that feeds the server at once, over each suite with X25519, over each suite with P-256 through a HelloRetryRequest, with the suite in the server's order, with ALPN chosen in the server's order, not chosen when one side has none, and refused with no_application_protocol, with data both ways, KeyUpdate both ways, and close_notify both ways; with unprotected alerts put between the records, which each side refuses, and the server also before the client's Finished (#103); and over a pipe between two threads with `accept`.
Hand-made clients cover the refusals, each with its alert: no TLS 1.3, no common suite, group or signature scheme, missing extensions, a malformed ClientHello, records out of place, a record too long, a ClientHello too long, a second ClientHello that differs from the first or brings a share in another group, a message that spans the change of keys, a wrong Finished, and a record under unknown keys without early_data; and one that offers early_data, whose unopened records are dropped.
A `WouldBlock` in the middle of a record, between records, and in the middle of the next leaves `ServerStream` usable, and the configuration's refusals each have a test.

**Against other clients**, on 20 December 2026, with OpenSSL 3.5.5 and curl 8.18.0 on the loopback, `live_server` served a page with a P-256 certificate made by `openssl` for `localhost` and `127.0.0.1`, signed by a CA made the same way; `kera-tls/README.md` has the commands.
`openssl s_client -tls1_3 -alpn h2,http/1.1` reported `ALPN protocol: h2` from a server that prefers it and `http/1.1` from one that offers it alone, `Peer signature type: ecdsa_secp256r1_sha256` and `Verify return code: 0 (ok)`, with X25519 by default and with `-groups P-256`; `curl --tlsv1.3 --cacert` fetched the page over each of the three suites and printed `HTTP/1.1 200`; and `openssl s_client -tls1_2` got protocol_version.
A curl offered `h2` by a server that prefers it speaks HTTP/2, which `live_server`'s page doesn't; `keratine-tls` serves it since #39.

## The client as a state machine (#206)

An async driver or HTTP client waits for its socket in a future, and `connect` waits in a read that blocks ("What would have to follow" in `async.md`).
So the client is `ClientConnection` now, in the shape of `ServerConnection`: `received(bytes)` takes what came, in pieces of any size, `output()` with `output_sent(count)`, or `take_output()`, gives what to send, and `read` and `write` move application data once `is_handshaking()` is false.
`TlsStream` runs it over a stream that blocks, with its API as it was, and `kera-tls` knows nothing of `kera-async`.

**The handshake is one message at a time.**
`Client` in `handshake.rs` keeps what it waits for in `Awaited`, a state for each message that the server may send next, and `message` takes one handshake message and moves on, or fails.
It is boxed and held by the connection only while the handshake runs, so its scalars and the key schedule's secrets are dropped, and so wiped, once it is over, has failed, or is given up by `close`.

**What a future needs of it.**
Everything owed to the peer stays in the output until `output_sent` says that it went, and everything that came of a record stays in the record layer, so a future dropped at any wait loses nothing, and the next one goes on.
A `write` is the exception to that for its caller: it seals all its data into the output, so a future dropped after it leaves the data owed, and writing it again would send it twice.
`write` puts no bound on the output, so a caller sends what is owed before it writes more.
A throwaway program, not kept, drove it over `kera_async::TcpStream` against `accept`, gave futures up after 0 to 5 polls in the handshake, in writes and in reads, 6 in all, went on with the next, and got every byte back, with a KeyUpdate that asked for an answer before each reply.

**The end of the stream is told, not guessed.**
`received_end()` says that the peer's bytes are over: it is `Ok` only after close_notify, and otherwise the error that `TlsStream` always gave, in the handshake and after it.
`ServerConnection` has no such method, and its callers judge by `received_close()`; a client cares more, since a body that was cut short looks whole without it.

**What the server's side was made to do holds here.**

- An alert that comes unprotected once the read keys are there is refused (#103), by the record layer that both share.
- A fatal alert goes out alone: after a failure nothing is sealed behind it, neither data, nor a KeyUpdate, nor close_notify (#141).
- A peer can't make the output grow by KeyUpdates that ask for one back (#123): one answer stands for every request until a part of it has gone, as RFC 8446 (4.6.3) allows.
  A hundred requests with nothing sent leave one record.
- After `close()` a KeyUpdate gets no answer, and `write` is `Closed`, while what the server still sends can be read.

**`TlsStream` reads no more than the next record needs**, a header and then its body, as before, so what follows stays in the stream for whoever takes it back.
After a retry, the ChangeCipherSpec goes out in one write with the second ClientHello, and later with Finished, where they were writes of their own; the bytes are the same.
A configuration that can't be offered, such as an empty ALPN name, makes `ClientConnection::new` return the error, with no connection to hold an alert, and `connect` sends the internal_error alert itself, as it did.
It now sends that alert too when the kernel gives no random numbers.

**Secrets.**
`ClientSecrets::generate` fills a box in place, so moving the connection leaves no copy of the scalars; before, the struct was returned by value.
The connection itself holds the traffic keys inline, as `TlsStream` always did, so each move of it leaves a copy of them in the frame that it left ("Constant time and wiping" in `crypto.md`); a caller that moves it often, as into a future and a pool, does well to box it.
The wipes were seen in the machine code of the drops, and in a run: with gdb on the test harness on 25 December 2026, a client that had read ServerHello and EncryptedExtensions was dropped, and each call of `kera_wipe::wipe` under the drop was stopped at.
It wiped both directions' IVs, the X25519 and the P-256 scalar, and the schedule's three secrets, each not zero before and zero after.
The AEAD's expanded keys are wiped through `wipe_u64`, which that run didn't stop at; their calls are in the listing.
Then every writable page of the process was searched for the first 16 bytes of each, or all 12 of an IV: neither scalar was found, nor two of the three secrets, and nothing was left on the heap.
The IVs were found on the stack, and the server's handshake traffic secret twice in stack that was no longer in use; the test's own server, in the same process, holds the same values, so whose copies those are was not told apart.

**The tests.**
`tests.rs` is unchanged: RFC 8448's traces and the hand-made servers pass over `TlsStream` as they did.
`tests_client.rs` cuts the bytes at every place, of a handshake and of one with a retry, in what comes and in what is sent, feeds them one at a time over each suite, and ends the stream at every place; a hand-made server sends every message out of its place in each state.
40 bugs were planted one at a time, unproved, and each made a test fail.
Among them, by what refused them:

| Planted | Refused by |
|---|---|
| ServerHello's, Certificate's or CertificateVerify's state is not left | most handshakes |
| EncryptedExtensions or CertificateVerify may be left out, or CertificateRequest come twice | `refuses_each_message_out_of_its_place` |
| A second retry is taken, or a suite that differs from the retry's | `refuses_a_second_retry_and_a_hello_that_differs_from_the_retry` |
| Finished isn't compared | `refuses_a_wrong_finished` |
| A message spans a change of keys | `refuses_a_message_that_spans_a_change_of_keys` |
| Data is taken in the handshake | `refuses_what_is_no_handshake_message_in_each_state` |
| Every KeyUpdate gets its answer, or one that was sent stands for the next | `one_answer_stands_for_every_key_update_that_came_before_it_went` |
| `close` leaves the handshake going | `a_handshake_closed_in_the_middle_is_over` |
| The end of the stream is taken without close_notify | `a_stream_that_ends_at_any_place_before_close_notify_is_an_error` |
| More is read than the record needs | `a_stream_is_read_no_further_than_the_record_that_is_needed` |

Four survived at first and got tests of their own: a ChangeCipherSpec taken after the handshake, which no test had looked for before either, more read than the record needs, a bad configuration that sends no alert, and an answer to a KeyUpdate that was not forgotten once taken.
With the end of the stream taken in the handshake the test run failed with no test named; that it looped until its time ran out is a guess.

The proof says that all of this is memory safe, and nothing about the protocol: no contract was written.

**A handshake is no slower than before.**
On mains power, two days after the change, the client took 1.4% less processor time for each handshake than before it, with a standard error of 0.5%, and as much as before for each request on a connection that is kept (`notes/load.md`, "The TLS client as a state machine (#206)").
What could have made it slower, by reading the code, and doesn't show: the leaf certificate is parsed twice, once for the chain and once for CertificateVerify, the configuration is cloned for each connection, and records are copied into the connection's buffers on their way.

Rejected:

- An async twin of `TlsStream` in `kera-tls`: it would tie the crate to one reactor, and each caller has its own rules for limits and for a future that is dropped.
- Keeping the blocking handshake beside the state machine: two copies of code that touches secrets, to read and to keep alike.
- Making `ServerConnection` answer several KeyUpdates once as well: its bound is its caller's, as #123 left it, and it is outside #206.
