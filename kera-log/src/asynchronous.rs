use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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

/// How many queues an `Async` keeps: a thread takes one when it first logs, in turn, so up to this many threads never
/// share one, and past it they share in turn (#82).
const QUEUES: usize = 64;

thread_local! {
    /// This thread's queue in every `Async`, from its first record on; `usize::MAX` until then.
    static QUEUE: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The queue that the next thread to log takes, before `% QUEUES`.
static NEXT_QUEUE: AtomicUsize = AtomicUsize::new(0);

/// The index of the calling thread's queue, below `QUEUES`.
fn queue_of_this_thread() -> usize {
    let index = QUEUE.get();
    if index < QUEUES {
        return index;
    }
    let index = NEXT_QUEUE.fetch_add(1, Ordering::Relaxed) % QUEUES;
    QUEUE.set(index);
    index
}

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
    /// Its place among all the records of its `Async`, which the writer writes them in.
    sequence: u64,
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
            sequence: 0,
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

/// What the writer and the threads that wait for it share, under a lock that a record takes only to wake the writer
/// or to wait for room.
struct Control {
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
    /// Set by the record that wakes the writer, and cleared by the writer before it sleeps.
    woken: bool,
    /// How long the writer gathers records: `GATHER_MILLIS` but in tests.
    gather: Duration,
    /// How many records woke the writer, since the appender was made.
    wakes: u64,
}

/// One thread's queue, on a cache line of its own, so that two threads that log at once touch no line in common but
/// the counter's.
#[repr(align(64))]
struct Queue {
    records: Mutex<Vec<Queued>>,
}

/// The number of the next record, on a cache line of its own: every record adds to it, and the flags beside it in
/// `Shared` are read by every record and seldom written.
#[repr(align(64))]
struct Counter {
    issued: AtomicU64,
}

struct Shared {
    /// One queue for each thread that logs, up to `QUEUES`.
    queues: Vec<Queue>,
    /// How many records were numbered: each takes its number under its queue's lock, so every number below what the
    /// writer reads here is in a queue by the time the writer takes that queue.
    counter: Counter,
    /// The numbers below this were taken by the writer, so `issued - taken` is how many records wait.
    taken: AtomicU64,
    /// Whether the writer sleeps with no timeout, so that the next record has to wake it. The writer sets it before it
    /// reads `issued` a last time, and a record reads it after it adds to `issued`, so one of the two sees the other.
    asleep: AtomicBool,
    /// Whether the queues reached half their capacity since the writer last took them, and the writer was woken for it.
    hurry: AtomicBool,
    /// Records dropped since the writer last took the queues.
    dropped: AtomicU64,
    /// Records dropped since the appender was made.
    dropped_in_all: AtomicU64,
    control: Mutex<Control>,
    /// The writer waits on it for records, a flush or the close.
    wake: Condvar,
    /// A logging thread waits on it for room in full queues.
    room: Condvar,
    /// `flush` waits on it for the writer.
    done: Condvar,
    /// The wrapped appender, with its failures reported once, as the logger reports its own appenders'.
    slot: Slot,
}

impl Shared {
    /// The lock, which is never poisoned: Rattle has no unwinding, so a thread that panics holding it ends the process.
    fn lock(&self) -> MutexGuard<'_, Control> {
        match self.control.lock() {
            Ok(control) => control,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// How many records wait to be taken, those that are being queued included.
    fn waiting_records(&self) -> u64 {
        let taken = self.taken.load(Ordering::SeqCst);
        self.counter.issued.load(Ordering::SeqCst).saturating_sub(taken)
    }

    /// Wakes the writer, from its gathering or its sleep.
    fn wake_writer(&self) {
        let mut control = self.lock();
        control.woken = true;
        control.wakes = control.wakes.saturating_add(1);
        drop(control);
        self.wake.notify_one();
    }
}

/// Locks a queue, which is never poisoned either.
fn lock_queue(queue: &Queue) -> MutexGuard<'_, Vec<Queued>> {
    match queue.records.lock() {
        Ok(records) => records,
        Err(poisoned) => poisoned.into_inner(),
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
/// what was queued with one `append_all`, which `Console` and `RollingFile` make one write. Each thread that logs has
/// a queue of its own, up to 64 threads, and records keep the order in which they were numbered, one counter for all.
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
        let mut queues = Vec::with_capacity(QUEUES);
        for _ in 0..QUEUES {
            queues.push(Queue { records: Mutex::new(Vec::new()) });
        }
        let shared = Arc::new(Shared {
            queues,
            counter: Counter { issued: AtomicU64::new(0) },
            taken: AtomicU64::new(0),
            asleep: AtomicBool::new(false),
            hurry: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            dropped_in_all: AtomicU64::new(0),
            control: Mutex::new(Control {
                waiting: 0,
                flush_wanted: 0,
                flushed: 0,
                flush_deadline: None,
                flush_complete: true,
                closed: false,
                woken: false,
                gather,
                wakes: 0,
            }),
            wake: Condvar::new(),
            room: Condvar::new(),
            done: Condvar::new(),
            slot: Slot::new(Box::new(appender)),
        });
        let worker = shared.clone();
        let writer = match thread::Builder::new().name(String::from("kera-log")).spawn(move || run(worker)) {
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

    /// Holds up to `records` in the queues, every thread's together, at least one; 8,192 by default. Threads that find
    /// room at the same moment may each queue one past it.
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
        self.shared.dropped_in_all.load(Ordering::SeqCst)
    }

    /// How many records woke the writer, since the appender was made.
    #[cfg(test)]
    pub(crate) fn wakes(&self) -> u64 {
        self.shared.lock().wakes
    }

    /// Whether the writer sleeps with no timeout, waiting for a record to wake it.
    #[cfg(test)]
    pub(crate) fn sleeping(&self) -> bool {
        self.shared.asleep.load(Ordering::SeqCst)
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
        let shared = &*self.shared;
        let capacity = self.capacity as u64;
        // Threads that find room at the same moment all queue, so the queues may hold one record past `capacity` for
        // each thread that logs at that moment.
        if shared.waiting_records() >= capacity {
            if !self.waits(record.level) {
                shared.dropped.fetch_add(1, Ordering::SeqCst);
                shared.dropped_in_all.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            let mut control = shared.lock();
            control.waiting = control.waiting.saturating_add(1);
            while shared.waiting_records() >= capacity {
                control = match shared.room.wait(control) {
                    Ok(control) => control,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            control.waiting = control.waiting.saturating_sub(1);
        }
        let mut queued = Queued::of(record);
        // The index is below `QUEUES`, the number of queues, so it can't fail.
        let queue = &shared.queues[queue_of_this_thread() % shared.queues.len()];
        let sequence = {
            let mut records = lock_queue(queue);
            let sequence = shared.counter.issued.fetch_add(1, Ordering::SeqCst);
            queued.sequence = sequence;
            records.push(queued);
            sequence
        };
        // A writer that gathers takes the queues when its time is up, so a record wakes it only if it sleeps with no
        // timeout, or if the queues have reached half their capacity, once until the writer takes them.
        let waiting = sequence.saturating_add(1).saturating_sub(shared.taken.load(Ordering::SeqCst));
        let half = waiting.saturating_mul(2) >= capacity
            && !shared.hurry.load(Ordering::SeqCst)
            && !shared.hurry.swap(true, Ordering::SeqCst);
        let asleep = shared.asleep.load(Ordering::SeqCst) && shared.asleep.swap(false, Ordering::SeqCst);
        if half || asleep {
            shared.wake_writer();
        }
        Ok(())
    }

    /// Waits until everything queued before the call is written and the wrapped appender has flushed it.
    fn flush(&self, timeout: Duration) -> bool {
        if self.writer.is_none() {
            return self.shared.slot.appender.flush(timeout);
        }
        let deadline = Instant::now() + timeout;
        let mut control = self.shared.lock();
        control.flush_wanted = control.flush_wanted.saturating_add(1);
        control.flush_deadline = Some(deadline);
        let wanted = control.flush_wanted;
        self.shared.wake.notify_one();
        while control.flushed < wanted {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            control = match self.shared.done.wait_timeout(control, deadline - now) {
                Ok((control, _)) => control,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        control.flush_complete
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

/// The writer: takes every queue at once, hands what it took to the appender in the records' order, and answers
/// flushes, until it is closed and the queues are empty.
///
/// It takes the queues at most once each `gather`, counted from its last take, so that the records of a burst wait for
/// one another and no record wakes it; when a whole `gather` brings nothing, it sleeps until a record wakes it, and
/// then gathers again from then. A flush, the close, or queues half full end the gathering at once.
///
/// It reads the counter before it takes the queues, and writes the records numbered below what it read: each of them
/// is in its queue by then, since a record is numbered and queued under its queue's lock. A record numbered after that
/// read may be taken too, and is kept for the next batch, so that none is written before one numbered earlier.
fn run(shared: Arc<Shared>) {
    let mut batch: Vec<Queued> = Vec::new();
    // Records taken but numbered at or past the counter as the writer read it, for the next batch.
    let mut early: Vec<Queued> = Vec::new();
    // Every record numbered below it was taken.
    let mut taken: u64 = 0;
    let mut flushed: u64 = 0;
    // Whether every batch since the last flush was written.
    let mut complete = true;
    let mut unreported: u64 = 0;
    let mut last_report: Option<Instant> = None;
    // When the writer last took the queues, or last woke from a sleep with no timeout.
    let mut since = Instant::now();
    loop {
        let (flush_wanted, flush_deadline, closed) = {
            let mut control = shared.lock();
            while !shared.hurry.load(Ordering::SeqCst) && control.flush_wanted == flushed && !control.closed {
                let gathered = since.elapsed();
                if gathered < control.gather {
                    let left = control.gather - gathered;
                    control = match shared.wake.wait_timeout(control, left) {
                        Ok((control, _)) => control,
                        Err(poisoned) => poisoned.into_inner().0,
                    };
                    continue;
                }
                if shared.counter.issued.load(Ordering::SeqCst) != taken || !early.is_empty() {
                    break;
                }
                // Says that it sleeps, then looks once more: a record numbered before it said so may not have seen it.
                control.woken = false;
                shared.asleep.store(true, Ordering::SeqCst);
                if shared.counter.issued.load(Ordering::SeqCst) != taken {
                    // A record that saw the flag already wakes a writer that is awake, which costs nothing.
                    shared.asleep.store(false, Ordering::SeqCst);
                    break;
                }
                while !control.woken && control.flush_wanted == flushed && !control.closed {
                    control = match shared.wake.wait(control) {
                        Ok(control) => control,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
                shared.asleep.store(false, Ordering::SeqCst);
                since = Instant::now();
            }
            (control.flush_wanted, control.flush_deadline, control.closed)
        };
        // Everything queued before the flush or the close that was just read is numbered below this.
        let bound = shared.counter.issued.load(Ordering::SeqCst);
        for queue in &shared.queues {
            let mut records = lock_queue(queue);
            if !records.is_empty() {
                early.append(&mut records);
            }
        }
        early.sort_by_key(|queued| queued.sequence);
        let ready = early.iter().take_while(|queued| queued.sequence < bound).count();
        batch.clear();
        batch.extend(early.drain(..ready));
        taken = bound;
        shared.taken.store(bound, Ordering::SeqCst);
        shared.hurry.store(false, Ordering::SeqCst);
        since = Instant::now();
        unreported = unreported.saturating_add(shared.dropped.swap(0, Ordering::SeqCst));
        // A thread that waits for room counts itself under the lock before it reads `taken`, so it either reads the
        // new value or is counted here.
        let control = shared.lock();
        if control.waiting > 0 {
            shared.room.notify_all();
        }
        drop(control);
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
            let mut control = shared.lock();
            control.flushed = flush_wanted;
            control.flush_complete = complete && flushed_inside;
            drop(control);
            flushed = flush_wanted;
            complete = true;
            shared.done.notify_all();
        }
        if closed && batch.is_empty() && early.is_empty() {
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
