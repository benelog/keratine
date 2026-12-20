use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::Sink;

/// How an exporter batches.
#[derive(Clone, Debug)]
pub struct ExporterConfig {
    /// Items waiting beyond this many are dropped, so a collector that is down can't grow the process.
    pub max_queue: usize,
    /// The most items in one request.
    pub max_batch: usize,
    /// How long an item waits for others before its batch is sent.
    pub interval: Duration,
}

impl Default for ExporterConfig {
    fn default() -> ExporterConfig {
        ExporterConfig { max_queue: 4096, max_batch: 512, interval: Duration::from_millis(500) }
    }
}

/// Turns one batch into the body of an export request.
pub(crate) type Encode<T> = Box<dyn Fn(&[T]) -> String + Send>;

struct State<T> {
    queue: Vec<T>,
    /// Items dropped because the queue was full, since the last report.
    dropped: u64,
    /// Bumped by each `flush`; the worker sets `flushed` to it once everything queued before it is sent.
    flush_wanted: u64,
    flushed: u64,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    /// The worker waits on it for items or a flush.
    wake: Condvar,
    /// `flush` waits on it for the worker.
    done: Condvar,
    config: ExporterConfig,
}

/// Sends items to a `Sink` from a thread of its own, in batches, and drops them rather than block the caller: spans
/// for `Exporter`, log records for `LogExporter`.
///
/// Clones share one queue and one thread, which lives as long as the process.
/// Its own trouble goes to standard error and never to a logger, so a collector that is down can't feed its failure
/// back into the logs that it fails to take.
pub(crate) struct Batcher<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Clone for Batcher<T> {
    fn clone(&self) -> Batcher<T> {
        Batcher { shared: self.shared.clone() }
    }
}

impl<T: Send + 'static> Batcher<T> {
    /// Starts the thread. `what` names the items in its messages, such as `spans`.
    pub(crate) fn start<S: Sink + 'static>(what: &'static str, encode: Encode<T>, sink: S, config: ExporterConfig) -> Batcher<T> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { queue: Vec::new(), dropped: 0, flush_wanted: 0, flushed: 0 }),
            wake: Condvar::new(),
            done: Condvar::new(),
            config,
        });
        let worker = shared.clone();
        // The handle is dropped, which detaches the thread.
        let _ = thread::spawn(move || run(worker, what, encode, sink));
        Batcher { shared }
    }

    /// Queues an item. It never blocks on the network; past `max_queue` the item is dropped and counted.
    pub(crate) fn add(&self, item: T) {
        let mut state = self.shared.state.lock().unwrap();
        if state.queue.len() >= self.shared.config.max_queue {
            state.dropped += 1;
            return;
        }
        state.queue.push(item);
        let full = state.queue.len() >= self.shared.config.max_batch;
        drop(state);
        if full {
            self.shared.wake.notify_one();
        }
    }

    /// Sends what is queued now and waits for it, up to `timeout`. Returns whether it was all handed to the sink,
    /// which may still have failed to deliver it.
    pub(crate) fn flush(&self, timeout: Duration) -> bool {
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

fn run<T, S: Sink>(shared: Arc<Shared<T>>, what: &'static str, encode: Encode<T>, mut sink: S) {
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
            let batch: Vec<T> = state.queue.drain(..).collect();
            let dropped = state.dropped;
            state.dropped = 0;
            (batch, dropped, state.flush_wanted)
        };
        // Its messages ignore a standard error that can't be written, as on a full disk, where `eprintln!` would panic
        // and end the program (#74).
        if dropped > 0 {
            let _ = writeln!(std::io::stderr(), "kera-otlp: dropped {} {}, as {} were already waiting", dropped, what, shared.config.max_queue);
        }
        for chunk in batch.chunks(shared.config.max_batch.max(1)) {
            match sink.send(&encode(chunk)) {
                Ok(()) => {
                    if failing {
                        let _ = writeln!(std::io::stderr(), "kera-otlp: sending {} to {} again", what, sink.describe());
                        failing = false;
                    }
                }
                Err(message) => {
                    // Said once, not once a batch: a collector that isn't running is common in development.
                    if !failing {
                        let _ = writeln!(std::io::stderr(), "kera-otlp: cannot send {} to {}, dropping them until it answers: {}", what, sink.describe(), message);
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
