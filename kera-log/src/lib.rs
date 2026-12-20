//! Logging with levels, named loggers, appenders, rolling files and patterns, after Logback.
//!
//! A logger is a value that the application builds in `main` and passes on, as it does a database; there is no global
//! logger to install.
//!
//! ```ignore
//! use kera_log::{info, Async, Console, Level, Logger, Pattern, RollingFile};
//!
//! let log = Logger::builder()
//!     .spec("info,todo.repository=debug,keratine=warn")?
//!     .appender(Console::new())
//!     .appender(Async::new(RollingFile::new("logs/todo.log").daily().max_size(10 << 20).keep(30)
//!         .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} - %msg%n")?)))
//!     .build();
//! let repository_log = log.named("todo.repository");
//! info!(repository_log, "added {}", id);
//! log.flush(Duration::from_secs(5)); // before the program exits
//! ```
//!
//! The macros format nothing when the level is off. A failing appender never panics: it says so once on standard
//! error and drops records until it works again. `Async` writes an appender's records from a thread of its own,
//! through a bounded queue.

#![targets("x86_64-linux")]

mod appender;
mod asynchronous;
mod clock;
mod date;
mod level;
mod logger;
mod pattern;
mod rolling;

pub use appender::{Appender, Console};
pub use asynchronous::{Async, WhenFull};
pub use clock::{Clock, ManualClock, SystemClock};
pub use level::{Level, Levels};
pub use logger::{Context, Logger, LoggerBuilder, Record};
pub use pattern::Pattern;
pub use rolling::RollingFile;

/// Logs at `level` if the logger takes it: `log!(log, Level::Info, "added {}", id)`. The arguments are formatted only
/// then.
#[macro_export]
macro_rules! log {
    ($logger:expr, $level:expr, $($argument:tt)+) => {{
        let logger_ = &$logger;
        let level_ = $level;
        if logger_.enabled(level_) {
            logger_.log(level_, &format!($($argument)+));
        }
    }};
}

#[macro_export]
macro_rules! error {
    ($logger:expr, $($argument:tt)+) => {
        $crate::log!($logger, $crate::Level::Error, $($argument)+)
    };
}

#[macro_export]
macro_rules! warn {
    ($logger:expr, $($argument:tt)+) => {
        $crate::log!($logger, $crate::Level::Warn, $($argument)+)
    };
}

#[macro_export]
macro_rules! info {
    ($logger:expr, $($argument:tt)+) => {
        $crate::log!($logger, $crate::Level::Info, $($argument)+)
    };
}

#[macro_export]
macro_rules! debug {
    ($logger:expr, $($argument:tt)+) => {
        $crate::log!($logger, $crate::Level::Debug, $($argument)+)
    };
}

#[macro_export]
macro_rules! trace {
    ($logger:expr, $($argument:tt)+) => {
        $crate::log!($logger, $crate::Level::Trace, $($argument)+)
    };
}

#[cfg(test)]
mod tests;
