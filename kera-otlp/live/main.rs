//! Posts one span to an OTLP/HTTP collector and says whether it took it: `live_check URL [CA_FILE]`, where URL is a
//! base such as `https://collector.example.com:4318`, and CA_FILE a PEM file to trust in place of the system's bundle.
//! It exits with 1 on any failure.

use kera_otlp::{encode_traces, now_nanos, Endpoint, HttpSink, IdSource, Resource, Scope, Sink, Span, SpanContext, SpanKind};

fn check(url: &str, ca_file: Option<&String>) -> Result<String, String> {
    let endpoint = Endpoint::base(url)?;
    let mut sink = HttpSink::new(endpoint);
    if let Some(path) = ca_file {
        sink = sink.ca_file(path);
    }
    let ids = IdSource::new();
    let context = SpanContext { trace_id: ids.trace_id(), span_id: ids.span_id(), sampled: true };
    let end = now_nanos();
    let span = Span::new(context, None, "live check", SpanKind::Internal, end.saturating_sub(1_000_000), end);
    sink.send(&encode_traces(&Resource::service("kera-otlp-live-check"), &Scope::new("kera-otlp", "0.1.0"), &[span]))?;
    Ok(format!("{} took trace {}", sink.describe(), context.trace_id.to_hex()))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let url = match args.get(1) {
        Some(url) => url.clone(),
        None => {
            println!("usage: live_check URL [CA_FILE]");
            std::process::exit(1);
        }
    };
    match check(&url, args.get(2)) {
        Ok(message) => println!("{}", message),
        Err(message) => {
            println!("{}", message);
            std::process::exit(1);
        }
    }
}
