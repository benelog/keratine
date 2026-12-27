# TLS and certificates

This file covers `kera-tls`, a TLS 1.3 client with the trust anchors that it checks a server against and a TLS 1.3 server, and `kera-webpki-algs`, the signature algorithms that the ported rustls-webpki checks certificates with.
For HTTP over TLS, `keratine-client` already wraps all of this; take `kera-tls` alone for another protocol, such as a database's or SMTP's.

Contents: [Labels](#labels) · [Connecting](#connecting) · [TlsConfig](#tlsconfig) · [TlsStream](#tlsstream) · [ClientConnection](#clientconnection) · [Trust anchors](#trust-anchors) · [Serving](#serving) · [Errors](#errors) · [What it speaks](#what-it-speaks) · [Checking a chain without a handshake](#checking-a-chain-without-a-handshake) · [Not rustls](#not-rustls)

## Labels

| To do | Add to `deps` | In code |
|---|---|---|
| Open or serve a TLS connection | `@keratine//kera-tls:kera_tls` | `kera_tls` |
| Name `CertificateDer` or webpki's `Error` in your own code | `@keratine//third_party/rustls-pki-types:pki_types`, `@keratine//third_party/rustls-webpki:webpki` | `pki_types`, `webpki` |
| Check a certificate chain yourself | the two above and `@keratine//kera-webpki-algs:kera_webpki_algs` | `kera_webpki_algs` |

```starlark
rattle_binary(
    name = "app",
    deps = [
        "@keratine//kera-tls:kera_tls",
        "@rattle//library/std",
    ],
)
```

`kera_tls` brings the crypto crates, webpki and pki-types with it.
A crate is listed when a `use` names it, so the two ported crates are listed only by code that names their types.
The crates are pure Rattle, with no C, so a program needs no `cc_deps` and no `axioms` for them.

## Connecting

```rust
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use kera_tls::{connect, TlsConfig, TrustAnchors};

fn fetch(host: &str) -> Result<Vec<u8>, String> {
    let anchors = Arc::new(TrustAnchors::system().map_err(|e| e.to_string())?);   // /etc/ssl/certs/ca-certificates.crt
    let config = TlsConfig::new(host, anchors);              // checks the chain and the host name

    let socket = TcpStream::connect((host, 443)).map_err(|e| e.to_string())?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(30)));   // timeouts are the socket's
    let mut tls = connect(socket, &config).map_err(|e| e.to_string())?;   // the handshake; Err(TlsError) if it fails

    let request = format!("GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", host);
    tls.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    let mut buffer = [0u8; 16384];
    loop {
        match tls.read(&mut buffer) {
            Ok(0) => break,                                  // the server sent close_notify
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(_) => break,                                 // closed without close_notify: see TlsStream
        }
    }
    let _ = tls.close();                                     // sends close_notify; drop sends nothing
    Ok(response)
}
```

`connect` takes any `S: Read + Write` by value, so a Unix socket or a test's in-memory pipe works as a `TcpStream` does.
In a checkout of Keratine, `bazel run //kera-tls:live_check -- www.google.com 443` runs this against a real server, and `kera-tls/live/main.rs` is its source.

## TlsConfig

`TlsConfig::new(server_name, anchors)` is the only constructor, and each option is a method that takes and returns the configuration.

| Method | What it does |
|---|---|
| `new(&str, Arc<TrustAnchors>)` | The name is a DNS name or an IP address, checked against the certificate; a DNS name is also sent as SNI, an address never is. |
| `verify_host_name(false)` | Still checks the chain, not the name; for a private CA whose certificates name no host, as MySQL's generated ones don't. |
| `insecure_skip_verification()` | Checks neither chain nor name, so anyone on the path can read the connection; for tests only. |
| `cipher_suites(&[CipherSuite])` | The suites offered, in order; an empty list keeps the default. |
| `alpn_protocols(&[&[u8]])` | Offers protocols by ALPN, such as `&[b"http/1.1"]`; none by default. A name of 0 or more than 255 bytes fails the handshake before anything is sent. |
| `time(unix_seconds)` | Checks certificates' dates at this time, not the clock's; for tests with fixed certificates. |
| `server_name()`, `trust_anchor_count()` | Read back the name, and how many anchors webpki took. |

`CipherSuite` is `Aes128GcmSha256`, `ChaCha20Poly1305Sha256` or `Aes256GcmSha384`, offered in that order by default, with `name()`, `code()` and `from_code(u16)`.

A configuration belongs to one server name and has no setter for it.
`new` takes the anchors as they are, so a program that ends soon reads the bundle once into an `Arc<TrustAnchors>`, builds one `TlsConfig` for each host from clones of that `Arc`, and calls `clone()` on the configuration for further connections.
One that runs for long keeps a [`CaFile`](#a-file-that-changes) and makes a `TlsConfig` for each connection from its `anchors()?`, so that a rotated CA takes no restart.

## TlsStream

`TlsStream<S>` implements `std::io::Read` and `std::io::Write`, and what it adds is:

| Method | Gives |
|---|---|
| `cipher_suite()` | The suite that the server chose. |
| `alpn_protocol()` | `Option<&[u8]>`: the server's choice, or `None` if none was offered or the server chose none. Going on without one is the caller's decision. |
| `peer_certificates()` | `&[CertificateDer<'static>]`, the server's own first; `as_ref()` gives each one's DER. |
| `buffered()` | Bytes decrypted and not yet read, which tells a pooled connection that the peer sent more than expected. |
| `handshake_times()` | A `HandshakeTimes` of `Duration`s: `key_exchange`, `certificate_chain`, `certificate_verify` and `key_schedule`, each the computation alone, and `total`, the network included. |
| `is_mid_record()` | Whether part of a record has come and the rest hasn't, after a `read` that stopped with `WouldBlock`. |
| `get_ref()`, `get_mut()` | The stream underneath, to change a timeout. |
| `close()` | Sends close_notify, once. |

- **`read` returns `Ok(0)` only after the server's close_notify, under its keys.** One in the clear is an `InvalidData` error.
  A connection that ends without it is an `io::Error` of kind `UnexpectedEof`, since the data could have been cut short.
  Many servers, `www.google.com` among them, close that way after `Connection: close`, so frame messages by the protocol's own lengths and don't treat that error as proof of failure once the message is whole.
- **`write` sends at most four records' worth a call,** so use `write_all`.
  `flush` flushes the stream underneath; records are written as they are made.
- **Dropping a stream sends nothing.**
  Call `close()` when the peer should know that the data is complete.
- **A failed stream stays failed.**
  After a fatal error every `read` and `write` returns it again, and after `close()` a `write` is `NotConnected`.
- **A `read` stopped by `WouldBlock` is not a failure.**
  When the stream underneath gives `WouldBlock`, from a non-blocking socket or a read timeout, `read` returns that error and keeps what came of the record, and the next `read` goes on from it.
  So a non-blocking socket works for reading; a `WouldBlock` in the handshake or in a write still fails the stream.
- **There are no timeouts of its own.**
  Set `set_read_timeout` and `set_write_timeout` on the `TcpStream`, and use `TcpStream::connect_timeout`, before `connect`.
- **One thread at a time.**
  Reading and writing both take `&mut self`, and the stream can't be split into halves.

## ClientConnection

`ClientConnection` is the same client with no stream, for a caller that waits for its socket in its own way, such as a future over `kera_async::TcpStream`: it never reads, writes or waits.

```rust
// socket: kera_async::TcpStream, limit: Option<kera_async::Limit>, tls: ClientConnection::new(&config)?
async fn send(&mut self) -> io::Result<()> {
    while !self.tls.output().is_empty() {
        let count = self.socket.write(self.tls.output(), self.limit).await?;
        self.tls.output_sent(count);
    }
    Ok(())
}

async fn receive(&mut self) -> io::Result<()> {
    let mut buffer = [0u8; 4096];
    let count = self.socket.read(&mut buffer, self.limit).await?;
    let taken = if count == 0 { self.tls.received_end() } else { self.tls.received(&buffer[..count]) };
    if let Err(error) = taken {
        let _ = self.send().await;                     // the alert that says why is in the output
        return Err(io::Error::new(io::ErrorKind::InvalidData, error.to_string()));
    }
    Ok(())
}

async fn handshake(&mut self) -> io::Result<()> {
    self.send().await?;                                // the ClientHello is there from the start
    while self.tls.is_handshaking() {
        self.receive().await?;
        self.send().await?;
    }
    Ok(())
}

async fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
    while self.tls.buffered() == 0 && !self.tls.received_close() {
        self.send().await?;                            // the answer to a KeyUpdate, say
        self.receive().await?;
    }
    Ok(self.tls.read(buffer))                          // 0 only after close_notify
}
```

| Method | What it does |
|---|---|
| `new(&TlsConfig)` | A connection whose ClientHello is in the output; an error for a configuration that can't be offered. |
| `received(&[u8])` | Takes bytes in pieces of any size. On `Err`, send the output, then close. |
| `received_end()` | Says that the stream ended: `Ok` after close_notify, otherwise the error that the data may be cut short. |
| `output()`, `output_sent(count)`, `take_output()` | What to send, and how much of it went. |
| `write(&[u8])` | Seals data into the output, all of it; `TlsError::Handshaking` before the handshake is over. |
| `read(&mut [u8])`, `buffered()` | Data that has come; 0 if none. |
| `close()`, `received_close()` | Puts close_notify into the output, once; says whether the server sent its own. |
| `key_update(request_peer)` | Changes the client's key, and asks for the server's to change. |
| `failure()`, `is_mid_record()`, `handshake_times()` | The error that ended it, if one did; whether part of a record waits; as on `TlsStream`. |
| `cipher_suite()`, `alpn_protocol()`, `peer_certificates()` | As on `TlsStream`, but `None` or empty until the handshake is over. |

- **A future dropped at a wait loses nothing:** what is owed stays in the output and part of a record stays in the connection, so the next call goes on.
  Data given to `write` is owed from then on, so don't write it again.
- **Send the output before writing more,** since `write` puts no bound on it.
- **Keep it in a `Box` if it moves about:** it holds the traffic keys inline, and a move leaves a copy of them in memory that isn't wiped.

## Trust anchors

`kera_tls::TrustAnchors` is the set of certificates that a chain has to lead to.

```rust
use kera_tls::TrustAnchors;
use pki_types::pem::PemObject;
use pki_types::CertificateDer;

let system = TrustAnchors::system()?;                        // kera_tls::SYSTEM_BUNDLE
let private = TrustAnchors::from_pem_file("/etc/app/ca.pem")?;
let inline = TrustAnchors::from_pem(pem_text)?;              // every CERTIFICATE block of a text

let mut pinned = TrustAnchors::new();
let certificate = CertificateDer::from_pem_slice(server_pem.as_bytes()).map_err(|e| format!("{}", e))?;
pinned.add(&certificate)?;                                   // one certificate, given in DER
```

- Each returns `Result<_, AnchorsError>`, which is a `std::error::Error`: `Io` for a file that can't be read, `Pem` for a text that isn't PEM, and `Certificate` for one that `add` was given and webpki can't read; `Empty` comes from a `CaFile` alone.
- `add` takes a `&CertificateDer`, so code that calls it lists `@keratine//third_party/rustls-pki-types:pki_types` in `deps`. The other constructors need `kera_tls` alone.
- `SYSTEM_BUNDLE` is `/etc/ssl/certs/ca-certificates.crt`, where Debian and Ubuntu keep it.
  On another distribution pass the path to `from_pem_file`, such as `/etc/pki/tls/certs/ca-bundle.crt`.
- A `CERTIFICATE` block that webpki can't read is skipped and counted: `len()` and `skipped()` say how it went.
  Other blocks, and text between blocks, are passed over.
  An empty set is not an error, and every handshake against it fails with `UnknownIssuer`, so check `config.trust_anchor_count()` at startup.
- An anchor's own dates and signature are not checked, as RFC 5280 treats anchors.
- There is no bundle compiled into the binary, so a container image needs its `ca-certificates`.

### A file that changes

`TrustAnchors` are what was read, for ever.
`kera_tls::CaFile` is the file, and gives the certificates that it has now:

```rust
use kera_tls::{connect, CaFile, TlsConfig};

let ca = CaFile::named("/etc/app/ca.pem");       // or CaFile::system(); nothing is read yet

// for each connection
let config = TlsConfig::new(host, ca.anchors()?);
let tls = connect(tcp, &config)?;
```

- `anchors()` returns `Result<Arc<TrustAnchors>, AnchorsError>`.
  The first call reads the file, and each later one asks the file system whether it has changed and reads it again only then, so a CA that is added is trusted by the next connection and one that is taken out by none.
  A connection that is open stays so.
- A file that has gone, isn't PEM (`Pem`) or has no certificate (`Empty`) is an error that names it, also after a good one was read, until there is a good one again. There is no falling back on what was read before.
- Clones share what was read, so keep one for the program; it can be used from several threads.
- Put a new file in its place by a rename, so that no connection meets one that is half written.

## Serving

`ServerConfig` holds the certificate chain, the server's own first, and its P-256 key, read from PEM: the key may be PKCS #8 (`PRIVATE KEY`, from `openssl genpkey`) or SEC 1 (`EC PRIVATE KEY`, from `openssl ecparam -genkey`).
It fails when it is made, with `ServerConfigError`, if the chain is empty, the key isn't P-256 or isn't the first certificate's, or the certificate's key usage forbids signatures, so check it at startup.

```rust
use std::sync::Arc;
use kera_tls::{accept, NamedGroup, ServerConfig};

let config = ServerConfig::from_pem(&std::fs::read("chain.pem")?, &std::fs::read("key.pem")?)
    .and_then(|config| config.alpn_protocols(&[b"h2", b"http/1.1"]))   // the server's order; a Result
    .map_err(|e| e.to_string())?;
let config = Arc::new(config);                                       // shared by every connection

let (socket, _) = listener.accept()?;
socket.set_read_timeout(Some(Duration::from_secs(10)))?;             // accept blocks until the client's Finished
let mut tls = accept(socket, &config).map_err(|e| e.to_string())?;
tls.alpn_protocol();                                                 // Option<&[u8]>, the first of the server's that the client offered
tls.server_name();                                                   // Option<&str>, the client's SNI, which chooses nothing
// then read, write_all and close, as on a TlsStream
```

`ServerConfig::cipher_suites(&[..])` and `key_exchange_groups(&[NamedGroup::X25519, NamedGroup::Secp256r1])` set the server's order, and return the configuration; `alpn_protocols` returns a `Result`, since a name has to have 1 to 255 bytes.
A client that offers ALPN protocols and none of the server's gets the alert no_application_protocol; a client that offers none, or a server with none, goes on with `alpn_protocol()` as `None`.

`ServerConnection` is the same server with no stream, for a server that parks connections waiting for bytes: it never reads, writes or waits.

```rust
let mut connection = kera_tls::ServerConnection::new(&config)?;
connection.received(&bytes_that_came)?;          // on Err, the alert is in the output: send it, then close
socket.write_all(connection.output())?;           // or write what the socket takes, then output_sent(count)
connection.output_sent(connection.output().len());
if !connection.is_handshaking() {
    let count = connection.read(&mut buffer);     // application data that has come; 0 if none
    connection.write(b"response")?;               // sealed into the output; TlsError::Handshaking before the end
}
```

`key_update(request_peer)` sends a KeyUpdate, `close()` puts close_notify into the output, and `received_close()` says the client sent its own.
`ServerStream::read` returns `WouldBlock` from the stream without failing the connection, as `TlsStream::read` does.
A deadline for a handshake that stalls, and a bound on how many handshakes run at once, are the caller's: each ClientHello costs a key exchange and an ECDSA signature.

## Errors

`connect` and `close` return `TlsError`, and `read` and `write` wrap it in an `io::Error` whose text is the same message.

| `TlsError` | Meaning | `io::ErrorKind` from `read` and `write` |
|---|---|---|
| `Io(String)` | The stream underneath failed or ended early. | `UnexpectedEof` |
| `AlertReceived(u8)` | The server sent this fatal alert; one in the clear may be anyone's. | `InvalidData` |
| `Protocol { alert, reason }` | The server broke the protocol or offered nothing in common; `alert` was sent. | `InvalidData` |
| `Certificate(webpki::Error)` | webpki refused the certificate: expired, unknown issuer, wrong name and so on. | `InvalidData` |
| `Closed` | The connection was already closed. | `NotConnected` |
| `Handshaking` | A `ClientConnection` or a server's connection was given data to write before its handshake was over; nothing was sent. | `InvalidData` |

`error.alert()` gives the alert that was sent, if one was, and `kera_tls::alert_name(code)` its name, such as `handshake_failure`.
A server that speaks only TLS 1.2 fails with a `Protocol` error of `protocol_version`, or with the server's own alert; there is no fallback to offer.
`TlsError` implements `std::error::Error`, `Display`, `Clone` and `PartialEq`; the examples in Keratine turn it into a message with `map_err(|e| e.to_string())` or `format!("{}", e)`.

## What it speaks

- TLS 1.3 only, as a client and as a server.
- Key exchange by X25519, or P-256 if the server asks with a HelloRetryRequest, which costs one more round trip.
- TLS_AES_128_GCM_SHA256, TLS_CHACHA20_POLY1305_SHA256 and TLS_AES_256_GCM_SHA384.
- Server certificates with RSA keys of 2048 to 8192 bits, P-256 or P-384, signed with RSA PKCS #1 v1.5, RSASSA-PSS or ECDSA; the handshake itself is signed with ECDSA or RSASSA-PSS.
- SNI, ALPN, KeyUpdate and alerts both ways.

It does not do TLS 1.2 or older, session resumption or 0-RTT, client certificates (a server that asks gets an empty one, so mutual TLS fails), revocation by CRL or OCSP, or Ed25519 or P-521 certificates.
As a server it does no resumption or tickets, 0-RTT, client certificates, RSA or P-384 keys, several certificates by SNI, OCSP stapling or TLS 1.2.
A server that needs one of these needs a proxy in front, or another client; say so, and don't work around it with `insecure_skip_verification`.

Secrets are wiped when the handshake and the stream drop them, and the key exchange and record protection aim at constant time, which is tested by reading the machine code and not proved.
Rattle proves the crate memory safe.

## Checking a chain without a handshake

webpki checks a chain that came some other way, such as a signed document's, with `kera_webpki_algs` as its algorithms.
`kera-webpki-algs/bench/main.rs` is the working example, and this is its core.

```rust
use std::time::Duration;

use pki_types::pem::PemObject;
use pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use webpki::{EndEntityCert, ExtendedKeyUsage, PathBuilder};

fn read_pem(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let text = std::fs::read(path).map_err(|e| format!("cannot read {}: {}", path, e))?;
    let mut certificates = Vec::new();
    for block in CertificateDer::pem_slice_iter(&text) {
        certificates.push(block.map_err(|e| format!("{}: {}", path, e))?);
    }
    Ok(certificates)
}

fn check(chain: &[CertificateDer<'static>], bundle: &[CertificateDer<'static>], host: &str, unix_seconds: u64) -> Result<(), String> {
    let mut roots: Vec<TrustAnchor<'static>> = Vec::new();
    for certificate in bundle {
        if let Ok(anchor) = webpki::anchor_from_trusted_cert(certificate) {
            roots.push(anchor.to_owned());
        }
    }
    let algorithms = kera_webpki_algs::all_verification_algs();
    let now = UnixTime::since_unix_epoch(Duration::from_secs(unix_seconds));
    let leaf = match chain.first() {
        Some(leaf) => EndEntityCert::try_from(leaf).map_err(|e| format!("{}", e))?,
        None => return Err("the chain is empty".to_string()),
    };
    let sources = [&chain[1..]];
    PathBuilder::new(&sources, None, &ExtendedKeyUsage::server_auth(), &algorithms, &roots)
        .build(&leaf, now)
        .map_err(|e| format!("{}", e))?;
    let name = ServerName::try_from(host).map_err(|e| format!("{:?}", e))?;
    leaf.verify_is_valid_for_subject_name(&name).map_err(|e| format!("{}", e))
}
```

- The API is rustls-webpki 0.104.0-alpha.9's, with the features `alloc` and `std`, so code written from memory of 0.103's `EndEntityCert::verify_for_usage` and `KeyUsage` doesn't compile: a chain is checked by `PathBuilder::new(intermediates, revocation, eku, algorithms, anchors).build(leaf, now)`, and the intermediates are a slice of slices.
  `ExtendedKeyUsage::server_auth()` and `client_auth()` are functions here, where upstream has the constants `SERVER_AUTH` and `CLIENT_AUTH`.
  webpki has no algorithms of its own, so an algorithm is a function of `kera_webpki_algs`, in lower case: `ecdsa_p256_sha256()` where rustls code writes `rustls_ring::ECDSA_P256_SHA256`.
- `all_verification_algs()` returns a new `Vec<&'static dyn SignatureVerificationAlgorithm>` at each call, for `PathBuilder::new`.
  One algorithm, for `EndEntityCert::verify_signature`, is `ecdsa_p256_sha256()`, `ecdsa_p384_sha384()`, `rsa_pss_2048_8192_sha256_legacy_key()`, `rsa_pkcs1_2048_8192_sha256()` and their kin; the crate's `lib.rs` lists all fourteen.
- RSA keys under 2048 bits are refused, and so is an even exponent or one above 2^33 - 1, as ring does.
  Ed25519, P-521 and ECDSA with SHA-512 are missing, since `kera-ecc` has none of them.
- `kera_tls::TrustAnchors` holds its anchors for a handshake and does not hand them out, so a chain checked by hand reads the bundle itself, as `read_pem` does.
  pki-types' `PemObject` gives `from_pem_slice`, `pem_slice_iter`, `from_pem_file` and `pem_file_iter` on `CertificateDer`.
- The `None` is the revocation options, and `with_path_verification` adds a check of the path; webpki checks CRLs that the caller gives, and nothing here fetches one.
- A CA whose KeyUsage leaves out `keyCertSign` issues nothing, as RFC 5280 says: a path through it fails with `IssuerNotCertSigner`, and webpki tries another path if there is one.

## Not rustls

Code written from memory of rustls doesn't compile here.

| rustls | Here |
|---|---|
| `ClientConfig::builder()...`, `ClientConnection` over a stream, `StreamOwned` | `TlsConfig::new(host, anchors)`, `kera_tls::connect(stream, &config)`, `TlsStream<S>` |
| `RootCertStore`, `webpki-roots`, `rustls-native-certs` | `kera_tls::TrustAnchors::system()` or `from_pem_file` |
| `ServerName::try_from(host)` passed to the connection | the `&str` given to `TlsConfig::new` |
| a config shared by every host | one `TlsConfig` for each server name |
| `ClientConnection` with `read_tls`, `process_new_packets`, `write_tls` | `kera_tls::ClientConnection` with `received(bytes)`, `output()` and `output_sent(count)` |
| `complete_io` | none: `connect` blocks through the handshake, and `read` and `write` block on the stream |
| `ServerConfig::builder().with_single_cert(chain, key)` | `kera_tls::ServerConfig::from_pem(chain_pem, key_pem)?`, with a P-256 key |
| `ServerConnection` with `read_tls`, `process_new_packets`, `write_tls` | `kera_tls::ServerConnection` with `received(bytes)`, `output()` and `output_sent(count)` |
| `ServerConnection` over a stream, `StreamOwned` | `kera_tls::accept(stream, &config)`, `ServerStream<S>` |
| client certificates, a `ResolvesServerCert` that picks by SNI | not offered |

Keratine once had a `kera-x509` crate that held `TrustAnchors` and a chain checker of its own.
It was deleted on 20 December 2026: the type is `kera_tls::TrustAnchors` now, and webpki is the only X.509 parser.
Code or notes that name `kera_x509` are from before that.
