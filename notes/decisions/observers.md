# Decisions: observers and OpenTelemetry

One part of the decisions; `notes/decisions.md` lists the others.

## Observers, and OpenTelemetry in a crate of its own

A developer who writes a handler wants to see what it did: how long each request took, which SQL it ran, and how often, so that an N+1 is found before it ships.
OpenTelemetry is the common form for that, and a viewer such as Spider Sense, a collector and UI in one jar, already reads it.

A JVM gets traces from an agent that rewrites bytecode as classes load, so the application changes nothing.
Rattle has no such moment: a program is compiled and proved ahead of time, and Keratine looks nothing up by name at run time.
So a Keratine application is traced only where it hands something a tracer, and that is two calls in `main`.

`keratine-core` and `keratine-db` know nothing of OpenTelemetry.
Each offers an observer trait instead, `RequestObserver` with `App::observe` and `StatementObserver` with `Database::observed`, which costs an empty `Vec` or a `None` when nothing observes.
`keratine-otel` is the one crate that knows both tiers, and it implements both traits on one `Otel`, so neither tier depends on the other, as before.
`kera-otlp` has what isn't Keratine's: ids, W3C trace context, spans, the OTLP JSON encoding and the exporter, over std and `kera-json` alone.

- **The router names the route.**
  A span is named after the route's pattern, such as `GET /api/todos/{id}`, since a name per path would make a viewer group every id apart; so `Router::find` now returns the pattern with the handler.
  A request that no route took, a 404 or a `before` filter's answer, is named after its method alone, as the conventions say.
- **The current span lives in a thread-local.**
  The server serves a request on one thread from its first byte to its last, so the request's span is in a thread-local from `started` to `finished`, and a statement's observer reads it there for its parent.
  Passing it through `Request` was rejected, since `Database` is called from code that holds no request, as a repository is.
  `RequestObserver`'s documentation states the thread rule, since a server that one day serves requests on readiness I/O would break it.
  A request whose handler takes its body as it comes (#188) goes from worker to worker, and other requests run on each in between, so the server calls `set_aside` as it lets go of the request on one thread, keeps what each observer gives, and hands it back with `take_up` on the next, before the sink, the `after` filters or `finished` run there.
  So does a request whose filters of `before_body` ran before its body was asked for (#234), between those filters and the rest.
  `keratine-otel` gives its current span, so that a sink's statements are children of their request's span; an observer that keeps nothing on the thread leaves both as they are.
  Finding the request's span by a request's id was rejected: a statement's observer has no request to ask.
  A body made as it is sent (#180) is made after `finished`, on any worker, so its source's statements get traces of their own.
- **Statements are observed in the pool.**
  `PooledConnection` times every call that reaches the driver, in one method, so a transaction's `BEGIN`, `COMMIT` and savepoints are spans too, of `StatementKind::Transaction`.
  Wrapping a driver's `Connection` was rejected, as it would need every driver's options type to name the wrapper; a driver now only says what it connects to, in `Connect::target`.
  The SQL goes into `db.query.text` with its `?` or `:name` placeholders; the parameters never leave the process.
- **The exporter never blocks a request.**
  A span goes into a bounded queue, and a thread of its own sends batches every half second, or at 512 spans, over a new connection each.
  Past 4,096 waiting spans it drops them and counts them, and a collector that isn't running is said once on standard error, not once a batch.
- **JSON, not protobuf.**
  OTLP/HTTP takes either, `kera-json` already writes JSON, and a protobuf encoder would be a new crate for no gain on a developer's machine.
  Ids are hex, as OTLP's JSON form says, and 64-bit numbers are strings, as protobuf's JSON mapping says.
- **Ids come from SplitMix64.**
  A trace id names a trace and guards nothing, so it needs to be unlikely to collide, not unpredictable; one seed from `/dev/urandom` and an atomic counter make ids without a system call or a lock.
- **A refused request is observed too.**
  A request that the server answers before it is whole, a 400, 408, 413, 431 or 501, never reaches `App::handle`, so the server tells the observers itself, through `RequestObserver::refused`, before it sends the error.
  It carries the method and target when the head was read, and `keratine-otel` makes it a server span of its own trace, named `HTTP` with the method `_OTHER` when the head couldn't be read.
  It says whether the connection was TLS too, as `is_secure` and `scheme()`, since there is no `Request` to ask, so `url.scheme` is `https` over TLS in the span and in the metric of a refused request as of a served one (#119).
  Until then `keratine-otel` wrote the literal `http` for every request, though `Request::scheme` knew.
  The field is a `bool` and not the scheme's text, so that an observer asks the same two questions of a `Refused` as of a `Request`.
  `keratine-tls`'s tests check it, with an `Otel` on a server that listens in cleartext and over TLS, over HTTP/1.1 and HTTP/2; the certificates are there, and `keratine-tls` takes `keratine-otel` for its tests alone.
  A connection that closes between requests, or idles out, is not a request and is not reported.
- **Sampling follows the caller.**
  A request whose `traceparent` says unsampled sends nothing, and every other request is traced, which is right for development; a ratio sampler can come when a production deployment needs one.
- **Configuration is OpenTelemetry's.**
  `Otel::from_env` reads `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_SERVICE_NAME` and `OTEL_SDK_DISABLED`, and gives `None` without an endpoint, so an application that is not asked to trace doesn't.
- **A remote collector is reached over TLS 1.3.**
  An `https://` endpoint goes through `kera-tls`, with the chain checked against the system's bundle, or the PEM file that `OTEL_EXPORTER_OTLP_CERTIFICATE` names, and the certificate against the endpoint's host, as the MySQL driver checks its server.
  The certificates are read at the first batch, not at startup, so a missing bundle is said by the exporter once, as a collector that is down is, and doesn't stop the application.
  They are read again at the next batch after their file has changed; while it is missing, batches are dropped and nothing is sent by the certificates read before ("A file of certificates to trust, followed by whoever connects (#229)" in `certificates.md`).
  `bazel run //kera-otlp:live_check -- URL [CA_FILE]` posts one span; on 20 December 2026 it was taken by a local TLS 1.3 server with a private P-256 CA, by host name and by IP address, and refused with the system's bundle alone.
- **A collector that asks for credentials gets headers.**
  `kera_otlp::Headers` goes on every request that an `HttpSink` makes, with `Headers::basic_auth` for RFC 7617's `Authorization: Basic`, and `Otel::from_env` reads `OTEL_EXPORTER_OTLP_HEADERS` and each signal's own `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `..._METRICS_HEADERS` and `..._LOGS_HEADERS`, whose headers go in place of the common ones of the same name, as the specification says.
  A name has to be a token and a value can't hold a control character, so a header from configuration can't add a line to the request, and the five headers that the sink writes itself are refused.
  The values are often secrets, so `Debug` prints the names alone and no error message quotes a value; they are not wiped, since the environment that they came from keeps them anyway.
  Before this, a collector that wanted a key needed a local collector or a proxy in front, which a viewer on a developer's machine, such as OpenObserve, shouldn't.

Checked on 20 December 2026 against Spider Sense 0.1.0 standalone, which reads OTLP/JSON: `example-todo --otel http://localhost:4000` showed each route as an endpoint, each statement with the routes that ran it, a caller's `traceparent` joined, and a request's queries as children of its span.
A scratch program that ran one `SELECT` 20 times a request was named by `findings` as an N+1, with its traces.
Checked on 20 December 2026 against two viewers that install as one program: otel-desktop-viewer 0.10.1 on `http://localhost:4318` kept the example's traces, metrics and logs, and OpenObserve's latest image, with `OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:5080/api/default` and `OTEL_EXPORTER_OTLP_HEADERS=Authorization=Basic%20…`, kept all three as well, where it answered 401 without the header.
Jaeger's all-in-one image took the traces and answered 404 at `/v1/metrics` and `/v1/logs`.

- **Metrics are what spans don't show.**
  A pool that is full shows as requests that wait with no slow statement, so `Database::observed` shows the observer the pool, through a `PoolView` that holds no connection, and `keratine-otel` sends `db.client.connection.count` by state, `.max` and `.pending_requests`, as OpenTelemetry's conventions name them.
  Beside them go `http.server.request.duration` and `db.client.operation.duration`, histograms with the conventions' bounds, so that a viewer that keeps no spans still has latency.
  Sums and histograms are cumulative from the start of the process, so a batch that is lost loses no count, and they go every 5 seconds from a thread of their own to `/v1/metrics` beside `/v1/traces`, or where `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` says.
  On 20 December 2026, six requests at once over a pool of two, with Spider Sense standalone reading, were named by `findings` as `pool-exhausted`, with 2 of 2 connections used and 4 callers waiting.

- **Logs go beside traces.**
  An `Otel` is a `kera_log::Appender`, which sends each record to `/v1/logs` as an OTLP log record, and a `kera_log::Context`, which adds `trace_id` and `span_id` to a record made while a request is served, so a file's pattern prints them with `%X{trace_id}` (#20).
  A record carries the trace and span of the request on its thread, from the thread-local that the spans use, as its own `traceId` and `spanId`, not as attributes.
  Records are grouped into one instrumentation scope per logger name, since Spider Sense reads the scope as the logger, and the logger's thread goes as `thread.name`.
  A 5xx's record carries `exception.type` and `exception.message`, through `Logger::log_with`; Rattle has no stack walking, so there is no `exception.stacktrace`.
  `exception.type`, there and on the request's span, is the type of the error that `?` converted, and `HttpError` for one that the application made ("An error's headers, code and cause (#158)" in `decisions/responses.md`).
  The endpoint is `/v1/logs` beside `/v1/traces`, or `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, and `OTEL_LOGS_EXPORTER=none` sends none; the console and the file still get every record.
- **`Logger::flush` reaches the collector, and `Otel::flush` is still called for spans and metrics (#81).**
  The `Otel` appender implements `Appender::flush` as its log exporter's flush, within the timeout that the logger gives it, so the records that wait for `/v1/logs` are sent by the same call that writes those that wait for the console and the file.
  Until then the trait's default said there was nothing to wait for, and a program that called `Logger::flush` alone lost the records queued since the last batch, a whole interval's worth, the error that ends a program among them, since `example-todo`'s exit after an error flushed only the logger.
  The appender's flush sends no span and no metric: they are no logger's, and a logger that sent them would do so only when its program happened to make the `Otel` an appender, and would spend the logs' timeout on them.
  So a program still calls `otel.flush(timeout)` after its server has stopped, for the spans and the metrics, and `Logger::flush` after it, which now sends the records the `Otel` appender still holds as well; `Otel::flush` keeps flushing the log records too, since a program may call it alone.
  Rejected was dropping the logs from `Otel::flush`, which would change what a public method sends; flushing the same queue twice costs nothing once the first flush has emptied it, so the stop's budget in "Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md` is unchanged.
  `keratine-otel`'s `logger_flush_reaches_the_collector` runs a collector on the loopback, logs six records through the `Otel` appender with batches a minute apart, calls `Logger::flush` alone and finds all six at `/v1/logs` and no span; `otel.flush` then sends the request's span to `/v1/traces`.
  With the appender's flush back at the trait's default, the test failed with the collector holding no record.
- **A request's own line is in its trace.**
  `log_requests` writes the line before the observers hear that the request ended, so the thread-local still holds its span, and a file's line and the collector's record both carry its trace id.
  On 20 December 2026, `example-todo --otel http://localhost:4000` against Spider Sense 1.0.0 standalone, with its table renamed under it to force a 500, showed the 5xx's record under `keratine.app` with the trace and span of the request, `exception.type` and `exception.message`, and its request line under `keratine.requests` in the same trace; the trace's page listed the record beside its two spans, and standard error printed the same message as before.
- **One batcher for spans and records.**
  `Exporter` and `LogExporter` are the same queue and thread over a different encoder, so both drop past `max_queue` rather than block the thread that made them.
  Their own failures go to standard error with `eprintln!`, never to a logger, so that a collector that is down can't feed its failure back into the logs it fails to take.
