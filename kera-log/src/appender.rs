use std::io::{self, Write};

use crate::logger::Record;
use crate::pattern::Pattern;

/// Where records go. An appender returns its failure instead of panicking, and the logger reports it once on
/// standard error, drops records while it lasts, and says when it ends.
pub trait Appender: Send + Sync {
    /// A name for kera-log's own messages about it, such as `console` or the file's path.
    fn name(&self) -> String;

    fn append(&self, record: &Record<'_>) -> Result<(), String>;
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
        "console".to_string()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        let mut line = String::new();
        self.pattern.format(record, &mut line);
        io::stderr().write_all(line.as_bytes()).map_err(|error| error.to_string())
    }
}
