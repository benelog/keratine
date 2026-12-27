# OpenTelemetry over OTLP/HTTP: `kera-otlp`

`kera-otlp` has ids, W3C trace context, spans, metrics, log records, their OTLP encoding as JSON, and exporters that send them in batches from threads of their own, over TCP or TLS 1.3.
It is for a Rattle program that sends OpenTelemetry data itself.
A Keratine app doesn't call it for its requests and SQL: `keratine-otel`'s `Otel` does that with two calls in `main`, and this crate is what it is built on.

```starlark
deps = [
    "@keratine//kera-otlp:kera_otlp",
    "@rattle//library/std",
]
```

```rust
use kera_otlp::{now_nanos, Endpoint, Exporter, HttpSink, IdSource, Resource, Scope, Span, SpanContext, SpanKind};
```

It is a data model and a wire format, not an SDK.
There is no global tracer or meter, no `Tracer`, no span that ends when it is dropped, no current-span context, no sampler, no propagator registry, no instrument types such as `Counter`, no protobuf and no gRPC.
The program keeps its own ids and times, builds a `Span` once the work is over, and hands it to an exporter.

## Sending spans

```rust
let endpoint = Endpoint::base("http://localhost:4318")?;       // Result<Endpoint, String>
let exporter = Exporter::start(Resource::service("billing"), Scope::new("billing", "0.1.0"), HttpSink::new(endpoint));
let ids = IdSource::new();

// One piece of work: take the time before, build the span after.
let context = SpanContext { trace_id: ids.trace_id(), span_id: ids.span_id(), sampled: true };
let started = now_nanos();
let outcome = run_job();
let mut span = Span::new(context, None, "nightly invoices", SpanKind::Internal, started, now_nanos());
span.set("job.name", "invoices").set("job.rows", rows as i64);
if let Err(error) = &outcome {
    span.fail("JobError", &error.to_string());
}
exporter.export(span);

// A program that ends sends what is queued first; a server never needs to.
exporter.flush(std::time::Duration::from_secs(5));
```

- `Exporter::start` starts a thread that lives as long as the process; `Exporter` is `Clone`, and clones share one queue and thread.
- `export` never blocks on the network.
  Past `max_queue` waiting spans it drops the span and counts it.
- `flush(timeout)` sends what is queued and waits; it returns whether everything was handed to the sink, which may still have failed to deliver it.
- `Exporter::start_with(resource, scope, sink, config)` takes an `ExporterConfig { max_queue, max_batch, interval }`, whose default is 4096 spans, 512 a request and 500 ms.
- Build one exporter and one `IdSource` at startup and pass them on; `IdSource` makes ids without a lock or a system call, and it is not a cryptographic generator.

## A span

`Span::new(context, parent, name, kind, start_unix_nano, end_unix_nano)` takes both times, in nanoseconds since 1970 as `now_nanos()` gives them, so a span is made when its work has ended.
Its fields are public: `context`, `parent`, `name`, `kind`, `start_unix_nano`, `end_unix_nano`, `attributes`, `events` and `status`.

| Call | What it does |
|---|---|
| `span.set(key, value)` | Sets an attribute, replacing one of the same key; chains |
| `span.attribute(key)` | Reads one back |
| `span.fail(kind, message)` | Sets `SpanStatus::Error(message)` and adds an `exception` event with `exception.type` and `exception.message` |

- An attribute's `Value` is `Str`, `Int`, `Bool` or `Double`, with `From` for `&str`, `String`, `i64`, `u16`, `bool` and `f64`.
  A bare integer literal doesn't pick one, so write `200i64` or cast: `span.set("http.response.status_code", status as i64)`.
- `SpanKind` is `Internal`, `Server`, `Client`, `Producer` or `Consumer`.
- `SpanStatus` is `Unset`, `Ok` or `Error(String)`; a span that didn't fail stays `Unset`, as OpenTelemetry says.
- `Resource::service(name)` sets `service.name`, `telemetry.sdk.name`, `telemetry.sdk.language` and `process.pid`, and `.with(key, value)` adds more, such as `service.version`.
- `Scope::new(name, version)` names the library that made the spans.

### A child span

A child keeps the trace id, takes a new span id, and names its parent's span id:

```rust
let child = SpanContext { span_id: ids.span_id(), ..context };
let span = Span::new(child, Some(context.span_id), "SELECT invoice", SpanKind::Client, started, now_nanos());
```

Nothing tracks the current span for you.
Pass the `SpanContext` to the code that makes children, or keep it in a thread-local as `keratine-otel` does.

## W3C trace context

```rust
// Incoming: join the caller's trace, or start one.
let parent = header.and_then(SpanContext::from_traceparent);            // header: Option<&str>
let context = match parent {
    Some(parent) => SpanContext { span_id: ids.span_id(), ..parent },
    None => SpanContext { trace_id: ids.trace_id(), span_id: ids.span_id(), sampled: true },
};
let parent_id = parent.map(|parent| parent.span_id);

// Outgoing: the header that hands this span on as the parent.
let value = context.to_traceparent();                                   // 00-<trace id>-<span id>-01
```

- `from_traceparent` returns `None` for anything malformed, and the caller then starts a trace of its own.
- `sampled` is only a flag that travels: the exporter sends every span it is given, so skip `export` for a context whose `sampled` is false.
- `TraceId` and `SpanId` are 16 and 8 bytes, with `to_hex()` and `from_hex(text)`, which takes lowercase hex that is not all zero.
- `tracestate` and baggage are not read or written.

## Endpoints

| Constructor | URL given | Posts to |
|---|---|---|
| `Endpoint::base(url)` | A base, as `OTEL_EXPORTER_OTLP_ENDPOINT` | `/v1/traces` under it |
| `Endpoint::base_for(url, "metrics")` | A base | `/v1/metrics` under it; `"logs"` for logs |
| `Endpoint::traces(url)`, `Endpoint::exact(url)` | A full URL, as `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | The URL as it is |
| `endpoint.sibling("logs")` | | `/v1/logs` beside a `/v1/traces`; `None` if the path isn't one |

- A URL is `http://` or `https://`; anything else is an `Err(String)`.
- Without a port it is 80 or 443, not 4318, so write the port: `http://localhost:4318`.
- `kera-otlp` reads no environment variable.
  `keratine_otel::Otel::from_env` is what reads `OTEL_EXPORTER_OTLP_ENDPOINT` and its neighbours; a program without it reads its own configuration and calls these constructors.
- `endpoint.url()` gives the URL back, and `tls`, `host`, `port` and `path` are public fields.

## The sink, and TLS

`HttpSink::new(endpoint)` posts each batch as `Content-Type: application/json` on a connection of its own.

```rust
let sink = HttpSink::new(Endpoint::base("https://collector.example.com:4318")?)
    .ca_file("/etc/ssl/private-ca.pem")                  // in place of the system's bundle
    .timeout(std::time::Duration::from_secs(5));         // for a connect, a write and a read; 5 seconds by default
```

An `https://` endpoint is reached over TLS 1.3 with `kera-tls`.
The collector's chain is checked against the system's bundle, or the PEM file that `ca_file` names, and its certificate against the endpoint's host.
The certificates are read at the first batch, so a missing bundle is reported by the exporter and doesn't stop the program.
They are read again at the next batch after their file has changed, so a rotated CA takes no restart.
While the file is missing, isn't PEM or has no certificate, batches are dropped as they are while the collector is down; nothing is sent by the certificates read before.
There is no way to turn the check off and no client certificate.

## Headers, such as a collector's credentials

`HttpSink::headers` adds headers to every request, for a collector that asks for a user and a password or an API key:

```rust
use kera_otlp::Headers;

let headers = Headers::new()
    .basic_auth("me@example.com", &password)?                // Authorization: Basic <base64 of user:password>
    .add("X-Tenant", "shop")?;                                // replaces a header of the same name, whatever its case
let sink = HttpSink::new(Endpoint::base("http://localhost:5080/api/default")?).headers(headers);

// What OTEL_EXPORTER_OTLP_HEADERS holds: name=value pairs separated by commas, values percent-decoded.
let headers = Headers::parse("Authorization=Basic%20bWU6cHc=,X-Tenant=shop")?;
let merged = common.with(&for_traces);                        // for_traces's headers in place of common's of the same name
```

- Every method returns `Result<Headers, String>`: a name that is not an RFC 9110 token, a value with a control character (CR and LF among them), a user with a colon, or `Host`, `Content-Type`, `Content-Length`, `Connection` and `Transfer-Encoding`, which the sink writes itself, are refused, so a header can't add a line to the request.
- A value may be a secret: `Debug` prints the names alone, and no error message quotes a value.
- `get(name)`, `len()` and `is_empty()` read them back.

`Sink` is a trait with `send(&mut self, body: &str) -> Result<(), String>` and `describe(&self) -> String`.
A test implements it to keep the bodies, and a program can call one directly with an encoder for a single request, as `kera-otlp/live/main.rs` does:

```rust
use kera_otlp::{encode_traces, Sink};

let mut sink = HttpSink::new(endpoint);
sink.send(&encode_traces(&Resource::service("check"), &Scope::new("check", "0.1.0"), &[span]))?;
```

`encode_traces`, `encode_metrics` and `encode_logs` return the request's JSON text, for a transport of one's own.

## Log records

```rust
use kera_otlp::{LogExporter, LogRecord, Severity};

let logs = LogExporter::start(Resource::service("billing"), HttpSink::new(Endpoint::base_for(url, "logs")?));
let mut record = LogRecord::new(now_nanos(), Severity::Warn, "billing.jobs", "retrying invoice 7");
record.set("job.attempt", 2i64);
record.trace_id = Some(context.trace_id);        // ties the record to a span
record.span_id = Some(context.span_id);
logs.export(record);
```

- `Severity` is `Trace`, `Debug`, `Info`, `Warn`, `Error` or `Fatal`.
- Records are grouped into one instrumentation scope per `logger` name, which a viewer reads as the logger, so `LogExporter::start` takes no `Scope`.
- `LogExporter` batches, drops and flushes as `Exporter` does, and has `start_with` for an `ExporterConfig`.
- `kera-otlp` has no `kera_log::Appender`: `keratine-otel`'s `Otel` is the one that turns `kera-log` records into these.

## Metrics

A `MetricExporter` asks a closure for the metrics every interval, and sends what it returns.
The program keeps the counts; there are no counter or gauge instruments.

```rust
use std::sync::{Arc, Mutex};
use std::time::Duration;
use kera_otlp::{Histogram, Metric, MetricData, MetricExporter, Number, NumberPoint, DURATION_BOUNDS};

let start = now_nanos();
let durations = Arc::new(Mutex::new(Histogram::new(&DURATION_BOUNDS)));
let read = durations.clone();
let produce = move || {
    let now = now_nanos();
    let point = read.lock().unwrap().point(&[], start, now);
    vec![Metric::new("job.duration", "How long a job took.", "s", MetricData::Histogram(vec![point]))]
};
let sink = HttpSink::new(Endpoint::base_for(url, "metrics")?);
let metrics = MetricExporter::start(Resource::service("billing"), Scope::new("billing", "0.1.0"), sink, Duration::from_secs(5), produce);

durations.lock().unwrap().record(0.042);        // seconds
metrics.export_now();                           // before the program ends
```

- `MetricData` is `Gauge(Vec<NumberPoint>)`, `Sum { points, monotonic }` or `Histogram(Vec<HistogramPoint>)`.
- A `NumberPoint` is `{ attributes, start_unix_nano, time_unix_nano, value }`, with `value` a `Number::Int` or `Number::Double`.
- Sums and histograms are cumulative from `start_unix_nano`, so keep counting from the start of the process and never reset: a batch that is lost then loses no count.
- `DURATION_BOUNDS` are the bounds that OpenTelemetry's conventions advise for durations in seconds.
- The interval is at least 100 ms, and the closure runs on the exporter's thread, so it is `Fn() -> Vec<Metric> + Send + Sync`.

## When the collector is down

Nothing here panics, and nothing blocks the thread that made a span or a record.
An exporter says once on standard error that it can't send, as `kera-otlp: cannot send spans to URL, dropping them until it answers: ...`, drops what it can't deliver, and says when it sends again.
Those lines go to standard error, never through a logger, so a collector that is down can't feed its failure back into the logs it fails to take, and a standard error that can't be written, as on a full disk, drops them rather than panic as `eprintln!` would.

`bazel run @keratine//kera-otlp:live_check -- http://localhost:4318` posts one span and says whether the collector took it; a second argument is a CA file.

## What goes wrong by habit

| Habit | Here |
|---|---|
| `global::tracer("x").start("name")` and a span that ends on drop | `Span::new(...)` with both times, after the work, then `exporter.export(span)` |
| `Context::current()`, `span.in_scope(...)` | Pass the `SpanContext`, or keep it in a thread-local of your own |
| `KeyValue::new("k", v)` | `span.set("k", v)`, with an `i64`, `u16`, `bool`, `f64`, `&str` or `String` |
| A `Counter` or `Histogram` instrument from a meter | Your own counts, returned from the `MetricExporter`'s closure |
| `OTEL_*` variables picked up by the SDK | Read them yourself, or use `keratine_otel::Otel::from_env` in a Keratine app |
| gRPC on port 4317 | OTLP/HTTP in JSON only, usually port 4318 |
| A shutdown hook that flushes | Call `exporter.flush(timeout)` and `metrics.export_now()` before `main` returns |
