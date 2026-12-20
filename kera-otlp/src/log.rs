use kera_json::Json;

use crate::encode::attributes;
use crate::{Resource, SpanId, TraceId, Value};

/// How severe a record is, as OpenTelemetry's logs data model numbers it: the first number of each range of four.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Severity {
    /// `SeverityNumber`: 1 for `TRACE` up to 21 for `FATAL`.
    pub fn number(self) -> i64 {
        match self {
            Severity::Trace => 1,
            Severity::Debug => 5,
            Severity::Info => 9,
            Severity::Warn => 13,
            Severity::Error => 17,
            Severity::Fatal => 21,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Severity::Trace => "TRACE",
            Severity::Debug => "DEBUG",
            Severity::Info => "INFO",
            Severity::Warn => "WARN",
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
        }
    }
}

/// One log record, as plain data: what was logged, by which logger, and the trace and span it happened in, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct LogRecord {
    pub time_unix_nano: u64,
    /// When the record was taken for export, which a viewer may show when the time is unknown.
    pub observed_time_unix_nano: u64,
    pub severity: Severity,
    pub body: String,
    /// The logger's name. Records are grouped into one instrumentation scope per name, which a viewer reads as the
    /// logger.
    pub logger: String,
    pub attributes: Vec<(String, Value)>,
    pub trace_id: Option<TraceId>,
    pub span_id: Option<SpanId>,
}

impl LogRecord {
    pub fn new(time_unix_nano: u64, severity: Severity, logger: &str, body: &str) -> LogRecord {
        LogRecord {
            time_unix_nano,
            observed_time_unix_nano: time_unix_nano,
            severity,
            body: body.to_string(),
            logger: logger.to_string(),
            attributes: Vec::new(),
            trace_id: None,
            span_id: None,
        }
    }

    /// Adds an attribute, or replaces the one with the same key.
    pub fn set<V: Into<Value>>(&mut self, key: &str, value: V) -> &mut LogRecord {
        let value = value.into();
        for (name, existing) in self.attributes.iter_mut() {
            if name == key {
                *existing = value;
                return self;
            }
        }
        self.attributes.push((key.to_string(), value));
        self
    }

    pub fn attribute(&self, key: &str) -> Option<&Value> {
        for (name, value) in &self.attributes {
            if name == key {
                return Some(value);
            }
        }
        None
    }
}

fn record(record: &LogRecord) -> Json {
    let mut out = Json::object()
        .with("timeUnixNano", record.time_unix_nano.to_string())
        .with("observedTimeUnixNano", record.observed_time_unix_nano.to_string())
        .with("severityNumber", record.severity.number())
        .with("severityText", record.severity.text())
        .with("body", Json::object().with("stringValue", record.body.as_str()))
        .with("attributes", attributes(&record.attributes));
    if let Some(trace_id) = &record.trace_id {
        out.insert("traceId", trace_id.to_hex());
    }
    if let Some(span_id) = &record.span_id {
        out.insert("spanId", span_id.to_hex());
    }
    out
}

/// An `ExportLogsServiceRequest` in OTLP's JSON form: one resource, and a scope for each logger, in the order their
/// first records came.
pub fn encode_logs(resource: &Resource, records: &[LogRecord]) -> String {
    // A few dozen loggers at most, so a list of pairs does; the names are the application's, not a client's.
    let mut scopes: Vec<(&str, Json)> = Vec::new();
    for item in records {
        let mut found = false;
        for (name, list) in scopes.iter_mut() {
            if *name == item.logger.as_str() {
                list.push(record(item));
                found = true;
                break;
            }
        }
        if !found {
            scopes.push((item.logger.as_str(), Json::array().with_item(record(item))));
        }
    }
    let mut scope_logs = Json::array();
    for (name, list) in scopes {
        scope_logs.push(Json::object().with("scope", Json::object().with("name", name)).with("logRecords", list));
    }
    let resource_logs = Json::object()
        .with("resource", Json::object().with("attributes", attributes(&resource.attributes)))
        .with("scopeLogs", scope_logs);
    Json::object().with("resourceLogs", Json::array().with_item(resource_logs)).to_compact()
}
