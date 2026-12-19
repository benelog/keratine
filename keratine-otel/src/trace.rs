use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kera_otlp::{
    now_nanos, Endpoint, Exporter, ExporterConfig, HttpSink, IdSource, MetricExporter, Resource, Scope, Sink, Span, SpanContext, SpanId,
    SpanKind, Value,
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
    /// For an `https://` endpoint, the PEM file of the certificates to trust in place of the system's bundle.
    pub ca_file: Option<String>,
    pub exporter: ExporterConfig,
}

impl OtelConfig {
    /// Spans to `endpoint`, and metrics every 5 seconds to `/v1/metrics` beside it, if it is the `/v1/traces` of a
    /// base URL, as `Endpoint::base` gives.
    pub fn new(service_name: &str, endpoint: Endpoint) -> OtelConfig {
        let metrics = endpoint.sibling("metrics");
        OtelConfig {
            service_name: service_name.to_string(),
            endpoint,
            metrics,
            metrics_interval: Duration::from_secs(5),
            ca_file: None,
            exporter: ExporterConfig::default(),
        }
    }
}

struct Inner {
    exporter: Exporter,
    ids: IdSource,
    /// What the metrics are made from, if any are sent.
    metrics: Option<(MetricExporter, Arc<Mutex<MetricState>>)>,
}

/// Turns requests and statements into spans, and sends them. Clones share one exporter.
///
/// It is a `RequestObserver` for `App::observe` and a `StatementObserver` for `Database::observed`; the two meet in
/// a thread-local, since Keratine serves a request on one thread from its first byte to its last.
#[derive(Clone)]
pub struct Otel {
    inner: Arc<Inner>,
}

const SCOPE: &str = "keratine";
const VERSION: &str = "0.1.0";

impl Otel {
    /// Sends to the OTLP/HTTP endpoints in `config`.
    pub fn start(config: OtelConfig) -> Otel {
        let sink = |endpoint: &Endpoint| -> HttpSink {
            let sink = HttpSink::new(endpoint.clone());
            match &config.ca_file {
                Some(path) => sink.ca_file(path),
                None => sink,
            }
        };
        let metrics = config.metrics.as_ref().map(|endpoint: &Endpoint| (sink(endpoint), config.metrics_interval));
        Otel::build(&config.service_name, sink(&config.endpoint), metrics, config.exporter.clone())
    }

    /// Sends spans to any sink, and no metrics, as a test does.
    pub fn with_sink<S: Sink + 'static>(service_name: &str, sink: S, config: ExporterConfig) -> Otel {
        Otel::build::<S, HttpSink>(service_name, sink, None, config)
    }

    /// Sends spans to one sink and metrics to another, every `interval`, as a test does.
    pub fn with_sinks<S: Sink + 'static, M: Sink + 'static>(service_name: &str, spans: S, metrics: M, interval: Duration, config: ExporterConfig) -> Otel {
        Otel::build(service_name, spans, Some((metrics, interval)), config)
    }

    fn build<S: Sink + 'static, M: Sink + 'static>(service_name: &str, spans: S, metrics: Option<(M, Duration)>, config: ExporterConfig) -> Otel {
        let resource = Resource::service(service_name);
        let scope = Scope::new(SCOPE, VERSION);
        let exporter = Exporter::start_with(resource.clone(), scope.clone(), spans, config);
        let metrics = metrics.map(|(sink, interval): (M, Duration)| {
            let state = Arc::new(Mutex::new(MetricState::new(now_nanos())));
            let read = state.clone();
            let produce = move || read.lock().unwrap().collect(now_nanos());
            (MetricExporter::start(resource, scope, sink, interval, produce), state)
        });
        Otel { inner: Arc::new(Inner { exporter, ids: IdSource::new(), metrics }) }
    }

    /// The configuration that OpenTelemetry's environment variables give, if they ask for traces at all.
    ///
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, or else `OTEL_EXPORTER_OTLP_ENDPOINT` with `/v1/traces` added, says where
    /// to send them; with neither, or with `OTEL_SDK_DISABLED=true`, this is `Ok(None)`. `OTEL_SERVICE_NAME` names the
    /// service, and `default_service` is the name without it. Metrics go to `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, or
    /// to `/v1/metrics` under `OTEL_EXPORTER_OTLP_ENDPOINT`, every `OTEL_METRIC_EXPORT_INTERVAL` milliseconds, and
    /// `OTEL_METRICS_EXPORTER=none` sends none. For an `https://` endpoint,
    /// `OTEL_EXPORTER_OTLP_TRACES_CERTIFICATE` or `OTEL_EXPORTER_OTLP_CERTIFICATE` names the certificates to trust.
    pub fn config_from_env(default_service: &str) -> Result<Option<OtelConfig>, String> {
        let read = |name: &str| -> Option<String> {
            match std::env::var(name) {
                Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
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
        let service = read("OTEL_SERVICE_NAME").unwrap_or_else(|| default_service.to_string());
        let mut config = OtelConfig::new(&service, endpoint);
        config.metrics = match (read("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"), &base) {
            (Some(url), _) => Some(Endpoint::exact(&url)?),
            (None, Some(url)) => Some(Endpoint::base_for(url, "metrics")?),
            (None, None) => None,
        };
        if read("OTEL_METRICS_EXPORTER").map(|value: String| value.eq_ignore_ascii_case("none")).unwrap_or(false) {
            config.metrics = None;
        }
        if let Some(millis) = read("OTEL_METRIC_EXPORT_INTERVAL") {
            let millis: u64 = millis.parse().map_err(|_| format!("OTEL_METRIC_EXPORT_INTERVAL is milliseconds, not {}", millis))?;
            config.metrics_interval = Duration::from_millis(millis);
        }
        config.ca_file = read("OTEL_EXPORTER_OTLP_TRACES_CERTIFICATE").or_else(|| read("OTEL_EXPORTER_OTLP_CERTIFICATE"));
        Ok(Some(config))
    }

    /// `start` over `config_from_env`.
    pub fn from_env(default_service: &str) -> Result<Option<Otel>, String> {
        Ok(Otel::config_from_env(default_service)?.map(Otel::start))
    }

    /// Sends the metrics as they stand and the spans that are queued, waiting for the spans up to `timeout`, as a
    /// program does before it ends. Returns whether both went to their sinks.
    pub fn flush(&self, timeout: Duration) -> bool {
        let metrics_sent = match &self.inner.metrics {
            Some((exporter, _)) => exporter.export_now(),
            None => true,
        };
        self.inner.exporter.flush(timeout) && metrics_sent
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
    fn request_attributes(method: &str, route: Option<&str>, status: Status) -> Vec<(String, Value)> {
        let mut attributes = vec![("http.request.method".to_string(), Value::from(method)), ("url.scheme".to_string(), Value::from("http"))];
        if let Some(route) = route {
            attributes.push(("http.route".to_string(), Value::from(route)));
        }
        attributes.push(("http.response.status_code".to_string(), Value::from(status.code())));
        if status.is_server_error() {
            attributes.push(("error.type".to_string(), Value::from(status.code().to_string())));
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
            return (address.to_string(), port.map(|port: u16| port as i64));
        }
    }
    match host.rsplit_once(':') {
        Some((address, port)) => match port.parse::<u16>() {
            Ok(port) => (address.to_string(), Some(port as i64)),
            Err(_) => (host.to_string(), None),
        },
        None => (host.to_string(), None),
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
            None => method.to_string(),
        };
        let end = current.start.saturating_add(nanos(outcome.elapsed));
        let mut span = Span::new(current.context, current.parent, &name, SpanKind::Server, current.start, end);
        let status = outcome.response.status();
        span.set("http.request.method", method).set("url.scheme", "http").set("url.path", request.path());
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
        self.measure(true, Otel::request_attributes(method, outcome.route, status), outcome.elapsed);
        // A 4xx is the client's mistake, so OpenTelemetry leaves a server span's status unset for it.
        if status.is_server_error() {
            let code = status.code().to_string();
            span.set("error.type", code.as_str());
            let message = match outcome.error {
                Some(error) => error.message().to_string(),
                None => status.reason().to_string(),
            };
            span.fail("HttpError", &message);
        }
        self.export(span);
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
        span.set("http.request.method", method).set("url.scheme", "http");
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
        self.measure(true, Otel::request_attributes(method, None, refused.status), refused.elapsed);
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
        let mut measured = vec![("db.system.name".to_string(), Value::from(target.system.as_str()))];
        if let Some(namespace) = &target.namespace {
            measured.push(("db.namespace".to_string(), Value::from(namespace.as_str())));
        }
        if let Some(operation) = &operation {
            measured.push(("db.operation.name".to_string(), Value::from(operation.as_str())));
        }
        if let Some(table) = &table {
            measured.push(("db.collection.name".to_string(), Value::from(table.as_str())));
        }
        if let Some(error) = event.error {
            let kind = match error.code() {
                Some(code) => code.to_string(),
                None => format!("{:?}", error.kind()),
            };
            measured.push(("error.type".to_string(), Value::from(kind)));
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
