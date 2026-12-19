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

## TLS, planned as `kera-tls` and the crates below it

A TLS 1.3 client, for MySQL on an untrusted network and for outgoing HTTPS.
Its primitives are crates of their own, so that a program takes only what it needs: AEAD ciphers in `kera-aead`, X25519 and ECDSA P-256 in `kera-ecc`, certificates in `kera-x509`, HKDF in `kera-sha`, and signature verification in `kera-rsa`.
The ciphers and X25519 handle secrets, so they have to run in constant time, which Rattle can't prove; that is a tested goal, not a claim.
Issue #8 has the plan.
