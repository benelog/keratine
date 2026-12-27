//! OpenTelemetry traces, metrics and logs over OTLP/HTTP, as JSON.
//!
//! A `Span` is plain data that the caller fills in once the work it describes is over, and an `Exporter` sends spans
//! in batches from a thread of its own, so the thread that made a span never waits on the network:
//!
//! ```ignore
//! let exporter = Exporter::start(Resource::service("todo"), Scope::new("myapp", "0.1.0"), HttpSink::new(endpoint));
//! let mut span = Span::new(context, None, "GET /todos", SpanKind::Server, started, now_nanos());
//! span.set("http.response.status_code", 200);
//! exporter.export(span);
//! ```
//!
//! OTLP's JSON form, not protobuf, is what is sent: every collector that speaks OTLP/HTTP takes it, and `kera-json`
//! already writes it.
//! Ids travel as hex, as the OTLP specification says.
//!
//! A collector that asks for credentials gets them from `Headers`, which `HttpSink::headers` adds to every request:
//! `Headers::new().basic_auth(user, password)?` for Basic authentication, or `Headers::parse` of what
//! `OTEL_EXPORTER_OTLP_HEADERS` holds.
//!
//! A `LogExporter` sends log records the same way, each with its logger's name as its scope and, if it happened
//! during a request, the trace and span ids.
//!
//! Nothing here panics on what it is given, and a collector that is down only costs the spans or records sent to it:
//! the exporter reports the failure once on standard error and drops them.
//! That report never goes through a logger, so that a collector that is down can't feed its failure back into the logs
//! it fails to take.

mod batcher;
mod encode;
mod exporter;
mod headers;
mod id;
mod log;
mod metric;
mod metric_exporter;
mod sink;
mod span;

pub use encode::encode_traces;
pub use batcher::ExporterConfig;
pub use exporter::{Exporter, LogExporter};
pub use headers::Headers;
pub use id::{now_nanos, IdSource, SpanContext, SpanId, TraceId};
pub use log::{encode_logs, LogRecord, Severity};
pub use metric::{encode_metrics, Histogram, HistogramPoint, Metric, MetricData, Number, NumberPoint, DURATION_BOUNDS};
pub use metric_exporter::MetricExporter;
pub use sink::{Endpoint, HttpSink, Sink};
pub use span::{Event, Resource, Scope, Span, SpanKind, SpanStatus, Value};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod trust_tests;
