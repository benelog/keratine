use std::time::Duration;

use crate::batcher::{Batcher, Encode};
use crate::{encode_logs, encode_traces, ExporterConfig, LogRecord, Resource, Scope, Sink, Span};

/// Sends spans to a `Sink` from a thread of its own, in batches, and drops them rather than block the caller.
///
/// Clones share one queue and one thread. The thread lives as long as the process, which is what a server needs;
/// a program that ends calls `flush` first.
#[derive(Clone)]
pub struct Exporter {
    batcher: Batcher<Span>,
}

impl Exporter {
    /// Starts the thread that sends to `sink`, with the default batching.
    pub fn start<S: Sink + 'static>(resource: Resource, scope: Scope, sink: S) -> Exporter {
        Exporter::start_with(resource, scope, sink, ExporterConfig::default())
    }

    pub fn start_with<S: Sink + 'static>(resource: Resource, scope: Scope, sink: S, config: ExporterConfig) -> Exporter {
        let encode: Encode<Span> = Box::new(move |spans: &[Span]| encode_traces(&resource, &scope, spans));
        Exporter { batcher: Batcher::start("spans", encode, sink, config) }
    }

    /// Queues a finished span. It never blocks on the network; past `max_queue` the span is dropped and counted.
    pub fn export(&self, span: Span) {
        self.batcher.add(span);
    }

    /// Sends what is queued now and waits for it, up to `timeout`. Returns whether it was all handed to the sink,
    /// which may still have failed to deliver it.
    pub fn flush(&self, timeout: Duration) -> bool {
        self.batcher.flush(timeout)
    }
}

/// Sends log records to a `Sink` as `Exporter` sends spans: from a thread of its own, in batches, dropping them rather
/// than block the thread that logged.
///
/// Its own failures go to standard error, never to a logger, so that a collector that is down can't feed its
/// failure back into the logs it fails to take.
#[derive(Clone)]
pub struct LogExporter {
    batcher: Batcher<LogRecord>,
}

impl LogExporter {
    pub fn start<S: Sink + 'static>(resource: Resource, sink: S) -> LogExporter {
        LogExporter::start_with(resource, sink, ExporterConfig::default())
    }

    pub fn start_with<S: Sink + 'static>(resource: Resource, sink: S, config: ExporterConfig) -> LogExporter {
        let encode: Encode<LogRecord> = Box::new(move |records: &[LogRecord]| encode_logs(&resource, records));
        LogExporter { batcher: Batcher::start("log records", encode, sink, config) }
    }

    /// Queues a record. It never blocks on the network; past `max_queue` the record is dropped and counted.
    pub fn export(&self, record: LogRecord) {
        self.batcher.add(record);
    }

    pub fn flush(&self, timeout: Duration) -> bool {
        self.batcher.flush(timeout)
    }
}
