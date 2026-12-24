//! A web application on Keratine, with SQLite.
//!
//! ```text
//! app                             # http://localhost:8080, with the notes in app.db
//! app --port 9090
//! app --db sqlite:/var/lib/app.db  # `bazel run` starts in a directory of Bazel's, so name one of yours
//! APP_LOG=debug app               # log levels, info by default
//! ```

mod notes;
mod routes;

use std::error::Error;
use std::time::Duration;

use kera_log::{error, info, Async, Console, Logger};
use keratine::Shutdown;
use keratine_db::{Drivers, PoolConfig};
use keratine_sqlite::SqliteDriver;

use notes::Notes;

struct Settings {
    port: u16,
    db_url: String,
}

fn read_settings() -> Result<Settings, String> {
    let mut settings = Settings { port: 8080, db_url: "sqlite:app.db".to_string() };
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        match (name.as_str(), args.next()) {
            ("--port", Some(port)) => settings.port = port.parse().map_err(|_| format!("not a port: {}", port))?,
            ("--db", Some(url)) => settings.db_url = url,
            (other, _) => return Err(format!("unknown or incomplete option: {}", other)),
        }
    }
    Ok(settings)
}

/// Logs to standard error, from a thread of its own, so that a request doesn't wait for the terminal.
fn build_logger() -> Result<Logger, String> {
    let levels = std::env::var("APP_LOG").unwrap_or_else(|_| "info".to_string());
    Ok(Logger::builder().spec(&levels)?.appender(Async::new(Console::new())).build())
}

/// What has to hold before the server can start.
fn prepare() -> Result<(Shutdown, Settings, Logger), Box<dyn Error>> {
    // First, before anything starts a thread, which would take the signal in its place.
    let shutdown = Shutdown::subscribe()?;
    Ok((shutdown, read_settings()?, build_logger()?))
}

/// Serves until SIGTERM or Ctrl-C, and then lets the requests in hand finish.
fn serve(shutdown: Shutdown, settings: &Settings, root: &Logger) -> Result<(), Box<dyn Error>> {
    // Another database is another driver here, in BUILD.bazel's deps and in the URL.
    let db = Drivers::new().with(SqliteDriver).open(&settings.db_url, PoolConfig::default())?;
    let mut app = routes::build(Notes::open(db)?);
    app.logger(root.clone());
    app.log_requests();
    let stopped = app.start(settings.port)?.stop_on(shutdown);
    info!(root.named("app"), "stopped in {} ms", stopped.took.as_millis());
    Ok(())
}

/// Exits with 2 for settings that it can't run with, and with 1 for a start that failed.
fn main() {
    let (shutdown, settings, root) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            // Not `eprintln!`, which panics when standard error can't be written, as on a full disk.
            let _ = writeln!(std::io::stderr(), "{}", error);
            std::process::exit(2);
        }
    };
    let served = serve(shutdown, &settings, &root);
    if let Err(error) = &served {
        error!(root.named("app"), "cannot start: {}", error);
    }
    // The log is written from a thread of its own, which ends with `main`.
    root.flush(Duration::from_secs(1));
    if served.is_err() {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
