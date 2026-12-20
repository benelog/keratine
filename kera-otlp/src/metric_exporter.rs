use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::{encode_metrics, Metric, Resource, Scope, Sink};

type Producer = Box<dyn Fn() -> Vec<Metric> + Send + Sync>;

struct Shared {
    resource: Resource,
    scope: Scope,
    sink: Mutex<Box<dyn Sink>>,
    produce: Producer,
    failing: AtomicBool,
}

/// Asks a producer for its metrics every `interval`, from a thread of its own, and sends them.
///
/// Sums and histograms are cumulative, so a batch that doesn't arrive loses no count: the next one carries it.
/// Clones share one thread, which lives as long as the process.
#[derive(Clone)]
pub struct MetricExporter {
    shared: Arc<Shared>,
}

impl MetricExporter {
    pub fn start<S, P>(resource: Resource, scope: Scope, sink: S, interval: Duration, produce: P) -> MetricExporter
    where
        S: Sink + 'static,
        P: Fn() -> Vec<Metric> + Send + Sync + 'static,
    {
        let sink: Box<dyn Sink> = Box::new(sink);
        let produce: Producer = Box::new(produce);
        let shared = Arc::new(Shared { resource, scope, sink: Mutex::new(sink), produce, failing: AtomicBool::new(false) });
        let worker = shared.clone();
        let interval = interval.max(Duration::from_millis(100));
        // The handle is dropped, which detaches the thread.
        let _ = thread::spawn(move || loop {
            thread::sleep(interval);
            send(&worker);
        });
        MetricExporter { shared }
    }

    /// Asks for the metrics and sends them now, on this thread, as a program does before it ends.
    /// Returns whether the sink took them.
    pub fn export_now(&self) -> bool {
        send(&self.shared)
    }
}

fn send(shared: &Shared) -> bool {
    let metrics = (shared.produce)();
    if metrics.is_empty() {
        return true;
    }
    let body = encode_metrics(&shared.resource, &shared.scope, &metrics);
    let mut sink = shared.sink.lock().unwrap();
    match sink.send(&body) {
        Ok(()) => {
            if shared.failing.swap(false, Ordering::Relaxed) {
                let _ = writeln!(std::io::stderr(), "kera-otlp: sending metrics to {} again", sink.describe());
            }
            true
        }
        Err(message) => {
            // Said once, not once an interval, as for spans.
            if !shared.failing.swap(true, Ordering::Relaxed) {
                let _ = writeln!(std::io::stderr(), "kera-otlp: cannot send metrics to {}, until it answers: {}", sink.describe(), message);
            }
            false
        }
    }
}
