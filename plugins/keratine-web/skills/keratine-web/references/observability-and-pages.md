# Tracing, logging and pages

How a Keratine application wires in three crates that are not part of `keratine` itself: `keratine_otel` for OpenTelemetry, `kera_log` for logging and `kera_template` for HTML pages.
This file has the wiring; the keratine-foundation skill has `kera_log`, `kera_template` and `kera_otlp` in full.

Nothing here is instrumented or configured behind the application's back.
A JVM gets traces from an agent that rewrites classes as they load; a Rattle program is compiled and proved ahead of time, so it is traced and logged only where `main` hands something a tracer or a logger.

## Logging

A logger is a value that `main` builds and passes on, as it does a `Database`.
There is no global logger and no `log::info!` that finds one.

```rust
use std::time::Duration;

use kera_log::{error, Async, Console, Logger, Pattern, RollingFile};

fn build_logger() -> Result<Logger, String> {
    let levels = std::env::var("APP_LOG").unwrap_or_else(|_| "info".to_string());   // the application picks the variable
    Ok(Logger::builder()
        .spec(&levels)?                                            // "info,app.repository=debug,keratine=warn"
        .appender(Async::new(Console::new()))                      // %msg%n on standard error, from a thread of its own
        .appender(Async::new(
            RollingFile::new("logs/app.log")                       // rolls to logs/app.2026-12-20.0.log, .1.log, ...
                .daily()                                           // at the change of day, in UTC
                .max_size(10 << 20)                                // and at 10 MiB
                .keep(30)                                          // deleting the oldest archives past 30
                .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} - %msg%n")?),
        ))
        .build())
}

fn main() {
    let root = match build_logger() {
        Ok(root) => root,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "cannot log: {}", message);   // eprintln! panics on a full disk
            std::process::exit(2);
        }
    };
    let log = root.named("app");
    let mut app = routes::build(repository, root.named("app.routes"));
    app.logger(root.clone());                // Keratine's own messages, under keratine.*
    app.log_requests();                      // one INFO line a request, to keratine.requests
    match app.start(8080) {
        Ok(server) => server.join(),         // it has logged `keratine: listening on http://0.0.0.0:8080`
        Err(cause) => {
            error!(log, "cannot start: {}", cause);  // cannot listen on 0.0.0.0:8080: Address already in use (os error 98)
            root.flush(Duration::from_secs(1));  // Async's queue, before exit runs no destructor
            std::process::exit(1);
        }
    }
}
```

- The logger is the first argument of every macro: `info!(log, "added {}", id)`. A record whose level is off formats nothing.
- `root.named("app.repository")` makes a logger of that name; names are absolute, and a logger is cheap to clone into a closure.
- Keratine's own loggers are `keratine.app` (a 5xx's message, at `ERROR`, and the name of a response's header that can't be sent, at `WARN`), `keratine.requests` (each request, with `log_requests`) and `keratine.server` (the startup lines `keratine: 32 workers in 8 shards`, `keratine: request bodies held to 8141677568 bytes (7764 MiB) at once` and, for each listener, `keratine: listening on http://0.0.0.0:8080` at `INFO`, a signal and the stop that follows it, and an `accept` or `epoll` failure). `keratine=warn` in the spec quiets all three, the startup lines included.
- Without `App::logger`, those messages go to standard error at `INFO` as plain lines.
- Levels are fixed when the logger is built. `.spec(...)` and `Pattern::parse(...)` return `Result<_, String>`, so a typo shows at startup.
- A failing appender, such as a file on a full disk, never panics: it says so once on standard error and drops records until it works again.
- `Async::new(appender)` writes from a thread of its own, so a request's line costs its worker a copy into a queue of 8,192; a full queue drops lines below `WARN` and counts them, and warnings wait. `root.flush(timeout)` writes what is queued, so call it before the program exits. The keratine-foundation skill has `WhenFull` and the rest.

A handler gets its logger as it gets a repository, from `with`.
`with` hands over one value, so a handler that needs both takes a tuple, and its parameter's pattern names the two:

```rust
use kera_log::{info, Logger};
use keratine::{with, App, HandlerResult, Request, Response, Status};

fn add((todos, log): &(TodoRepository, Logger), req: &Request) -> HandlerResult {
    let input: TodoInput = req.body_as()?;
    let todo = todos.add(&input.title)?;
    info!(log, "added todo {}", todo.id);
    Ok(Response::json(&todo).with_status(Status::CREATED))
}

pub fn build(todos: TodoRepository, log: Logger) -> App {
    let mut app = App::new();
    let state = (todos, log);                // each route below clones it once, as it is registered
    app.post("/todos", with(&state, add));
    app
}
```

From three on, a struct of the application's own that derives `Clone` reads better: `fn add(state: &State, req: &Request)`, with `state.todos` and `state.log`.

Do not log a 5xx by hand before returning it: Keratine logs the error's message with the method and the path.

## Tracing

One `Otel` value observes both tiers.
`App::observe` gives it every request, and `Database::observed` every statement, and each statement that a request runs becomes a span under that request's span, in the same trace.

```rust
use keratine_otel::Otel;

// OTEL_EXPORTER_OTLP_ENDPOINT says where to send; without it from_env is Ok(None), and nothing is traced.
let otel: Option<Otel> = Otel::from_env("todo")?;          // Result<_, String>; "todo" is the service's name

let mut db = drivers.open(&url, PoolConfig::default())?;
if let Some(otel) = &otel {
    db = db.observed(otel.clone());
}
let mut app = routes::build(TodoRepository::new(db));
if let Some(otel) = &otel {
    app.observe(otel.clone());
}
```

`deps` needs `@keratine//keratine-otel:keratine_otel`, and `@keratine//kera-otlp:kera_otlp` when the code names `Endpoint` or `OtelConfig`'s parts.

- **Spans.** A request is a server span named after its route's pattern, such as `GET /api/todos/{id}`, and a statement is a client span with its SQL in `db.query.text`. The SQL carries its `?` or `:name` placeholders, and the parameters never leave the process.
- **Metrics.** Every 5 seconds: the durations of requests and statements as histograms, and how many connections each observed pool has used, idle and waited for, so a full pool shows.
- **Logs.** An `Otel` is also a `kera_log` appender and context, so records go to `/v1/logs` with the trace and span of the request they were made in, and a file's pattern can print the trace id:

  ```rust
  let mut builder = Logger::builder()
      .spec(&levels)?
      .appender(Console::new())
      .appender(RollingFile::new("logs/app.log").daily().pattern(Pattern::parse("%d %-5level %logger{36} %X{trace_id} - %msg%n")?));
  if let Some(otel) = &otel {
      builder = builder.appender(otel.clone()).context(otel.clone());
  }
  let root = builder.build();
  ```

  So tracing starts before the logger is built.
- **Joining traces.** A request with a `traceparent` header joins its caller's trace. `Otel::traceparent()` gives the header for a call that the handler makes to another service, and is `None` outside a request.
- **The environment.** `from_env` reads OpenTelemetry's own variables: `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `..._METRICS_ENDPOINT`, `..._LOGS_ENDPOINT`), `OTEL_SERVICE_NAME`, `OTEL_SDK_DISABLED=true`, `OTEL_METRICS_EXPORTER=none`, `OTEL_LOGS_EXPORTER=none`, `OTEL_METRIC_EXPORT_INTERVAL`, `OTEL_EXPORTER_OTLP_CERTIFICATE` for the PEM file to trust at an `https://` endpoint, which the next batch reads again once it has changed, and `OTEL_EXPORTER_OTLP_HEADERS` (or `..._TRACES_HEADERS`, `..._METRICS_HEADERS`, `..._LOGS_HEADERS`) for headers such as `Authorization=Basic%20<base64 of user:password>`.
- **A URL from the program's own configuration** takes the place of the environment:

  ```rust
  use kera_otlp::Endpoint;
  use keratine_otel::{Otel, OtelConfig};

  let otel = Otel::start(OtelConfig::new("todo", Endpoint::base("http://localhost:4318")?));
  ```

  Write the port: a URL without one means 80 or 443, not 4318.
- **A collector that asks for credentials**, such as OpenObserve, gets headers: `OtelConfig::headers` goes to every endpoint, and `traces_headers`, `metrics_headers` and `logs_headers` to one, in place of a header of the same name.

  ```rust
  use kera_otlp::Headers;                                   // not keratine::Headers, which is a request's

  let mut config = OtelConfig::new("todo", Endpoint::base("http://localhost:5080/api/default")?);
  config.headers = Headers::new().basic_auth(&user, &password)?;   // Authorization: Basic ...
  let otel = Otel::start(config);
  ```
- **The protocol is OTLP/HTTP in JSON.** A collector that takes only gRPC or protobuf needs its HTTP receiver turned on.
- **Exporting never blocks a request.** Spans leave on a thread of their own in batches, and are dropped and counted past 4,096 waiting. A collector that is down is said once on standard error.
- **A program that ends** calls `otel.flush(Duration::from_secs(5))` first, and so does a server once `stop_on` has returned (see [web.md](web.md#stopping)); there `Duration::from_secs(1)` keeps it within Cloud Run's 10 s, since `flush` waits up to its timeout for the traces and again for the log records. `root.flush(timeout)`, which comes after it, sends the log records that the `Otel` appender holds as well, so a program that forgets `otel.flush` loses its last spans and metrics but no record.
- **Sampling follows the caller.** A request whose `traceparent` says unsampled sends nothing, and every other request is traced. There is no ratio sampler.

To see the traces on a developer's machine, [Spider Sense](https://spider-sense.benelog.net) standalone is a collector and a UI in one jar:

```sh
java -jar spider-sense.jar                                         # UI and OTLP/HTTP on http://localhost:4000
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4000 bazel run //:app
```

It names an N+1 (one statement run many times in a request) and a pool that is exhausted.

Any viewer that takes OTLP/HTTP in JSON works too:

```sh
otel-desktop-viewer                                                # go install github.com/CtrlSpice/otel-desktop-viewer@latest; UI on :8000
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318 bazel run //:app

# OpenObserve, which asks for a user and a password
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:5080/api/default \
OTEL_EXPORTER_OTLP_HEADERS="Authorization=Basic%20$(printf '%s' 'me@example.com:Secret123!' | base64 -w0)" bazel run //:app
```

Jaeger's all-in-one takes traces alone and answers 404 to metrics and logs; set `OTEL_METRICS_EXPORTER=none` and `OTEL_LOGS_EXPORTER=none` for it.

The observer rule that makes this work: Keratine serves a request on one thread from its first byte to its last, and `Otel` keeps the request's span in a thread-local.
A handler that hands work to a thread of its own runs its statements outside the request's span.

## Pages from templates

A template is a file under `templates/` with typed parameters, which the build turns into a Rust function, so a misspelt field is a compile error.

`templates/index.html`:

```html
@import crate::todo::Todo
@param todos: &[Todo]

<ul>
  @for(todo in todos)
  <li@if(todo.done) class="done"@endif>${todo.title}</li>
  @endfor
</ul>
```

`BUILD.bazel`: the binary is built from a copy of `src/` that has the generated module beside it, so `srcs` and `root` both change.

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary")
load("@keratine//kera-template:templates.bzl", "template_sources")

template_sources(name = "app_src", templates = glob(["templates/*.html"]))

rattle_binary(
    name = "app",
    srcs = [":app_src"],
    root = "app_src/main.rs",
    deps = [
        "@keratine//kera-template:kera_template",
        "@keratine//keratine-core:keratine",
        "@rattle//library/std",
    ],
)
```

`src/main.rs` declares `mod templates;`, and a handler calls the function named after the file:

```rust
app.get("/", with(&todos, |todos: &TodoRepository, _: &Request| Ok(Response::html(templates::index(&todos.list()?)))));
```

- `templates::index(...)` returns `kera_template::Html`, with every `${...}` value escaped, and `Response::html` takes it as it is.
- The directives are `@import`, `@param`, `${expr}`, `@if(...)`, `@elseif(...)`, `@else`, `@endif`, `@for(x in xs)`, `@endfor`, `@raw` and `@endraw`. There is no include, layout or `@let`: a template calls another as `${crate::templates::header(title)}`.
- JavaScript's own `${...}` goes between `@raw` and `@endraw`.
- Escaping is safe in an element's text and in a quoted attribute. Keep values out of `<script>`, `<style>` and unquoted attributes.
- Never write `src/templates.rs` by hand; the build writes it under `bazel-bin`.
- A `.txt` template returns a `String` with nothing escaped, for mail and other text.

An error page from a template is the `on_error` hook in [web.md](web.md#errors) calling a template.
The keratine-foundation skill's `references/template.md` has the whole syntax and the compiler's error messages.
