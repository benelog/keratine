use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use kera_otlp::{now_nanos, Endpoint, Exporter, ExporterConfig, HttpSink, IdSource, Resource, Scope, Sink, Span, SpanContext, SpanId, SpanKind};
use keratine::{Outcome, Refused, Request, RequestObserver};
use keratine_db::{StatementEvent, StatementKind, StatementObserver};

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
    pub endpoint: Endpoint,
    /// For an `https://` endpoint, the PEM file of the certificates to trust in place of the system's bundle.
    pub ca_file: Option<String>,
    pub exporter: ExporterConfig,
}

impl OtelConfig {
    pub fn new(service_name: &str, endpoint: Endpoint) -> OtelConfig {
        OtelConfig { service_name: service_name.to_string(), endpoint, ca_file: None, exporter: ExporterConfig::default() }
    }
}

struct Inner {
    exporter: Exporter,
    ids: IdSource,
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
    /// Sends to the OTLP/HTTP endpoint in `config`.
    pub fn start(config: OtelConfig) -> Otel {
        let mut sink = HttpSink::new(config.endpoint.clone());
        if let Some(path) = &config.ca_file {
            sink = sink.ca_file(path);
        }
        Otel::with_sink(&config.service_name, sink, config.exporter)
    }

    /// Sends to any sink, as a test does.
    pub fn with_sink<S: Sink + 'static>(service_name: &str, sink: S, config: ExporterConfig) -> Otel {
        let exporter = Exporter::start_with(Resource::service(service_name), Scope::new(SCOPE, VERSION), sink, config);
        Otel { inner: Arc::new(Inner { exporter, ids: IdSource::new() }) }
    }

    /// The configuration that OpenTelemetry's environment variables give, if they ask for traces at all.
    ///
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, or else `OTEL_EXPORTER_OTLP_ENDPOINT` with `/v1/traces` added, says where
    /// to send them; with neither, or with `OTEL_SDK_DISABLED=true`, this is `Ok(None)`. `OTEL_SERVICE_NAME` names the
    /// service, and `default_service` is the name without it. For an `https://` endpoint,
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
        let endpoint = match (read("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"), read("OTEL_EXPORTER_OTLP_ENDPOINT")) {
            (Some(url), _) => Endpoint::traces(&url)?,
            (None, Some(url)) => Endpoint::base(&url)?,
            (None, None) => return Ok(None),
        };
        let service = read("OTEL_SERVICE_NAME").unwrap_or_else(|| default_service.to_string());
        let mut config = OtelConfig::new(&service, endpoint);
        config.ca_file = read("OTEL_EXPORTER_OTLP_TRACES_CERTIFICATE").or_else(|| read("OTEL_EXPORTER_OTLP_CERTIFICATE"));
        Ok(Some(config))
    }

    /// `start` over `config_from_env`.
    pub fn from_env(default_service: &str) -> Result<Option<Otel>, String> {
        Ok(Otel::config_from_env(default_service)?.map(Otel::start))
    }

    /// Sends what is queued and waits for it, up to `timeout`, as a program does before it ends.
    pub fn flush(&self, timeout: Duration) -> bool {
        self.inner.exporter.flush(timeout)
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
        if refused.status.is_server_error() {
            let code = refused.status.code().to_string();
            span.set("error.type", code.as_str());
            span.fail("HttpError", refused.status.reason());
        }
        self.export(span);
    }
}

impl StatementObserver for Otel {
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
