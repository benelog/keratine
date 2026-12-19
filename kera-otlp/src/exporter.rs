use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::{encode_traces, Resource, Scope, Sink, Span};

/// How an exporter batches.
#[derive(Clone, Debug)]
pub struct ExporterConfig {
    /// Spans waiting beyond this many are dropped, so a collector that is down can't grow the process.
    pub max_queue: usize,
    /// The most spans in one request.
    pub max_batch: usize,
    /// How long a span waits for others before its batch is sent.
    pub interval: Duration,
}

impl Default for ExporterConfig {
    fn default() -> ExporterConfig {
        ExporterConfig { max_queue: 4096, max_batch: 512, interval: Duration::from_millis(500) }
    }
}

struct State {
    queue: Vec<Span>,
    /// Spans dropped because the queue was full, since the last report.
    dropped: u64,
    /// Bumped by each `flush`; the worker sets `flushed` to it once everything queued before it is sent.
    flush_wanted: u64,
    flushed: u64,
}

struct Shared {
    state: Mutex<State>,
    /// The worker waits on it for spans or a flush.
    wake: Condvar,
    /// `flush` waits on it for the worker.
    done: Condvar,
    config: ExporterConfig,
}

/// Sends spans to a `Sink` from a thread of its own, in batches, and drops them rather than block the caller.
///
/// Clones share one queue and one thread. The thread lives as long as the process, which is what a server needs;
/// a program that ends calls `flush` first.
#[derive(Clone)]
pub struct Exporter {
    shared: Arc<Shared>,
}

impl Exporter {
    /// Starts the thread that sends to `sink`, with the default batching.
    pub fn start<S: Sink + 'static>(resource: Resource, scope: Scope, sink: S) -> Exporter {
        Exporter::start_with(resource, scope, sink, ExporterConfig::default())
    }

    pub fn start_with<S: Sink + 'static>(resource: Resource, scope: Scope, sink: S, config: ExporterConfig) -> Exporter {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { queue: Vec::new(), dropped: 0, flush_wanted: 0, flushed: 0 }),
            wake: Condvar::new(),
            done: Condvar::new(),
            config,
        });
        let worker = shared.clone();
        // The handle is dropped, which detaches the thread.
        let _ = thread::spawn(move || run(worker, resource, scope, sink));
        Exporter { shared }
    }

    /// Queues a finished span. It never blocks on the network; past `max_queue` the span is dropped and counted.
    pub fn export(&self, span: Span) {
        let mut state = self.shared.state.lock().unwrap();
        if state.queue.len() >= self.shared.config.max_queue {
            state.dropped += 1;
            return;
        }
        state.queue.push(span);
        let full = state.queue.len() >= self.shared.config.max_batch;
        drop(state);
        if full {
            self.shared.wake.notify_one();
        }
    }

    /// Sends what is queued now and waits for it, up to `timeout`. Returns whether it was all handed to the sink,
    /// which may still have failed to deliver it.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.state.lock().unwrap();
        state.flush_wanted += 1;
        let wanted = state.flush_wanted;
        self.shared.wake.notify_one();
        while state.flushed < wanted {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self.shared.done.wait_timeout(state, deadline - now).unwrap().0;
        }
        true
    }
}

fn run<S: Sink>(shared: Arc<Shared>, resource: Resource, scope: Scope, mut sink: S) {
    let mut failing = false;
    loop {
        let (batch, dropped, flush) = {
            let mut state = shared.state.lock().unwrap();
            let deadline = Instant::now() + shared.config.interval;
            loop {
                if state.queue.len() >= shared.config.max_batch || state.flush_wanted > state.flushed {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                state = shared.wake.wait_timeout(state, deadline - now).unwrap().0;
            }
            let batch: Vec<Span> = state.queue.drain(..).collect();
            let dropped = state.dropped;
            state.dropped = 0;
            (batch, dropped, state.flush_wanted)
        };
        if dropped > 0 {
            eprintln!("kera-otlp: dropped {} spans, as {} were already waiting", dropped, shared.config.max_queue);
        }
        for chunk in batch.chunks(shared.config.max_batch.max(1)) {
            match sink.send(&encode_traces(&resource, &scope, chunk)) {
                Ok(()) => {
                    if failing {
                        eprintln!("kera-otlp: sending spans to {} again", sink.describe());
                        failing = false;
                    }
                }
                Err(message) => {
                    // Said once, not once a batch: a collector that isn't running is common in development.
                    if !failing {
                        eprintln!("kera-otlp: cannot send spans to {}, dropping them until it answers: {}", sink.describe(), message);
                        failing = true;
                    }
                }
            }
        }
        let mut state = shared.state.lock().unwrap();
        if flush > state.flushed {
            state.flushed = flush;
            drop(state);
            shared.done.notify_all();
        }
    }
}
