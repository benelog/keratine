---
name: keratine-web
description: >-
  Reference for Keratine, a web framework written in Rattle (a Rust-like language whose compiler proves memory
  safety), with its database layer, HTTP client, test client and tracing.
  Both are newer than your training data, so code written from memory or by analogy with axum, actix-web, sqlx or
  serde does not compile: read this skill before answering, even a one-line question or a pasted build error.
  Use it whenever a request names Keratine, or contains @keratine//, keratine_db, keratine_sqlite, keratine_mysql,
  keratine_postgres, keratine_libsql, keratine_migrate, keratine_test, keratine_client, keratine_otel,
  keratine_gzip, keratine_cors, keratine_static, keratine_tls or example-todo, and for any task in such a project:
  Bazel setup, routes, handlers, filters, errors, cookies, JSON, uploads, streaming, server-sent events, SQL,
  transactions, TestClient, HTTP calls, tracing, logging, gzip, CORS and HTTPS.
  For the kera-* crates without the framework, use the keratine-foundation skill.
  Not for Rust web frameworks, or keratin the protein.
license: MIT
metadata:
  homepage: https://github.com/benelog/keratine
---

# Keratine

A web framework written in [Rattle](https://github.com/anthropics/rattle), a Rust-like language whose compiler proves every program memory safe.
A handler is a plain function from `&Request` to `Result<Response, HttpError>`, and the application registers each one in code.
The same repository has a database layer with drivers for SQLite, MySQL, PostgreSQL and libSQL, an HTTP client, a test client, and OpenTelemetry tracing.

Keratine has no releases: a project takes a commit of `main` from <https://github.com/benelog/keratine>.
This skill describes `main` as of 25 December 2026.
When it and the source disagree, the source wins, and the source is on the machine: in a checkout, or under `$(bazel info output_base)/external/` in the directory whose name starts with `keratine`.
Before relying on a method that this skill does not show, find it there with `grep -rn "pub fn name"`.

## Principles the code you write must respect

1. **A panic aborts the process.**
   Rattle has no unwinding, so a panic in one handler kills the server and every request in flight.
   Every method that reads a request's input returns a `Result` or an `Option`, and a handler passes failures on with `?`.
   Never write `unwrap()`, `expect()`, an unchecked index, or arithmetic that can overflow on a path that input can reach.
   `assert!` and `unwrap()` are for bugs that show at startup, such as a malformed route pattern.
2. **A handler is a function, registered in code.**
   `Fn(&Request) -> Result<Response, HttpError>`, as a closure or a function name.
   There are no attribute macros, no extractors as parameters, and no scanning: what runs is what `app.get(...)` and its neighbours registered.
3. **No reflection and no derive for data.**
   A type becomes JSON by a `ToJson` it writes, is read from JSON by a `FromJson` it writes, and is read from a row by a function it writes.
   For a struct whose fields are its JSON's, `json_fields!` writes the first two from a list of the fields and their keys.
   There is no serde, and Rattle has no procedural macros to add one.
4. **No DI container and no global state.**
   `main` builds the object graph by calling constructors, and `with(&state, handler)` hands a handler what it needs (a repository, a `Logger`, a tuple of both) as its first argument.
5. **A handler blocks its worker, unless it is registered as `async`.**
   A plain handler is ordinary blocking code that runs on one of the server's worker threads until it returns, and it is what to write by default.
   One that waits for another service over a socket, or for a time, can be an `async fn` under `app.get_async`, which holds no worker while it waits ([references/web.md](references/web.md#an-async-handler)).
   The HTTP client has calls for both, `send` and `send_async`; a `Database` blocks in both, and every driver has an `AsyncDatabase` beside it ([references/database.md](references/database.md#in-an-async-handler)).
6. **The web tier and the database tier are separate crates.**
   `keratine` (the crate of `keratine-core`) knows no database, and `keratine_db` knows no HTTP.
   The application joins them: a `DbError` returned with `?` from a handler becomes a 500.
7. **C is the exception.**
   Only `keratine-sqlite` links C, and a program that uses it gets a verdict that assumes SQLite's functions.
   The MySQL, PostgreSQL and libSQL drivers, TLS and the crypto under it are all Rattle.

## First-run setup

Rattle runs on x86-64 Linux with AVX2 only (WSL2 on Windows, a Linux virtual machine on macOS).
It has no releases and no package registry of its own (RattleRack, a community's, has `kera-multipart` alone, which a program with Keratine must not take from there too): the compiler is built from a checkout (`cd rattle/rattle && ./bootstrap.sh`, several hours), and a program is a Bazel module that takes Keratine as another Bazel module.
Check for `rattle/rattle/build/rattle` before starting a bootstrap, and ask the user where their Rattle checkout is rather than cloning another.

**Start a new project from a copy** of `starter/web` in Keratine's checkout, or of `starter/sqlite` for SQLite, and fill in `KERATINE_COMMIT` and `RATTLE` at the top of its `MODULE.bazel` ([references/setup.md](references/setup.md)).
What follows is the least that a project has, for reading one that exists.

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
# or, for a checkout on this machine:
# local_path_override(module_name = "keratine", path = "/path/to/keratine")
```

`.bazelrc` says where Rattle's checkout is, since only the root module may, and `.bazelversion` is a copy of Keratine's:

```
common --override_module=rattle=/path/to/rattle/rattle
```

`BUILD.bazel` lists each crate the program uses by its label, with `@rattle//library/std` always among them:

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

The crate root is `src/main.rs`, and `bazel run //:app` builds the program, proves it and serves.
The first build proves Rattle's standard library and takes about a quarter of an hour on 8 cores; later builds reuse it.

The labels for the database, the test client, the HTTP client and tracing, and the three extra steps for SQLite, are in [references/setup.md](references/setup.md).
Read it before adding `keratine-sqlite`: without `cc_deps`, `axioms` and the `rules_rust` block in the root module, the build fails.

## Hello, world

```rust
use keratine::{App, Request, Response};

fn main() {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    app.start(8080).unwrap().join();
}
```

`start` returns a `Server` once the port is bound, and `join` waits for it, which for most programs is forever.
`unwrap()` is right here and only here: a port that cannot be bound is a failure at startup.

A program that runs in a container, under Kubernetes or under systemd stops on SIGTERM instead of `join`ing:

```rust
use keratine::{App, Request, Response, Shutdown};

fn main() {
    let shutdown = Shutdown::subscribe().unwrap();   // first in main, before anything starts a thread
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    let server = app.start(8080).unwrap();
    let stopped = server.stop_on(shutdown);          // waits for SIGTERM or SIGINT, then stops within stop_timeout
    let _ = writeln!(std::io::stderr(), "stopped in {} ms", stopped.took.as_millis());   // eprintln! panics on a full disk
    // flush the traces and metrics (`otel.flush(timeout)`), then every appender, the collector's too (`root.flush(timeout)`), then return: the program exits 0
}
```

`Shutdown::subscribe` fails once any thread has started, such as `Otel::start`'s or a database pool's, so it is the first line of `main`.
Without it, `docker stop` waits its 10 seconds and kills the program, as Cloud Run and Kubernetes do after their grace period, cutting every request in flight; [references/web.md](references/web.md#stopping) has what `stop_on` does.

## The core API at a glance

```rust
use keratine::{guarded, with, App, Cookie, HandlerResult, HttpError, Json, Request, Response, ServerConfig, Status};

let mut app = App::new();

// A path parameter as an integer: a value that is not one answers 404.
fn find(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    match todos.find(id)? {                    // a DbError becomes a 500 with `?`
        Some(todo) => Ok(Response::json(&todo)),        // through the type's own ToJson
        None => Err(HttpError::not_found(&format!("no todo {}", id))),
    }
}
app.get("/todos/{id}", with(&todos, find));    // `with` hands a handler its state, so no route clones it by hand

// A JSON body read through the type's own FromJson: a body that does not fit answers 400.
// A closure under `with` writes the types of all its parameters.
app.post("/todos", with(&todos, |todos: &TodoRepository, req: &Request| {
    let input: TodoInput = req.body_as()?;
    let todo = todos.add(&input.title)?;
    Ok(Response::json(&todo).with_status(Status::CREATED).with_header("Location", &format!("/todos/{}", todo.id)))
}));

// Query and form parameters: Option for one that may be missing, a 400 for one that must be there.
app.get("/search", |req: &Request| {
    let q = req.require_param("q")?;                   // 400 "missing parameter 'q'"
    let page = req.param_i64("page")?.unwrap_or(1);    // None if missing, 400 if not a number
    let done: Option<bool> = req.param_as("done")?;    // any FromStr type: None if missing, 400 if it doesn't parse
    Ok(Response::json_value(&Json::object().with("q", q).with("page", page).with("done", done)))
});

// Routes under a prefix: the closure gets a Routes, which adds routes and filters and sets nothing else.
app.path("/api", |api| {
    api.get("/", |_: &Request| Ok(Response::text("root")));       // GET /api
    api.get("/files/*", |req: &Request| Ok(Response::text(req.path_param("*")?)));   // the rest of the path
});

// Filters: a `before` goes on with Ok(None), answers in place of the handler with Ok(Some(response)), or fails with
// `?` as a handler does, and an `after` sees every response. A `before_body` is a `before` that needs the head alone.
// In a group they are for the paths under its prefix, and on `app` for every request.
app.path("/admin", |admin| {
    admin.before_body(|req: &Request| match req.cookie("session") {     // /admin, /admin/ and everything below
        Some(_) => Ok(None),
        None => Ok(Some(Response::redirect("/login"))),
    });
    admin.get("/", |_: &Request| Ok(Response::text("dashboard")));
});
app.after(|_: &Request, response: Response| response.with_header("X-Content-Type-Options", "nosniff"));

// A handler that needs what a check found: fn current_user(users: &Users, req: &Request) -> Result<User, HttpError>.
app.get("/me", guarded(with(&users, current_user), |_: &Request, user: User| Ok(Response::json(&user))));
// Its state too: fn rename(todos: &TodoRepository, req: &Request, user: User) -> HandlerResult.
app.post("/todos/{id}/title", guarded(with(&users, current_user), with(&todos, rename)));

// One shape for every error response, in place of the default.
app.on_error(|_: &Request, error: &HttpError| {
    let shown = if error.status().is_server_error() { error.status().reason() } else { error.message() };
    Response::json_value(&Json::object().with("error", shown)).with_status(error.status())
});

app.config(ServerConfig { workers: 8, ..ServerConfig::default() });
app.log_requests();
app.start(8080)?.join();
```

The crate of `keratine-core` is `keratine`: `App`, `Routes`, `Request`, `Response`, `HttpError`, `Status`, `Method`, `Headers`, `Cookie`, `SameSite`, `Server`, `ServerConfig`, `Listen`, `Shutdown`, `Stopped`, `HandlerResult`, `BeforeResult`, `guarded`, `with`, `Upload`, `BodySink`, `Taken`, `RequestObserver`, and `Json`, `ToJson`, `FromJson`, `JsonError` and `json_fields!` passed on from `kera_json`, and `Part`, `Form`, `FormPiece`, `FileHead` and `FormReader` from `kera_multipart`.
[references/web.md](references/web.md) has every method.

A struct's JSON is a list of its fields and their keys:

```rust
use keratine::json_fields;

json_fields!(Todo { id: "id", title: "title", created_at: "createdAt" });      // ToJson and FromJson
json_fields!(ToJson for Summary { count: "count" });                           // out alone
json_fields!(FromJson for TodoInput { title: "title", done: "done" });         // in alone
```

A field that the list forgets doesn't compile.
An `Option` field may be missing or null, and goes out as `null`; any other field that is missing is an error, as is a body that isn't an object.

A type that does more, such as a check, a default or an enum, writes the impl itself:

```rust
use keratine::{FromJson, Json, JsonError, ToJson};

impl ToJson for Priority {                                      // an enum, as a string
    fn to_json(&self) -> Json {
        Json::from(match self { Priority::Low => "low", Priority::High => "high" })
    }
}

impl FromJson for Booking {
    fn from_json(json: &Json) -> Result<Booking, JsonError> {
        let seats: u32 = json.opt_field_as("seats")?.unwrap_or(1);      // a default
        if seats > 8 {
            return Err(JsonError::new("at most 8 seats"));              // a check: 400 with this message
        }
        Ok(Booking { name: json.str_field("name")?, seats })
    }
}
```

`Vec<T>` and `Option<T>` are `ToJson` and `FromJson` when `T` is, so `Response::json(&todos)` writes an array.
The readers are `str_field`, `i64_field`, `f64_field`, `bool_field` for a field that must be there, and `opt_str_field`, `opt_i64_field`, `opt_f64_field`, `opt_bool_field` for one that may be missing or null.
`field_as::<T>(key)` and `opt_field_as::<T>(key)` read a field of any `FromJson` type, such as a nested object, a list or a `u32`.
An error has the path to it, so `body_as::<Vec<TodoInput>>()` answers 400 with `field '[2].title' is not a string`.
The keratine-foundation skill has the rest of `kera_json`.

## Contracts that hold everywhere

- Write the parameter's type on a handler or filter closure, `|req: &Request|`, as every example does.
- `HttpError` converts from any `std::error::Error` with `?`, as a 500. `DbError`, `JsonError`, `keratine_client::ClientError` and `std::io::Error` are such errors. A `String` and a `&str` are not, and `?` doesn't take an error whose type borrows or has a parameter, as `SendError<T>` has: write `.map_err(HttpError::internal)?`.
- `HttpError::with_header` puts a field on the error's response, `on_error`'s page too, as a 401's `WWW-Authenticate` or a 429's `Retry-After`, and `with_code` names the failure for the client.
- A 4xx's message is sent to the client, so it says what was wrong with the request. A 5xx's message goes to the log (`keratine.app`), and the client sees only the reason phrase, `Internal Server Error`.
- The default error body is `{"status":404,"error":"..."}` for a client whose `Accept` contains `application/json`, and plain text otherwise, with `"code"` in the JSON if the error has one. `on_error` replaces both.
- `Json::parse(text)?` in a handler is a 500, since a `JsonError` is an error like any other. For a request's body use `req.body_json()?` or `req.body_as::<T>()?`, which answer 400.
- `path_param_i64` and `path_param_as::<T>` answer 404 for a value that does not parse (it names no resource), and `param_i64`, `param_as::<T>` and `require_param_as::<T>` answer 400. `path_param` for a name the route's pattern lacks is a bug, so it answers 500.
- `query_param`, `form_param`, `param` and `cookie` return `Option<String>`, owned. `param` reads the query string first and then a form body.
- A pattern's segment is a literal, `{name}`, or a final `*`, the pattern starts with `/`, and no name comes twice. Anything else panics at registration, which is startup. The rest of a `*` route is `req.path_param("*")`.
- The most specific route wins, segment by segment: a literal beats `{name}`, which beats `*`. Order never matters: a second route with the same method and shape, as `/todos/{name}` after `/todos/{id}`, panics at registration.
- A trailing slash is another path: `/todos/` does not match a route registered as `/todos`. Inside `app.path("/todos", ...)`, the pattern `"/"` is the prefix itself, `/todos`. A slash that ends a prefix is dropped, so `app.path("/todos/", ...)` is the same, and `app.path("/", ...)` adds nothing.
- `/admin/*` needs at least one segment after `/admin`, so a route that must answer `/admin` too is registered for both. A group's filter covers both by itself.
- HEAD is answered by the GET route, unless the path has a HEAD route. A path that matches under other methods answers 405 with `Allow`, and OPTIONS on it answers 204 with `Allow`.
- `before` filters run before routing, so they guard paths with no route too. A `before` or an `after` of a group is for the group's prefix and every path under it, by segment (`/admin` covers `/admin/x` and not `/administrators`) and however the path is percent-encoded, also for routes that were registered outside the group. There is no `before_path`: a filter for some paths goes in a group.
- `app`'s `before` filters run first, then an outer group's, then an inner one's; `after` filters run the other way round, `app`'s last. Within one prefix, both run in the order they were registered.
- A check that needs nothing of the body, as a login check, goes in `before_body`, on `app` or in a group: a client that waits with `Expect: 100-continue` is refused before it sends its body. It finds `req.body()` empty always, and all such filters run before every `before`. One that reads the body, as a signature's check, goes in `before`.
- A `before` or `before_body` filter returns `Result<Option<Response>, HttpError>`, and its error is answered, logged and observed as a handler's is: through `on_error` if there is one, and a 5xx with its message in the log alone.
- A filter can't hand a handler anything. `guarded(guard, handler)` does: the guard's value is the handler's second argument, its error answers as the handler's own does, and the handler can't be registered without it. Two guards are one closure that returns a tuple; [references/web.md](references/web.md#filters) shows both.
- `app.after` sees every response that `App::handle` makes: a handler's, a `before` filter's, an error page's. It has to return a response.
- `Response` is a value: each `with_` method returns the changed response, so a call whose result is dropped changes nothing.
- `with_header` replaces a field of that name and `add_header` keeps it, as two `Set-Cookie` lines need; `with_cookie` adds.
- The server writes `Content-Length`, `Date` and `Connection` itself and drops a handler's. A header whose name is not a token, or whose line holds a CR, an LF or a NUL, is left out, so a value from input cannot add a header, and its name is logged at `WARN` to `keratine.app`.
- A `Cookie` starts as `Path=/; HttpOnly; SameSite=Lax`. `Cookie::new(name, value)`, `path` and `domain` check their text and return a `Result`, so a handler writes `.with_cookie(&Cookie::new("session", &token)?.max_age(3600))`. `expire_cookie(name)` returns a `Result` too, and tells the client to drop the cookie with `Path=/` and no domain. A name that starts with `__Host-` or `__Secure-` gets `Secure` by itself in both, and with `__Host-`, `domain` and any `path` but `/` fail.
- A request's body is read whole before the handler runs, up to `ServerConfig::max_body_bytes` (10 MiB by default, 413 beyond), but on a route of `app.upload(method, path, max_bytes, handler)`, whose handler sees the head and returns an `Upload`, `Upload::fold(state, |state, piece| Ok(()), |state| Ok(response))`, that takes the body as it comes; see references/web.md, "A body taken as it comes". A response's body is in memory, or made as it is sent: `Response::stream(content_type, closure)` for an export, and `Response::from_source(content_type, receiver)` with `body_channel` for what other threads push; see references/web.md, "A body made as it is sent".
- Server-sent events are `let (sender, response) = event_stream();`: the handler keeps the `EventSender` where other threads find it and returns the response. `sender.send(&Event::new(data).with_id(7)?)` never waits, and after an error the program drops the sender; `req.last_event_id()` is where a browser that comes back left off. See references/web.md, "Server-sent events".
- The server speaks HTTP/1.1, and HTTPS with `@keratine//keratine-tls:keratine_tls`: `app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", Tls::from_pem_files("fullchain.pem", "privkey.pem")?)])`, with a P-256 certificate. The TLS port offers HTTP/2 by ALPN by default (`Tls::http2(false)` turns it off); in cleartext, HTTP/2 with prior knowledge is off by default (`ServerConfig { http2: true, .. }` for a proxy or a gRPC client in front). Certificate reloading, several certificates, and ACME belong to a proxy in front. Compression does too, or, where nothing in front compresses (Cloud Run, a server facing its clients), `app.after(keratine_gzip::filter)` from `@keratine//keratine-gzip:keratine_gzip`.
- A form with a file (`multipart/form-data`) is `req.multipart()? -> Vec<Part>`, a 400 for a body that isn't one. A part with `filename()` is a file and `content()` its bytes, in memory with the rest of the body, so a form whose files may be larger than memory goes to an `app.upload` route whose handler returns `Upload::form(req, state, |state, found| Ok(()), |state| Ok(response))`, which is given each `FormPiece` as it comes; see references/web.md, "A form taken as it comes"; `form_param` and `param` find the texts and never a file. The file name is the client's text: never use it as a path.
- Core has no sessions or WebSocket. Each is application code over `Request` and `Response`, or a proxy's job; do not invent a method for one.
- CORS is `keratine_cors::Cors`, in a crate of its own: `Cors::origins(&["https://app.example.com"]).methods(&[Method::Put]).headers(&["Content-Type"]).add_to(&mut app)`; see references/web.md, "CORS".
- Static files are built into the program by `embedded_files` (`@keratine//kera-embed:embed.bzl`) and served by `keratine_static::StaticFiles`, not read with `std::fs`, which finds nothing under `bazel run`; see references/web.md, "Static files".
- Statuses are `Status` constants (`Status::CREATED`), or `Status(418)` for one without a constant.
- Register everything before `start`: it takes the `App` by value, and nothing changes after.
- A handler has to be `Send + Sync + 'static`, so it owns what it uses. `with(&todos, find)` gives it a clone of the `Database` or the repository, made at registration, as its first argument, `&TodoRepository`. Two pieces of state are a tuple, `with(&(todos.clone(), log.clone()), add)`, and `guarded(guard, with(&todos, rename))` hands a handler its state, the request and the guard's value, in that order. There is no state on `App`.

## A database

A program names the drivers it links, and a URL from its configuration picks one, as a JDBC URL does:

```rust
use keratine_db::{named_params, params, Database, DbError, Drivers, PoolConfig, Row};
use keratine_mysql::MySqlDriver;
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;

let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver);
// sqlite:todo.db, sqlite::memory:, mysql://user:password@host:3306/db, postgres://user:password@host:5432/db,
// and libsql://host?authToken=… for a libSQL server once LibsqlDriver is added
let db: Database = drivers.open(&url, PoolConfig::default())?;

let changed = db.execute("UPDATE todo SET done = ? WHERE id = ?", params![true, 3])?;        // rows changed
let id = db.insert("INSERT INTO todo (title) VALUES (:title)", named_params! { title: title }, "id")?;   // the generated key
let titles: Vec<String> = db.query_map("SELECT title FROM todo ORDER BY id", params![], |row| row.get("title"))?;
let one: Option<Row> = db.query_one("SELECT id, title FROM todo WHERE id = ?", params![id])?;

db.transaction(|tx| {
    tx.execute("UPDATE account SET balance = balance - ? WHERE id = ?", params![amount, from])?;
    tx.execute("UPDATE account SET balance = balance + ? WHERE id = ?", params![amount, to])?;
    Ok::<(), DbError>(())                      // COMMIT on Ok, ROLLBACK on Err
})?;
```

- `Database` is the pool and is shared by cloning, as a `JdbcTemplate` is passed around.
- Set `read_timeout=SECONDS` in a MySQL or PostgreSQL URL, as `?read_timeout=30`: without it, a database that goes silent holds a worker for ever.
- Placeholders are `?` on every database with `params![...]`, or `:name` with `named_params! { ... }`; never both in one statement.
- Inside `transaction`, run statements on `tx`. One run on `db` from inside takes another connection and is outside the transaction.
- A row is read by column name with `row.get::<T>("name")?`, strictly: an integer column does not become a `String`, and a NULL becomes only an `Option`.
- Values are `Null`, `Int`, `Float`, `Text` and `Blob`. A boolean is 1 or 0 and reads as `bool`; NUMERIC and dates come back as text.

[references/database.md](references/database.md) has URLs and their options, TLS, named parameters and `IN` lists, savepoints, isolation levels, retries, streaming results, batches, and errors.

## Testing

`keratine_test::TestClient` calls an `App` without opening a socket, and keeps cookies between calls:

```rust
use keratine::Json;
use keratine_test::TestClient;

#[test]
fn creates_a_todo() {
    let app = routes::build(repository());     // the same function that main calls
    let mut client = TestClient::new(&app);
    let created = client.post_json("/api/todos", &Json::object().with("title", "write tests"));
    created.assert_status(201).assert_header("Location", "/api/todos/1");
    assert_eq!(created.json().str_field("title").unwrap(), "write tests");
    client.get("/api/todos/abc").assert_status(404);
}
```

Build the app in a function that takes its dependencies, so a test builds the same routes over `SqliteOptions::memory().pool(1)`.
Each test runs in its own process, so a panic fails that test alone, and `unwrap()` is fine in tests.
[references/testing.md](references/testing.md) has the client's methods and the `BUILD.bazel` that a test needs.

## Verify a change before calling it done

```sh
bazel build //:app            # compiles and proves
bazel test //...              # runs the tests, each in its own process
bazel run //:app              # serves; then curl it
```

A build that passes has been proved memory safe, which says nothing about whether a route answers what it should, so cover a new route with a `TestClient` test.
Before finishing, look over the paths that input can reach for `unwrap()`, `expect()`, `[index]` and unchecked arithmetic: each is a way for one request to abort the server.
Rattle's Rust dialect differs from Rust in places that matter; [references/setup.md](references/setup.md) lists the habits that break.

## When something fails

| Symptom | Cause |
|---|---|
| `bazel` cannot find the module `rattle` | `.bazelrc` in the root module lacks `common --override_module=rattle=/path/to/rattle/rattle`. Only the root module may point at Rattle |
| A crate of Keratine is not found by `use` | Its label is missing from `deps`. The crate of `keratine-core` is `keratine`, and the others are their directory's name with underscores |
| The link fails, or analysis says the program adds foreign code, once `keratine-sqlite` is a dependency | The binary needs `cc_deps = ["@keratine//keratine-sqlite:sqlite_shim"]` and `axioms = ["keratine_sqlite"]`, and the root module the `rules_rust` block. See [references/setup.md](references/setup.md) |
| A `rattle_test` over a binary that links SQLite fails analysis naming `axioms` | The test's harness is a crate of its own: `axioms = ["keratine_sqlite", "<the binary's crate>"]`, with the same `cc_deps` |
| `?` does not compile on a `Result<_, String>` in a handler | A `String` is not a `std::error::Error`. `.map_err(HttpError::internal)?` |
| ``no proof can be generated yet for `Any` ``, or `a lifetime may not live long enough`, at a `?` in a handler | The error's type has a parameter, as `SendError<T>` has, or borrows, as `lock()`'s does. `.map_err(HttpError::internal)?`, or `.lock().unwrap()` |
| The server process dies with `SIGILL` under a request | A panic: an `unwrap()`, a failed `assert!`, an overflow or a bad index in the dialect. Return a `Result` instead |
| A panic at startup naming a path pattern | The pattern does not start with `/`, has `*` before its end, a `{name}` that does not fill its segment, or one name twice; or two routes of one method match the same paths, and the message names both |
| A 404 for `/todos/` | A trailing slash is another path. Register it too, or redirect |
| `config`, `logger`, `on_error` or `before_path` is not found on what `app.path` gives | A group is a `Routes`, which adds routes and filters alone. Set the application on `app`, and give a filter for some paths a group of its own with `path` |
| A 500 where a 400 was meant | An error passed on with `?` is a 500. Return `HttpError::bad_request(...)` or another 4xx for what the client got wrong |
| A 400 or 404 body is text where JSON was expected | The default page writes JSON only for `Accept: application/json`. Register `on_error` |
| A header set by a handler is missing | `Content-Length`, `Date`, `Connection` and `Transfer-Encoding` are the server's, and a header with a CR, LF or NUL is dropped, with a `WARN` in `keratine.app` that names it. Percent-encode what input puts into a `Location` |
| A statement inside `transaction` is not rolled back | It ran on the `Database` and not on `tx` |
| `DbError` of kind `Usage` naming a parameter | A `:name` in the SQL has no value, a `list` is empty, or the SQL mixes `?` and `:name` |
| A request waits and then fails with a pool timeout | Every connection is in use for `acquire_timeout` (30 seconds). A transaction that calls the `Database` on a pool of one waits for itself |
| `https` requests fail with `NoTrustAnchors` | `Client::new()` is for `http` alone. Use `Client::with_system_anchors()?` |
| `cannot resolve HOST: failed to lookup address information: no name server answered` on Cloud Run, though the name resolves elsewhere | Cloud Run's first generation runs the container under gVisor, where Rattle's resolver gets no answer. Deploy with `--execution-environment gen2`. See [references/setup.md](references/setup.md) |

## Where to look next

| Task | Read |
|---|---|
| Starting from a copy of `starter/`, labels for every crate, SQLite's extra steps, running and shipping the binary, Rust habits that break in Rattle | [references/setup.md](references/setup.md) |
| Routing, `Request`, `Response`, errors, filters, cookies, the server's limits and timeouts, observers, gzip with `keratine_gzip`, CORS with `keratine_cors`, static files with `keratine_static` | [references/web.md](references/web.md) |
| Drivers and URLs, parameters, rows, transactions, large results, batches, pools, errors, locks, migrations with `keratine_migrate` | [references/database.md](references/database.md) |
| `TestClient`, a handler alone, a database in tests, the test's `BUILD.bazel` | [references/testing.md](references/testing.md) |
| Calling another service: `keratine_client` over HTTP and HTTPS | [references/client.md](references/client.md) |
| Tracing with `keratine_otel`, logging through `kera_log`, pages from `kera_template` | [references/observability-and-pages.md](references/observability-and-pages.md) |
| JSON, logging, templates, hashes, ciphers and TLS in full | the keratine-foundation skill, from the plugin of the same name in this marketplace |

The worked example is <https://github.com/benelog/keratine/tree/main/example-todo>: a JSON API and one page, on SQLite, MySQL or PostgreSQL by a URL.
For why a piece is built as it is, `notes/decisions.md` in the repository lists the files under `notes/decisions/`.
