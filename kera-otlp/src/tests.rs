use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kera_json::Json;

use crate::sink::status_code;
use crate::*;

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[test]
fn reads_and_writes_traceparent() {
    let context = SpanContext::from_traceparent(PARENT).unwrap();
    assert_eq!(context.trace_id.to_hex(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(context.span_id.to_hex(), "00f067aa0ba902b7");
    assert!(context.sampled);
    assert_eq!(context.to_traceparent(), PARENT);
    assert!(!SpanContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00").unwrap().sampled);
    // A later version may add fields after the flags; version 00 may not.
    assert!(SpanContext::from_traceparent("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra").is_some());
}

#[test]
fn refuses_malformed_traceparent() {
    for header in [
        "",
        "00",
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e473-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-1",
    ] {
        assert!(SpanContext::from_traceparent(header).is_none(), "{}", header);
    }
}

#[test]
fn ids_differ_and_are_never_zero() {
    let ids = IdSource::seeded(0);
    let first = ids.trace_id();
    let second = ids.trace_id();
    assert!(first != second);
    assert!(ids.span_id() != ids.span_id());
    assert_eq!(TraceId::from_hex(&first.to_hex()), Some(first));
    let random = IdSource::new();
    assert!(random.trace_id() != random.trace_id());
}

fn sample_span() -> Span {
    let context = SpanContext::from_traceparent(PARENT).unwrap();
    let child = SpanContext { span_id: SpanId([1, 2, 3, 4, 5, 6, 7, 8]), ..context };
    let mut span = Span::new(child, Some(context.span_id), "GET /todos/{id}", SpanKind::Server, 1_000, 2_500);
    span.set("http.request.method", "GET").set("http.response.status_code", 500u16).set("http.route", "/todos/{id}");
    span.fail("HttpError", "the disk is full");
    span
}

#[test]
fn encodes_otlp_json() {
    let body = encode_traces(&Resource::service("todo"), &Scope::new("keratine", "0.1.0"), &[sample_span()]);
    let json = Json::parse(&body).unwrap();
    let resource_spans = json.get("resourceSpans").unwrap().at(0).unwrap();
    let service = resource_spans.get("resource").unwrap().get("attributes").unwrap().at(0).unwrap();
    assert_eq!(service.str_field("key").unwrap(), "service.name");
    assert_eq!(service.get("value").unwrap().str_field("stringValue").unwrap(), "todo");
    let scope_spans = resource_spans.get("scopeSpans").unwrap().at(0).unwrap();
    assert_eq!(scope_spans.get("scope").unwrap().str_field("name").unwrap(), "keratine");
    let span = scope_spans.get("spans").unwrap().at(0).unwrap();
    assert_eq!(span.str_field("traceId").unwrap(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(span.str_field("spanId").unwrap(), "0102030405060708");
    assert_eq!(span.str_field("parentSpanId").unwrap(), "00f067aa0ba902b7");
    assert_eq!(span.i64_field("kind").unwrap(), 2);
    assert_eq!(span.str_field("startTimeUnixNano").unwrap(), "1000");
    assert_eq!(span.str_field("endTimeUnixNano").unwrap(), "2500");
    let code = span.get("attributes").unwrap().at(1).unwrap();
    assert_eq!(code.str_field("key").unwrap(), "http.response.status_code");
    assert_eq!(code.get("value").unwrap().str_field("intValue").unwrap(), "500");
    let status = span.get("status").unwrap();
    assert_eq!(status.i64_field("code").unwrap(), 2);
    assert_eq!(status.str_field("message").unwrap(), "the disk is full");
    let event = span.get("events").unwrap().at(0).unwrap();
    assert_eq!(event.str_field("name").unwrap(), "exception");
}

#[test]
fn a_root_span_has_no_parent() {
    let ids = IdSource::seeded(7);
    let context = SpanContext { trace_id: ids.trace_id(), span_id: ids.span_id(), sampled: true };
    let body = encode_traces(&Resource::service("x"), &Scope::new("s", "1"), &[Span::new(context, None, "work", SpanKind::Internal, 5, 3)]);
    let span = Json::parse(&body).unwrap().get("resourceSpans").unwrap().at(0).unwrap().get("scopeSpans").unwrap().at(0).unwrap().get("spans").unwrap().at(0).unwrap().clone();
    assert!(span.get("parentSpanId").is_none());
    assert!(span.get("status").is_none());
    // An end before the start is clamped to the start.
    assert_eq!(span.str_field("endTimeUnixNano").unwrap(), "5");
}

#[test]
fn parses_endpoints() {
    let local = Endpoint::base("http://localhost:4318").unwrap();
    assert_eq!(local, Endpoint { tls: false, host: "localhost".to_string(), port: 4318, path: "/v1/traces".to_string() });
    assert_eq!(local.url(), "http://localhost:4318/v1/traces");
    let remote = Endpoint::base("https://collector.example.com/otlp").unwrap();
    assert!(remote.tls);
    assert_eq!(remote.url(), "https://collector.example.com:443/otlp/v1/traces");
    assert_eq!(Endpoint::traces("https://[::1]:4318/v1/traces").unwrap().url(), "https://[::1]:4318/v1/traces");
    assert_eq!(Endpoint::base("http://collector/otlp/").unwrap().path, "/otlp/v1/traces");
    assert_eq!(Endpoint::base("http://collector").unwrap().port, 80);
    assert_eq!(Endpoint::traces("http://127.0.0.1:4000/v1/traces").unwrap().path, "/v1/traces");
    let v6 = Endpoint::base("http://[::1]:4000").unwrap();
    assert_eq!((v6.host.as_str(), v6.port), ("::1", 4000));
    assert!(Endpoint::base("ftp://collector:4318").is_err());
    assert!(Endpoint::base("http://:4318").is_err());
    assert!(Endpoint::base("http://collector:port").is_err());
    assert!(Endpoint::base("http://[::1:4000").is_err());
}

#[test]
fn reads_status_lines() {
    assert_eq!(status_code(b"HTTP/1.1 200 OK\r\n"), Some(200));
    assert_eq!(status_code(b"HTTP/1.0 415 Unsupported"), Some(415));
    assert_eq!(status_code(b"SSH-2.0-OpenSSH"), None);
    assert_eq!(status_code(b""), None);
}

/// A sink that keeps each body.
#[derive(Clone)]
struct Keeper {
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Sink for Keeper {
    fn send(&mut self, body: &str) -> Result<(), String> {
        self.bodies.lock().unwrap().push(body.to_string());
        Ok(())
    }

    fn describe(&self) -> String {
        "memory".to_string()
    }
}

fn spans_in(body: &str) -> usize {
    let json = Json::parse(body).unwrap();
    let spans = json.get("resourceSpans").unwrap().at(0).unwrap().get("scopeSpans").unwrap().at(0).unwrap().get("spans").unwrap().clone();
    spans.as_array().unwrap().len()
}

#[test]
fn the_exporter_batches_and_flushes() {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 100, max_batch: 3, interval: Duration::from_secs(60) };
    let exporter = Exporter::start_with(Resource::service("t"), Scope::new("s", "1"), keeper.clone(), config);
    for _ in 0..7 {
        exporter.export(sample_span());
    }
    assert!(exporter.flush(Duration::from_secs(10)));
    let bodies = keeper.bodies.lock().unwrap().clone();
    let total: usize = bodies.iter().map(|body: &String| spans_in(body)).sum();
    assert_eq!(total, 7);
    for body in &bodies {
        assert!(spans_in(body) <= 3);
    }
    // A flush with nothing queued returns at once.
    assert!(exporter.flush(Duration::from_secs(10)));
}

#[test]
fn the_exporter_drops_past_its_queue() {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 2, max_batch: 100, interval: Duration::from_secs(60) };
    let exporter = Exporter::start_with(Resource::service("t"), Scope::new("s", "1"), keeper.clone(), config);
    for _ in 0..5 {
        exporter.export(sample_span());
    }
    assert!(exporter.flush(Duration::from_secs(10)));
    let bodies = keeper.bodies.lock().unwrap().clone();
    let total: usize = bodies.iter().map(|body: &String| spans_in(body)).sum();
    assert_eq!(total, 2);
}

#[test]
fn posts_to_a_collector() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let count = stream.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..count]);
            let text = String::from_utf8_lossy(&request).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|line: &str| line.strip_prefix("Content-Length: "))
                    .map(|value: &str| value.parse::<usize>().unwrap())
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break;
                }
            }
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        String::from_utf8(request).unwrap()
    });
    let headers = Headers::new().basic_auth("kera", "kerapw").unwrap().add("X-Tenant", "shop").unwrap();
    let mut sink = HttpSink::new(Endpoint::base(&format!("http://127.0.0.1:{}", port)).unwrap()).headers(headers);
    sink.send("{\"resourceSpans\":[]}").unwrap();
    let request = received.join().unwrap();
    assert!(request.starts_with("POST /v1/traces HTTP/1.1\r\n"));
    assert!(request.contains("Content-Type: application/json\r\n"));
    assert!(request.contains("\r\nAuthorization: Basic a2VyYTprZXJhcHc=\r\nX-Tenant: shop\r\n\r\n"), "{}", request);
    assert!(request.ends_with("\r\n\r\n{\"resourceSpans\":[]}"));
}

#[test]
fn basic_auth_is_base64_of_user_and_password() {
    // RFC 7617's example.
    let headers = Headers::new().basic_auth("Aladdin", "open sesame").unwrap();
    assert_eq!(headers.get("authorization"), Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="));
    assert_eq!(Headers::new().basic_auth("a", "").unwrap().get("Authorization"), Some("Basic YTo="));
    assert_eq!(Headers::new().basic_auth("ab", "").unwrap().get("Authorization"), Some("Basic YWI6"));
    assert!(Headers::new().basic_auth("a:b", "c").is_err());
}

#[test]
fn reads_otel_exporter_otlp_headers() {
    let headers = Headers::parse(" Authorization = Basic%20a2VyYTprZXJhcHc= , x-tenant=shop%2Cnorth,, ").unwrap();
    assert_eq!(headers.len(), 2);
    assert_eq!(headers.get("Authorization"), Some("Basic a2VyYTprZXJhcHc="));
    assert_eq!(headers.get("X-Tenant"), Some("shop,north"));
    // A value may hold an =; only the first one splits.
    assert_eq!(Headers::parse("api-key=abc==").unwrap().get("api-key"), Some("abc=="));
    assert!(Headers::parse("").unwrap().is_empty());
    assert!(Headers::parse("Authorization").is_err());
    assert!(Headers::parse("a=%zz").is_err());
    assert!(Headers::parse("a=%4").is_err());
    assert!(Headers::parse("a=%FF").is_err());
}

#[test]
fn a_header_cannot_add_a_line_or_replace_the_framing() {
    assert!(Headers::new().add("X-Tenant", "shop\r\nX-Admin: yes").is_err());
    assert!(Headers::parse("X-Tenant=shop%0D%0AX-Admin: yes").is_err());
    assert!(Headers::new().add("X Tenant", "shop").is_err());
    assert!(Headers::new().add("X-Tenant:", "shop").is_err());
    assert!(Headers::new().add("", "shop").is_err());
    assert!(Headers::new().add("Content-Length", "0").is_err());
    assert!(Headers::new().add("host", "elsewhere").is_err());
    assert!(Headers::new().add("X-Tenant", "a\tb").is_ok());
}

#[test]
fn a_later_header_replaces_one_of_the_same_name() {
    let common = Headers::parse("Authorization=Basic%20one,X-Tenant=shop").unwrap();
    let traces = Headers::parse("authorization=Basic%20two").unwrap();
    let merged = common.with(&traces);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged.get("Authorization"), Some("Basic two"));
    assert_eq!(merged.get("X-Tenant"), Some("shop"));
    // Debug names the headers and never shows a value, which may be a secret.
    assert_eq!(format!("{:?}", merged), "Headers(X-Tenant, authorization)");
}

#[test]
fn a_missing_collector_is_an_error_not_a_panic() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut sink = HttpSink::new(Endpoint::base(&format!("http://127.0.0.1:{}", port)).unwrap()).timeout(Duration::from_secs(1));
    assert!(sink.send("{}").is_err());
}

#[test]
fn tls_to_a_server_that_is_not_tls_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answered = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 1024];
        let _ = stream.read(&mut buffer);
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
    });
    let endpoint = Endpoint::base(&format!("https://127.0.0.1:{}", port)).unwrap();
    let mut sink = HttpSink::new(endpoint).timeout(Duration::from_secs(2));
    let error = sink.send("{}").unwrap_err();
    assert!(error.starts_with("TLS with 127.0.0.1 failed"), "{}", error);
    answered.join().unwrap();
}

#[test]
fn a_missing_ca_file_is_an_error_before_connecting() {
    let endpoint = Endpoint::base("https://127.0.0.1:1").unwrap();
    let mut sink = HttpSink::new(endpoint).ca_file("/nonexistent/ca.pem");
    let error = sink.send("{}").unwrap_err();
    assert!(error.starts_with("cannot read the certificates to trust: cannot read /nonexistent/ca.pem: "), "{}", error);
}

#[test]
fn a_histogram_counts_into_buckets() {
    let mut histogram = Histogram::new(&[0.1, 1.0]);
    for value in [0.05, 0.1, 0.5, 3.0, f64::NAN] {
        histogram.record(value);
    }
    let point = histogram.point(&[("k".to_string(), Value::from("v"))], 10, 20);
    assert_eq!(point.count, 4);
    assert_eq!(point.bucket_counts, vec![2, 1, 1]);
    assert_eq!((point.min, point.max), (0.05, 3.0));
    assert!((point.sum - 3.65).abs() < 1e-9);
}

#[test]
fn encodes_otlp_json_metrics() {
    let mut histogram = Histogram::new(&DURATION_BOUNDS);
    histogram.record(0.02);
    let attributes = vec![("http.route".to_string(), Value::from("/todos"))];
    let metrics = vec![
        Metric::new("http.server.request.duration", "", "s", MetricData::Histogram(vec![histogram.point(&attributes, 1, 2)])),
        Metric::new(
            "db.client.connection.count",
            "Connections",
            "{connection}",
            MetricData::Sum { points: vec![NumberPoint { attributes: vec![], start_unix_nano: 1, time_unix_nano: 2, value: Number::Int(3) }], monotonic: false },
        ),
        Metric::new("load", "", "", MetricData::Gauge(vec![NumberPoint { attributes: vec![], start_unix_nano: 0, time_unix_nano: 2, value: Number::Double(0.5) }])),
    ];
    let body = encode_metrics(&Resource::service("todo"), &Scope::new("keratine", "0.1.0"), &metrics);
    let json = Json::parse(&body).unwrap();
    let list = json.get("resourceMetrics").unwrap().at(0).unwrap().get("scopeMetrics").unwrap().at(0).unwrap().get("metrics").unwrap().clone();
    let duration = list.at(0).unwrap();
    assert_eq!(duration.str_field("unit").unwrap(), "s");
    let histogram = duration.get("histogram").unwrap();
    assert_eq!(histogram.i64_field("aggregationTemporality").unwrap(), 2);
    let point = histogram.get("dataPoints").unwrap().at(0).unwrap();
    assert_eq!(point.str_field("count").unwrap(), "1");
    assert_eq!(point.get("bucketCounts").unwrap().as_array().unwrap().len(), 15);
    assert_eq!(point.get("bucketCounts").unwrap().at(2).unwrap().as_str(), Some("1"));
    assert_eq!(point.get("explicitBounds").unwrap().at(0).unwrap().as_f64(), Some(0.005));
    let sum = list.at(1).unwrap().get("sum").unwrap();
    assert_eq!(sum.bool_field("isMonotonic").unwrap(), false);
    assert_eq!(sum.get("dataPoints").unwrap().at(0).unwrap().str_field("asInt").unwrap(), "3");
    let gauge = list.at(2).unwrap().get("gauge").unwrap().get("dataPoints").unwrap().at(0).unwrap().clone();
    assert_eq!(gauge.f64_field("asDouble").unwrap(), 0.5);
    assert!(gauge.get("startTimeUnixNano").is_none());
}

#[test]
fn the_metric_exporter_sends_what_it_is_given() {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let exporter = MetricExporter::start(Resource::service("t"), Scope::new("s", "1"), keeper.clone(), Duration::from_secs(60), || {
        vec![Metric::new("up", "", "", MetricData::Gauge(vec![NumberPoint { attributes: vec![], start_unix_nano: 0, time_unix_nano: 1, value: Number::Int(1) }]))]
    });
    assert!(exporter.export_now());
    let bodies = keeper.bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("\"name\":\"up\""));
}

#[test]
fn finds_the_metrics_endpoint_beside_the_traces_one() {
    let traces = Endpoint::base("http://localhost:4000/otlp").unwrap();
    assert_eq!(traces.sibling("metrics").unwrap().path, "/otlp/v1/metrics");
    assert_eq!(Endpoint::base_for("http://localhost:4000", "metrics").unwrap().path, "/v1/metrics");
    assert!(Endpoint::traces("http://localhost:4000/custom").unwrap().sibling("metrics").is_none());
}

fn sample_record(logger: &str, body: &str) -> LogRecord {
    let context = SpanContext::from_traceparent(PARENT).unwrap();
    let mut record = LogRecord::new(1_000, Severity::Error, logger, body);
    record.trace_id = Some(context.trace_id);
    record.span_id = Some(context.span_id);
    record.set("exception.type", "HttpError").set("exception.message", "the disk is full");
    record
}

#[test]
fn encodes_otlp_json_logs() {
    let mut info = LogRecord::new(2_000, Severity::Info, "todo", "started");
    info.observed_time_unix_nano = 2_500;
    let records = [sample_record("keratine.app", "GET /todos failed"), info, sample_record("keratine.app", "again")];
    let json = Json::parse(&encode_logs(&Resource::service("todo"), &records)).unwrap();
    let resource_logs = json.get("resourceLogs").unwrap().at(0).unwrap();
    let service = resource_logs.get("resource").unwrap().get("attributes").unwrap().at(0).unwrap();
    assert_eq!(service.get("key").unwrap().as_str(), Some("service.name"));
    // One scope per logger, in the order of their first records.
    let scopes = resource_logs.get("scopeLogs").unwrap();
    assert_eq!(scopes.as_array().unwrap().len(), 2);
    let app = scopes.at(0).unwrap();
    assert_eq!(app.get("scope").unwrap().get("name").unwrap().as_str(), Some("keratine.app"));
    assert_eq!(app.get("logRecords").unwrap().as_array().unwrap().len(), 2);
    let first = app.get("logRecords").unwrap().at(0).unwrap();
    assert_eq!(first.get("timeUnixNano").unwrap().as_str(), Some("1000"));
    assert_eq!(first.get("severityNumber").unwrap().as_i64(), Some(17));
    assert_eq!(first.get("severityText").unwrap().as_str(), Some("ERROR"));
    assert_eq!(first.get("body").unwrap().get("stringValue").unwrap().as_str(), Some("GET /todos failed"));
    assert_eq!(first.get("traceId").unwrap().as_str(), Some("4bf92f3577b34da6a3ce929d0e0e4736"));
    assert_eq!(first.get("spanId").unwrap().as_str(), Some("00f067aa0ba902b7"));
    let attribute = first.get("attributes").unwrap().at(0).unwrap();
    assert_eq!(attribute.get("key").unwrap().as_str(), Some("exception.type"));
    assert_eq!(attribute.get("value").unwrap().get("stringValue").unwrap().as_str(), Some("HttpError"));
    // A record outside a trace has no ids.
    let todo = scopes.at(1).unwrap();
    assert_eq!(todo.get("scope").unwrap().get("name").unwrap().as_str(), Some("todo"));
    let plain = todo.get("logRecords").unwrap().at(0).unwrap();
    assert_eq!(plain.get("severityNumber").unwrap().as_i64(), Some(9));
    assert_eq!(plain.get("observedTimeUnixNano").unwrap().as_str(), Some("2500"));
    assert!(plain.get("traceId").is_none());
    assert!(plain.get("spanId").is_none());
}

fn records_in(body: &str) -> usize {
    let json = Json::parse(body).unwrap();
    let scopes = json.get("resourceLogs").unwrap().at(0).unwrap().get("scopeLogs").unwrap().clone();
    let mut total = 0;
    for scope in scopes.as_array().unwrap() {
        total += scope.get("logRecords").unwrap().as_array().unwrap().len();
    }
    total
}

#[test]
fn the_log_exporter_batches_and_flushes() {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 100, max_batch: 2, interval: Duration::from_secs(60) };
    let exporter = LogExporter::start_with(Resource::service("t"), keeper.clone(), config);
    for i in 0..5 {
        exporter.export(sample_record("a", &format!("record {}", i)));
    }
    assert!(exporter.flush(Duration::from_secs(10)));
    let bodies = keeper.bodies.lock().unwrap().clone();
    let total: usize = bodies.iter().map(|body: &String| records_in(body)).sum();
    assert_eq!(total, 5);
    for body in &bodies {
        assert!(records_in(body) <= 2);
    }
}

#[test]
fn finds_the_logs_endpoint_beside_the_traces_one() {
    let traces = Endpoint::base("http://localhost:4000").unwrap();
    assert_eq!(traces.sibling("logs").unwrap().path, "/v1/logs");
    assert_eq!(Endpoint::base_for("http://localhost:4000/otlp/", "logs").unwrap().path, "/otlp/v1/logs");
}
