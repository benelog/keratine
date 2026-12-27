# ![Keratine](assets/keratine.svg)

Segment by segment, proven.

Keratine is a web framework written in [Rattle](https://github.com/anthropics/rattle), the Rust-like language whose compiler proves memory safety, and functional contracts where they are written.
It has an HTTP/1.1 and HTTP/2 server, HTTPS, one database layer over SQLite, MySQL, PostgreSQL and libSQL, an HTTP client, templates and OpenTelemetry tracing.

```rust
use keratine::{App, Request, Response};

fn main() {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| {
        Ok(Response::text(format!("Hello, {}", req.path_param("name")?)))
    });
    app.start(8080).unwrap().join();
}
```

```sh
$ curl localhost:8080/hello/keratine
Hello, keratine
```

A rattlesnake's rattle is made of keratin, one segment added at each shed.

**Contents:** [Why Keratine](#why-keratine) · [How it fits together](#how-it-fits-together) · [Using Keratine in your project](#using-keratine-in-your-project) · [A tour](#a-tour) · [Modules](#modules) · [AI coding agents](#ai-coding-agents) · [Status](#status) · [Working on Keratine](#working-on-keratine)

## Why Keratine

### Proved by the build

- **Memory safe.** Rattle's prover checks every crate, so a request can't make the server read or write memory it shouldn't.
- **An HTTP parser with contracts.** No request can panic it, no accepted head can be read two ways, and no header value can add a header to a response.
- **More than HTTP.** The readers of HTTP/2 frames, HPACK, JSON, multipart forms and MySQL packets have contracts too ([what is proved](notes/status.md#functional-contracts)).

### Simple to write

- **A handler is a function** from `&Request` to `Result<Response, HttpError>`, registered in code. What runs is what the code registers.
- **Failures are values.** `?` turns an error into an error response, and input that doesn't parse is a 400 that says what was wrong.
- **`async fn` handlers beside the plain ones**, for a handler that waits for a timer, a socket or another service.
- **JSON from one list of fields.** `json_fields!` writes both directions, and a field that the list forgets is a compile error.
- **One executable.** Templates and static files are built into it, so there is no directory to ship.

### Built to stay up

- **Few threads, many connections.** Only a request in hand holds a thread, so slow uploads, downloads and event streams don't use them up.
- **Bodies of any size.** An upload goes to its handler as it comes, and an export is made as it is sent.
- **Limits by default** on connections, on the memory that bodies take and on how long a client may be late.
- **HTTP/2 and HTTPS without a proxy**, or HTTP/2 in cleartext behind one.
- **A graceful stop on SIGTERM**, with a drain for Kubernetes.

### Everything around the web tier

- **One database API over four databases.** A URL picks the driver, and the MySQL, PostgreSQL and libSQL ones are written in Rattle.
- **Schema migrations** that run once each, also when several instances start together.
- **An HTTP client** with connection reuse, HTTP/2 and TLS 1.3, by plain calls and by `async` ones, that sends and reads bodies of any size.
- **OpenTelemetry** traces, metrics and logs, with a request and its SQL in one trace.

## How it fits together

![An application uses a web tier, built around keratine-core, and a database tier, built around keratine-db. keratine-otel is the one crate that knows both. Under them are the standalone kera crates, and Rattle proves all of it memory safe, assuming only SQLite's C library.](assets/architecture.drawio.svg)

- The web tier and the database tier don't know each other. The application joins them in `main`, by calling constructors.
- The `kera-*` crates depend only on Rattle's std, on each other and on the crates ported under `third_party/`, so any Rattle program can take one alone.
- C is the exception: only `keratine-sqlite` links any.

### When a request holds a thread

![Parked connections hold no thread. When bytes come or a waker rings, a worker parses the head, runs the before filters, the handler and the after filters, and writes the response. When it would have to wait, the connection is parked again. A plain handler that waits for a database holds its worker until it returns.](assets/connections-and-workers.drawio.svg)

The server starts four workers for each processor, and counts a container's CPU quota as its processors.
The extra ones are for plain handlers that wait, such as on a database.
Where many wait at once, set `ServerConfig::workers` to the requests a second times the seconds that each waits, and add the default for the rest: 200 a second that wait half a second are 100, so 132 on 8 processors.
[The web guide][web-workers] says what more workers cost.
A handler that waits long for something else can be an [`async fn`][web-async], which gives its worker back meanwhile.
Use one where more than about 1,000 requests wait at once, or where slow calls mustn't hold up fast routes; for quick queries a plain handler answers more and takes less than half the processor time ([When to use one][web-when-async]).

## Using Keratine in your project

### What it needs

- **x86-64 Linux with AVX2.** On Windows use WSL2, and on macOS a Linux virtual machine.
- **Rattle's compiler, built from source**, since it has no releases yet. This takes several hours, once:

  ```sh
  git clone git@github.com:anthropics/rattle.git
  cd rattle/rattle && ./bootstrap.sh
  ```

### Start from a copy

Rattle has no package registry of its own: a program is a [Bazel](https://bazel.build) module, and it takes Keratine as another one.
The quickest start is a copy of one of the two in `starter/`:

| Starter | What it has |
|---|---|
| `starter/web` | A route that takes and gives JSON, a test, a logger and a stop on SIGTERM |
| `starter/sqlite` | The same, with a table in SQLite |

```sh
git clone --depth 1 https://github.com/benelog/keratine.git
cp -r keratine/starter/web myapp
git -C keratine rev-parse HEAD      # the commit to fill in below
cd myapp
```

Fill in the two values at the top of `MODULE.bazel`: `KERATINE_COMMIT`, which `git rev-parse` printed, and `RATTLE`, the path of `rattle/rattle`.
Then:

```sh
bazel test //...                    # proves it and tests it
bazel run --config=unproved //:app  # serves on http://localhost:8080, with no proof
```

```sh
$ curl -d '{"name": "Keratine"}' localhost:8080/greetings
{"message":"Hello, Keratine"}
```

With `starter/sqlite`, run `bazel run //:app_unproved` in place of the second command, and ask for `/notes`.

The first proved build also proves Rattle's standard library, which took a quarter of an hour on 8 cores.
Later builds reuse that.

### Three builds

| Build | Command | For |
|---|---|---|
| Unproved | `bazel run --config=unproved //:app` | Trying an edit: half a second for the hello world above, but nothing says that it is memory safe |
| Proved | `bazel run //:app` | Testing, and the default: 15.6 seconds for the same edit on 8 cores |
| Release | `bazel build --config=release //:app` | Deploying: proved, and optimized at O3 |

All of them write `bazel-bin/app`, so build the release again before you copy that file anywhere.

### Adding to it

A crate goes into `deps` in `BUILD.bazel` by its directory and its name, as `@keratine//keratine-client:keratine_client`; [Modules](#modules) lists them.
[The setup guide][setup] explains each file, for a project that exists already, and the three more steps that SQLite takes.

> [!NOTE]
> On Cloud Run, a program that looks up a host by name needs the second-generation execution environment (`--execution-environment gen2`).
> On the first it fails with `failed to lookup address information: no name server answered`.

## A tour

Each part below shows the usual case and links to the guide that has the rest.
The guides are the ones that coding agents install, and they serve people as well.

### Handlers, state and guards

```rust
use keratine::{guarded, with, App, HandlerResult, HttpError, Request, Response};

fn find(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    match todos.find(id)? {
        Some(todo) => Ok(Response::json(&todo)),
        None => Err(HttpError::not_found(&format!("no todo {}", id))),
    }
}

// The state is the first argument.
app.get("/todos/{id}", with(&todos, find));
// What the check found is the last, as in fn rename(items: &Items, req: &Request, user: User).
app.post("/items/{id}", guarded(with(&users, current_user), with(&items, rename)));
```

- `with` hands a function its state, and `guarded` what a check found, such as the user behind a session, so the handler can't be registered without the check.
- `app.path("/admin", |admin| …)` groups routes, and a filter in the group guards every path under it.
- A panic ends the whole server, since Rattle has no unwinding, so return errors with `?` and never `unwrap` what a client sent.

More in [the web guide][web]: [requests and forms][web-request], [uploads][web-upload], [streams][web-stream] and [server-sent events][web-sse], [errors][web-errors], [filters][web-filters], [CORS][web-cors], [`async` handlers][web-async] and [every setting of the server][web-server].

### A database

```rust
use keratine_db::{params, Drivers, PoolConfig};
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;

let drivers = Drivers::new().with(SqliteDriver).with(PostgresDriver);
// sqlite:todo.db, or postgres://user:password@127.0.0.1:5432/todo
let db = drivers.open(&url, PoolConfig::default())?;

let id = db.insert("INSERT INTO todo (title) VALUES (?)", params!["write the manual"], "id")?;
let titles = db.query_map("SELECT title FROM todo", params![], |row| row.get::<String>("title"))?;

db.transaction(|tx| {    // COMMIT on Ok, ROLLBACK on Err
    tx.execute("UPDATE todo SET done = ? WHERE id = ?", params![true, id])?;
    tx.execute("INSERT INTO note (todo_id) VALUES (?)", params![id])
})?;
```

- Placeholders are `?` on every database, or `:name` with `named_params!`.
- A transaction inside another is a savepoint.
- `keratine-migrate` runs a list of SQL scripts, each once, and writes down which ran.
- Set `read_timeout` in a MySQL or PostgreSQL URL, or a server that goes silent holds its workers for ever.

More in [the database guide][database]: [URLs and their options][db-urls], [transactions][db-transactions], [batches and large results][db-batches], [the pool][db-pool] and [migrations][db-migrations].

### Templates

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

A handler calls `templates::index(&todos)`, which escapes every value, and a misspelt field is a compile error.
[The template guide][template] has the syntax and the lines for `BUILD.bazel`.

### Calling another service

```rust
use keratine_client::{Client, Request, RequestBody};

let client = Client::with_system_anchors()?;    // one for the program, which keeps its connections
let rates = client.get("https://api.example.com/rates")?.text()?.to_string();

// A file of any size, read as it is sent.
let file = File::open("backup.tar")?;
let body = RequestBody::reader(Some(file.metadata()?.len()), file);
let response = client.upload(&Request::put("https://files.example.com/backup.tar")?, body)?;
```

Each call has an `async` one beside it, which holds no thread while it waits.
A CA that is added to the system's bundle, or taken out of it, counts from the next connection on, with no restart.
[The client's guide][client] has downloads of any size, uploads of a form, time limits and what is sent again.

### Static files

The build writes a directory's files into a crate, and the program serves them from memory:

```rust
use keratine_static::StaticFiles;

let files = StaticFiles::new(app_static::files());
app.get("/static/*", move |req: &Request| files.serve(req));
```

They come with a type by extension, an `ETag`, 304s and byte ranges, and with a gzip copy made at build time if you ask for one.
[The guide][web-static] has the `embedded_files` rule and its limits.

### HTTPS

```rust
use keratine::Listen;
use keratine_tls::Tls;

let tls = Tls::from_pem_files("fullchain.pem", "privkey.pem")?;   // a mistake in them is an error
app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", tls)])?.join();
```

The server speaks TLS 1.3 with a P-256 (ECDSA) certificate, and browsers get HTTP/2 with no setting.
A proxy in front is still better for TLS 1.2, RSA certificates, ACME, several certificates, client certificates, or a new certificate without a restart.
[keratine-tls/README.md](keratine-tls/README.md) makes a certificate for `localhost` and tries it.

### Stopping

```rust
use keratine::Shutdown;

let shutdown = Shutdown::subscribe()?;    // first in main, before anything starts a thread
let server = app.start(8080)?;
let stopped = server.stop_on(shutdown);   // waits for SIGTERM or Ctrl-C
```

After the signal the requests in hand have `stop_timeout`, 5 seconds by default, to finish.
Under Kubernetes, set `drain_after_signal` too, since it sends new connections for some seconds after the signal.
[The guide][web-stopping] has the drain, a readiness route and what to flush before the program ends.

### Tracing

```rust
use keratine_otel::Otel;

// OTEL_EXPORTER_OTLP_ENDPOINT says where to send; without it, nothing is traced.
if let Some(otel) = Otel::from_env("todo")? {
    db = db.observed(otel.clone());
    app.observe(otel);
}
```

Each request becomes a span named after its route, with a span under it for each SQL statement, which carries the SQL and never its parameters.
Metrics go too, and logs if the `Otel` is given to the logger.

To see them on your machine, run [Spider Sense](https://spider-sense.benelog.net), a collector and a UI in one jar:

```sh
java -jar spider-sense.jar                                  # UI and OTLP/HTTP on http://localhost:4000
bazel run //example-todo:todo -- --otel http://localhost:4000
```

<details>
<summary>Other viewers: otel-desktop-viewer and OpenObserve</summary>

Any viewer that takes OTLP/HTTP in JSON works.
These two took the example's traces, metrics and logs on 20 December 2026:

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

Jaeger's all-in-one image takes the traces alone, so set `OTEL_METRICS_EXPORTER=none` and `OTEL_LOGS_EXPORTER=none` for it.

</details>

More in [the observability guide][tracing].

### Logging

A logger is a value that `main` builds and passes on, as it does a `Database`; there is no global one.

```rust
use kera_log::{info, Async, Console, Logger, RollingFile};

let log = Logger::builder()
    .spec("info,todo.repository=debug,keratine=warn")?    // levels by logger name
    .appender(Async::new(Console::new()))                 // written from a thread of its own
    .appender(Async::new(RollingFile::new("logs/todo.log").daily().max_size(10 << 20).keep(30)))
    .build();
app.logger(log.clone());                                  // Keratine's own messages, under keratine.*

info!(log.named("todo.repository"), "added {}", id);
```

[The logging guide][logging] has patterns, rolling and what happens when a disk is full.

## Modules

A module's label is `@keratine//MODULE:CRATE`, as `@keratine//keratine-core:keratine`.

### The framework

| Module | Crate | What it is |
|---|---|---|
| `keratine-core` | `keratine` | The server, routing, requests, responses and filters |
| `keratine-tls` | `keratine_tls` | HTTPS for the server, with HTTP/2 by ALPN |
| `keratine-client` | `keratine_client` | An HTTP client, for `http` and `https` |
| `keratine-static` | `keratine_static` | Static files built into the program |
| `keratine-gzip` | `keratine_gzip` | A filter that compresses responses, where no proxy does |
| `keratine-cors` | `keratine_cors` | CORS for an application or a group of routes |
| `keratine-otel` | `keratine_otel` | OpenTelemetry for requests and their SQL |
| `keratine-test` | `keratine_test` | A test client that calls an app without a network |

### Databases

| Module | Crate | What it is |
|---|---|---|
| `keratine-db` | `keratine_db` | The API that the drivers share: statements, rows, transactions and a connection pool, and the same for `async fn`s, which all four drivers have |
| `keratine-db-wire` | `keratine_db_wire` | The connection under a driver that speaks its server's protocol, over TCP or TLS, for a thread or a future |
| `keratine-migrate` | `keratine_migrate` | Schema migrations, with any driver |
| `keratine-sqlite` | `keratine_sqlite` | SQLite, over its C library |
| `keratine-mysql` | `keratine_mysql` | MySQL and MariaDB, by plain calls and by `async` ones |
| `keratine-postgres` | `keratine_postgres` | PostgreSQL, by plain calls and by `async` ones |
| `keratine-libsql` | `keratine_libsql` | libSQL servers, such as Turso's and `sqld` |

### Standalone crates

These need nothing of the framework.
[Their own guide][foundation] shows each in use.
`kera-multipart` is also in [RattleRack](https://rattlerack.com/cans/kera_multipart), a community's registry of Rattle crates, for a program that takes nothing else of Keratine.

| Module | Crate | What it is |
|---|---|---|
| `kera-json` | `kera_json` | JSON values, a parser and a writer |
| `kera-multipart` | `kera_multipart` | Forms with files (`multipart/form-data`), read and written whole or in pieces |
| `kera-time` | `kera_time` | Instants, dates, fixed-offset zones and RFC 3339 |
| `kera-gzip` | `kera_gzip` | gzip compression; it doesn't decompress |
| `kera-log` | `kera_log` | Levels, named loggers, rolling files and patterns |
| `kera-cgroup` | `kera_cgroup` | The processors and the memory that a container allows |
| `kera-template` | `kera_template` | HTML and text templates, compiled into Rust functions |
| `kera-embed` | `kera_embed` | Files built into a program, in place of `include_bytes!` |
| `kera-async` | `kera_async` | Timers, TCP sockets and name lookups for an `async fn` to wait for |
| `kera-tls` | `kera_tls` | A TLS 1.3 client and server |
| `kera-h2` | `kera_h2` | HTTP/2 for a client and a server, without I/O |
| `kera-hpack` | `kera_hpack` | HPACK, HTTP/2's header compression |
| `kera-otlp` | `kera_otlp` | OpenTelemetry spans and an OTLP/HTTP exporter |
| `kera-sha` | `kera_sha` | SHA-1, SHA-2, HMAC, HKDF and PBKDF2 |
| `kera-aead` | `kera_aead` | AES-GCM and ChaCha20-Poly1305 |
| `kera-ecc` | `kera_ecc` | X25519, P-256 key exchange, and ECDSA on P-256 and P-384 |
| `kera-rsa` | `kera_rsa` | RSA encryption and signature verification |
| `kera-webpki-algs` | `kera_webpki_algs` | Signature algorithms for rustls-webpki |
| `kera-wipe` | `kera_wipe` | Overwrites secrets in memory |

### Examples

| Module | What it shows |
|---|---|
| `example-todo` | A JSON API and a page, on any of the four databases |
| `example-stream` | An export, server-sent events, and uploads of any size, over HTTPS too, and behind a login if asked for |
| `starter/web`, `starter/sqlite` | Applications to copy as the start of a new one |

## AI coding agents

Rattle and Keratine are newer than what a coding agent was trained on, so one that writes from memory writes another framework's API.
Two [Agent Skills](https://agentskills.io) tell it what is here instead, and this repository is a plugin marketplace for them:

| Plugin | For |
|---|---|
| `keratine-web` | An application on Keratine |
| `keratine-foundation` | A Rattle program that takes only the `kera-*` crates |

In Claude Code, the first brings the second with it:

```
/plugin marketplace add benelog/keratine
/plugin install keratine-web@keratine
```

In Codex, a web application takes both by name:

```sh
codex plugin marketplace add benelog/keratine
codex plugin add keratine-web@keratine
codex plugin add keratine-foundation@keratine
```

The plugins follow `main`.
To update them, run `/plugin marketplace update keratine` and `claude plugin update keratine-web@keratine`, or `codex plugin marketplace upgrade keratine` and the `codex plugin add` lines again.
For another agent, copy `plugins/keratine-web/skills/keratine-web/` and `plugins/keratine-foundation/skills/keratine-foundation/` into the directory that it reads skills from.

## Status

- **There are no releases.** A project takes a commit of `main`.
- **Every crate is proved memory safe**, its tests included, with the compiler bootstrapped from Rattle's `main` on 19 December 2026.
- **The proof reaches the executable where no C is linked.** Rattle proves such a program, `example-stream` for one, memory safe down to its x86-64 bytes, with no axioms.
- **A program that links SQLite is proved down to MIR**, the compiler's intermediate form, and its verdict assumes that the C functions that the driver calls are safe.
- **Constant time in the crypto crates isn't proved.** It is checked by reading their machine code.
- **The drivers, TLS and the HTTP client are checked against real servers**, such as MySQL 8.4, MariaDB 11, PostgreSQL 17 and `sqld`.

<a name="what-the-provers-verdicts-say"></a>
[notes/status.md](notes/status.md) lists each proof, what it claims and assumes, and each run against a real server.

## Working on Keratine

Tell Bazel where Rattle's checkout is in `user.bazelrc`, which git ignores:

```
common --override_module=rattle=/path/to/rattle/rattle
```

```sh
bazel test //...                                 # build, prove and test
bazel run //example-todo:todo                    # the example, on http://localhost:8080
bazel run //example-todo:todo_unproved           # the same with no proof, for trying an edit
bazel run //example-todo:todo -- --db postgres://user:password@127.0.0.1:5432/todo   # on another database
tools/starter.sh                                 # build, prove and serve starter/, which //... leaves out
```

- [AGENTS.md](AGENTS.md) has the design principles and every command.
- [notes/decisions.md](notes/decisions.md) says why each piece is built as it is, and what was rejected.
- [notes/load.md](notes/load.md) has the measurements.

## License

Keratine is under the [MIT License](LICENSE).
The crates ported under `third_party/` keep the licenses they came with, each in its own directory.

[setup]: plugins/keratine-web/skills/keratine-web/references/setup.md
[web]: plugins/keratine-web/skills/keratine-web/references/web.md
[web-async]: plugins/keratine-web/skills/keratine-web/references/web.md#an-async-handler
[web-when-async]: plugins/keratine-web/skills/keratine-web/references/web.md#when-to-use-one
[web-workers]: plugins/keratine-web/skills/keratine-web/references/web.md#how-many-workers
[web-request]: plugins/keratine-web/skills/keratine-web/references/web.md#request
[web-upload]: plugins/keratine-web/skills/keratine-web/references/web.md#a-body-taken-as-it-comes
[web-stream]: plugins/keratine-web/skills/keratine-web/references/web.md#a-body-made-as-it-is-sent
[web-sse]: plugins/keratine-web/skills/keratine-web/references/web.md#server-sent-events
[web-errors]: plugins/keratine-web/skills/keratine-web/references/web.md#errors
[web-filters]: plugins/keratine-web/skills/keratine-web/references/web.md#filters
[web-cors]: plugins/keratine-web/skills/keratine-web/references/web.md#cors
[web-server]: plugins/keratine-web/skills/keratine-web/references/web.md#the-server
[web-stopping]: plugins/keratine-web/skills/keratine-web/references/web.md#stopping
[web-static]: plugins/keratine-web/skills/keratine-web/references/web.md#static-files
[client]: plugins/keratine-web/skills/keratine-web/references/client.md
[database]: plugins/keratine-web/skills/keratine-web/references/database.md
[db-urls]: plugins/keratine-web/skills/keratine-web/references/database.md#urls-and-their-options
[db-transactions]: plugins/keratine-web/skills/keratine-web/references/database.md#transactions
[db-batches]: plugins/keratine-web/skills/keratine-web/references/database.md#large-results-and-batches
[db-pool]: plugins/keratine-web/skills/keratine-web/references/database.md#the-pool
[db-migrations]: plugins/keratine-web/skills/keratine-web/references/database.md#migrations
[tracing]: plugins/keratine-web/skills/keratine-web/references/observability-and-pages.md#tracing
[template]: plugins/keratine-foundation/skills/keratine-foundation/references/template.md
[logging]: plugins/keratine-foundation/skills/keratine-foundation/references/log.md
[foundation]: plugins/keratine-foundation/skills/keratine-foundation/SKILL.md
