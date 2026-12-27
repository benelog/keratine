# Decisions

Why each piece is built as it is, and what was rejected.
The decisions that hold for every crate are below, and the rest are in `notes/decisions/`, one file a subject.
A section is named by its title, as in `notes/decisions/server.md` ("The server"), so a title changes only together with the places that name it.
A new decision goes into the file of its subject, or into a new file listed here when it has none.
A file is meant to be read whole, in one read of an agent's tools, which return about 25,000 tokens at a time, so one that grows past about 60 KB is split by subject, and a section that a later one overtakes is rewritten to say what holds now.
With one sentence to a line, of about 150 characters, 60 KB is 400 to 450 lines and about 15,000 tokens, which leaves room for a file to grow between splits; `wc -c notes/decisions/*.md` shows where each stands.
The limit was 300 lines until 21 December 2026, set when one file of 1,094 lines and 130 KB had become too long to read at once; it split three files that one read took whole.

- `decisions/drivers.md`, what the database drivers share: "SQLite through C, MySQL in Rattle", "One URL picks the database", "Large results and batches", "Named parameters", "Times in `example-todo`", "A lock by name (#184)", "A right that is missing (#197)".
- `decisions/sqlite.md`, SQLite: "SQLite's statements, kept per connection (#71)", "SQLite's writers take turns (#72)", "`mmap_size` and a lighter turn, measured (#90)", "SQLite's SQL, read by both of its drivers (#109, #110)", "The write transaction in place of a lock by name (#184)".
- `decisions/network-drivers.md`, the drivers over the network: "A server that goes silent (#150)", "A CA's file is read once, until it changes (#218)", "MySQL details", "PostgreSQL in Rattle", "libSQL over HTTP", "A batch that outlasts the wait for its answer (#225)", "An answer that doesn't come (#227)", "A `read_timeout` for libSQL (#228)", "The first request, by the wait (#231)".
- `decisions/keratine-db.md`, `keratine-db`: "keratine-db as a whole (#27)", "The pool's size, and its handoff (#66)", "Past 16 processors, and a handoff to the woken (#78)", "A connection's state between statements (#96, #100, #107, #108)".
- `decisions/migrations.md`, schema migrations: "Schema migrations: `keratine-migrate` (#184)".
- `decisions/building.md`, building a program: "A release build: `--config=release` (#57)", "Editing without the proof: `--config=unproved` (#167)", "Modules to copy: `starter/` (#185)", "A crate in a registry: a recipe, and no files here (#222)".
- `decisions/routes.md`, routes, filters and handlers: "A filter that fails (#155)", "A group, and the filters for its prefix (#114, #156)", "What a check found, for the handler: `guarded` (#157)", "A handler's state: `with` (#168)", "A filter of the head alone: `before_body` (#234)", "The example's login: `example-stream --token-file` (#237)", "Two routes of the same shape (#153)", "CORS: `keratine-cors` (#183)".
- `decisions/requests.md`, what a request carries: "What the parser refuses (#136)", "A parameter read as a type (#172)", "A form with files: `kera-multipart` (#182)", "A form read as it comes: `FormReader` (#192)", "A form written as it is sent: `FormOutline` and `FormWriter` (#220)", "A request's body as it comes (#188)", "A body that no route takes (#232)".
- `decisions/responses.md`, responses and errors: "A response's body (#159)", "A body made as it is sent (#180)", "Server-sent events (#181)", "A file name in `attachment` (#154)", "Cookies (#151, #166)", "A header that can't be sent (#152)", "An error's headers, code and cause (#158)".
- `decisions/server.md`, how the server takes connections and answers them: "The server", "Where it listens, in the log and in the error (#169)".
- `decisions/workers.md`, the server's workers: "Shards of workers, and how many (#59)", "Processors and memory from the control group (#67)", "How many workers for handlers that wait (#203)", "What a worker does first while a shard is held (#235)".
- `decisions/async.md`, handlers that are futures, and what such a future waits for: "`async fn` handlers beside the plain ones, tried and measured (#193)", "What a future waits for: `kera-async` (#204)", "`async fn` handlers beside the plain ones (#205)", "`keratine-db`'s async half (#207)", "The HTTP client's futures (#210)", "Bytes that are always there: a budget for reads (#215)", "What async handlers gain, with a database and without (#213)".
- `decisions/async-drivers.md`, the async halves of the drivers: "The PostgreSQL driver's async half (#208)", "The MySQL driver's async half (#209)", "libSQL's async half (#211)", "A dropped transaction is ended by a thread (#216)", "SQLite's async half: only its locks are waited for (#212)".
- `decisions/stalls.md`, a write to a peer that stops taking what is sent, for the client, the drivers and `kera-async`: "A write under a limit: `Stall` (#233)".
- `decisions/stopping.md`, stopping the server: "Stopping on a signal, within a deadline (#56)", "Draining before stopping, for Kubernetes (#62)", "A drain from code, and a readiness route (#75)".
- `decisions/limits.md`, the server's limits: "Limits on connections, bodies and waiting requests (#63)", "The soft limit on descriptors (#79)", "The byte limit in a container (#80)", "Responses that wait for their clients (#122)", "A client that vanishes (#187)", "A client that vanishes while its body is quiet (#195)", "A request that no worker reads in time (#201)".
- `decisions/https.md`, HTTPS in the server: "HTTPS: TLS from a crate beside the server (#39)".
- `decisions/observers.md`, observers and OpenTelemetry: "Observers, and OpenTelemetry in a crate of its own".
- `decisions/logging.md`, logging: "Logging: `kera-log`, a logger passed as a value", "Writing logs from a thread of their own (#58)", "When the writer wakes, and how long a record waits (#70)", "A log file at the file size limit (#77)", "A queue for each thread that logs (#82)".
- `decisions/client.md`, the HTTP client: "An HTTP client: `keratine-client`", "A request's body as it is made (#221)", "A body that waits until it is wanted (#226)", "Names on Cloud Run's first generation (#49)".
- `decisions/template.md`, templates: "Templates: `kera-template`".
- `decisions/static.md`, static files: "Static files built in: `kera-embed` and `keratine-static` (#52)", "gzip copies made at build time (#73)", "Byte ranges (#86)", "Files over 65,536 bytes (#164)", "Large files in pieces (#173)".
- `decisions/proofs.md`, what is proved: "What is proved about HTTP", "What is proved about MySQL", "What is proved about JSON", "What is proved about HPACK", "What is proved about HTTP/2 frames", "What is proved about HTTP/2 requests", "What is proved about multipart forms".
- `decisions/json.md`, JSON: "Where a JSON error is (#171)", "Integers of every size (#172)", "A struct's fields in one list: `json_fields!` (#178)".
- `decisions/crypto.md`, the crypto under TLS: "TLS: the primitives, then `kera-x509` and `kera-tls`", "Porting RustCrypto and rustls (#24)", "ECDSA signing on P-256 (#37)", "RSA's products reduced by limbs (#47)".
- `decisions/hpack.md`, HPACK: "HPACK: `kera-hpack` (#28)".
- `decisions/http2.md`, HTTP/2 in `kera-h2` and the client: "HTTP/2 in the client: `kera-h2` (#29)".
- `decisions/http2-server.md`, HTTP/2 in the server: "HTTP/2 in the server: prior knowledge (#36)".
- `decisions/gzip.md`, compression: "gzip: `kera-gzip` (#51)", "Compression where no proxy compresses: `keratine-gzip` (#53)".
- `decisions/time.md`, dates and time: "Dates and time: `kera-time` (#54)", "Zones: fixed offsets now, the zone database later (#54)", "The calendar elsewhere".
- `decisions/tls.md`, TLS: "`kera-tls`", "A handshake's cost, and why it is neither cached nor resumed (#48)", "The server's side (#38)", "The client as a state machine (#206)".
- `decisions/certificates.md`, certificates: "`kera-x509`", "rustls-webpki in place of kera-x509 (#25)", "A file of certificates to trust, followed by whoever connects (#229)".

## Rattle's Rust dialect first, contracts where they pay

Every crate starts as `.rs` files in Rattle's Rust dialect.
The dialect turns overflow and out-of-bounds indexing into run-time checks, and Rattle proves the result memory safe with no contracts and no handwritten proofs.
Contracts cost proofs, and a web framework is mostly plumbing whose spec would restate its code.
They go where a precise claim says something a reader can't see at a glance: the HTTP request parser (that it consumes exactly one request, and never reads past the buffer it was given), percent decoding, and the MySQL packet reader ("What is proved about MySQL" in `decisions/proofs.md`).

## Results instead of panics

Rattle has no unwinding, so a panic aborts the process.
In a server that means one bad request kills every request in flight.
So every method that reads request input returns a `Result`: `path_param`, `param_as`, `body_json`, `body_as`.
`HttpError` converts from any `std::error::Error` with `?`, as a 500 whose message is logged and not sent, but for one whose type borrows or has a parameter, which takes `.map_err(HttpError::internal)?` ("An error's headers, code and cause (#158)" in `decisions/responses.md`).
The only `assert!`s are in route registration, which runs at startup, where failing fast is right.
A full disk is not input, but `eprintln!` panics when standard error can't be written, so a server's own messages go through `writeln!(std::io::stderr(), …)` with the error ignored (#74, "Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md`).

## Text is copied with `String::from` (#83)

Rattle's `ToString` is the blanket impl over `Display`, with no special case for `str` as Rust's std has, so `to_string()` on a `&str` runs the formatter: `Formatter::pad`, `write_str` and a buffer that grows as it is written.
`String::from(text)` allocates the length once and copies, so every crate copies a `&str` with it, and `to_string()` is kept for numbers and other `Display` types, whose text the formatter has to make.
On `GET /health` with six fields that a browser sends, the change took 25 calls of `Formatter::pad` and about 25 growths of a buffer from each request, most of them in `Headers::add` and `Headers::set`, which copy each field's name and value ("Text copied with `String::from` in place of `to_string` (#83)" in `load.md`).
Where the receiver is a `&&str`, as in a closure over `slice.iter()`, the call is `String::from(*text)`, since `String` has no `From<&&str>` and `to_string()` had dereferenced it on its own.
`to_owned()`, which a `&str` has through the library's `StrExt`, copies the same way; `String::from` was taken because it names the type it makes, as `kera-log`'s `Queued::of` already did (#70), and a wrong receiver is then a compile error, not another type.
A `Cow<str>` from `String::from_utf8_lossy` and a `&String` still go through the formatter when `to_string()` is called on them; they are other `Display` types, left for a change of their own.

## Standalone `kera-*` crates

SHA, RSA, JSON and, later, TLS are general, and a program that isn't a web app should be able to take them alone.
They depend on nothing but std and each other, and they are named `kera-*` instead of `keratine-*` to say that they are not part of the framework.
