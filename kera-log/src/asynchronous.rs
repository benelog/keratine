use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::appender::Appender;
use crate::level::Level;
use crate::logger::{report, Record, Slot};

/// How many records `Async` holds by default before its policy for a full queue applies.
const DEFAULT_CAPACITY: usize = 8192;

/// How often, at most, `Async` says on standard error how many records it dropped.
const REPORT_EVERY_MILLIS: u64 = 1000;

/// How long the writer gathers records before it takes the queue, unless it fills to half, a flush is wanted or the
/// `Async` is dropped; it is also the longest that a record waits for a writer that isn't busy writing.
const GATHER_MILLIS: u64 = 10;

/// What `Async` does with a record that finds its queue full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenFull {
    /// The logging thread waits for room, so nothing is lost and the program goes as fast as the appender writes.
    Wait,
    /// The record is dropped and counted, so the logging thread never waits.
    Drop,
    /// Records below the level are dropped and counted, and those at it or above wait, as Logback's `AsyncAppender`
    /// does by default. `DropBelow(Level::Warn)` is `Async`'s default.
    DropBelow(Level),
}

/// A record whose parts were copied where it was logged, so that its time, thread and context fields are those of
/// the moment it was made.
struct Queued {
    time_millis: u64,
    level: Level,
    logger: String,
    thread: String,
    message: String,
    fields: Vec<(String, String)>,
    attributes: Vec<(String, String)>,
}

impl Queued {
    /// Copies with `String::from`, since `to_string` on a `&str` goes through `Display` and its formatter (#70).
    fn of(record: &Record<'_>) -> Queued {
        let mut attributes = Vec::with_capacity(record.attributes.len());
        for (key, value) in record.attributes {
            attributes.push((String::from(*key), String::from(*value)));
        }
        Queued {
            time_millis: record.time_millis,
            level: record.level,
            logger: String::from(record.logger),
            thread: String::from(record.thread),
            message: String::from(record.message),
            fields: record.fields.to_vec(),
            attributes,
        }
    }
}

struct State {
    queue: Vec<Queued>,
    /// Records dropped since the writer last took the queue.
    dropped: u64,
    /// Records dropped since the appender was made.
    dropped_in_all: u64,
    /// Threads waiting for room, so that the writer wakes them only when there are some.
    waiting: usize,
    /// Bumped by each `flush`; the writer sets `flushed` to it once everything queued before it is written.
    flush_wanted: u64,
    flushed: u64,
    /// The latest flush's deadline, which bounds the wrapped appender's own flush.
    flush_deadline: Option<Instant>,
    /// Whether everything that the last flush covered was written.
    flush_complete: bool,
    /// Set when the `Async` is dropped: the writer writes what is queued and ends.
    closed: bool,
    /// Whether the writer sleeps with no timeout, so that the next record has to wake it.
    asleep: bool,
    /// Whether the queue reached half its capacity since the writer last took it, and the writer was woken for it.
    hurry: bool,
    /// How long the writer gathers records: `GATHER_MILLIS` but in tests.
    gather: Duration,
    /// How many records woke the writer, since the appender was made.
    woken: u64,
}

struct Shared {
    state: Mutex<State>,
    /// The writer waits on it for records, a flush or the close.
    wake: Condvar,
    /// A logging thread waits on it for room in a full queue.
    room: Condvar,
    /// `flush` waits on it for the writer.
    done: Condvar,
    /// The wrapped appender, with its failures reported once, as the logger reports its own appenders'.
    slot: Slot,
}

impl Shared {
    /// The lock, which is never poisoned: Rattle has no unwinding, so a thread that panics holding it ends the process.
    fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Writes another appender's records from a thread of its own, as Jetty's `AsyncRequestLogWriter` and Logback's
/// `AsyncAppender` do, so the thread that logs only copies the record into a bounded queue.
///
/// ```ignore
/// Logger::builder()
///     .appender(Async::new(Console::new()))
///     .appender(Async::new(RollingFile::new("logs/todo.log").daily()).capacity(8192).when_full(WhenFull::Wait))
///     .build();
/// ```
///
/// The record's parts are copied where it is logged, and the appender lays it out on the writer's thread and writes
/// what was queued with one `append_all`, which `Console` and `RollingFile` make one write. Records keep their order.
/// The writer gathers records for 10 milliseconds before it takes the queue, so a burst wakes it once at most, and a
/// record waits that long, or until the write before it ends, unless the queue fills to half or a flush is wanted.
/// The queue holds 8,192 records unless `capacity` says otherwise, and `when_full` says what a record that finds it full
/// does, `WhenFull::DropBelow(Level::Warn)` by default: an `INFO` request line is dropped and counted rather than slow
/// the server, and a warning or an error waits. What was dropped is said on standard error, at most once a second.
///
/// `Logger::flush` waits until what was queued is written, and dropping the `Async`, with the last clone of its
/// logger, writes what is queued and ends the thread. A record queued when the process ends otherwise is lost, as
/// one logged just before a crash is.
///
/// An appender that reads the thread it is called on, as `keratine-otel`'s `Otel` reads the request's trace, would
/// read the writer's here; `Otel` only queues, so it needs no `Async`.
pub struct Async {
    shared: Arc<Shared>,
    capacity: usize,
    when_full: WhenFull,
    /// The writer, or `None` if Linux refused the thread, when records are written by the thread that logs them.
    writer: Option<JoinHandle<()>>,
}

impl Async {
    /// Starts the thread that writes `appender`'s records, named `kera-log`.
    pub fn new<A: Appender + 'static>(appender: A) -> Async {
        Async::start(appender, Duration::from_millis(GATHER_MILLIS))
    }

    /// An `Async` whose writer gathers records for `gather` in place of `GATHER_MILLIS`, so that a test can tell a wake
    /// from the end of the gathering.
    #[cfg(test)]
    pub(crate) fn gathering<A: Appender + 'static>(appender: A, gather: Duration) -> Async {
        Async::start(appender, gather)
    }

    fn start<A: Appender + 'static>(appender: A, gather: Duration) -> Async {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: Vec::new(),
                dropped: 0,
                dropped_in_all: 0,
                waiting: 0,
                flush_wanted: 0,
                flushed: 0,
                flush_deadline: None,
                flush_complete: true,
                closed: false,
                asleep: false,
                hurry: false,
                gather,
                woken: 0,
            }),
            wake: Condvar::new(),
            room: Condvar::new(),
            done: Condvar::new(),
            slot: Slot::new(Box::new(appender)),
        });
        let worker = shared.clone();
        let writer = match thread::Builder::new().name("kera-log".to_string()).spawn(move || run(worker)) {
            Ok(writer) => Some(writer),
            Err(error) => {
                report(&format!(
                    "cannot start a thread for the {} appender, so records are written as they are logged: {}",
                    shared.slot.appender.name(),
                    error
                ));
                None
            }
        };
        Async { shared, capacity: DEFAULT_CAPACITY, when_full: WhenFull::DropBelow(Level::Warn), writer }
    }

    /// Holds up to `records` in the queue, at least one; 8,192 by default.
    pub fn capacity(mut self, records: usize) -> Async {
        self.capacity = records.max(1);
        self
    }

    /// What a record that finds the queue full does; `WhenFull::DropBelow(Level::Warn)` by default.
    pub fn when_full(mut self, policy: WhenFull) -> Async {
        self.when_full = policy;
        self
    }

    /// How many records were dropped because the queue was full, since the appender was made.
    pub fn dropped(&self) -> u64 {
        self.shared.lock().dropped_in_all
    }

    /// How many records woke the writer, since the appender was made.
    #[cfg(test)]
    pub(crate) fn wakes(&self) -> u64 {
        self.shared.lock().woken
    }

    /// Whether the writer sleeps with no timeout, waiting for a record to wake it.
    #[cfg(test)]
    pub(crate) fn sleeping(&self) -> bool {
        self.shared.lock().asleep
    }

    fn waits(&self, level: Level) -> bool {
        match self.when_full {
            WhenFull::Wait => true,
            WhenFull::Drop => false,
            WhenFull::DropBelow(threshold) => threshold.takes(level),
        }
    }
}

impl Appender for Async {
    fn name(&self) -> String {
        self.shared.slot.appender.name()
    }

    /// Queues a copy of the record, or applies `when_full`; it fails only if there is no writer and the wrapped
    /// appender fails.
    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        if self.writer.is_none() {
            return self.shared.slot.appender.append(record);
        }
        let queued = Queued::of(record);
        let mut state = self.shared.lock();
        if state.queue.len() >= self.capacity {
            if !self.waits(record.level) {
                state.dropped = state.dropped.saturating_add(1);
                state.dropped_in_all = state.dropped_in_all.saturating_add(1);
                return Ok(());
            }
            state.waiting = state.waiting.saturating_add(1);
            while state.queue.len() >= self.capacity {
                state = match self.shared.room.wait(state) {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            state.waiting = state.waiting.saturating_sub(1);
        }
        state.queue.push(queued);
        // A writer that gathers takes the queue when its time is up, so a record wakes it only if it sleeps with no
        // timeout, or if the queue has reached half its capacity, once until the writer takes it.
        let half = !state.hurry && state.queue.len().saturating_mul(2) >= self.capacity;
        if half {
            state.hurry = true;
        }
        let wake = state.asleep || half;
        if wake {
            state.asleep = false;
            state.woken = state.woken.saturating_add(1);
        }
        drop(state);
        if wake {
            self.shared.wake.notify_one();
        }
        Ok(())
    }

    /// Waits until everything queued before the call is written and the wrapped appender has flushed it.
    fn flush(&self, timeout: Duration) -> bool {
        if self.writer.is_none() {
            return self.shared.slot.appender.flush(timeout);
        }
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.lock();
        state.flush_wanted = state.flush_wanted.saturating_add(1);
        state.flush_deadline = Some(deadline);
        let wanted = state.flush_wanted;
        self.shared.wake.notify_one();
        while state.flushed < wanted {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = match self.shared.done.wait_timeout(state, deadline - now) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        state.flush_complete
    }
}

/// Writes what is queued and ends the writer.
impl Drop for Async {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            self.shared.lock().closed = true;
            self.shared.wake.notify_one();
            let _ = writer.join();
        }
    }
}

/// The writer: takes the whole queue at once, hands it to the appender, and answers flushes, until it is closed and
/// the queue is empty.
///
/// It takes the queue at most once each `gather`, counted from its last take, so that the records of a burst wait for
/// one another and no record wakes it; when a whole `gather` brings nothing, it sleeps until a record wakes it, and
/// then gathers again from then. A flush, the close, or a queue half full ends the gathering at once.
fn run(shared: Arc<Shared>) {
    let mut batch: Vec<Queued> = Vec::new();
    let mut flushed: u64 = 0;
    // Whether every batch since the last flush was written.
    let mut complete = true;
    let mut unreported: u64 = 0;
    let mut last_report: Option<Instant> = None;
    // When the writer last took the queue, or last woke from a sleep with no timeout.
    let mut since = Instant::now();
    loop {
        batch.clear();
        let (flush_wanted, flush_deadline, closed, waiting) = {
            let mut state = shared.lock();
            while !state.hurry && state.flush_wanted == flushed && !state.closed {
                let gathered = since.elapsed();
                if gathered < state.gather {
                    let left = state.gather - gathered;
                    state = match shared.wake.wait_timeout(state, left) {
                        Ok((state, _)) => state,
                        Err(poisoned) => poisoned.into_inner().0,
                    };
                    continue;
                }
                if !state.queue.is_empty() {
                    break;
                }
                state.asleep = true;
                while state.queue.is_empty() && state.flush_wanted == flushed && !state.closed {
                    state = match shared.wake.wait(state) {
                        Ok(state) => state,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
                state.asleep = false;
                since = Instant::now();
            }
            std::mem::swap(&mut state.queue, &mut batch);
            state.hurry = false;
            since = Instant::now();
            unreported = unreported.saturating_add(state.dropped);
            state.dropped = 0;
            (state.flush_wanted, state.flush_deadline, state.closed, state.waiting)
        };
        if waiting > 0 {
            shared.room.notify_all();
        }
        if !batch.is_empty() {
            complete &= write(&shared.slot, &batch);
        }
        let flushing = flush_wanted > flushed;
        let report_due = match last_report {
            Some(at) => at.elapsed() >= Duration::from_millis(REPORT_EVERY_MILLIS),
            None => true,
        };
        if unreported > 0 && (report_due || flushing || closed) {
            report(&format!(
                "dropped {} records for the {} appender, as its queue was full",
                unreported,
                shared.slot.appender.name()
            ));
            unreported = 0;
            last_report = Some(Instant::now());
        }
        if flushing {
            let left = match flush_deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::from_millis(0),
            };
            let flushed_inside = shared.slot.appender.flush(left);
            let mut state = shared.lock();
            state.flushed = flush_wanted;
            state.flush_complete = complete && flushed_inside;
            drop(state);
            flushed = flush_wanted;
            complete = true;
            shared.done.notify_all();
        }
        if closed && batch.is_empty() {
            return;
        }
    }
}

/// Hands the batch to the appender as records, and says whether it took them.
fn write(slot: &Slot, batch: &[Queued]) -> bool {
    let mut attributes: Vec<Vec<(&str, &str)>> = Vec::with_capacity(batch.len());
    for queued in batch {
        let mut pairs = Vec::new();
        for (key, value) in &queued.attributes {
            pairs.push((key.as_str(), value.as_str()));
        }
        attributes.push(pairs);
    }
    let mut records = Vec::with_capacity(batch.len());
    for (queued, attributes) in batch.iter().zip(&attributes) {
        records.push(Record {
            time_millis: queued.time_millis,
            level: queued.level,
            logger: &queued.logger,
            thread: &queued.thread,
            message: &queued.message,
            fields: &queued.fields,
            attributes,
        });
    }
    slot.append_all(&records)
}
