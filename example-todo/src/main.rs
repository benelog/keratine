//! A todo list: a JSON API under /api and one page that uses it.
//!
//! ```text
//! todo                         # SQLite, in todo.db
//! todo --db /tmp/other.db      # SQLite, in another file
//! todo --mysql mysql://user:password@127.0.0.1:3306/todo?allow_public_key_retrieval=true
//! todo --port 9090
//! todo --otel http://localhost:4000        # traces to an OTLP/HTTP collector, such as Spider Sense
//! todo --workers 4               # threads that run handlers; 32 by default
//! todo --log /var/log/todo.log   # the rolling log file; logs/todo.log by default
//! TODO_LOG=debug,keratine=warn todo        # log levels, info by default
//! ```
//!
//! Without `--otel`, OpenTelemetry's environment variables decide: `OTEL_EXPORTER_OTLP_ENDPOINT` turns tracing on,
//! and `OTEL_SERVICE_NAME` renames the service from `todo`.
//!
//! It logs to standard error and to a file that rolls each day and at 10 MiB, keeping 30 archives.

mod repository;
mod routes;
mod templates;
mod todo;

use kera_log::{error, info, Console, Logger, Pattern, RollingFile};
use kera_otlp::Endpoint;
use keratine::ServerConfig;
use keratine_db::{Database, DbError};
use keratine_mysql::MySqlOptions;
use keratine_otel::{Otel, OtelConfig};
use keratine_sqlite::SqliteOptions;

use repository::{Schema, TodoRepository};

struct Settings {
    port: u16,
    sqlite_path: String,
    mysql_url: Option<String>,
    otel_url: Option<String>,
    workers: Option<usize>,
    log_path: String,
}

fn read_settings() -> Result<Settings, String> {
    let mut settings = Settings { port: 8080, sqlite_path: "todo.db".to_string(), mysql_url: None, otel_url: None, workers: None, log_path: "logs/todo.log".to_string() };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1).cloned();
        match (args[i].as_str(), value) {
            ("--port", Some(port)) => settings.port = port.parse().map_err(|_| format!("not a port: {}", port))?,
            ("--db", Some(path)) => settings.sqlite_path = path,
            ("--mysql", Some(url)) => settings.mysql_url = Some(url),
            ("--otel", Some(url)) => settings.otel_url = Some(url),
            ("--log", Some(path)) => settings.log_path = path,
            ("--workers", Some(count)) => {
                settings.workers = Some(count.parse().ok().filter(|&count| count > 0).ok_or(format!("not a count: {}", count))?)
            }
            (other, _) => return Err(format!("unknown or incomplete option: {}", other)),
        }
        i += 2;
    }
    Ok(settings)
}

fn open_database(settings: &Settings) -> Result<(Database, Schema), DbError> {
    match &settings.mysql_url {
        Some(url) => Ok((MySqlOptions::from_url(url)?.pool(10), Schema::MySql)),
        None => Ok((SqliteOptions::file(&settings.sqlite_path).pool(10), Schema::Sqlite)),
    }
}

/// Tracing, if `--otel` or the environment asks for it.
fn start_tracing(settings: &Settings) -> Result<Option<Otel>, String> {
    match &settings.otel_url {
        Some(url) => Ok(Some(Otel::start(OtelConfig::new("todo", Endpoint::base(url)?)))),
        None => Otel::from_env("todo"),
    }
}

/// The logger, as a `logback.xml` would set it up: the console, and a file that rolls each day and at 10 MiB.
fn build_logger(settings: &Settings) -> Result<Logger, String> {
    let levels = std::env::var("TODO_LOG").unwrap_or_else(|_| "info".to_string());
    Ok(Logger::builder()
        .spec(&levels)?
        .appender(Console::new())
        .appender(
            RollingFile::new(&settings.log_path)
                .daily()
                .max_size(10 << 20)
                .keep(30)
                .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} - %msg%n")?),
        )
        .build())
}

fn main() {
    let settings = match read_settings() {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("{}", message);
            std::process::exit(2);
        }
    };
    let root = match build_logger(&settings) {
        Ok(root) => root,
        Err(message) => {
            eprintln!("cannot log: {}", message);
            std::process::exit(2);
        }
    };
    let log = root.named("todo");
    let otel = match start_tracing(&settings) {
        Ok(otel) => otel,
        Err(message) => {
            error!(log, "cannot trace: {}", message);
            std::process::exit(2);
        }
    };
    let opened = open_database(&settings).map(|(db, schema)| match &otel {
        Some(otel) => (db.observed(otel.clone()), schema),
        None => (db, schema),
    });
    let repository = match opened.and_then(|(db, schema)| TodoRepository::create(db, schema)) {
        Ok(repository) => repository,
        Err(error) => {
            error!(log, "cannot open the database: {}", error);
            std::process::exit(1);
        }
    };
    let mut app = routes::build(repository);
    app.logger(root.clone());
    app.log_requests();
    if let Some(otel) = &otel {
        app.observe(otel.clone());
    }
    if let Some(workers) = settings.workers {
        app.config(ServerConfig { workers, ..ServerConfig::default() });
    }
    match app.start(settings.port) {
        Ok(server) => {
            info!(log, "Todo: http://localhost:{}", server.port());
            server.join();
        }
        Err(error) => {
            error!(log, "cannot listen on port {}: {}", settings.port, error);
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests;
