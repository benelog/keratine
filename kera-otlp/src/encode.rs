use kera_json::Json;

use crate::{Event, Resource, Scope, Span, SpanStatus, Value};

fn value(value: &Value) -> Json {
    match value {
        Value::Str(text) => Json::object().with("stringValue", text.as_str()),
        // int64 is a string in protobuf's JSON mapping, so no reader loses digits past 2^53.
        Value::Int(number) => Json::object().with("intValue", number.to_string()),
        Value::Bool(flag) => Json::object().with("boolValue", *flag),
        Value::Double(number) => Json::object().with("doubleValue", *number),
    }
}

pub(crate) fn attributes(list: &[(String, Value)]) -> Json {
    let mut out = Json::array();
    for (key, item) in list {
        out.push(Json::object().with("key", key.as_str()).with("value", value(item)));
    }
    out
}

fn event(event: &Event) -> Json {
    Json::object()
        .with("timeUnixNano", event.time_unix_nano.to_string())
        .with("name", event.name.as_str())
        .with("attributes", attributes(&event.attributes))
}

fn span(span: &Span) -> Json {
    let mut out = Json::object()
        .with("traceId", span.context.trace_id.to_hex())
        .with("spanId", span.context.span_id.to_hex());
    if let Some(parent) = &span.parent {
        out.insert("parentSpanId", parent.to_hex());
    }
    out.insert("name", span.name.as_str());
    out.insert("kind", span.kind.code());
    out.insert("startTimeUnixNano", span.start_unix_nano.to_string());
    out.insert("endTimeUnixNano", span.end_unix_nano.to_string());
    out.insert("attributes", attributes(&span.attributes));
    if !span.events.is_empty() {
        let mut events = Json::array();
        for item in &span.events {
            events.push(event(item));
        }
        out.insert("events", events);
    }
    match &span.status {
        SpanStatus::Unset => {}
        SpanStatus::Ok => {
            out.insert("status", Json::object().with("code", 1));
        }
        SpanStatus::Error(message) => {
            out.insert("status", Json::object().with("code", 2).with("message", message.as_str()));
        }
    }
    out
}

/// An `ExportTraceServiceRequest` in OTLP's JSON form: one resource, one scope, and the spans.
pub fn encode_traces(resource: &Resource, scope: &Scope, spans: &[Span]) -> String {
    let mut list = Json::array();
    for item in spans {
        list.push(span(item));
    }
    let scope_spans = Json::object()
        .with("scope", Json::object().with("name", scope.name.as_str()).with("version", scope.version.as_str()))
        .with("spans", list);
    let resource_spans = Json::object()
        .with("resource", Json::object().with("attributes", attributes(&resource.attributes)))
        .with("scopeSpans", Json::array().with_item(scope_spans));
    Json::object().with("resourceSpans", Json::array().with_item(resource_spans)).to_compact()
}
