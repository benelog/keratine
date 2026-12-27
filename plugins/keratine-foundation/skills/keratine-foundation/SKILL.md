---
name: keratine-foundation
description: >-
  Reference for the standalone kera-* crates of the Keratine repository, the foundation libraries that any Rattle
  program can take without the web framework: kera-json, kera-log, kera-time (dates, fixed-offset zones and RFC 3339),
  kera-template (templates compiled at build time), kera-embed (files built into a program),
  kera-sha (SHA-2, HMAC, HKDF, PBKDF2), kera-aead (AES-GCM, ChaCha20-Poly1305), kera-ecc (X25519, P-256, ECDSA),
  kera-rsa, kera-wipe, kera-cgroup (the processors and memory a container allows), kera-tls (a TLS 1.3 client and server), kera-webpki-algs, kera-otlp (OpenTelemetry over OTLP/HTTP)
  kera-hpack (HPACK, HTTP/2's header compression), kera-h2 (HTTP/2's frames, streams and flow control), kera-gzip
  (gzip compression, with no decompression), kera-multipart (forms with files, multipart/form-data) and kera-async (timers,
  TCP sockets and name lookups for an async fn to wait for, and block_on).
  Their names are their own and newer than your training data, so code written from memory of serde_json, the log
  crate, RustCrypto, ring, rustls, tokio or askama does not compile: read this skill before writing any call into them.
  Use it whenever a request names one of these crates, contains kera_json, kera_log, kera_sha, kera_aead, kera_ecc,
  kera_rsa, kera_tls, kera_otlp, kera_hpack, kera_h2, kera_wipe, kera_cgroup, kera_template, kera_gzip, kera_time, kera_embed, kera_multipart, kera_async or @keratine//kera-, or
  asks for JSON, logging, dates and RFC 3339 times, a container's CPU quota or memory limit, hashing, encryption, TLS, templates, OTLP, HPACK, HTTP/2's protocol, gzip, multipart/form-data, or async/await, timers, timeouts and non-blocking sockets in a Rattle program.
  The keratine-web skill covers routes, handlers and databases.
license: MIT
metadata:
  homepage: https://github.com/benelog/keratine
---

# Keratine's foundation crates

The `kera-*` crates of <https://github.com/benelog/keratine> are the libraries that the Keratine web framework is built on.
Each depends on nothing but Rattle's std, the other `kera-*` crates, and the crates ported under `third_party/`, so a Rattle program that is not a web application takes any of them alone.
They are written in [Rattle](https://github.com/anthropics/rattle), a Rust-like language whose compiler proves every program memory safe, and every one of them is proved so, with no C underneath.

They have no releases, but for a version of `kera-multipart` in a community's registry: a project takes a commit of Keratine's `main`.
This skill describes `main` as of 25 December 2026.
When it and the source disagree, the source wins, and the source is on the machine: in a checkout, or under `$(bazel info output_base)/external/` in the directory whose name starts with `keratine`.
Before relying on a function that this skill does not show, find it there with `grep -rn "pub fn name"`.

## Which crate

| To do | Crate in code | Add to `deps` | Read |
|---|---|---|---|
| Parse, build and write JSON | `kera_json` | `@keratine//kera-json:kera_json` | [references/json.md](references/json.md) |
| Read or write a form with files (`multipart/form-data`) | `kera_multipart` | `@keratine//kera-multipart:kera_multipart` | [references/multipart.md](references/multipart.md) |
| Log with levels, named loggers, a rolling file | `kera_log` | `@keratine//kera-log:kera_log` | [references/log.md](references/log.md) |
| Read and write RFC 3339, dates, weekdays, fixed-offset zones | `kera_time` | `@keratine//kera-time:kera_time` | [references/time.md](references/time.md) |
| Render HTML or text from typed templates | `kera_template` | `@keratine//kera-template:kera_template` | [references/template.md](references/template.md) |
| Build files into the program, in place of `include_bytes!` | `kera_embed` | `@keratine//kera-embed:kera_embed`, and `embedded_files` from `embed.bzl` | [references/embed.md](references/embed.md) |
| SHA-1, SHA-256, SHA-384, SHA-512, HMAC, HKDF, PBKDF2 | `kera_sha` | `@keratine//kera-sha:kera_sha` | [references/crypto.md](references/crypto.md) |
| AES-128-GCM, AES-256-GCM, ChaCha20-Poly1305 | `kera_aead` | `@keratine//kera-aead:kera_aead` | [references/crypto.md](references/crypto.md) |
| X25519 and P-256 key exchange, ECDSA P-256 and P-384 verification, ECDSA P-256 signing | `kera_ecc` | `@keratine//kera-ecc:kera_ecc` | [references/crypto.md](references/crypto.md) |
| RSA public keys, OAEP encryption, PSS and PKCS #1 v1.5 verification, base64 | `kera_rsa` | `@keratine//kera-rsa:kera_rsa` | [references/crypto.md](references/crypto.md) |
| Overwrite a secret with zeros | `kera_wipe` | `@keratine//kera-wipe:kera_wipe` | [references/crypto.md](references/crypto.md) |
| Count the processors and the memory that a container's control group allows | `kera_cgroup` | `@keratine//kera-cgroup:kera_cgroup` | [references/cgroup.md](references/cgroup.md) |
| Open a TLS 1.3 connection as a client | `kera_tls` | `@keratine//kera-tls:kera_tls` | [references/tls.md](references/tls.md) |
| Serve TLS 1.3 with a P-256 certificate and ALPN | `kera_tls` | `@keratine//kera-tls:kera_tls` | [references/tls.md](references/tls.md) |
| Check a certificate chain without a handshake | `webpki`, `kera_webpki_algs` | see the file | [references/tls.md](references/tls.md) |
| Send spans, metrics and log records over OTLP/HTTP | `kera_otlp` | `@keratine//kera-otlp:kera_otlp` | [references/otlp.md](references/otlp.md) |
| Encode and decode HTTP/2 header blocks (HPACK) | `kera_hpack` | `@keratine//kera-hpack:kera_hpack` | [references/hpack.md](references/hpack.md) |
| Speak HTTP/2 as a client or a server over a socket of one's own | `kera_h2` | `@keratine//kera-h2:kera_h2` | [references/h2.md](references/h2.md) |
| Wait in an `async fn` for a time, a TCP socket or a name's addresses, and run one with `block_on` | `kera_async` | `@keratine//kera-async:kera_async` | [references/async.md](references/async.md) |
| Compress to gzip or raw DEFLATE, CRC-32 (compression only) | `kera_gzip` | `@keratine//kera-gzip:kera_gzip` | [references/gzip.md](references/gzip.md) |

For HTTP there are no `kera-*` crates but `kera-hpack`, HTTP/2's header compression, `kera-h2`, HTTP/2's protocol without I/O, and `kera-multipart`, a body of `multipart/form-data`.
An HTTP client is `keratine_client` and a server is `keratine`, both part of the framework, which the keratine-web skill covers.

## First-run setup

Rattle runs on x86-64 Linux with AVX2 only.
It has no releases and no package registry of its own: the compiler is built from a checkout, and a program is a Bazel module that takes Keratine as another Bazel module, whatever part of it the program uses.
The one exception is `kera-multipart`, which is also in RattleRack, a community's registry with a tool of its own, `rack`; [references/multipart.md](references/multipart.md) says when to take it from there.

`MODULE.bazel`:

```starlark
module(name = "myapp")

bazel_dep(name = "rattle")
bazel_dep(name = "keratine")

git_override(
    module_name = "keratine",
    remote = "https://github.com/benelog/keratine.git",
    commit = "...",  # a commit of main
)
```

`.bazelrc`, since only the root module may say where Rattle is, with `.bazelversion` copied from Keratine's:

```
common --override_module=rattle=/path/to/rattle/rattle
```

`BUILD.bazel`, with a label for each crate that the code names in a `use`, and `@rattle//library/std` always:

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary")

rattle_binary(
    name = "tool",
    deps = [
        "@keratine//kera-json:kera_json",
        "@keratine//kera-sha:kera_sha",
        "@rattle//library/std",
    ],
)
```

`bazel run //:tool` compiles `src/main.rs`, proves it and runs it.
None of these crates links C, so a program needs no `cc_deps` and no `axioms` for them, and its verdict is unconditional.
[references/setup.md](references/setup.md) has the rest: the checkout, the first build's cost, running an edit without the proof, tests, and the Rust habits that break in Rattle.

## Each crate at a glance

```rust
// kera_json: a value, a parser and a writer. No derive and no json! macro, but json_fields! for a struct.
use kera_json::{json_fields, FromJson, Json, JsonError, ToJson};
let value = Json::object().with("id", 7).with("tags", Json::array().with_item("a"));
let parsed = Json::parse(text)?;                       // Result<Json, JsonError>
let title: String = parsed.str_field("title")?;        // opt_str_field for missing or null
let tags: Vec<String> = parsed.field_as("tags")?;      // any FromJson type; an error says "tags[1]: expected a string"
let text: String = value.to_string();                  // compact; to_pretty() indents
json_fields!(Point { x: "x", y: "y" });                // at the top level: ToJson and FromJson for a struct

// kera_multipart: a form with files, as slices of the body.
use kera_multipart::{parse, Form, Part};
let parts: Vec<Part> = parse(content_type, &body)?;    // Result<_, MultipartError>; the Content-Type has the boundary
// part.name(), part.filename() is Some for a file, part.content() is &[u8], part.text() is Option<&str>
let (content_type, body) = Form::new().with_text("title", "a cat").with_file("photo", "cat.png", "image/png", bytes).encode();
// A form with a file that doesn't fit in memory: FormReader reads it in pieces, and FormOutline and FormWriter write it

// kera_log: a logger is a value, and the first argument of every macro.
use kera_log::{info, Async, Console, Logger, RollingFile};
let root = Logger::builder()
    .spec("info,billing.import=debug")?                // Result<_, String>
    .appender(Console::new())
    .appender(Async::new(RollingFile::new("logs/billing.log").daily().max_size(10 << 20).keep(30)))   // written from a thread of its own
    .build();
let log = root.named("billing.import");
info!(log, "imported {} rows", count);
root.flush(std::time::Duration::from_secs(5));         // before exit: Async's queue is written

// kera_time: instants from 0000 to 9999, RFC 3339, and zones as fixed offsets only.
use kera_time::{Fraction, Instant, Zone};
let created = Instant::parse_rfc3339("2026-08-22T03:34:57.168873093Z")?;   // any offset; Err(TimeError) if not one
let stored: String = created.to_rfc3339(Fraction::Fixed(3));            // UTC, "2026-08-22T03:34:57.168Z"
let local = created.date_time(Zone::parse("+09:00")?)?;                 // local.date(), local.hour(), ...

// kera_embed: files that `embedded_files` in BUILD.bazel wrote into a crate, here one named app_files.
let files: kera_embed::Files = app_files::files();
let help: Option<&kera_embed::Embedded> = files.find("help.txt");   // .bytes() is &'static [u8], .sha256() hex
// .gzip() is Some(&Gzipped) with its own .bytes() and .sha256() if embedded_files had gzip = True and it shrank

// kera_sha
use kera_sha::{hkdf_sha256_expand, hkdf_sha256_extract, hmac_sha256, pbkdf2_hmac_sha256, sha256, Sha256};
let digest: [u8; 32] = sha256(b"abc");
let mut hasher = Sha256::new();
hasher.update(b"a");
let digest = hasher.finish();                          // finish, not finalize
let mac = hmac_sha256(key, message);
let okm = hkdf_sha256_expand(&hkdf_sha256_extract(salt, ikm), info, 42)?;
let derived = pbkdf2_hmac_sha256(password, salt, 4096, 32);

// kera_aead
use kera_aead::Aes256Gcm;
let cipher = Aes256Gcm::new(&key);                     // &[u8; 32]; from_slice(&bytes)? for a slice
let sealed = cipher.seal(&nonce, aad, plaintext)?;     // ciphertext followed by the 16-byte tag
let plain = cipher.open(&nonce, aad, &sealed)?;

// kera_ecc, kera_rsa, kera_wipe
let shared = kera_ecc::x25519_shared_secret(&secret, &peer_public)?;
let key = kera_rsa::PublicKey::from_pem(pem)?;
kera_rsa::verify_pss(&key, kera_rsa::SignatureHash::Sha256, message, signature)?;
kera_wipe::wipe(&mut secret_bytes);

// kera_tls: a blocking TLS 1.3 client over any Read + Write.
use std::sync::Arc;
let anchors = Arc::new(kera_tls::TrustAnchors::system()?);   // or a kera_tls::CaFile, which follows its file
let config = kera_tls::TlsConfig::new(host, anchors).alpn_protocols(&[b"http/1.1"]);
let mut tls = kera_tls::connect(std::net::TcpStream::connect((host, 443))?, &config)?;
// The same client fed bytes, for an async socket: kera_tls::ClientConnection::new(&config)?.
// And a TLS 1.3 server, over a stream or fed bytes by kera_tls::ServerConnection.
let server = Arc::new(kera_tls::ServerConfig::from_pem(&chain_pem, &key_pem)?.alpn_protocols(&[b"http/1.1"])?);
let mut served = kera_tls::accept(socket, &server)?;

// kera_async: one thread that wakes futures. No spawn, no macros and no global: the reactor is a value.
use kera_async::{block_on, Limit, Reactor, TcpStream};
let reactor = Reactor::start()?;                       // io::Result; after std::signal::Signals::new, if the program has it
let limit = Some(Limit::new("read_timeout", std::time::Duration::from_secs(30)));   // the error names it
let count = block_on(async {
    let stream = TcpStream::connect(&reactor, address, limit).await?;   // a SocketAddr; reactor.look_up(host, port, limit) gives them
    stream.write_all(b"PING\r\n", limit).await?;       // &self, so one future may read while another writes
    stream.read(&mut buffer, limit).await              // io::Result<usize>, 0 at the end
})?;

// kera_gzip: compression only, and nothing in it fails.
let packed: Vec<u8> = kera_gzip::gzip(body);           // one gzip member, the same bytes for the same input
let raw: Vec<u8> = kera_gzip::deflate(body);           // the raw RFC 1951 stream, with no header
let check: u32 = kera_gzip::crc32(body);
```

Each `?` above is on that crate's own error type, so a real function maps them to one error of its own, as `map_err(|e| e.to_string())` does in the references' examples.

A template is a file, and the build turns it into a function:

```html
@param name: &str
@param items: &[String]

<h1>Hello, ${name}</h1>
<ul>
  @for(item in items)
  <li>${item}</li>
  @endfor
</ul>
```

`templates/greeting.html` becomes `templates::greeting(name, &items)`, which returns `kera_template::Html` with every value escaped.
It needs `template_sources` in `BUILD.bazel` and two changed attributes on the binary; read [references/template.md](references/template.md) before writing either.

## What holds for all of them

- **A panic aborts the process.**
  Rattle has no unwinding and no `catch_unwind`, so what reads input returns a `Result` or an `Option`, and the caller matches it or passes it on with `?`.
  `unwrap()` and `expect()` are for tests and for failures at startup.
- **The names are these crates' own.**
  A hasher ends with `finish`, an AEAD has `seal` and `open`, JSON's string variant is `Json::Str`, and a logging macro takes the logger first.
  There are no traits to be generic over a hash or a cipher.
  When a name from another ecosystem comes to mind, look it up in the reference before writing it.
- **Nothing is derived or reflected.**
  Rattle has no procedural macros, so there is no `#[derive(Serialize)]` and no template macro: a type converts to JSON by a `ToJson` it writes, or that `json_fields!` writes from a list of its fields, and a template is compiled by a Bazel rule.
- **Nothing is global.**
  A logger, an exporter and a TLS configuration are values that `main` builds and passes on.
  No crate reads an environment variable for its configuration; the program reads its own and calls constructors.
- **No crate makes randomness.**
  Keys, nonces and scalars are the caller's, as fixed-size arrays (`&[u8; 32]`, `&[u8; 12]`).
  `kera_rsa::random_bytes(length)` reads `/dev/urandom`, and a program without `kera-rsa` reads that file itself.
- **Secrets: a type wipes what it holds, and the caller wipes what it passed.**
  The key array given to a cipher or an HMAC, a shared secret and a plaintext are the caller's to zero with `kera_wipe::wipe`, since a plain loop of zero stores may be optimized away.
- **Memory safety is proved; constant time is tested.**
  Rattle proves each crate memory safe.
  That the crypto runs in constant time on its secrets was checked by reading its machine code, and is not a proof.
  Some functions also have functional contracts that the build proves: the JSON parser and writer, `escape_html`, the parser of `kera-multipart`, HPACK's decoder, and HTTP/2's frames, stream states, windows and requests.
- **One signer, TLS 1.3 only, compression only.**
  `kera-ecc` signs with ECDSA on P-256 and SHA-256 and with nothing else, `kera-rsa` verifies signatures and does not sign, RSA has the public half alone, `kera-tls` is a client and a server of TLS 1.3 and of nothing older, whose server takes a P-256 certificate and no other, and `kera-gzip` compresses and does not decompress.
  When the user needs what is missing, say so; do not improvise a primitive.

## When something fails

| Symptom | Cause |
|---|---|
| `bazel` cannot find the module `rattle` | `.bazelrc` in the root module lacks `common --override_module=rattle=/path/to/rattle/rattle` |
| A crate is not found by `use` | Its label is missing from `deps`. A crate that the code names is listed, even when another dependency already brings it |
| The process dies with `SIGILL` | A panic: an `unwrap()`, a failed `assert!`, an overflow or a bad index. Return a `Result` instead |
| `hasher.finalize()`, `cipher.encrypt(...)`, `Json::String(...)`, `serde_json::json!` do not exist | They are other libraries' names: `finish()`, `seal(...)`, `Json::Str(...)`, `Json::object().with(...)` |
| `info!("...")` does not compile | The logger is the first argument: `info!(log, "...")` |
| Nothing is logged | The builder has no appender, or the logger's level is above the record's. Levels are fixed at `build()` |
| `Pattern::parse` fails at startup | An unknown conversion word, or a letter straight after `%n`. That is the intent: a typo shows at startup |
| `as_i64()` is `None` for `1.0`, or a large integer came back as a float | `Int` is a number written without a fraction or exponent that fits an `i64`; every other number is `Float` |
| `mod templates;` finds no file | The binary is still built from `src/`: set `srcs = [":NAME"]` and `root = "NAME/main.rs"` to the `template_sources` target |
| A template's `${...}` is refused as not closed | A value or directive has to close on the line where it opens, and JavaScript's own `${...}` goes between `@raw` and `@endraw` |
| Every TLS handshake fails with `UnknownIssuer` | The trust anchors are empty or the wrong bundle. `TrustAnchors::system()` reads Debian's path; pass another to `from_pem_file` |
| A CA that was added to the file, or taken out of it, changes nothing until a restart | The program keeps `TrustAnchors`. Keep a `kera_tls::CaFile` and call `anchors()` for each connection |
| A TLS read fails with `UnexpectedEof` at the end | The server closed without close_notify. `read` returns `Ok(0)` only after close_notify |
| `open` returns `AeadError::Forged` | The tag does not match: the message, its associated data or its nonce was changed, or the key is wrong. There is no partial plaintext to use |
| Spans do not arrive | The endpoint's URL has no port, which means 80 or 443 and not 4318; or the collector takes only gRPC. `kera-otlp` speaks OTLP/HTTP in JSON |

## Where to look next

| Task | Read |
|---|---|
| The Rattle checkout, the first build, `--config=unproved`, tests, Rust habits that break in Rattle | [references/setup.md](references/setup.md) |
| `Json`, readers, `ToJson`, `FromJson` and `json_fields!`, what the parser accepts and what is proved | [references/json.md](references/json.md) |
| `Logger`, specs, appenders, rolling, patterns, an appender of one's own | [references/log.md](references/log.md) |
| Instants, RFC 3339, dates, weekdays, zones, and why there is no zone database | [references/time.md](references/time.md) |
| Template syntax, `template_sources`, escaping, the compiler's errors | [references/template.md](references/template.md) |
| Files built into a program with `embedded_files`, and the paths it takes | [references/embed.md](references/embed.md) |
| Hashes, HMAC, HKDF, PBKDF2, AEADs, X25519, P-256, ECDSA, RSA, wiping | [references/crypto.md](references/crypto.md) |
| A TLS 1.3 client and server, trust anchors, checking a chain, what TLS leaves out | [references/tls.md](references/tls.md) |
| Spans, trace context, metrics and logs over OTLP/HTTP | [references/otlp.md](references/otlp.md) |
| HTTP/2 header blocks with HPACK | [references/hpack.md](references/hpack.md) |
| HTTP/2's frames, streams and flow control, for a client and for a server | [references/h2.md](references/h2.md) |
| gzip and DEFLATE, what they write, how fast, and what is left out | [references/gzip.md](references/gzip.md) |

For why a crate is built as it is and what was rejected, `notes/decisions.md` in Keratine's repository lists the files under `notes/decisions/`.
