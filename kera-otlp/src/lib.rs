//! OpenTelemetry traces and metrics over OTLP/HTTP, as JSON.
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
//! Nothing here panics on what it is given, and a collector that is down only costs the spans sent to it: the
//! exporter reports the failure once on standard error and drops them.

mod encode;
mod exporter;
mod id;
mod metric;
mod metric_exporter;
mod sink;
mod span;

pub use encode::encode_traces;
pub use exporter::{Exporter, ExporterConfig};
pub use id::{now_nanos, IdSource, SpanContext, SpanId, TraceId};
pub use metric::{encode_metrics, Histogram, HistogramPoint, Metric, MetricData, Number, NumberPoint, DURATION_BOUNDS};
pub use metric_exporter::MetricExporter;
pub use sink::{Endpoint, HttpSink, Sink};
pub use span::{Event, Resource, Scope, Span, SpanKind, SpanStatus, Value};

#[cfg(test)]
mod tests;
