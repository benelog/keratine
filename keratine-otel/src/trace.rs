use std::any::Any;
use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kera_log::{Appender, Context, Level, Record};
use kera_otlp::{
    now_nanos, Endpoint, Exporter, ExporterConfig, Headers, HttpSink, IdSource, LogExporter, LogRecord, MetricExporter, Resource, Scope,
    Severity, Sink, Span, SpanContext, SpanId, SpanKind, Value,
};
use keratine::{Outcome, Refused, Request, RequestObserver, Status};
use keratine_db::{PoolView, StatementEvent, StatementKind, StatementObserver};

use crate::metrics::MetricState;
use crate::sql::summarize;

/// The span of the request that this thread is serving.
#[derive(Clone, Copy)]
struct Current {
    context: SpanContext,
    parent: Option<SpanId>,
    start: u64,
}

thread_local! {
    static CURRENT: Cell<Option<Current>> = const { Cell::new(None) };
}

/// Where spans go and what they say made them.
#[derive(Clone, Debug)]
pub struct OtelConfig {
    /// `service.name`, which a viewer groups spans by.
    pub service_name: String,
    /// Where spans go.
    pub endpoint: Endpoint,
    /// Where metrics go; `None` sends none.
    pub metrics: Option<Endpoint>,
    /// How often the metrics are sent.
    pub metrics_interval: Duration,
    /// Where log records go, if the `Otel` is one of a logger's appenders; `None` sends none.
    pub logs: Option<Endpoint>,
    /// For an `https://` endpoint, the PEM file of the certificates to trust in place of the system's bundle.
    pub ca_file: Option<String>,
    /// Headers for every request to every endpoint, such as a collector's `Authorization`.
    pub headers: Headers,
    /// Headers for the spans' requests alone, in place of any of the same name in `headers`.
    pub traces_headers: Headers,
    /// Headers for the metrics' requests alone, in place of any of the same name in `headers`.
    pub metrics_headers: Headers,
    /// Headers for the log records' requests alone, in place of any of the same name in `headers`.
    pub logs_headers: Headers,
    pub exporter: ExporterConfig,
}

impl OtelConfig {
    /// Spans to `endpoint`, and metrics every 5 seconds to `/v1/metrics` and log records to `/v1/logs` beside it, if
    /// it is the `/v1/traces` of a base URL, as `Endpoint::base` gives.
    pub fn new(service_name: &str, endpoint: Endpoint) -> OtelConfig {
        let metrics = endpoint.sibling("metrics");
        let logs = endpoint.sibling("logs");
        OtelConfig {
            service_name: String::from(service_name),
            endpoint,
            metrics,
            metrics_interval: Duration::from_secs(5),
            logs,
            ca_file: None,
            headers: Headers::new(),
            traces_headers: Headers::new(),
            metrics_headers: Headers::new(),
            logs_headers: Headers::new(),
            exporter: ExporterConfig::default(),
        }
    }
}

struct Inner {
    exporter: Exporter,
    ids: IdSource,
    /// What the metrics are made from, if any are sent.
    metrics: Option<(MetricExporter, Arc<Mutex<MetricState>>)>,
    /// Where log records go, if any are sent.
    logs: Option<LogExporter>,
}

/// Turns requests and statements into spans, and sends them. Clones share one exporter.
///
/// It is a `RequestObserver` for `App::observe` and a `StatementObserver` for `Database::observed`; the two meet in
/// a thread-local, since Keratine serves a request on one thread from its first byte to its last, or, for one whose body
/// comes in pieces, tells the observer as the request goes from one thread to another.
#[derive(Clone)]
pub struct Otel {
    inner: Arc<Inner>,
}

const SCOPE: &str = "keratine";
const VERSION: &str = "0.1.0";

impl Otel {
    /// Sends to the OTLP/HTTP endpoints in `config`.
    pub fn start(config: OtelConfig) -> Otel {
        let sink = |endpoint: &Endpoint, own: &Headers| -> HttpSink {
            let sink = HttpSink::new(endpoint.clone()).headers(config.headers.with(own));
            match &config.ca_file {
                Some(path) => sink.ca_file(path),
                None => sink,
            }
        };
        let metrics = config.metrics.as_ref().map(|endpoint: &Endpoint| (sink(endpoint, &config.metrics_headers), config.metrics_interval));
        let logs = config.logs.as_ref().map(|endpoint: &Endpoint| sink(endpoint, &config.logs_headers));
        Otel::build(&config.service_name, sink(&config.endpoint, &config.traces_headers), metrics, logs, config.exporter.clone())
    }

    /// Sends spans to any sink, and no metrics or logs, as a test does.
    pub fn with_sink<S: Sink + 'static>(service_name: &str, sink: S, config: ExporterConfig) -> Otel {
        Otel::build::<S, HttpSink, HttpSink>(service_name, sink, None, None, config)
    }

    /// Sends spans to one sink and metrics to another, every `interval`, as a test does.
    pub fn with_sinks<S: Sink + 'static, M: Sink + 'static>(service_name: &str, spans: S, metrics: M, interval: Duration, config: ExporterConfig) -> Otel {
        Otel::build::<S, M, HttpSink>(service_name, spans, Some((metrics, interval)), None, config)
    }

    /// Sends spans to one sink and log records to another, as a test does.
    pub fn with_log_sink<S: Sink + 'static, L: Sink + 'static>(service_name: &str, spans: S, logs: L, config: ExporterConfig) -> Otel {
        Otel::build::<S, HttpSink, L>(service_name, spans, None, Some(logs), config)
    }

    fn build<S: Sink + 'static, M: Sink + 'static, L: Sink + 'static>(
        service_name: &str,
        spans: S,
        metrics: Option<(M, Duration)>,
        logs: Option<L>,
        config: ExporterConfig,
    ) -> Otel {
        let resource = Resource::service(service_name);
        let scope = Scope::new(SCOPE, VERSION);
        let exporter = Exporter::start_with(resource.clone(), scope.clone(), spans, config.clone());
        let logs = logs.map(|sink: L| LogExporter::start_with(resource.clone(), sink, config));
        let metrics = metrics.map(|(sink, interval): (M, Duration)| {
            let state = Arc::new(Mutex::new(MetricState::new(now_nanos())));
            let read = state.clone();
            let produce = move || read.lock().unwrap().collect(now_nanos());
            (MetricExporter::start(resource, scope, sink, interval, produce), state)
        });
        Otel { inner: Arc::new(Inner { exporter, ids: IdSource::new(), metrics, logs }) }
    }

    /// The configuration that OpenTelemetry's environment variables give, if they ask for traces at all.
    ///
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, or else `OTEL_EXPORTER_OTLP_ENDPOINT` with `/v1/traces` added, says where
    /// to send them; with neither, or with `OTEL_SDK_DISABLED=true`, this is `Ok(None)`. `OTEL_SERVICE_NAME` names the
    /// service, and `default_service` is the name without it. Metrics go to `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, or
    /// to `/v1/metrics` under `OTEL_EXPORTER_OTLP_ENDPOINT`, every `OTEL_METRIC_EXPORT_INTERVAL` milliseconds, and
    /// `OTEL_METRICS_EXPORTER=none` sends none. Log records go to `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, or to `/v1/logs`
    /// under `OTEL_EXPORTER_OTLP_ENDPOINT`, and `OTEL_LOGS_EXPORTER=none` sends none. For an `https://` endpoint,
    /// `OTEL_EXPORTER_OTLP_TRACES_CERTIFICATE` or `OTEL_EXPORTER_OTLP_CERTIFICATE` names the certificates to trust.
    /// `OTEL_EXPORTER_OTLP_HEADERS` lists headers for every request, as `Authorization=Basic%20…`, and
    /// `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `..._METRICS_HEADERS` and `..._LOGS_HEADERS` those of one signal.
    pub fn config_from_env(default_service: &str) -> Result<Option<OtelConfig>, String> {
        let read = |name: &str| -> Option<String> {
            match std::env::var(name) {
                Ok(value) if !value.trim().is_empty() => Some(String::from(value.trim())),
                _ => None,
            }
        };
        if read("OTEL_SDK_DISABLED").map(|value: String| value.eq_ignore_ascii_case("true")).unwrap_or(false) {
            return Ok(None);
        }
        let base = read("OTEL_EXPORTER_OTLP_ENDPOINT");
        let endpoint = match (read("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"), &base) {
            (Some(url), _) => Endpoint::traces(&url)?,
            (None, Some(url)) => Endpoint::base(url)?,
            (None, None) => return Ok(None),
        };
        let service = read("OTEL_SERVICE_NAME").unwrap_or_else(|| String::from(default_service));
        let mut config = OtelConfig::new(&service, endpoint);
        config.metrics = match (read("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"), &base) {
            (Some(url), _) => Some(Endpoint::exact(&url)?),
            (None, Some(url)) => Some(Endpoint::base_for(url, "metrics")?),
            (None, None) => None,
        };
        if read("OTEL_METRICS_EXPORTER").map(|value: String| value.eq_ignore_ascii_case("none")).unwrap_or(false) {
            config.metrics = None;
        }
        config.logs = match (read("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"), &base) {
            (Some(url), _) => Some(Endpoint::exact(&url)?),
            (None, Some(url)) => Some(Endpoint::base_for(url, "logs")?),
            (None, None) => None,
        };
        if read("OTEL_LOGS_EXPORTER").map(|value: String| value.eq_ignore_ascii_case("none")).unwrap_or(false) {
            config.logs = None;
        }
        if let Some(millis) = read("OTEL_METRIC_EXPORT_INTERVAL") {
            let millis: u64 = millis.parse().map_err(|_| format!("OTEL_METRIC_EXPORT_INTERVAL is milliseconds, not {}", millis))?;
            config.metrics_interval = Duration::from_millis(millis);
        }
        config.ca_file = read("OTEL_EXPORTER_OTLP_TRACES_CERTIFICATE").or_else(|| read("OTEL_EXPORTER_OTLP_CERTIFICATE"));
        let headers = |name: &str| -> Result<Headers, String> {
            match read(name) {
                Some(text) => Headers::parse(&text).map_err(|e: String| format!("{}: {}", name, e)),
                None => Ok(Headers::new()),
            }
        };
        config.headers = headers("OTEL_EXPORTER_OTLP_HEADERS")?;
        config.traces_headers = headers("OTEL_EXPORTER_OTLP_TRACES_HEADERS")?;
        config.metrics_headers = headers("OTEL_EXPORTER_OTLP_METRICS_HEADERS")?;
        config.logs_headers = headers("OTEL_EXPORTER_OTLP_LOGS_HEADERS")?;
        Ok(Some(config))
    }

    /// `start` over `config_from_env`.
    pub fn from_env(default_service: &str) -> Result<Option<Otel>, String> {
        Ok(Otel::config_from_env(default_service)?.map(Otel::start))
    }

    /// Sends the metrics as they stand and the spans and log records that are queued, waiting for them up to
    /// `timeout` each, as a program does before it ends. Returns whether all went to their sinks.
    pub fn flush(&self, timeout: Duration) -> bool {
        let metrics_sent = match &self.inner.metrics {
            Some((exporter, _)) => exporter.export_now(),
            None => true,
        };
        let logs_sent = match &self.inner.logs {
            Some(exporter) => exporter.flush(timeout),
            None => true,
        };
        self.inner.exporter.flush(timeout) && metrics_sent && logs_sent
    }

    /// Adds a duration to the metrics, if they are sent.
    fn measure(&self, request: bool, attributes: Vec<(String, Value)>, elapsed: Duration) {
        if let Some((_, state)) = &self.inner.metrics {
            let mut state = state.lock().unwrap();
            if request {
                state.request(attributes, elapsed.as_secs_f64());
            } else {
                state.statement(attributes, elapsed.as_secs_f64());
            }
        }
    }

    /// The attributes of `http.server.request.duration`.
    fn request_attributes(method: &str, scheme: &str, route: Option<&str>, status: Status) -> Vec<(String, Value)> {
        let mut attributes = vec![(String::from("http.request.method"), Value::from(method)), (String::from("url.scheme"), Value::from(scheme))];
        if let Some(route) = route {
            attributes.push((String::from("http.route"), Value::from(route)));
        }
        attributes.push((String::from("http.response.status_code"), Value::from(status.code())));
        if status.is_server_error() {
            attributes.push((String::from("error.type"), Value::from(status.code().to_string())));
        }
        attributes
    }

    /// The `traceparent` header for a call that the current request makes to another service, so its spans join
    /// this trace; `None` outside a request.
    pub fn traceparent() -> Option<String> {
        CURRENT.with(|current: &Cell<Option<Current>>| current.get()).map(|current: Current| current.context.to_traceparent())
    }

    fn export(&self, span: Span) {
        if span.context.sampled {
            self.inner.exporter.export(span);
        }
    }
}

fn nanos(duration: Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

/// `Host: example.com:8080` as `server.address` and `server.port`.
fn host_and_port(host: &str) -> (String, Option<i64>) {
    if let Some(inner) = host.strip_prefix('[') {
        if let Some((address, after)) = inner.split_once(']') {
            let port = after.strip_prefix(':').and_then(|port: &str| port.parse::<u16>().ok());
            return (String::from(address), port.map(|port: u16| port as i64));
        }
    }
    match host.rsplit_once(':') {
        Some((address, port)) => match port.parse::<u16>() {
            Ok(port) => (String::from(address), Some(port as i64)),
            Err(_) => (String::from(host), None),
        },
        None => (String::from(host), None),
    }
}

/// The address of `ip:port` or `[ip]:port`, without the port.
fn peer_address(peer: &str) -> &str {
    if let Some(inner) = peer.strip_prefix('[') {
        if let Some((address, _)) = inner.split_once(']') {
            return address;
        }
    }
    match peer.rsplit_once(':') {
        Some((address, _)) => address,
        None => peer,
    }
}

impl RequestObserver for Otel {
    fn started(&self, request: &Request) {
        let parent = request.header("traceparent").and_then(SpanContext::from_traceparent);
        let context = match parent {
            Some(parent) => SpanContext { span_id: self.inner.ids.span_id(), ..parent },
            None => SpanContext { trace_id: self.inner.ids.trace_id(), span_id: self.inner.ids.span_id(), sampled: true },
        };
        let current = Current { context, parent: parent.map(|parent: SpanContext| parent.span_id), start: now_nanos() };
        CURRENT.with(|slot: &Cell<Option<Current>>| slot.set(Some(current)));
    }

    fn finished(&self, request: &Request, outcome: &Outcome<'_>) {
        let current = match CURRENT.with(|slot: &Cell<Option<Current>>| slot.take()) {
            Some(current) => current,
            // `started` wasn't called on this thread, as when another observer's started panicked; nothing to end.
            None => return,
        };
        let method = request.method().as_str();
        let name = match outcome.route {
            Some(route) => format!("{} {}", method, route),
            None => String::from(method),
        };
        let end = current.start.saturating_add(nanos(outcome.elapsed));
        let mut span = Span::new(current.context, current.parent, &name, SpanKind::Server, current.start, end);
        let status = outcome.response.status();
        span.set("http.request.method", method).set("url.scheme", request.scheme()).set("url.path", request.path());
        if !request.query_string().is_empty() {
            span.set("url.query", request.query_string());
        }
        if let Some(route) = outcome.route {
            span.set("http.route", route);
        }
        span.set("http.response.status_code", status.code());
        if let Some(host) = request.header("Host") {
            let (address, port) = host_and_port(host);
            span.set("server.address", address);
            if let Some(port) = port {
                span.set("server.port", port);
            }
        }
        if let Some(peer) = request.remote_addr() {
            span.set("client.address", peer_address(peer));
        }
        if let Some(agent) = request.header("User-Agent") {
            span.set("user_agent.original", agent);
        }
        self.measure(true, Otel::request_attributes(method, request.scheme(), outcome.route, status), outcome.elapsed);
        // A 4xx is the client's mistake, so OpenTelemetry leaves a server span's status unset for it.
        if status.is_server_error() {
            let code = status.code().to_string();
            span.set("error.type", code.as_str());
            let (kind, message) = match outcome.error {
                Some(error) => (error.cause_type().unwrap_or("HttpError"), error.message()),
                None => ("HttpError", status.reason()),
            };
            span.fail(kind, message);
        }
        self.export(span);
    }

    /// The span of a request whose body comes in pieces, or whose handler is async, goes from thread to thread with it, so that
    /// the statements that a piece runs, or the future between two waits, are the request's.
    fn set_aside(&self) -> Option<Box<dyn Any + Send>> {
        let current = CURRENT.with(|slot: &Cell<Option<Current>>| slot.take())?;
        Some(Box::new(current))
    }

    fn take_up(&self, kept: Box<dyn Any + Send>) {
        let current = kept.downcast_ref::<Current>().copied();
        CURRENT.with(|slot: &Cell<Option<Current>>| slot.set(current));
    }

    /// A request that the server refused before it was whole is a trace of its own: its `traceparent`, if it had
    /// one, was never read. It is named after its method, or `HTTP` if its head couldn't be read, and its method is
    /// `_OTHER` then, as the conventions say of a method that isn't known.
    fn refused(&self, refused: &Refused<'_>) {
        let end = now_nanos();
        let start = end.saturating_sub(nanos(refused.elapsed));
        let context = SpanContext { trace_id: self.inner.ids.trace_id(), span_id: self.inner.ids.span_id(), sampled: true };
        let (name, method) = match refused.method {
            Some(method) => (method.as_str(), method.as_str()),
            None => ("HTTP", "_OTHER"),
        };
        let mut span = Span::new(context, None, name, SpanKind::Server, start, end);
        span.set("http.request.method", method).set("url.scheme", refused.scheme());
        if let Some(target) = refused.target {
            let (path, query) = match target.split_once('?') {
                Some((path, query)) => (path, query),
                None => (target, ""),
            };
            span.set("url.path", path);
            if !query.is_empty() {
                span.set("url.query", query);
            }
        }
        span.set("http.response.status_code", refused.status.code());
        span.set("client.address", peer_address(refused.peer));
        self.measure(true, Otel::request_attributes(method, refused.scheme(), None, refused.status), refused.elapsed);
        if refused.status.is_server_error() {
            let code = refused.status.code().to_string();
            span.set("error.type", code.as_str());
            span.fail("HttpError", refused.status.reason());
        }
        self.export(span);
    }
}

impl StatementObserver for Otel {
    /// Keeps the pool, to send its state with the metrics.
    fn observing(&self, pool: &PoolView) {
        if let Some((_, state)) = &self.inner.metrics {
            state.lock().unwrap().pool(pool.clone());
        }
    }

    fn statement(&self, event: &StatementEvent<'_>) {
        let end = now_nanos();
        let start = end.saturating_sub(nanos(event.elapsed));
        let current = CURRENT.with(|slot: &Cell<Option<Current>>| slot.get());
        // A statement outside a request, such as a schema script at startup, is a trace of its own.
        let (trace_id, parent, sampled) = match current {
            Some(current) => (current.context.trace_id, Some(current.context.span_id), current.context.sampled),
            None => (self.inner.ids.trace_id(), None, true),
        };
        let context = SpanContext { trace_id, span_id: self.inner.ids.span_id(), sampled };
        let target = event.target;
        let (operation, table) = summarize(event.sql);
        let name = match (&operation, &table) {
            (Some(operation), Some(table)) => format!("{} {}", operation, table),
            (Some(operation), None) => operation.clone(),
            _ => target.system.clone(),
        };
        let mut measured = vec![(String::from("db.system.name"), Value::from(target.system.as_str()))];
        if let Some(namespace) = &target.namespace {
            measured.push((String::from("db.namespace"), Value::from(namespace.as_str())));
        }
        if let Some(operation) = &operation {
            measured.push((String::from("db.operation.name"), Value::from(operation.as_str())));
        }
        if let Some(table) = &table {
            measured.push((String::from("db.collection.name"), Value::from(table.as_str())));
        }
        if let Some(error) = event.error {
            let kind = match error.code() {
                Some(code) => code.to_string(),
                None => format!("{:?}", error.kind()),
            };
            measured.push((String::from("error.type"), Value::from(kind)));
        }
        self.measure(false, measured, event.elapsed);
        let mut span = Span::new(context, parent, &name, SpanKind::Client, start, end);
        span.set("db.system.name", target.system.as_str()).set("db.query.text", event.sql);
        if let Some(namespace) = &target.namespace {
            span.set("db.namespace", namespace.as_str());
        }
        if let Some(operation) = operation {
            span.set("db.operation.name", operation);
        }
        if let Some(table) = table {
            span.set("db.collection.name", table);
        }
        if let Some(host) = &target.host {
            span.set("server.address", host.as_str());
        }
        if let Some(port) = target.port {
            span.set("server.port", port);
        }
        if let (StatementKind::Query, Some(rows)) = (event.kind, event.rows) {
            span.set("db.response.returned_rows", rows.min(i64::MAX as u64) as i64);
        }
        if let Some(error) = event.error {
            let kind = match error.code() {
                Some(code) => code.to_string(),
                None => format!("{:?}", error.kind()),
            };
            span.set("error.type", kind.as_str());
            span.fail("DbError", error.message());
        }
        self.export(span);
    }
}

fn severity(level: Level) -> Severity {
    match level {
        Level::Trace => Severity::Trace,
        Level::Debug => Severity::Debug,
        Level::Info => Severity::Info,
        Level::Warn => Severity::Warn,
        // `Off` never reaches an appender; a record that claims it is taken as the most severe.
        Level::Error | Level::Off => Severity::Error,
    }
}

/// The context's own fields, which a record carries as its trace and span ids instead of as attributes.
const TRACE_FIELD: &str = "trace_id";
const SPAN_FIELD: &str = "span_id";

/// Sends each record to `/v1/logs`, with the trace and span of the request that its thread is serving, so a viewer
/// shows it beside the trace. A logger takes an `Otel` with `appender`, beside the console and the file, which still
/// get every record.
impl Appender for Otel {
    fn name(&self) -> String {
        String::from("OpenTelemetry")
    }

    /// Only queues the record, so it never blocks on the network and never fails; the exporter says on standard
    /// error, not through a logger, when the collector doesn't take what it sends.
    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        let exporter = match &self.inner.logs {
            Some(exporter) => exporter,
            None => return Ok(()),
        };
        let logger = if record.logger.is_empty() { "ROOT" } else { record.logger };
        let mut item = LogRecord::new(record.time_millis.saturating_mul(1_000_000), severity(record.level), logger, record.message);
        item.observed_time_unix_nano = now_nanos();
        item.set("thread.name", record.thread);
        for (key, value) in record.attributes {
            item.set(key, *value);
        }
        for (key, value) in record.fields {
            if key != TRACE_FIELD && key != SPAN_FIELD {
                item.set(key, value.as_str());
            }
        }
        if let Some(current) = CURRENT.with(|slot: &Cell<Option<Current>>| slot.get()) {
            item.trace_id = Some(current.context.trace_id);
            item.span_id = Some(current.context.span_id);
        }
        exporter.export(item);
        Ok(())
    }

    /// Sends the log records that are queued and waits for them up to `timeout`, so `Logger::flush` reaches the
    /// collector as it reaches the console and the file. Spans and metrics are no logger's, and wait for `Otel::flush`.
    fn flush(&self, timeout: Duration) -> bool {
        match &self.inner.logs {
            Some(exporter) => exporter.flush(timeout),
            None => true,
        }
    }
}

/// Adds `trace_id` and `span_id` to every record made while a request is served, so a pattern prints them with
/// `%X{trace_id}` and `%X{span_id}`; outside a request it adds nothing.
impl Context for Otel {
    fn add_fields(&self, fields: &mut Vec<(String, String)>) {
        if let Some(current) = CURRENT.with(|slot: &Cell<Option<Current>>| slot.get()) {
            fields.push((String::from(TRACE_FIELD), current.context.trace_id.to_hex()));
            fields.push((String::from(SPAN_FIELD), current.context.span_id.to_hex()));
        }
    }
}
