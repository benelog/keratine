# ![Keratine](assets/keratine.svg)

Segment by segment, proven.

Keratine is a web framework written in [Rattle](https://github.com/anthropics/rattle), the Rust-like language whose compiler proves memory safety, and functional contracts where they are written.
It serves HTTP/1.1 and HTTP/2, in cleartext and over TLS 1.3, with routing, filters, an HTTP client, templates compiled at build time, one database layer over SQLite, MySQL, PostgreSQL and libSQL, and tracing with OpenTelemetry.

A rattlesnake's rattle is made of keratin, one segment added at each shed.

## Why Keratine

* **Proven memory safe.**
  Every crate is checked by Rattle's prover, so a request can't make the server read or write memory it shouldn't, even through the HTTP parser or the MySQL protocol reader.
* **A proved HTTP parser.**
  The code that frames requests, parses their heads and writes response heads has contracts that the build proves: no request can panic it, a head ends at its first empty line, an accepted head can't be read two ways, and no header value can add a header to a response.
  A handler reads one `Host` at most: the target's authority when the target is an absolute form, whatever `Host` came with it.
* **An HTTP client with the same proofs.**
  `keratine-client` calls other services over HTTP and HTTPS, and reads their responses with the server's proved framing and a response-head parser whose contracts the build proves too.
  It keeps connections alive in a pool for the next request to the same origin, and speaks HTTP/2 to a server that chooses `h2` by ALPN, with the requests of every thread sharing one connection as streams.
  A response gives its trailers over both protocols, where gRPC puts its status.
  `send_streaming` gives a body as an `io::Read` as it comes, as large as it likes or without end, while a reader that falls behind holds an HTTP/2 server at the stream's window.
* **Threads only for requests in hand.**
  A connection that waits for bytes holds no thread, and the workers that read and answer requests wait in shards, about one for each processor, each with its own `epoll` set, so the four workers for each processor that the server starts by default, for handlers that wait on a database, cost the other requests little.
  When every worker of a shard is held by a handler that waits, the other shards' workers take its connections' requests 20 to 40 ms later, not when a handler ends.
  The processors are those that a container's CPU quota allows, rounded up, as Rust's std and the JVM count them, so `docker run --cpus 1` on a large machine gets 8 workers in one shard and not the machine's count.
* **Limits on what many clients hold together.**
  `ServerConfig::max_connections` stops accepting at three quarters of `ulimit -n` by default, so the connections run out before the descriptors that the program's files and database need, and the excess waits in the kernel's backlog.
  It follows the soft limit, which Rattle's std can't raise to the hard one as Go and the JVM do, so a server whose soft limit is below its hard one, such as 1,024 under systemd's 524,288, says at startup what it holds `max_connections` at and the `ulimit -n` that raises it.
  `max_buffered_bytes`, a quarter of the memory by default, bounds the request bodies held over every connection and both protocols, and `max_queued_requests` (4,096) the HTTP/2 requests that wait for a worker; past either, a request gets 503 with `Retry-After`, before its client sends its body if it waits for `100 Continue`.
  A client that vanishes without closing, as one that lost power, is let go about a minute after something was sent to it, by a time that follows `write_timeout`.
  `max_unsent_bytes`, a quarter of the memory too, bounds the responses that wait for clients that read slowly: past it, the one that would wait longest at the rate its client takes it is cut, so a slow but steady download still ends whole while clients that take a byte at a time can't fill the memory.
  The server logs the byte limits it chose at startup; `max_buffered_bytes` counts bodies alone, not heads, responses or what handlers build, and "The byte limit in a container (#80)" in `notes/decisions/limits.md` says what that leaves out.
  When handlers hold every worker, a client that has sent its request isn't taken for a silent one: it waits up to `body_timeout` past its time for a worker, over both protocols, and gets 503 with `Retry-After` after that, and the log says how many waited so.
  A client that sends its whole body before it reads still sees the 413 or the 503: the server reads and drops the rest for a while before it closes the connection, holding no worker for it.
* **HTTP/2 behind a proxy.**
  With `ServerConfig::http2` on, the server also speaks HTTP/2 with prior knowledge on the same port, as Envoy, HAProxy, nginx's `grpc_pass` and gRPC clients without TLS do, and runs a connection's streams on as many workers as are free, up to all but a quarter of them or as many as `workers_per_connection` says, with the connections that have requests waiting taking turns, and one worker at a time writing a connection's answers outside its lock, those that finish meanwhile in the same write; responses that wait for a slow client share its connection's window in turns, so a large download doesn't hold back the ones behind it; its limits answer Rapid Reset, CONTINUATION floods, HPACK bombs and settings floods.
* **HTTPS, and HTTP/2 for browsers.**
  `keratine-tls` puts `kera-tls`'s TLS 1.3 under a listener, so one server serves cleartext on one port and HTTPS on another, and a handshake runs on a parked connection that holds no thread.
  The TLS port offers `h2` and `http/1.1` by ALPN, so a browser gets HTTP/2 with no setting; a program that serves no HTTPS builds none of the TLS stack.
* **Plain functions.**
  A handler is `Fn(&Request) -> Result<Response, HttpError>`, registered as a closure or a function name, and what runs is what the code registers.
  `app.path("/admin", |admin| …)` groups routes, and a filter in the group guards the prefix and every path under it, also one with no route.
  `guarded(current_user, handler)` hands a handler what its check found, such as the user behind a session, so the handler can't be registered without the check.
  `with(&todos, find)` hands a function its state, such as a repository, as its first argument, so no route clones it into a closure of its own, and the two go together as `guarded(current_user, with(&todos, rename))`.
* **`async fn` handlers beside the plain ones.**
  `app.get_async("/rates/{code}", with_async(&rates, |rates, req| Box::pin(rate(rates, req))))` registers a handler that holds no worker while it waits, over HTTP/1.1, HTTP/2 and TLS, so one worker can have a hundred requests waiting and still answer the next.
  It waits for what `kera-async` has, timers, TCP sockets and names; the database drivers and the HTTP client still block.
  One whose client leaves is dropped where it waits, and `keratine-otel` keeps its statements in the request's span across the waits.
* **Failures are values.**
  A panic in Rattle aborts the process, so every method that reads request input returns a `Result`, and `?` turns an error into an error response.
  `req.param_as::<bool>("done")?` reads a parameter as any type with a `FromStr`, an application's own enum too, and answers 400 for one that doesn't parse.
  An `HttpError` carries the headers that its response needs, such as a 401's `WWW-Authenticate`, and a code that a client can test, onto the default page and the application's own.
* **Forms with files.**
  `req.multipart()?` gives the parts of a browser's `multipart/form-data` as slices of the body, with no copy, and answers 400 with what was wrong; `form_param` finds its texts as it does a plain form's.
  On a route of `app.upload`, `Upload::form(&req, state, |state, found| .., |state| ..)` reads the form as it comes, so that a file in it can be larger than memory.
  The parser, `kera-multipart`, has contracts that the build proves: no body can panic it, and the parts it gives are the body, with nothing left out, however the body was cut into pieces.
* **Uploads larger than memory.**
  `app.upload(Method::Put, "/files/{name}", 1 << 40, handler)` runs its handler on the request's head, which refuses or gives a sink, and the server gives the sink the body as it comes, some 64 KiB at a time, over HTTP/1.1 and HTTP/2.
  A worker is held only while a piece is handled, so a server has many more slow uploads than threads, and a sink that isn't ready holds its own client back.
  Over HTTP/2 the window of a stream whose sink keeps up grows with the client's distance, up to 4 MiB, from what `max_buffered_bytes` has to spare, so an upload from far away isn't held to 64 KiB a round trip.
  Nor is a body that is taken whole, such as JSON with a `content-length`, whose room was counted with its head.
* **JSON from one list of fields.**
  `json_fields!(Todo { id: "id", created_at: "createdAt" })` writes the code that turns a struct into JSON and reads it back, or one of the two alone, and a field of the struct that the list forgets is a compile error.
  A body that doesn't fit answers 400 with the path to what is wrong, as `field '[2].title' is not a string`.
* **A database layer of its own.**
  SQLite comes linked from source, and the MySQL and PostgreSQL drivers speak their databases' protocols in Rattle, with no C client library, over TLS 1.3 if asked.
  A libSQL server, such as Turso's, is reached by Hrana over HTTP, through the HTTP client.
  The application writes the same `?` placeholders for each, and a URL picks the database, as JDBC's does, so moving to another one changes configuration, not code.
* **Traced with OpenTelemetry, if asked.**
  `keratine-otel` turns each request and each SQL statement into OpenTelemetry spans and sends them over OTLP/HTTP, so any collector, or [Spider Sense](https://spider-sense.benelog.net) on a developer's machine, shows what was slow and which request ran which queries.
* **Compressed where no proxy does.**
  `app.after(keratine_gzip::filter)` sends text, JSON, JavaScript and SVG as gzip to a client that takes it, for a server that faces its clients with nothing in front that compresses, as on Cloud Run.
* **Bodies made as they are sent.**
  `Response::stream("text/csv", next)` calls `next` for each piece once the client has taken the last, so an export of any size holds a piece or two in memory and its first rows go before its last are read.
  `body_channel` gives a sender that any thread pushes into, for progress or events, and a client that listens to a quiet one holds no worker, over HTTP/1.1 and HTTP/2, so a server has many more listeners than threads.
  A body that fails halfway ends so that its client can tell, and one whose client leaves frees what made it, also when the client vanishes without a word while nothing is sent.
* **Server-sent events.**
  `event_stream()` gives a handler its response and a sender that any thread sends an `Event` with, so a page follows progress or notifications with the browser's own `EventSource`.
  Listeners take no thread and no worker, a quiet stream says a comment every 15 seconds so that no proxy closes it, and a browser that comes back after a restart says the last id that it saw (`Request::last_event_id`).
  A listener that falls 64 KiB behind is ended, to come back for what it missed, rather than go on with a gap.
* **CORS in one call.**
  `Cors::origins(&["https://app.example.com"]).methods(&[Method::Put]).headers(&["Content-Type"]).add_to(&mut app)`, from `keratine-cors`, lets a page on that origin call the application, or one group of it: it answers the browser's preflight, also where a login check runs first, and puts the headers on error pages too, so that the page reads a 404 or a 500 as one.
  A list that no browser would match, and any origin together with credentials, stop the program as it starts.
* **Stops gracefully on SIGTERM.**
  `server.stop_on(shutdown)` closes the ports when `docker stop`, Cloud Run, Kubernetes or systemd sends SIGTERM, lets the requests in hand finish within `stop_timeout` (5 seconds), and returns, so `main` can send what its tracer and its logger hold and exit 0; a second signal ends it at once.
  Under Kubernetes, which goes on sending new connections for some seconds after the signal, `drain_after_signal` keeps serving them first, with `Connection: close` and HTTP/2's GOAWAY telling each client to go elsewhere, so that a rollout sends none of them to a closed port.
  A program that stops for a reason of its own drains the same way with `server.stop_after(drain)`, and a readiness route reads `app.draining()` to answer 503 while the server drains.
* **One executable, its static files inside.**
  Rattle has no `include_bytes!`, so `embedded_files` writes a package's `static/` into a crate at build time, and `keratine-static` serves it from memory with a type by extension, an `ETag` that the build computed, a 304 for a client that has the file, and a 206 for one that asks for a byte range.
  With `gzip = True` the build also keeps a gzip copy of each file that shrinks, which a client that takes gzip gets with no compression at run time.
* **Standalone pieces.**
  JSON (`kera-json`), SHA-1 and SHA-2 with HMAC and HKDF (`kera-sha`), RSA-OAEP and RSA signatures (`kera-rsa`), AES-GCM and ChaCha20-Poly1305 (`kera-aead`), X25519, P-256 ECDH, ECDSA P-256 and P-384 verification and ECDSA P-256 signing (`kera-ecc`), signature algorithms for rustls-webpki (`kera-webpki-algs`), a TLS 1.3 client and server (`kera-tls`), HPACK for HTTP/2 (`kera-hpack`), HTTP/2's frames, streams and flow control without I/O (`kera-h2`), a wipe for secrets (`kera-wipe`), the processors and the memory that a control group allows (`kera-cgroup`), dates, fixed-offset zones and RFC 3339 (`kera-time`), gzip compression (`kera-gzip`), forms with files (`kera-multipart`), a reactor whose timers, TCP sockets and name lookups an `async fn` can wait for (`kera-async`), files built into a program (`kera-embed`) and templates compiled to Rust (`kera-template`) depend on nothing but std, each other and the crates ported under `third_party/`, so any Rattle program can take them alone.
* **Skills for coding agents.**
  Two Agent Skills, for the framework and for the standalone crates, install into Claude Code and Codex from this repository as a plugin marketplace ("AI coding agents" below).

## Modules

| Module | Crate | What it is |
|---|---|---|
| `keratine-core` | `keratine` | The HTTP/1.1 server, with HTTP/2 by prior knowledge when asked and by ALPN under `keratine-tls`, routing, requests, responses and filters |
| `keratine-db` | `keratine_db` | Values, rows, the `Connection` trait, a connection pool, transactions, and `Drivers`, which picks a driver by a URL |
| `keratine-migrate` | `keratine_migrate` | Schema migrations: numbered SQL scripts in the program, each run once under a lock and written down in the database, with any driver |
| `keratine-sqlite` | `keratine_sqlite` | The SQLite driver, over SQLite's C library |
| `keratine-mysql` | `keratine_mysql` | The MySQL driver, in Rattle |
| `keratine-postgres` | `keratine_postgres` | The PostgreSQL driver, in Rattle |
| `keratine-libsql` | `keratine_libsql` | The driver for libSQL servers, Turso's and `sqld`, by Hrana over HTTP, in Rattle |
| `keratine-test` | `keratine_test` | A test client that calls an app without a network |
| `keratine-client` | `keratine_client` | An HTTP/1.1 client over TCP and over TLS 1.3, with a proved response parser, and HTTP/2 over TLS when the server chooses it |
| `keratine-otel` | `keratine_otel` | OpenTelemetry traces of requests and their SQL statements |
| `keratine-gzip` | `keratine_gzip` | A filter that sends responses as gzip, where no proxy in front compresses them |
| `keratine-cors` | `keratine_cors` | CORS for an application or a group: preflights, the headers on every response, and `Vary` |
| `keratine-tls` | `keratine_tls` | HTTPS for the server: TLS 1.3 from `kera-tls` under a listener, with `h2` and `http/1.1` by ALPN |
| `keratine-static` | `keratine_static` | Static files built into the program, served with a type by extension, an `ETag`, 304s and byte ranges |
| `kera-json` | `kera_json` | JSON values, parsing and writing, and a macro that converts a struct both ways from one list of its fields |
| `kera-multipart` | `kera_multipart` | Forms with files, `multipart/form-data`: a proved parser that gives slices of the body, one that takes the body in pieces, and a writer |
| `kera-log` | `kera_log` | Logging: levels, named loggers, appenders, rolling files and patterns, with a logger passed as a value, and appenders written from a thread of their own |
| `kera-time` | `kera_time` | Instants, the Gregorian calendar from 0000 to 9999, zones as fixed offsets, and RFC 3339 read with any offset and written in UTC |
| `kera-sha` | `kera_sha` | SHA-1, SHA-256, SHA-384 and SHA-512, HMAC-SHA-256 and HMAC-SHA-384, HKDF, and PBKDF2-HMAC-SHA-256 |
| `kera-rsa` | `kera_rsa` | RSA public keys (PEM, DER), OAEP encryption, PSS and PKCS #1 v1.5 signature verification, and base64 |
| `kera-aead` | `kera_aead` | AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305 |
| `kera-ecc` | `kera_ecc` | X25519 and P-256 ECDH key exchange, ECDSA P-256 and P-384 signature verification, and ECDSA P-256 signing with SHA-256 and RFC 6979's nonces, with its private key read from PKCS #8 or SEC 1 |
| `kera-webpki-algs` | `kera_webpki_algs` | ECDSA P-256 and P-384, RSA PKCS #1 v1.5 and RSASSA-PSS over `kera-ecc` and `kera-rsa`, as rustls-webpki's signature algorithms |
| `kera-tls` | `kera_tls` | A TLS 1.3 client over any `Read + Write`, whose server certificates rustls-webpki 0.104.0-alpha.9 checks against the trust anchors of a PEM bundle, KeyUsage included, and a TLS 1.3 server with ALPN and a P-256 certificate; each is also a state machine fed bytes (`ClientConnection`, `ServerConnection`), for a caller that waits for its socket in its own way |
| `kera-otlp` | `kera_otlp` | OpenTelemetry spans, W3C trace context, and an exporter over OTLP/HTTP in JSON |
| `kera-hpack` | `kera_hpack` | HPACK, HTTP/2's header compression: a decoder with a proved reader of what a peer sends, and an encoder |
| `kera-h2` | `kera_h2` | HTTP/2 for a client and a server, without I/O: a proved frame parser, proved stream states and flow-control windows both ways, proved rules for what a client sends a server, a response's body whole or in parts, and limits against floods |
| `kera-wipe` | `kera_wipe` | Overwrites secrets with zeros, in calls that the optimizer keeps |
| `kera-cgroup` | `kera_cgroup` | The processors and the memory that a process may use, with a control group's CPU quota and memory limit read from cgroup v2 or v1, as Rust's std and the JVM read them |
| `kera-async` | `kera_async` | What an `async fn` waits for: timers, timeouts, TCP connect, read and write with named time limits, and name lookups, woken by one thread over `epoll`, and `block_on`; an async handler of `keratine-core` waits for these |
| `kera-gzip` | `kera_gzip` | gzip compression: `gzip`, `deflate` (raw RFC 1951) and `crc32`; it only compresses |
| `kera-template` | `kera_template` | HTML and text templates, compiled at build time into typed Rust functions |
| `kera-embed` | `kera_embed` | Files built into a program at build time, in place of `include_bytes!`, each with its SHA-256 and, if asked, a gzip copy |
| `example-todo` | | A todo list with a JSON API and a page from a template, on SQLite, MySQL, PostgreSQL or a libSQL server by a URL |
| `example-stream` | | An export and server-sent events whose bodies are made as they are sent, for `curl -N`, a page that shows the events, `/sha256` and `/form-sha256`, which hash an upload, or the files of a form, of any size as they come, and `/whole-sha256`, which hashes a body taken whole |
| `starter/web`, `starter/sqlite` | | Two applications to copy as the start of a new one, each a Bazel module of its own |

## Requirements

Rattle runs only on x86-64 Linux with AVX2, and its programs are x86-64 Linux executables.
On Windows use WSL2, and on macOS a Linux virtual machine.

Rattle has no releases yet, so its compiler is built from source, which takes several hours:

```sh
git clone git@github.com:anthropics/rattle.git
cd rattle/rattle && ./bootstrap.sh
```

On Cloud Run, a program that looks up a host by name, as one that calls another service or a database by its name does, needs the second-generation execution environment (`gcloud run deploy --execution-environment gen2`).
The first generation, Cloud Run's default, runs containers under gVisor, where Rattle's std can't receive a name server's answer, and the program fails with `failed to lookup address information: no name server answered`.
A server that calls nothing by name runs on either; `notes/decisions/client.md` ("Names on Cloud Run's first generation (#49)") has what fails and how to reproduce it.

## Using Keratine in your project

Rattle has no package registry: a program is a Bazel module, and it takes Keratine as another Bazel module.

`starter/web` is such a module, whole and short: one route that takes and gives JSON, a test, a logger, a stop on SIGTERM, and the release and unproved builds.
`starter/sqlite` is the same with a table in SQLite, whose steps are the ones most easily got wrong.
Copy the one you want out of a checkout, and fill in the two values at the top of its `MODULE.bazel`: the commit of Keratine, and the path of Rattle.

```sh
git clone --depth 1 https://github.com/benelog/keratine.git
cp -r keratine/starter/web myapp
git -C keratine rev-parse HEAD      # KERATINE_COMMIT in myapp/MODULE.bazel, with RATTLE beside it
cd myapp
bazel test //...                    # proves it and tests it
bazel run --config=unproved //:app  # serves on http://localhost:8080 with no proof; //:app_unproved with SQLite
```

```sh
$ curl -d '{"name": "Keratine"}' localhost:8080/greetings
{"message":"Hello, Keratine"}
```

A build before that stops with the name of the value that is missing.
`tools/starter.sh` builds and serves both copies against Keratine's own working tree, so they follow its labels and flags.

The rest of this section says what each piece is, for a program that puts them together itself or adds to them.

`MODULE.bazel` in your project names both, and says where Keratine is:

```starlark
module(name = "myapp")

bazel_dep(name = "rattle")
bazel_dep(name = "keratine")

git_override(
    module_name = "keratine",
    remote = "https://github.com/benelog/keratine.git",
    commit = "...",  # a commit of main
)
# or, for a checkout on your machine:
# local_path_override(module_name = "keratine", path = "/path/to/keratine")
```

`.bazelrc` says where Rattle's checkout is, since only the root module can point at it, and `.bazelversion` is a copy of Keratine's:

```
common --override_module=rattle=/path/to/rattle/rattle
```

The starter names that path in `MODULE.bazel` instead, with `local_path_override(module_name = "rattle", path = ...)`, so that both values are in one file; the line above wins over it, on a machine that has Rattle elsewhere.

`BUILD.bazel` lists the crates that a program uses, each by its label in Keratine, with `@rattle//library/std` always among them:

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary")

rattle_binary(
    name = "app",
    deps = [
        "@keratine//keratine-core:keratine",
        "@rattle//library/std",
    ],
)
```

With `src/main.rs` as in the next section, `bazel run //:app` builds the program, proves it, and serves.
The first build proves Rattle's standard library and the crates it uses, which took a quarter of an hour on 8 cores; later builds reuse that.

That is a dev build, and every edit is proved again before it runs, 15.6 seconds on 8 cores for the program above after one string changed.
While you edit and try, `--config=unproved` skips that, for a program whose `proved` selects on Keratine's flag:

```starlark
rattle_binary(
    name = "app",
    proved = select({
        "@keratine//:unproved_build": False,
        "//conditions:default": True,
    }),
    deps = [...],
)
```

with the config in `.bazelrc`:

```
build:unproved --@keratine//:unproved
```

`bazel run --config=unproved //:app` then compiled and served the same edit in half a second.
It skips the proof of the program and of every crate below it, so nothing says that what runs is memory safe, though overflow and bounds are still checked at run time.
The build to test and to deploy stays the proved one, which is what you get without the config: `bazel test` with it refuses the program, since a test is proved and can't take an unproved crate, and `--config=release` beside it gives the proved release build.
Both builds write `bazel-bin/app`, so build without the config again before you copy that file anywhere.
A program that links SQLite can't select `proved`, and takes a second target instead, as below.

The build to deploy is a release build, proved and with every optimization, which a program asks for by selecting `o3` on Keratine's flag, and `.bazelrc` names:

```starlark
rattle_binary(
    name = "app",
    o3 = select({
        "@keratine//:release_build": True,
        "//conditions:default": False,
    }),
    deps = [...],
)
```

```
build:release --@keratine//:release
```

`bazel build --config=release //:app` then builds it at O3, and only the program's last step changes, so the crates below it and their proofs are shared with the dev build, and tests stay on the dev build.
`example-todo` does the same; at O3 its server took a quarter to a third less processor time of its own for each request, and answered up to a quarter more requests ("Release and dev builds of the server (#57)" in `notes/load.md`).

| To use | Add to `deps` |
|---|---|
| The web framework | `@keratine//keratine-core:keratine` |
| The test client, in `test_deps` | `@keratine//keratine-test:keratine_test` |
| An HTTP client, for `http` and `https` | `@keratine//keratine-client:keratine_client` |
| Databases, and the MySQL, PostgreSQL and libSQL drivers | `@keratine//keratine-db:keratine_db`, `@keratine//keratine-mysql:keratine_mysql`, `@keratine//keratine-postgres:keratine_postgres`, `@keratine//keratine-libsql:keratine_libsql` |
| The SQLite driver | `@keratine//keratine-sqlite:keratine_sqlite`, and see below |
| Schema migrations | `@keratine//keratine-migrate:keratine_migrate` |
| JSON, hashes, RSA, ciphers or X25519 and P-256 alone | `@keratine//kera-json:kera_json`, `@keratine//kera-sha:kera_sha`, `@keratine//kera-rsa:kera_rsa`, `@keratine//kera-aead:kera_aead`, `@keratine//kera-ecc:kera_ecc` |
| A TLS 1.3 client or server | `@keratine//kera-tls:kera_tls` |
| HTTP/2's protocol, or HPACK, alone | `@keratine//kera-h2:kera_h2`, `@keratine//kera-hpack:kera_hpack` |
| Tracing with OpenTelemetry | `@keratine//keratine-otel:keratine_otel`, `@keratine//kera-otlp:kera_otlp` |
| Forms with files, without the web framework | `@keratine//kera-multipart:kera_multipart` |
| Templates | `@keratine//kera-template:kera_template`, and see "Templates" below |
| gzip compression | `@keratine//kera-gzip:kera_gzip` |
| Dates, zones as fixed offsets, RFC 3339 | `@keratine//kera-time:kera_time` |
| The processors and the memory that a container allows | `@keratine//kera-cgroup:kera_cgroup` |
| Timers, TCP sockets and names for an `async fn` to wait for | `@keratine//kera-async:kera_async` |
| Responses sent as gzip, with no proxy in front | `@keratine//keratine-gzip:keratine_gzip` |
| Calls from a page on another origin (CORS) | `@keratine//keratine-cors:keratine_cors` |
| HTTPS for the server, with HTTP/2 by ALPN | `@keratine//keratine-tls:keratine_tls`, and see "HTTPS" below |
| Static files inside the executable | `@keratine//keratine-static:keratine_static`, `@keratine//kera-embed:kera_embed`, and see "Static files" below |

The SQLite driver links SQLite's C library, so a program that uses it takes three more steps:

- In `BUILD.bazel`, `cc_deps = ["@keratine//keratine-sqlite:sqlite_shim"]` and `axioms = ["keratine_sqlite"]` on the binary, so that its verdict states that it assumes the driver's C functions.
- In `MODULE.bazel`, a copy of the `rules_rust` dependency and of the `rust.toolchain(...)` block, through `register_toolchains`, from Keratine's `MODULE.bazel`, since C is linked with Rust's toolchain and that reads only the root module's settings.
- In `.bazelrc`, `build --@rules_rust//rust/toolchain/channel=nightly`.

Its loop without the proof is a target beside it, since Rattle's rules decide how to link C before Bazel reads a `select()`: a second `rattle_binary`, such as `app_unproved`, with the same `cc_deps`, `foreign_stack` and `deps`, `proved = False` in place of `axioms`, and `tags = ["manual"]` to keep it out of `//...`.
`example-todo/BUILD.bazel` has one, and `bazel run //example-todo:todo_unproved` served an edit in 4 to 7 seconds where `//example-todo:todo` took 68 to 81, both on a machine busy with other builds (`notes/decisions/building.md` has the runs).

## Hello, world

```rust
use keratine::{App, Request, Response};

fn main() {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    app.start(8080).unwrap().join();
}
```

```sh
$ curl localhost:8080/hello/keratine
Hello, keratine
```

A program that runs in a container, under Kubernetes or under systemd stops on SIGTERM instead of `join`ing, and Ctrl-C stops it the same way:

```rust
use keratine::{App, Request, Response, Shutdown};

fn main() {
    // First, before anything starts a thread: every thread has to block the signals, and a thread blocks what its
    // parent blocked when it started, so this fails once one has.
    let shutdown = Shutdown::subscribe().unwrap();
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    let server = app.start(8080).unwrap();
    // Waits for SIGTERM or SIGINT, closes the port, and lets the requests in hand finish within `stop_timeout`.
    let stopped = server.stop_on(shutdown);
    // Not `eprintln!`, which panics, and so ends the process with SIGILL, when standard error is on a full disk.
    let _ = writeln!(std::io::stderr(), "stopped in {} ms", stopped.took.as_millis());
    // Here a program flushes its traces and metrics, as `otel.flush(timeout)`, then every appender, the collector's
    // included, as `log.flush(timeout)`, and returns, which exits 0.
}
```

The server closes its ports and the connections that wait for a request at once, so an idle server exits within milliseconds, and a request whose head has come is served whole with `Connection: close`; over HTTP/2 a connection says GOAWAY and answers the streams it has.
What is still open after `ServerConfig::stop_timeout` is cut, and `stopped.cut` counts it.
A stream of events, whose body says that it is endless, is ended in good order as the stop begins.
`ServerConfig::drain_after_signal`, zero by default, puts the stop off for that long after the signal, while the server goes on accepting and tells each client to go elsewhere, for Kubernetes, which sends new connections for some seconds after its SIGTERM.
`server.stop_after(drain)` does the same drain and stop with no signal, for a program that stops for a reason of its own, such as a deploy hook.
`app.draining()`, taken before the app starts, gives a `Draining` that a readiness route holds and reads with `is_on()`, true from the drain's start, or the stop's, so that the route answers 503 meanwhile:

```rust
let draining = app.draining();
app.get("/ready", move |_: &Request| {
    if draining.is_on() {
        return Ok(Response::text("draining").with_status(Status::SERVICE_UNAVAILABLE));
    }
    Ok(Response::text("ready"))
});
```

`notes/decisions/stopping.md` ("Stopping on a signal, within a deadline (#56)") says why it is built so.

## A database

A program names the drivers it links, and a URL from its configuration picks one, as a JDBC URL does:

```rust
use keratine_db::{params, Drivers, PoolConfig};
use keratine_libsql::LibsqlDriver;
use keratine_mysql::MySqlDriver;
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;

let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver).with(LibsqlDriver);
// sqlite:todo.db, sqlite::memory:, mysql://user:password@127.0.0.1:3306/todo or postgres://user:password@127.0.0.1:5432/todo,
// and over TLS 1.3: mysql://…?tls=required or postgres://…?sslmode=verify-full;
// a libSQL server: libsql://db-org.turso.io?authToken=… or http://127.0.0.1:8080
let db = drivers.open(&url, PoolConfig::default())?;

let changed = db.execute("UPDATE todo SET done = ? WHERE id = ?", params![true, 3])?;   // how many rows
let id = db.insert("INSERT INTO todo (title) VALUES (?)", params!["write the manual"], "id")?;
let titles = db.query_map("SELECT title FROM todo ORDER BY id", params![], |row| row.get::<String>("title"))?;
```

`PoolConfig::default()` opens up to four connections for each processor, counted as the server counts them, with a container's CPU quota, at least 10 and at most 64, which on up to 16 processors is at least the server's default count of workers, so that no handler waits for one; a program that sets its workers sets `max_connections` to match, as `example-todo` does.
`notes/decisions/keratine-db.md` ("The pool's size, and its handoff (#66)") says why, and "Past 16 processors, and a handoff to the woken (#78)" why the cap stays at 64 there, under PostgreSQL's default of 100 connections, though the server has more workers.

The rest of the code is the same for every database:

- Parameters are `?` everywhere; the PostgreSQL driver numbers them as `$1`, `$2`, … itself.
- `insert` returns the key that the database generated, from SQLite's, MySQL's and libSQL's last insert id, and from PostgreSQL by `RETURNING`, as from SQLite and libSQL for an `ON CONFLICT … DO UPDATE`, which gives the updated row's, and for a `WITHOUT ROWID` table.
- Each connection to SQLite, MySQL or PostgreSQL keeps up to 64 of the statements it prepared, by their SQL text, so a statement run again isn't parsed again; `statement_cache=N` in the URL changes how many, and `statement_cache=0` keeps none.
- SQLite's writers take turns in Rattle: a pool's connections wait for one writer to commit and are woken when it does, rather than sleeping in SQLite's busy handler, and a transaction that isn't read-only takes the turn at `BEGIN IMMEDIATE`, so it never fails for another writer; reads don't wait.
- `read_timeout=SECONDS` in a MySQL or PostgreSQL URL bounds how long a statement waits for the server, to read and to write; it is unset by default, and a web application should set it, or a server that goes silent holds its workers for ever.
- An option that the driver doesn't have is refused by its name, so a misspelt `sslmode` or `tls` never connects in plain text, and no error quotes a part of a URL that may be a password or a token.
- A CA's file with TLS off is refused too, as `sslrootcert` with no `sslmode`, where the connection would be in plain text.
- Values come back alike: integers as `Int`, a boolean as 1 or 0, which `row.get::<bool>` reads, and NUMERIC and dates as text.
- `db.target().system` says which database it is (`sqlite`, `mysql` or `postgresql`), for the SQL that does differ, such as a table's definition; a libSQL server says `sqlite`, since its SQL is SQLite's.

Statements that belong together run in a transaction, on one connection: COMMIT if the closure returns `Ok`, ROLLBACK if it returns `Err`, as Spring's `TransactionTemplate` does.
The closure's `tx` runs everything that `db` runs, and a transaction inside it is a savepoint:

```rust
use keratine_db::{Isolation, TransactionOptions};

db.transaction(|tx| {
    let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id")?;
    // If this fails, only its own statements are undone, and the insert above is kept.
    let noted: Result<u64, DbError> = tx.transaction(|inner| inner.execute("INSERT INTO note (todo_id) VALUES (?)", params![id]));
    Ok::<i64, DbError>(id)
})?;

// With an isolation level, or read-only, on each database in its own words.
let report = TransactionOptions::new().isolation(Isolation::RepeatableRead).read_only();
let open = db.transaction_with(report, |tx| tx.query("SELECT id FROM todo WHERE done = ?", params![false]))?;
```

A transaction that lost to another one, as a deadlock's victim or a serialization failure, fails with an error that says so on every database, and the application runs it again:

```rust
let mut tries = 0;
let moved = loop {
    match db.transaction_with(TransactionOptions::new().isolation(Isolation::Serializable), |tx| transfer(tx, from, to, amount)) {
        Err(error) if error.is_concurrency_failure() && tries < 3 => tries += 1,
        other => break other,
    }
}?;
```

Once the database has ended a transaction by itself, as MySQL does for a deadlock's victim, nothing more runs in it and `transaction` returns an error, even if the closure handled the first one and went on.
A transaction that a script left open, as `execute_batch("BEGIN; …; COMMIT")` does when a statement in it fails, is rolled back when its connection goes back to the pool, so the next caller never runs inside it.

A function that takes `&mut Transaction` has to be called in one, and a function that takes `&mut PooledConnection` runs inside a transaction, with `tx`, or outside, with `&mut db.connection()?`.

The schema is a list of scripts in the program, which `keratine-migrate` runs once each and writes down in the table `keratine_migration`, as Flyway does:

```rust
use keratine_migrate::{Migration, Migrations};

let migrations = Migrations::new(vec![
    Migration::new(1, "create note", "CREATE TABLE note (id INTEGER PRIMARY KEY AUTOINCREMENT, text TEXT NOT NULL)")
        .on("mysql", "CREATE TABLE note (id BIGINT AUTO_INCREMENT PRIMARY KEY, text TEXT NOT NULL)")
        .on("postgresql", "CREATE TABLE note (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, text TEXT NOT NULL)"),
    Migration::new(2, "add due", "ALTER TABLE note ADD COLUMN due BIGINT"),
]);
let ran = migrations.run(&db)?;   // the versions that ran now: [1, 2] on a new database, [2] on one that had 1, then []
```

- Instances that start at once run each script once between them, under a lock that the database lets go when an instance dies.
- A script that was edited after it ran is refused; a change is a new script at the end.
- A script that fails leaves nothing on SQLite, PostgreSQL and libSQL.
  MySQL commits at each schema change, so what ran before the failure stays, and nothing more runs until a person has looked, which the error says how to do.
- `.outside_transaction()` after a script runs it outside one, for PostgreSQL's `CREATE INDEX CONCURRENTLY`; if it fails, its part stays as on MySQL, and SQLite and libSQL refuse it.
- It runs at startup, as in `example-todo`, or from a command of its own before a rollout; during one the version before runs on the new schema, so a column is added first and dropped a release later.
- With nothing left to run, `run` only reads its table, so a role with `SELECT` on `keratine_migration` can call it at startup.
- `migrations.pending(&db)?` gives the versions that haven't run and changes nothing, for a program that refuses to start until that command has run.

`connection.with_lock("nightly", limit, |connection| …)` is the lock alone, for other work that one instance does at a time.

For batch jobs, a result larger than memory is read a row at a time, and many rows go in a few round trips:

```rust
// Streamed, or from a server-side cursor 1000 rows at a time with ?fetch_size=1000 in the URL,
// or for this job alone with db.with_fetch(Fetch::Cursor(1000)).query_each(…).
let count = db.query_each("SELECT id, title FROM todo WHERE done = ?", params![false], |row| {
    export(row.get::<i64>("id")?, &row.get::<String>("title")?)
})?;
// One statement of many rows on MySQL with ?rewrite_batched_statements=true, and on PostgreSQL with
// ?rewrite_batched_inserts=true; without it, PostgreSQL still sends a thousand rows for each round trip.
let rows: Vec<Vec<Value>> = titles.iter().map(|title| vec![Value::from(title)]).collect();
db.execute_many("INSERT INTO todo (title) VALUES (?)", &rows)?;
```

A driver can also be used alone, as `SqliteOptions::file("todo.db").pool(10)`, `PostgresOptions::from_url(&url)?.pool(10)` or `LibsqlOptions::from_url(&url)?.auth_token(&token)?.pool(10)`.

The same methods take `:name` placeholders, as Spring's `NamedParameterJdbcTemplate` does, when the parameters are given by name, and `list` binds a list for `IN`:

```rust
use keratine_db::{list, named_params};

db.execute("UPDATE todo SET done = :done WHERE id = :id", named_params! { id: 7, done: true })?;
let titles = db.query_map(
    "SELECT title FROM todo WHERE done = :done AND id IN (:ids)",
    named_params! { done: false, ids: list(vec![1, 2, 3]) },
    |row| row.get::<String>("title"),
)?;
db.transaction(|tx| tx.insert("INSERT INTO todo (title) VALUES (:title)", named_params! { title: "tea" }, "id"))?;
```

A statement's parameters say which form its SQL has, `params![…]` for `?` and `named_params! { … }` for `:name`, so one transaction can run both, and `example-todo` writes all of its SQL with names.

## Templates

A template is a file in `templates/` with typed parameters, and the build turns it into a Rust function:

```html
@import crate::todo::Todo
@param todos: &[Todo]

<ul>
  @for(todo in todos)
  <li@if(todo.done) class="done"@endif>${todo.title}</li>
  @endfor
</ul>
```

```starlark
load("@keratine//kera-template:templates.bzl", "template_sources")

template_sources(name = "app_src", templates = glob(["templates/*.html"]))

rattle_binary(
    name = "app",
    srcs = [":app_src"],
    root = "app_src/main.rs",
    deps = ["@keratine//kera-template:kera_template", ...],
)
```

With `mod templates;` in `src/main.rs`, a handler calls `templates::index(&todos)`, which returns `Html` with every value escaped.
A misspelt field is a compile error, and a `.txt` template prints values without escaping.
`notes/decisions/template.md` has the whole syntax, under "Templates".

## Static files

Rattle has no `include_bytes!`, so the build writes a package's files into a crate of their own, and the program serves them from memory, with no directory to ship beside it:

```starlark
load("@keratine//kera-embed:embed.bzl", "embedded_files")

# gzip = True keeps a gzip copy of each file that shrinks, made at build time.
embedded_files(name = "app_static", srcs = glob(["static/**"]), strip_prefix = "static/", gzip = True)

rattle_binary(
    name = "app",
    deps = [":app_static", "@keratine//keratine-static:keratine_static", ...],
)
```

```rust
use keratine_static::StaticFiles;

let files = StaticFiles::new(app_static::files()).with_type("glb", "model/gltf-binary");
app.get("/static/*", move |req: &Request| files.serve(req));
```

A file is found in a table by its path, so `/static/../anything` and every other path that the build didn't write answer 404.
Its `Content-Type` comes from its extension, `application/octet-stream` when the table doesn't know it, and its `ETag` is the SHA-256 that the build computed, so a request whose `If-None-Match` names it gets a 304 with no body.
With `gzip = True`, a client that takes gzip gets the build's copy, with `Content-Encoding: gzip`, `Vary: Accept-Encoding` and the copy's own `ETag`, and nothing is compressed at run time.
A GET with one byte range in `Range` gets those bytes in a 206, of the copy when the copy is sent, and a range past the end a 416; several ranges get the whole file, and so does an `If-Range` that isn't the `ETag` of what is sent.
The files of one `embedded_files` and their gzip copies have at most 512 KiB together, and the build stops on more and names the largest.
`max_bytes = 1048576` raises that, at the price of a proof with up to 5.2 GB of memory for each MiB.
`example-todo` serves its stylesheet this way, and `notes/decisions/static.md` says why.

## HTTPS

The server serves TLS 1.3 itself, through `keratine-tls`, with a P-256 certificate and its chain in PEM files, such as Let's Encrypt's `fullchain.pem` and `privkey.pem` for an ECDSA certificate:

```rust
use keratine::{Listen, ServerConfig};
use keratine_tls::Tls;

let tls = Tls::from_pem_files("fullchain.pem", "privkey.pem")?;   // every mistake in them is an error here
app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", tls)])?.join();
```

`serve` takes any number of listeners, so a health check or a proxy may keep cleartext on one port while browsers use the other, and it opens no port if a listener's TLS can't start.
A handler tells HTTPS from cleartext with `req.is_secure()` or `req.scheme()`, for a redirect or a `Secure` cookie.
The TLS port offers `h2` and then `http/1.1` by ALPN, so a browser gets HTTP/2 with no setting, and `Tls::http2(false)` offers `http/1.1` alone; `ServerConfig::http2`, which serves HTTP/2 with prior knowledge in cleartext, stays off by default, since there the first bytes choose for any client.
`example-todo` serves HTTPS on 8443 beside HTTP with `--cert chain.pem --key key.pem`, and `keratine-tls/README.md` has the commands that make a certificate for `localhost` and fetch its API with `curl --cacert`.

A proxy in front is still better for reloading a certificate without a restart, several certificates chosen by `server_name`, ACME, client certificates, TLS 1.2 for old clients, and an RSA certificate.
Redirecting cleartext to HTTPS is a `before` filter that the application writes, as `notes/decisions/https.md` ("HTTPS: TLS from a crate beside the server (#39)") says with the rest.

## Tracing

One `Otel` value observes both tiers: `App::observe` gives it every request, and `Database::observed` every statement.
Each request becomes a server span named after its route, such as `GET /api/todos/{id}`, and each statement that the request runs becomes a client span under it, in the same trace.

```rust
use keratine_otel::Otel;

// OTEL_EXPORTER_OTLP_ENDPOINT says where to send; without it, from_env is Ok(None) and nothing is traced.
let otel = Otel::from_env("todo")?;
let mut db = SqliteOptions::file("todo.db").pool(10);
if let Some(otel) = &otel {
    db = db.observed(otel.clone());
}
let mut app = routes::build(db);
if let Some(otel) = &otel {
    app.observe(otel.clone());
}
```

The spans follow OpenTelemetry's semantic conventions for HTTP servers and databases, carry the SQL with its `?` placeholders but never the parameters, and leave on a thread of their own in batches, as OTLP/HTTP in JSON.
Every 5 seconds the metrics go too: the durations of requests and statements as histograms, and how many connections each observed pool has used, idle and waited for, so that a full pool shows.
A request with a `traceparent` header joins its caller's trace, and `Otel::traceparent()` gives the header for a call that the handler makes.

An `https://` endpoint is reached over TLS 1.3 with `kera-tls`, trusting the system's bundle, or the PEM file that `OTEL_EXPORTER_OTLP_CERTIFICATE` names.
A collector that asks for credentials gets them from `OTEL_EXPORTER_OTLP_HEADERS`, as `Authorization=Basic%20…`, and a program that sets them itself gives `OtelConfig::headers` a `kera_otlp::Headers`, such as `Headers::new().basic_auth(user, password)?`.

An `Otel` is also an appender and a context for the logger, so records go to `/v1/logs` with the trace and span of the request they were made in, and a file's pattern can print `%X{trace_id}`:

```rust
let log = Logger::builder()
    .appender(Console::new())                    // standard error still gets every record
    .appender(otel.clone())                      // OTLP log records, one scope per logger name
    .context(otel.clone())                       // trace_id and span_id for %X{...}
    .build();
```

A 5xx's record carries `exception.type`, which names the type of the error that `?` converted, such as `keratine_db::error::DbError`, and `exception.message`; `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` moves the records elsewhere, and `OTEL_LOGS_EXPORTER=none` keeps them home.
`log.flush(timeout)` sends the records that wait for the collector, as it writes those for the console and the file, and `otel.flush(timeout)` is still what sends the spans and the metrics.

### Trying it on a developer's machine

What an application sends is tested with [Spider Sense](https://spider-sense.benelog.net) standalone, which is a collector and a UI in one jar, and which also names an N+1 query and a pool that is exhausted:

```sh
java -jar spider-sense.jar                                  # UI and OTLP/HTTP on http://localhost:4000
bazel run //example-todo:todo -- --otel http://localhost:4000
```

Any viewer that takes OTLP/HTTP in JSON works too, and two others that install as one program took the example's traces, metrics and logs on 20 December 2026:

```sh
# otel-desktop-viewer: one Go program, with its UI on http://localhost:8000
go install github.com/CtrlSpice/otel-desktop-viewer@latest
otel-desktop-viewer
bazel run //example-todo:todo -- --otel http://localhost:4318

# OpenObserve: one binary or one container, with its UI on http://localhost:5080, which asks for a user and a password
docker run -p 127.0.0.1:5080:5080 -e ZO_ROOT_USER_EMAIL=me@example.com -e 'ZO_ROOT_USER_PASSWORD=Secret123!' \
    public.ecr.aws/zinclabs/openobserve:latest
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:5080/api/default \
OTEL_EXPORTER_OTLP_HEADERS="Authorization=Basic%20$(printf '%s' 'me@example.com:Secret123!' | base64 -w0)" \
    bazel run //example-todo:todo
```

[otel-desktop-viewer](https://github.com/CtrlSpice/otel-desktop-viewer) keeps what it is sent in DuckDB for the session, and [OpenObserve](https://github.com/openobserve/openobserve) is a whole observability platform that also runs alone.
Jaeger's all-in-one image takes the traces alone and answers 404 to the metrics and logs, which `OTEL_METRICS_EXPORTER=none` and `OTEL_LOGS_EXPORTER=none` keep home.

## Logging

A logger is a value that the application builds in `main` and passes on, as it does a `Database`; there is no global one.
`kera-log` gives what a small `logback.xml` gives a JVM application: levels per logger name, a console, a file that rolls, and Logback's patterns.

```rust
use kera_log::{info, Async, Console, Logger, Pattern, RollingFile};

let log = Logger::builder()
    .spec("info,todo.repository=debug,keratine=warn")?         // <root level="info"/>, <logger name=... level=.../>
    .appender(Async::new(Console::new()))                        // %msg%n on standard error, from a thread of its own
    .appender(Async::new(
        RollingFile::new("logs/todo.log")                        // rolls to logs/todo.2026-12-20.0.log, .1.log, ...
            .daily()                                             // at the change of day, in UTC
            .max_size(10 << 20)                                  // and at 10 MiB
            .keep(30)                                            // deleting the oldest archives past 30
            .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} - %msg%n")?),
    ))
    .build();
app.logger(log.clone());                                         // Keratine's own, under keratine.*

let repository_log = log.named("todo.repository");
info!(repository_log, "added {}", id);                           // formats nothing when INFO is off
```

Keratine's own messages go to `keratine.app` (a 5xx's message, and the name of a response's header that has a line break and so is left out), `keratine.requests` (each request, with `log_requests`) and `keratine.server` (the startup lines `keratine: 32 workers in 8 shards`, `keratine: request bodies held to 8141677568 bytes (7764 MiB) at once` and, for each listener, `keratine: listening on http://0.0.0.0:8080` at `INFO`, a signal and the stop that follows it, and an `accept` or `epoll` failure).
The address is the one bound, so port 0 shows the port that it became, and it is `https://` over TLS; one that can't be opened is named in the error of `start` and `serve`, as `cannot listen on 0.0.0.0:8080: Address already in use (os error 98)`, whose `kind()` is still `AddrInUse`.
`Async` writes an appender's records from a thread of its own, through queues of 8,192 records in all, one for each thread that logs so that workers share no lock, which drop request lines rather than slow the server when they are full and hold warnings until there is room, and `log.flush(timeout)` writes what is queued before the program exits; it took the cost of `log_requests` on `example-todo` from about a quarter of its rate to about an eighth (`notes/load.md`).
Its writer gathers records for 10 ms before it writes them, so a burst of requests wakes it once at most and costs one write a batch, which cut the server's processor time for a `/health` request by about a sixth (`notes/load.md`, "The request log's wakes (#70)").
Without `App::logger`, they go to standard error at `INFO`, as `%msg%n`, which prints what Keratine printed before it had a logger.
The patterns know `%d{...}`, `%level`, `%logger{n}`, `%thread`, `%msg`, `%X{key}`, `%n` and `%%`, with widths such as `%-5level`; a `Context` adds the fields that `%X` prints.
A failing appender, such as a file on a full disk, never panics: it says so once on standard error and drops records until it works again.
A file at the file size limit (`ulimit -f`) is one: `RollingFile` drops the record that would pass it, where writing it would have ended the process with `SIGXFSZ` (#77).
An old archive that can't be deleted is not: `RollingFile` says so once and goes on writing records (#105).
`log.log_with(Level::Error, &message, &[("exception.type", "HttpError")])` adds key-values to one record, for appenders such as OpenTelemetry's ("Tracing").
`example-todo` reads its levels from `TODO_LOG` and writes to the console and to `logs/todo.log`, and with `--otel` to the collector too.

## AI coding agents

Rattle and Keratine are newer than what a coding agent was trained on, so an agent that writes from memory writes Rust and another framework's API.
`plugins/` holds two [Agent Skills](https://agentskills.io) that tell it what is here instead, and the repository is a plugin marketplace for both Claude Code and Codex, which install them.

| Plugin | For | What its skill covers |
|---|---|---|
| `keratine-web` | A web application or an API on Keratine | The Bazel setup, routes, handlers, filters and errors, the database layer and its drivers, the test client, the HTTP client, tracing and logging |
| `keratine-foundation` | A Rattle program that takes only the `kera-*` crates | JSON, logging, templates, hashes and HMAC, AEAD ciphers, X25519 and P-256, RSA, the TLS 1.3 client and server, and OpenTelemetry over OTLP/HTTP |

Claude Code installs one with two commands inside a session:

```
/plugin marketplace add benelog/keratine
/plugin install keratine-web@keratine
```

`keratine-web` depends on `keratine-foundation`, since a web application also uses JSON, logging and templates, so installing it installs both.
A program that uses the `kera-*` crates without the framework takes the second alone:

```
/plugin install keratine-foundation@keratine
```

The same from a shell is `claude plugin marketplace add benelog/keratine` and `claude plugin install keratine-web@keratine`.

Codex installs them from a shell, and has no dependencies between plugins, so a web application takes both by name:

```sh
codex plugin marketplace add benelog/keratine
codex plugin add keratine-web@keratine
codex plugin add keratine-foundation@keratine
```

Keratine has no releases, so the plugins have no version and follow `main`, as a project's `git_override` does.
In Claude Code, `/plugin marketplace update keratine` and then `claude plugin update keratine-web@keratine` bring an installed skill up to it, and in Codex, `codex plugin marketplace upgrade keratine` followed by `codex plugin add` for each plugin again.
A project pinned to an older commit may meet an API that the skill no longer describes; the skill tells the agent to check the source that Bazel fetched in that case.

A skill is a directory of Markdown, so another agent takes a copy: `plugins/keratine-web/skills/keratine-web/` and `plugins/keratine-foundation/skills/keratine-foundation/` go into the directory that the agent reads skills from, such as `.claude/skills/` in a project.

## Working on Keratine

Clone this repository, and tell Bazel where Rattle's checkout is in `user.bazelrc` at its root, which git ignores:

```
common --override_module=rattle=/path/to/rattle/rattle
```

```sh
bazel test //...                          # build, prove and test
bazel run //example-todo:todo             # the example, on http://localhost:8080
bazel run //example-todo:todo_unproved    # the same with no proof, for trying an edit
bazel run --config=release //example-todo:todo   # the same, built at O3, as it would be deployed
bazel run //example-todo:todo -- --db postgres://user:password@127.0.0.1:5432/todo   # the same, on PostgreSQL
bazel run //example-todo:todo -- --db http://127.0.0.1:8099                          # the same, on a libSQL server
tools/starter.sh                          # build, prove and serve the modules of starter/, which //... leaves out
```

The first build also proves Rattle's standard library, which took 10 minutes on 8 cores.

## Status

Every crate builds, and every test passes, with the compiler bootstrapped from Rattle's main branch on 19 December 2026.
No module is left out of a proof with `unproved`.

### What the prover's verdicts say

| What | Verdict |
|---|---|
| `kera-json`, `kera-multipart`, `kera-log`, `kera-time`, `kera-sha`, `kera-rsa`, `kera-aead`, `kera-ecc`, `kera-webpki-algs`, `kera-tls`, `kera-wipe`, `kera-cgroup`, `kera-async`, `kera-gzip`, `kera-otlp`, `kera-hpack`, `kera-h2`, `kera-template` and its compiler, `kera-embed` and its tool, `keratine-core`, `keratine-client`, `keratine-db`, `keratine-mysql`, `keratine-postgres`, `keratine-libsql`, `keratine-migrate`, `keratine-sqlite` and its `sql`, `keratine-otel`, `keratine-gzip`, `keratine-cors`, `keratine-static`, `keratine-tls`, `keratine-test`, `example-stream` | Proved memory safe, every module, with their tests |
| `third_party/rustcrypto-sha2` and `third_party/cfg-if`, RustCrypto's SHA-2 compression ported to weigh against `kera-sha` (#24), which nothing else uses | Proved memory safe, with their tests |
| `third_party/rustls-webpki` 0.104.0-alpha.9 (#34), `third_party/rustls-pki-types` 1.16.0 and `third_party/untrusted` 0.9.0, ported for `kera-tls` (#25), and the shims `third_party/zeroize` and `third_party/base64` | Proved memory safe, with their tests; pki-types' one unsafe call, whose `requires` its `proofs/` proves |
| `keratine-mysql`'s, `keratine-postgres`'s, `keratine-libsql`'s, `keratine-migrate`'s, `kera-tls`'s and `keratine-client`'s `live_check`, and `kera-tls`'s `live_server` | Executables with an unconditional verdict |
| `example-todo`, and `keratine-sqlite`'s and `keratine-migrate`'s tests | An executable with a verdict that assumes `keratine_sqlite`'s C functions as axioms |

`example-todo` links SQLite, so its verdict is conditional:

- Rattle proves the program's MIR keeps `main`'s contract if each of the 27 functions in `keratine-sqlite/src/ffi.rs` is safe at any arguments, returns a valid value and doesn't exit.
- That is true of the handles that the driver passes, not of any integer: the C side trusts that a handle is one that `ksq_open` or `ksq_prepare` returned and that hasn't been closed, and that one thread uses it at a time.
- The prover doesn't check that; the code does, by construction, and a reader can check it in one file:
  - `ffi` is private to `keratine-sqlite`.
  - Each handle is owned by one `SqliteConnection` or `Statement` that closes it in `Drop`.
  - A `Statement` is owned by the connection that prepared it, in the statements it keeps or in the method that runs it, and the connection finalizes the ones it keeps before it closes its own handle.
  - Every method that uses one takes `&mut self`.
- The verdict also trusts SQLite and the shim in `keratine-sqlite/c/`, the backend, the link and libc, and `bazel build //example-todo:todo` writes the full list to `bazel-bin/example-todo/todo.verdict.axioms`.

### Functional contracts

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

### Against real servers and clients

- **Databases:**
  - The MySQL driver passes its live check against MySQL 8.4, with both of `caching_sha2_password`'s paths, in plain TCP and over TLS 1.3, also with `require_secure_transport=ON`, and against MariaDB 11.
  - The PostgreSQL driver passes its live check against PostgreSQL 17, with SCRAM-SHA-256, in plain TCP and over TLS 1.3, streamed and fetched results, and batches pipelined and rewritten; `keratine-postgres/README.md` lists the runs.
  - Both live checks also run nested transactions, isolation levels and read-only transactions against their servers, and `keratine-sqlite`'s tests do on SQLite.
  - The libSQL driver passes its live check against `sqld` 0.24.33, with a transaction that the server ended, one that `INSERT OR ROLLBACK` ended, and batches that stop at their first error; `keratine-libsql/README.md` lists the run and what was left out.
  - `keratine-migrate` passes its live check on MySQL 8.4, MariaDB 11, PostgreSQL 17 and `sqld` 0.24.33, with four programs that migrate at once, a script that fails halfway, and an index made with `CREATE INDEX CONCURRENTLY`; `keratine-migrate/README.md` lists the runs.
  - The example serves its API on SQLite, on MySQL, on PostgreSQL and on `sqld`, with only its URL changed.
- **TLS 1.3, `kera-tls`:**
  - Its client replays RFC 8448's 1-RTT and HelloRetryRequest traces byte for byte.
  - Its live check fetches `https://www.google.com/` with each of its three suites, and passes against `github.com`, `example.com` and `www.rfc-editor.org`, whose chains need P-384 keys.
  - The client is a state machine under `TlsStream`, and its tests cut a handshake's bytes at every place in both directions.
  - `TlsStream::handshake_times` gives how long a handshake's key exchange, chain, CertificateVerify and key schedule took, which the live check prints; `notes/load.md` has them against an RSA chain and an ECDSA one.
  - Its server answers RFC 8448's ClientHello with the trace's ServerHello and handshake keys, and serves its own client over each suite and both groups.
  - The server also serves `curl --tlsv1.3` and `openssl s_client -tls1_3`, which reports the ALPN protocol that it chose.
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
  - Each page is then read as it comes, to its end and once dropped after its first piece.
    A body dropped before its end leaves the next fetch a new connection over HTTP/1.1 and the same one over HTTP/2.

`notes/decisions.md` and the files under `notes/decisions/` explain each piece and what was rejected.

## License

Keratine is under the MIT License, in `LICENSE`.
The crates ported under `third_party/` keep the licenses they came with, each in its own directory.
