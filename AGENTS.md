# Keratine

Keratine is a web framework written in Rattle.
Rattle is a Rust-like language whose compiler proves memory safety, and functional contracts where they are written.

## Writing Rattle

- **Read `skills/rattle-coding/SKILL.md` before writing or building Rattle code.**
  It covers project setup, the Rust dialect, the Rust habits that break, calling C and the build loop.
- **Read Rattle's own skill before writing a contract or a proof.**
  It is `skills/rattle/SKILL.md` in the Rattle repository, which `user.bazelrc` points at.
- **Code starts in the Rust dialect, as `.rs` files.**
  The dialect checks overflow and bounds at run time, and Rattle still proves the code memory safe without contracts.
  A module moves to `.rt` with contracts when its behaviour is worth proving, such as the HTTP parser.
- **A panic aborts the process.**
  Rattle has no unwinding, so a panic in one handler kills the server and every request in flight.
  A method that can fail on a request's input returns a `Result`, and `assert!` is only for bugs found at startup, such as a malformed route pattern or a route registered twice.

## Design Principles

- **keratine-core covers the web tier only.**
  Routing, requests, responses, filters and the HTTP server are its territory.
  It never depends on keratine-db, and keratine-db never depends on it.
  Each offers an observer trait instead, and `keratine-otel` is the one crate that knows both, to trace a request and its SQL as one trace.
- **`kera-*` crates stand alone.**
  `kera-json`, `kera-sha` and `kera-rsa` depend on nothing but Rattle's std (and each other), so a program that is not a Keratine one can take any of them.
  A crate ported from crates.io under `third_party/`, such as rustls-webpki, counts as one of them: it depends on std alone, and `third_party/rustls-webpki/README.md` says how one is ported.
  Code that is general, such as a hash or a cipher, goes into one of them or a new `kera-*` crate, not into a driver.
- **A module names what it is tied to.**
  `keratine-sqlite`, `keratine-mysql`, `keratine-postgres` and `keratine-libsql` implement `keratine_db::Connection` and `keratine_db::Driver`; the core of keratine-db knows no database.
  Nor does `keratine-db-wire`, the connection over TCP or TLS under a driver, for a thread and for a future; `keratine-db/testing` runs a driver's checks over both of its halves.
- **No reflection and no lookup by name at run time.**
  A handler is a closure or a function registered in code, and a type converts to JSON or from a row by code that it writes.
  `json_fields!` writes a struct's JSON code from a list of its fields and their keys, which counts as code that the type writes: it runs at compile time, in the application's own source, and names nothing that the list doesn't.
- **Foreign code is the exception, and it is named.**
  Only `keratine-sqlite` calls C, through `c/keratine_sqlite.c`, which passes handles as integers and text as slices, so the Rattle side holds no raw pointer.
  A new dependency on C needs a reason in `notes/decisions/drivers.md`, or in the file of what it is for.
- **There is no DI container.**
  An application builds its object graph by calling constructors, as `example-todo` does in `main.rs`.

## Building

- `bazel test //...` builds, proves and tests everything; the programs that link SQLite get a verdict that assumes its C functions.
- `bazel run //example-todo:todo` serves the example on port 8080.
  With `--config=release` it is built at O3, the build to deploy and to measure; `notes/decisions/building.md` says how a program selects it.
  `bazel run //example-todo:todo_unproved` serves it with no proof, for trying an edit; a program that links no C selects `proved` on `//:unproved_build` instead, for `--config=unproved`.
  With `-- --cert $PWD/chain.pem --key $PWD/leaf.key` it serves HTTPS on 8443 too, with HTTP/2 by ALPN; `keratine-tls/README.md` makes a certificate and fetches it with `curl --cacert`.
  With `-- --otel http://localhost:4000` it sends traces to a Spider Sense started with `java -jar spider-sense.jar`.
- `bazel run //example-stream:stream -- 8080 [WORKERS]` serves an export and a stream of server-sent events whose bodies are made as they are sent, for `curl -N http://127.0.0.1:8080/export` and `/events`, and a page at `/` that shows the events; `curl -T FILE http://127.0.0.1:8080/sha256` gives the hash of a file of any size, taken as it comes, and `curl -F file=@FILE http://127.0.0.1:8080/form-sha256`, or the form on the page, that of each file in a form.
  With `--cert $PWD/chain.pem --key $PWD/leaf.key` it serves HTTPS on 8443 too, with HTTP/2 by ALPN, or on `--https-port`.
  With `--token-file FILE`, a file kept outside the checkout and readable by its owner alone, every request needs `Authorization: Bearer` and the file's token, which `before_body` checks; `example-stream/src/main.rs` has the `curl` runs.
- `bazel run //keratine-mysql:live_check -- mysql://kera:kerapw@127.0.0.1:3307/keratine?allow_public_key_retrieval=true` checks both halves of the MySQL driver, plain and async, against a live server; `plain` or `async` before the URL checks that one alone.
  `keratine-mysql/README.md` has the runs that cover each authentication path.
- `bazel run //keratine-postgres:live_check -- postgres://kera:kerapw@127.0.0.1:5433/keratine` checks both halves of the PostgreSQL driver, plain and async, against a live server, such as `docker run -e POSTGRES_USER=kera -e POSTGRES_PASSWORD=kerapw -e POSTGRES_DB=keratine -p 127.0.0.1:5433:5432 postgres:17`.
- `bazel run //keratine-libsql:live_check -- http://127.0.0.1:8099` checks the libSQL driver against a live server, such as `sqld` from `skills/live-check/scripts/servers.sh up libsql`; a token can follow the URL, and `?read_timeout=60` in it has every check run with that wait.
- `bazel run //keratine-migrate:live_check -- URL` runs schema migrations against a live MySQL, PostgreSQL or libSQL server, by the same URLs; it drops `keratine_migration`, and on PostgreSQL makes and drops two roles, so point it at a scratch database; a second URL, with a libSQL token that may only read, checks what `run` tells it.
- `bazel run //kera-tls:live_check -- www.google.com 443` fetches a page over TLS 1.3 with the system's CA bundle.
  It prints how long each part of the handshake took, and `--connections N` repeats it; `notes/load.md` has the numbers.
- `bazel run //kera-tls:live_server -- CHAIN_PEM KEY_PEM [PORT] [CONNECTIONS] [ALPN]` serves a page over TLS 1.3 on the loopback for `curl --tlsv1.3` and `openssl s_client -tls1_3`; `kera-tls/README.md` has the commands that make a certificate and fetch the page.
- `bazel run //keratine-client:live_check` fetches `http://example.com/` and `https://www.google.com/` with the HTTP client, the second over HTTP/2 and four times at once over one connection, then four times at once on a new client, which opens one, and reads each as it comes with `send_streaming`, to its end and dropped halfway, and then does all of it again by futures on one thread; other URLs can follow `--`.
- `bazel run //keratine-client:upload -- URL FILE [--ca CA_PEM] [--chunked] [--async] [--expect]` sends a file of any size in a form, made as it is sent, such as to `example-stream`'s `/form-sha256`, and prints the answer, how much of the file it read and the most memory that it had; `--expect` has the form wait for the server's 100; `notes/load.md` has a run.
- `bazel run //keratine-core/bench:load -- 127.0.0.1:8080 /health 10 50 10` loads a running server over HTTP/1.1 with 50 kept-alive connections and then over HTTP/2 with 10 streams on each, and prints each rate, of the requests answered within the 10 seconds; 0 streams leave the HTTP/2 run out, a JSON `BODY` after them POSTs it instead, `-H 'Accept-Encoding: gzip'` before the address adds a field to every request, and `--config=release` builds the client at O3; `notes/load.md` has the numbers.
- `bazel run --config=release //keratine-core/bench:waiting -- PORT WORKERS` serves a handler that waits, `/wait?ms=100`, and one that doesn't, `/health`, for `load`; `tools/workers/measure.py` runs the two at several numbers of workers, and `notes/load.md` ("Workers for handlers that wait (#203)") has the numbers.
- `bazel run --config=release //keratine-db/bench:handlers -- check URL` shows, over a scratch database of any driver, that a server of one worker answers while its `async fn` handlers wait, and what a client that leaves in a transaction leaves behind; `serve` and `service` are for `load`, and `notes/load.md` ("Async handlers with a database (#213)") has the numbers.
- `bazel run //keratine-tls/bench:load -- $PWD/ca.pem 127.0.0.1:8080 localhost:8443 /health 10 50 10` loads a running server over HTTP/1.1 in cleartext and over TLS on kept-alive connections, then over HTTP/2 in cleartext and over TLS, with `h2` by ALPN and 10 streams on each connection, then over TLS with a handshake for each request; 0 streams leave HTTP/2 out, `--config=release` builds the client at O3, and `notes/load.md` has the numbers.
- `tools/starter.sh` copies `starter/web` and `starter/sqlite` out of the checkout, one after the other, and builds, proves, tests and serves each against the working tree, in every build that they offer; `tools/README.md` says how long it takes.
  `bazel test //...` leaves `starter/` out, since each is a module of its own, so run the script after a change to `starter/`, `MODULE.bazel`, `.bazelversion`, a flag of the root `BUILD.bazel`, or a label or public name that a starter uses, and after moving to a newer Rattle.
- `tools/rollout/run.sh TODO_BINARY 0 15` rolls `example-todo` out on a kind cluster under load with each drain and counts the failed requests; `tools/README.md` says what it needs.
- `tools/vanish/run.sh STREAM_BINARY` shows how long `example-stream` holds the stream of a client that vanished from its network, in two containers that it starts and removes, and with `/quiet` after the binary that of one to which nothing is sent; `tools/README.md` says what it needs.
- `tools/far/run.sh STREAM_BINARY 100 32 3` measures an upload of 32 MiB to `example-stream` over HTTP/1.1 and HTTP/2 at a round trip of 100 ms, between two containers that it starts and removes; `tools/README.md` says what it needs and why a few runs are slow, and `notes/load.md` has the numbers.
  `tools/far/memory.sh STREAM_BINARY default 100 64 100` prints the server's resident memory over a hundred uploads of 64 MiB, one after the other, on the default workers or as many as are given in place of `default`.
- `bazel run //kera-aead/bench:bench -- 5` measures how fast each AEAD seals, in turn; `notes/load.md` has the numbers.
- `bazel run --config=release //keratine-sqlite/bench:ways -- [DIR] [ROUNDS] [MILLIS]` measures three ways to run SQLite in an async handler, which take turns, with the file in DIR; `notes/load.md` ("SQLite in an async handler (#212)") has the numbers.
- `bazel run //kera-webpki-algs:bench -- CHAIN_PEM HOST` times rustls-webpki checking a chain with Keratine's signature algorithms; `notes/load.md` has the numbers.
- `bazel run //kera-gzip/check -- OUT_DIR FILE...` compresses files with `kera-gzip` and times it, for `gunzip -c` to check; `notes/decisions/gzip.md` has the numbers.
- `tools/constant-time.sh` lists the branches and indices in the machine code of every function that touches a secret; `tools/README.md` says how to compare it with the listing last read.

## Working on issues

Several sessions work here at once, so work on an issue happens in a worktree of its own, on a branch named `issue-N`, which is the claim on that issue.

- `skills/issue/SKILL.md` takes issues from open to closed: `scripts/open.sh` shows what is free, `claim.sh` makes the worktree, and `release.sh` removes it once its commits are in `origin/main`.
- `skills/file-issues/SKILL.md` is the form of an issue: a title that states the lack and the remedy, then **Where**, **What** and **Done when**.
- `skills/live-check/SKILL.md` runs the live checks, with `scripts/servers.sh` for the database containers.
- `skills/tidy/SKILL.md` cleans up worktrees, branches, containers and Bazel output, and asks before removing anything that holds work.
- `.claude/agents/` has the agents to hand work to: `issue-worker` for one issue in its own worktree, `rattle-prover` for a contract and its proof, and `constant-time-reader` for the machine code of a change to the crypto.

## Documentation

- **Markdown is one sentence per line.**
  A line ends where a sentence ends, however long it runs, so a diff shows the sentence that changed.
- `notes/decisions/` keeps the reasoning behind each piece and what was rejected, one file a subject.
  `notes/decisions.md` lists the files and their sections, and holds what is true of every crate.
  A reference names the file and the section's title, as in `notes/decisions/server.md` ("The server").
- **`README.md` is the way in, and stays short.**
  It says what a thing is, shows its usual case and links to the guide under `plugins/` that has the rest; reasons go to `notes/decisions/`.
  `notes/status.md` lists what each proof claims and each run against a real server.
- The pictures in `assets/*.drawio.svg` hold their own draw.io source: open the `.svg` in draw.io, and save it as an editable SVG.
- `notes/adding-a-database.md` is the checklist for a new database driver, such as Oracle.
- **`plugins/` holds the skills for people who use Keratine, and `skills/` those for working on it.**
  `plugins/keratine-web` is for an application on the framework and `plugins/keratine-foundation` for a program that takes the `kera-*` crates alone; `.claude-plugin/marketplace.json` offers both to Claude Code, where the first depends on the second, and `.agents/plugins/marketplace.json` offers both to Codex, which has no dependencies.
  They describe the public API, so a change to a public name, signature, label, URL option or default changes the skill file that states it, in the same commit, as it changes `README.md`.
  A `kera-*` crate is described once, in `keratine-foundation`; `keratine-web` shows only how an application wires it in.
  Each plugin has a manifest for each of the two, `.claude-plugin/plugin.json` and `.codex-plugin/plugin.json`, which say the same.
  Neither has a `version`, so an installed plugin follows `main`; `claude plugin validate .` and `claude plugin validate plugins/NAME` check Claude Code's manifests.
