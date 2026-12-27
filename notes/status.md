# Status

What the build proves about each crate, what it assumes, and what was run against real servers and clients.
`README.md` has the short version.

Every crate builds, and every test passes, with the compiler bootstrapped from Rattle's main branch on 19 December 2026.
No module is left out of a proof with `unproved`.

## What the prover's verdicts say

| What | Verdict |
|---|---|
| `kera-json`, `kera-multipart`, `kera-log`, `kera-time`, `kera-sha`, `kera-rsa`, `kera-aead`, `kera-ecc`, `kera-webpki-algs`, `kera-tls`, `kera-wipe`, `kera-cgroup`, `kera-async`, `kera-gzip`, `kera-otlp`, `kera-hpack`, `kera-h2`, `kera-template` and its compiler, `kera-embed` and its tool, `keratine-core`, `keratine-client`, `keratine-db` and its `testing`, `keratine-db-wire`, `keratine-mysql`, `keratine-postgres`, `keratine-libsql`, `keratine-migrate`, `keratine-sqlite` and its `sql`, `keratine-otel`, `keratine-gzip`, `keratine-cors`, `keratine-static`, `keratine-tls`, `keratine-test`, `example-stream` | Proved memory safe, every module, with their tests |
| `third_party/rustcrypto-sha2` and `third_party/cfg-if`, RustCrypto's SHA-2 compression ported to weigh against `kera-sha` (#24), which nothing else uses | Proved memory safe, with their tests |
| `third_party/rustls-webpki` 0.104.0-alpha.9 (#34), `third_party/rustls-pki-types` 1.16.0 and `third_party/untrusted` 0.9.0, ported for `kera-tls` (#25), and the shims `third_party/zeroize` and `third_party/base64` | Proved memory safe, with their tests; pki-types' one unsafe call, whose `requires` its `proofs/` proves |
| `keratine-mysql`'s, `keratine-postgres`'s, `keratine-libsql`'s, `keratine-migrate`'s, `kera-tls`'s and `keratine-client`'s `live_check`, and `kera-tls`'s `live_server` | Executables with an unconditional verdict |
| `example-todo`, and `keratine-sqlite`'s and `keratine-migrate`'s tests | An executable with a verdict that assumes `keratine_sqlite`'s C functions as axioms |

How far a proof reaches depends on whether the program links C, as Rattle's `docs/THREAT_MODEL.md` says ("What a verified build guarantees" and "With foreign code"):

- One that links none, such as `example-stream`, is proved memory safe down to the bytes of its x86-64 executable, as Rattle's models of x86 and Linux run them, with no axioms.
  `bazel build //example-stream:stream` writes no list of axioms, and `bazel-bin/example-stream/stream` is a copy of `stream.verdict`, the verified executable.
- One that links SQLite is proved down to MIR, the compiler's intermediate form, and no theorem covers its executable.
- What reaches the executable is memory safety, since no `main` here has a contract; the functional contracts below are proved of the functions that have them.

`example-todo` links SQLite, so its verdict is conditional:

- Rattle proves the program's MIR keeps `main`'s contract if each of the 28 functions in `keratine-sqlite/src/ffi.rs` is safe at any arguments, returns a valid value and doesn't exit.
- That is true of the handles that the driver passes, not of any integer: the C side trusts that a handle is one that `ksq_open` or `ksq_prepare` returned and that hasn't been closed, and that one thread uses it at a time.
- The prover doesn't check that; the code does, by construction, and a reader can check it in one file:
  - `ffi` is private to `keratine-sqlite`.
  - Each handle is owned by one `SqliteConnection` or `Statement` that closes it in `Drop`.
  - A `Statement` is owned by the connection that prepared it, in the statements it keeps or in the method that runs it, and the connection finalizes the ones it keeps before it closes its own handle.
  - Every method that uses one takes `&mut self`, but for `in_transaction` of the async half, which reads one flag of the connection by `&self` and so can't run beside a method that changes it.
- The verdict also trusts SQLite and the shim in `keratine-sqlite/c/`, the backend, the link and libc, and `bazel build //example-todo:todo` writes the full list to `bazel-bin/example-todo/todo.verdict.axioms`.

## Functional contracts

These are plain Rattle with functional contracts, which the build proves.
The rest of Keratine is proved memory safe, with no functional contract.

- **HTTP:** `keratine-core`'s HTTP framing, head parser, response heads and percent-encoding.
  "What is proved about HTTP" in `notes/decisions/proofs.md` lists each claim and what it assumes.
  - `keratine-client` reuses that framing, and its response-head parser has contracts that the build proves as well; "An HTTP client" in `notes/decisions/client.md` lists them.
- **Templates:** `kera-template`'s `escape_html`.
  Its output holds none of `&`, `<`, `>`, `"` and `'` except as the first character of the five references it writes, and decodes back to its input.
  The rest of `kera-template` is dialect code, proved memory safe.
- **MySQL:** the driver's packet framing, field reader and rows; "What is proved about MySQL" lists those claims.
- **JSON:** `kera-json`'s parser and writer.
  - The parser is total, with its 128-level bound in the proof.
  - It accepts exactly what a twin of RFC 8259's grammar accepts.
  - Parsing what the writer wrote gives the value back, for every value without floats; "What is proved about JSON" in `notes/decisions/proofs.md` says what is claimed about numbers and why floats are left out of the round trip.
- **Forms with files:** `kera-multipart`'s parser, which is total.
  - The parts that it gives are the whole body between its first boundary and its last, each ends at the first delimiter, and there are no more of them, nor of their header fields, than the limits say.
  - A body that comes in pieces gives the same parts, wherever it was cut.
  - "What is proved about multipart forms" lists the claims.
- **HPACK:** `kera-hpack`'s decoder, which is total.
  - It never reads past a block, and accepts Huffman code only with at most 7 bits of EOS's padding.
  - It keeps its dynamic table within the limit the caller set, accepts only indices that name an entry, and stops at the caller's limit on a header list.
  - "What is proved about HPACK" lists the claims, and the crate encodes and decodes every example of RFC 7541's Appendix C.
- **HTTP/2:** `kera-h2`.
  - Its frame parser: a frame header is its nine bytes as RFC 9113 draws them, a frame is cut where its length says and refused above `SETTINGS_MAX_FRAME_SIZE`, padding is removed as 6.1 says, and fixed payloads have their lengths and fields.
  - Its stream states and flow-control windows: each frame on a stream moves it or refuses it as RFC 9113's 5.1 says, no window passes 2^31 - 1, DATA never goes out beyond the server's windows, DATA beyond the client's is refused, and no more window is given back than data came.
    "What is proved about HTTP/2 frames" lists the claims, and the connection that acts on them is dialect code with tests.
  - What a client sends the server, in `rules.rt` and `request.rt`: no stream takes HEADERS or DATA after the client ended it, no window passes 2^31 - 1 or drops below 0, and an accepted request's fields have names that are tokens in lower case, clean values, none of HTTP/1.1's connection fields, and `content-length`s that agree.
    "What is proved about HTTP/2 requests" lists the claims.

The crypto crates' constant time, and that their secrets are wiped, are not proved: they are checked by reading their machine code, which `tools/constant-time.sh` lists (`tools/README.md`).

## Against real servers and clients

- **Databases:**
  - The MySQL driver passes its live check against MySQL 8.4, with both of `caching_sha2_password`'s paths, in plain TCP and over TLS 1.3, also with `require_secure_transport=ON`, with `mysql_native_password`, and against MariaDB 11, in plain TCP and over TLS 1.3, by plain calls and by futures alike, and with futures dropped at each of their waits; `keratine-mysql/README.md` lists the runs.
  - The PostgreSQL driver passes its live check against PostgreSQL 17, with SCRAM-SHA-256, in plain TCP and over TLS 1.3, streamed and fetched results, and batches pipelined and rewritten, by plain calls and by futures alike, and with futures dropped at each of their waits; `keratine-postgres/README.md` lists the runs.
  - Both live checks also run nested transactions, isolation levels and read-only transactions against their servers, and `keratine-sqlite`'s tests do on SQLite.
  - The libSQL driver passes its live check against `sqld` 0.24.33, with a transaction that the server ended, one that `INSERT OR ROLLBACK` ended, and batches that stop at their first error and say how many rows are kept, by calls that block and by futures, and with a write transaction dropped at each of its waits, after which another writer has the lock within a second; `keratine-libsql/README.md` lists the runs and what was left out.
  - `keratine-migrate` passes its live check on MySQL 8.4, MariaDB 11, PostgreSQL 17 and `sqld` 0.24.33, with four programs that migrate at once, a script that fails halfway, and an index made with `CREATE INDEX CONCURRENTLY`; `keratine-migrate/README.md` lists the runs.
  - The example serves its API on SQLite, on MySQL, on PostgreSQL and on `sqld`, with only its URL changed.
- **TLS 1.3, `kera-tls`:**
  - Its client replays RFC 8448's 1-RTT and HelloRetryRequest traces byte for byte.
  - Its live check fetches `https://www.google.com/` with each of its three suites, and passes against `github.com`, `example.com` and `www.rfc-editor.org`, whose chains need P-384 keys.
  - The client is a state machine under `TlsStream`, and its tests cut a handshake's bytes at every place in both directions.
  - `TlsStream::handshake_times` gives how long a handshake's key exchange, chain, CertificateVerify and key schedule took, which the live check prints; `notes/load.md` has them against an RSA chain and an ECDSA one.
  - Its server answers RFC 8448's ClientHello with the trace's ServerHello and handshake keys, and serves its own client over each suite and both groups.
  - The server also serves `curl --tlsv1.3` and `openssl s_client -tls1_3`, which reports the ALPN protocol that it chose.
  - Whoever checks a server follows the file of the CAs that it trusts, by `CaFile`: tests of `keratine-client`, `kera-otlp` and the MySQL, PostgreSQL and libSQL drivers add a CA to the file and take it out again, and the next new connection to a TLS server follows each time.
- **HTTPS in the server, `keratine-tls`:**
  - `example-todo` with a certificate serves its API over HTTPS to `curl --cacert`, over HTTP/2 by ALPN and over HTTP/1.1 with `--http1.1`, and to `keratine-client` in its tests.
  - A client that stalls in the handshake is closed at `head_timeout` while others are served.
  - `keratine-tls/README.md` lists the run.
- **Stopping on SIGTERM:**
  - `docker stop` of a container running `example-todo` ends it with exit code 0 in about a quarter of a second, under runc, where it is PID 1, and under gVisor's runsc, where before it was killed with 137 and 143.
  - A request in flight at the signal gets its whole response, and an idle HTTPS connection gets close_notify; "Stopping on a signal, within a deadline (#56)" in `notes/decisions/stopping.md` lists the runs.
  - `curl -N` shows each row of `example-stream`'s `/export` and each event of its `/events` as it is made, over HTTP/1.1 and with `--http2-prior-knowledge`.
  - `curl -T` sends a 1 GiB file to `example-stream`'s `/sha256` over HTTP/1.1, in chunks and with a length, and over HTTP/2, and gets `sha256sum`'s hash from a server that holds at most 6.1 MB at its peak; `notes/load.md` has the runs.
  - `curl -F` and Chrome 159 send a 1 GiB file in a form to its `/form-sha256`, and get the same from one that holds at most 7.1 MB.
  - Headless Chrome shows the events of `example-stream`'s page over HTTP/1.1, and after a restart of the server comes back by itself with its `Last-Event-ID` and misses none; "Server-sent events (#181)" in `notes/decisions/responses.md` has the run.
  - With `--drain 3`, `example-todo` answers `curl` with `Connection: close`, and over HTTP/2, for the 3 seconds after SIGTERM, then refuses a connection and exits 0; "Draining before stopping, for Kubernetes (#62)" in `notes/decisions/stopping.md` lists the runs.
  - On a kind cluster under load from outside, a rollout of three pods of `example-todo` failed 42 to 68 requests with no drain, each refused or closed before its answer, and none with `--drain 3` or `--drain 15`; the same section lists the runs, and `tools/rollout/run.sh` repeats them.
- **A container's CPU quota:**
  - `example-todo` under `docker run --cpus 1` starts 8 workers in 1 shard, under runc on cgroup v2, in the host's group namespace, and under gVisor's runsc, which shows cgroup v1; with `--cpus 0.5`, `1.5` and a quota above the processors it rounds up and stays under them; "Processors and memory from the control group (#67)" in `notes/decisions/workers.md` lists the runs.
  - On Kubernetes, a pod with `limits.cpu: 1` starts 8 workers in 1 shard where one with no limit starts 32 in 8; on Cloud Run's second generation, a revision of 1 vCPU starts 8 workers in 2 shards, since startup CPU boost gives it 2 while it starts.
- **A container's memory limit:**
  - `example-todo` under `docker run --memory 256m` holds request bodies to 64 MiB and under `512m` to 128 MiB, and says so at startup; thirty bodies of 9 MiB at once got 503 past the limit, over HTTP/1.1 and HTTP/2, and the container stayed under 110 and 170 MiB, where with the limit off the OOM killer ended it; "The byte limit in a container (#80)" in `notes/decisions/limits.md` lists the runs.
- **The HTTP client, `keratine-client`** (`bazel run //keratine-client:live_check`):
  - It fetches `http://example.com/` and `https://www.google.com/`, and pages framed by `Content-Length` over both, each twice, the second time over the connection that the first one kept.
  - `https://www.google.com/`, `https://github.com/` and `https://example.com/` choose HTTP/2, and four fetches at once from four threads share the origin's one connection.
  - Four more at once on a new client, which has no connection yet, open one between them: one thread opens it and the others wait for it.
  - Futures on one thread do all of it again, over the connections that the plain calls left, and four at once share one HTTP/2 connection.
  - Each page is then read as it comes, to its end and once dropped after its first piece.
    A body dropped before its end leaves the next fetch a new connection over HTTP/1.1 and the same one over HTTP/2.
  - `bazel run //keratine-client:upload` sends a form with a file of 64 MiB, made as it is sent, to `example-stream` over HTTP/1.1 and over HTTP/2 with TLS, in a control group of 16 MiB, and gets the file's hash; `notes/load.md` has the runs.
    It also gets nginx 1.31.11's 413 for such a form without sending the rest, over both, and a form that nginx takes arrives whole.
    With `--expect`, nginx's 413 and a 401 of Go 1.27.5's server come before anything is read of the file, over both, and a server that says nothing gets the form after a second; "A body that waits until it is wanted (#226)" in `notes/decisions/client.md` lists the runs.
