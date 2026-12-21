use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::appender::{Appender, Console};
use crate::clock::{Clock, SystemClock};
use crate::level::{Level, Levels};

/// One thing that was logged, as appenders see it.
pub struct Record<'a> {
    /// Milliseconds since 1970, UTC, from the logger's clock.
    pub time_millis: u64,
    pub level: Level,
    /// The logger's name; the root's is `""`.
    pub logger: &'a str,
    pub thread: &'a str,
    pub message: &'a str,
    /// What the contexts added, in their order, such as `("trace_id", "4bf9…")`.
    pub fields: &'a [(String, String)],
    /// What the call itself added with `log_with`, such as `("exception.type", "HttpError")`; patterns don't print
    /// them, and an appender such as OpenTelemetry's sends them as the record's attributes.
    pub attributes: &'a [(&'a str, &'a str)],
}

impl Record<'_> {
    /// The value of a context field, as `%X{key}` prints it.
    pub fn field(&self, key: &str) -> Option<&str> {
        for (name, value) in self.fields {
            if name == key {
                return Some(value.as_str());
            }
        }
        None
    }
}

/// A source of key-values for every record, as Logback's MDC is, such as the trace that a tracer knows on this thread.
pub trait Context: Send + Sync {
    fn add_fields(&self, fields: &mut Vec<(String, String)>);
}

/// An appender, and whether its last record failed, so that a failure is reported once and not for every record.
pub(crate) struct Slot {
    pub(crate) appender: Box<dyn Appender>,
    failing: AtomicBool,
}

impl Slot {
    pub(crate) fn new(appender: Box<dyn Appender>) -> Slot {
        Slot { appender, failing: AtomicBool::new(false) }
    }

    fn append(&self, record: &Record<'_>) {
        let appended = self.appender.append(record);
        self.note(appended);
    }

    /// Hands over several records, and says whether the appender took them.
    pub(crate) fn append_all(&self, records: &[Record<'_>]) -> bool {
        let appended = self.appender.append_all(records);
        let took = appended.is_ok();
        self.note(appended);
        took
    }

    fn note(&self, appended: Result<(), String>) {
        match appended {
            Ok(()) => {
                if self.failing.swap(false, Ordering::AcqRel) {
                    report(&format!("the {} appender works again", self.appender.name()));
                }
            }
            Err(message) => {
                if !self.failing.swap(true, Ordering::AcqRel) {
                    report(&format!(
                        "the {} appender failed, and records are dropped until it works again: {}",
                        self.appender.name(),
                        message
                    ));
                }
            }
        }
    }
}

/// Writes kera-log's own trouble to standard error, and ignores a failure there, since nothing is left to tell.
pub(crate) fn report(text: &str) {
    let line = format!("kera-log: {}\n", text);
    let _ = io::stderr().write_all(line.as_bytes());
}

struct Core {
    levels: Levels,
    slots: Vec<Slot>,
    contexts: Vec<Box<dyn Context>>,
    clock: Box<dyn Clock>,
}

/// A named logger. Clones are cheap, share their appenders, and may go to other threads.
///
/// Its level is read from the levels once, when `named` makes it, so `enabled` is one comparison.
#[derive(Clone)]
pub struct Logger {
    name: String,
    threshold: Level,
    core: Arc<Core>,
}

impl Logger {
    pub fn builder() -> LoggerBuilder {
        LoggerBuilder::new()
    }

    /// A root logger that writes records at `level` and above to standard error as `%msg%n`.
    pub fn console(level: Level) -> Logger {
        LoggerBuilder::new().level(level).appender(Console::new()).build()
    }

    /// A logger that takes nothing.
    pub fn off() -> Logger {
        LoggerBuilder::new().level(Level::Off).build()
    }

    /// The logger called `name`, such as `todo.repository`, with the same appenders. Names are absolute, so a name
    /// given to a named logger does not add to its own.
    pub fn named(&self, name: &str) -> Logger {
        Logger { name: String::from(name), threshold: self.core.levels.of(name), core: self.core.clone() }
    }

    /// The logger's name; the root's is `""`.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn level(&self) -> Level {
        self.threshold
    }

    pub fn enabled(&self, level: Level) -> bool {
        self.threshold.takes(level)
    }

    /// Sends `message` to every appender if the logger takes `level`. The macros call it after `enabled`, so that a
    /// record that is off is never formatted.
    pub fn log(&self, level: Level, message: &str) {
        self.log_with(level, message, &[]);
    }

    /// `log`, with key-values for this record alone, such as the type of an error:
    /// `log.log_with(Level::Error, &message, &[("exception.type", "HttpError")])`.
    pub fn log_with(&self, level: Level, message: &str, attributes: &[(&str, &str)]) {
        if !self.enabled(level) {
            return;
        }
        let core = &*self.core;
        let mut fields = Vec::new();
        for context in &core.contexts {
            context.add_fields(&mut fields);
        }
        let thread = thread_name();
        let record = Record {
            time_millis: core.clock.now_millis(),
            level,
            logger: &self.name,
            thread: &thread,
            message,
            fields: &fields,
            attributes,
        };
        for slot in &core.slots {
            slot.append(&record);
        }
    }

    /// Waits up to `timeout` until every appender has written what it was given, as `Async` writes on a thread of
    /// its own, and says whether all did. A program calls it before it exits, after the server has stopped, since
    /// `std::process::exit` runs no destructor.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut all = true;
        for slot in &self.core.slots {
            let left = deadline.saturating_duration_since(Instant::now());
            if !slot.appender.flush(left) {
                all = false;
            }
        }
        all
    }
}

/// The current thread's name, or `thread-N` from its id if it has none.
fn thread_name() -> String {
    let thread = std::thread::current();
    if let Some(name) = thread.name() {
        return String::from(name);
    }
    let id = format!("{:?}", thread.id());
    match id.strip_prefix("ThreadId(").and_then(|rest| rest.strip_suffix(')')) {
        Some(number) => format!("thread-{}", number),
        None => id,
    }
}

/// What a logger is built from: levels, appenders, contexts and a clock.
pub struct LoggerBuilder {
    levels: Levels,
    appenders: Vec<Box<dyn Appender>>,
    contexts: Vec<Box<dyn Context>>,
    clock: Option<Box<dyn Clock>>,
}

impl LoggerBuilder {
    /// A root at `INFO` with no appender.
    pub fn new() -> LoggerBuilder {
        LoggerBuilder { levels: Levels::new(Level::Info), appenders: Vec::new(), contexts: Vec::new(), clock: None }
    }

    /// The root's level.
    pub fn level(mut self, level: Level) -> LoggerBuilder {
        self.levels.set_root(level);
        self
    }

    /// The level of `name` and its descendants, as `<logger name="todo" level="debug"/>`.
    pub fn level_of(mut self, name: &str, level: Level) -> LoggerBuilder {
        self.levels.set(name, level);
        self
    }

    pub fn levels(mut self, levels: Levels) -> LoggerBuilder {
        self.levels = levels;
        self
    }

    /// Applies a spec such as `info,todo.repository=debug` over the levels set so far.
    pub fn spec(mut self, spec: &str) -> Result<LoggerBuilder, String> {
        self.levels.apply(spec)?;
        Ok(self)
    }

    /// Adds an appender. Every logger writes to every appender, in the order they were added.
    pub fn appender<A: Appender + 'static>(mut self, appender: A) -> LoggerBuilder {
        self.appenders.push(Box::new(appender));
        self
    }

    /// Adds a context, whose fields every record gets.
    pub fn context<C: Context + 'static>(mut self, context: C) -> LoggerBuilder {
        self.contexts.push(Box::new(context));
        self
    }

    /// The clock that times records, in place of the system's.
    pub fn clock<C: Clock + 'static>(mut self, clock: C) -> LoggerBuilder {
        self.clock = Some(Box::new(clock));
        self
    }

    /// The root logger.
    pub fn build(self) -> Logger {
        let LoggerBuilder { levels, appenders, contexts, clock } = self;
        let mut slots = Vec::new();
        for appender in appenders {
            slots.push(Slot::new(appender));
        }
        let clock: Box<dyn Clock> = match clock {
            Some(clock) => clock,
            None => Box::new(SystemClock),
        };
        let threshold = levels.root();
        Logger { name: String::new(), threshold, core: Arc::new(Core { levels, slots, contexts, clock }) }
    }
}

impl Default for LoggerBuilder {
    fn default() -> LoggerBuilder {
        LoggerBuilder::new()
    }
}
