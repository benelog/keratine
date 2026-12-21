use std::io::{self, Write};
use std::time::Duration;

use crate::logger::Record;
use crate::pattern::Pattern;

/// Where records go. An appender returns its failure instead of panicking, and the logger reports it once on
/// standard error, drops records while it lasts, and says when it ends.
pub trait Appender: Send + Sync {
    /// A name for kera-log's own messages about it, such as `console` or the file's path.
    fn name(&self) -> String;

    fn append(&self, record: &Record<'_>) -> Result<(), String>;

    /// Several records, in order, as `Async`'s thread hands over what was queued. An appender that can write them
    /// in one call, as `Console` and `RollingFile` do, says so here; by default each goes to `append`, and the first
    /// failure is returned after the rest were tried.
    fn append_all(&self, records: &[Record<'_>]) -> Result<(), String> {
        let mut first_failure = None;
        for record in records {
            if let Err(message) = self.append(record) {
                if first_failure.is_none() {
                    first_failure = Some(message);
                }
            }
        }
        match first_failure {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }

    /// Waits up to `timeout` until what it was given is written, and says whether it all was. An appender that
    /// writes before `append` returns has nothing to wait for, as is the default; one that queues and writes from a
    /// thread of its own, as `Async` does, waits here for that thread, so `Logger::flush` covers it.
    fn flush(&self, timeout: Duration) -> bool {
        let _ = timeout;
        true
    }
}

/// Writes records to standard error, as `%msg%n` unless a pattern says otherwise.
pub struct Console {
    pattern: Pattern,
}

impl Console {
    pub fn new() -> Console {
        Console { pattern: Pattern::message_only() }
    }

    pub fn pattern(self, pattern: Pattern) -> Console {
        Console { pattern }
    }
}

impl Default for Console {
    fn default() -> Console {
        Console::new()
    }
}

impl Appender for Console {
    fn name(&self) -> String {
        String::from("console")
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        let mut line = String::new();
        self.pattern.format(record, &mut line);
        io::stderr().write_all(line.as_bytes()).map_err(|error| error.to_string())
    }

    /// The records' lines in one write.
    fn append_all(&self, records: &[Record<'_>]) -> Result<(), String> {
        let mut lines = String::new();
        for record in records {
            self.pattern.format(record, &mut lines);
        }
        io::stderr().write_all(lines.as_bytes()).map_err(|error| error.to_string())
    }
}
