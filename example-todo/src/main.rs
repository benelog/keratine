//! A todo list: a JSON API under /api and one page that uses it.
//!
//! ```text
//! todo                         # SQLite, in todo.db
//! todo --db /tmp/other.db      # SQLite, in another file
//! todo --db mysql://user:password@127.0.0.1:3306/todo?allow_public_key_retrieval=true
//! todo --db postgres://user:password@127.0.0.1:5432/todo
//! todo --db http://127.0.0.1:8099           # a libSQL server; libsql://db.turso.io?authToken=… for Turso
//! todo --port 9090
//! todo --cert chain.pem --key key.pem      # HTTPS on 8443 too, with h2 by ALPN; --https-port moves it
//! todo --otel http://localhost:4000        # traces to an OTLP/HTTP collector, such as Spider Sense
//! todo --workers 4               # threads that run handlers; 4 a processor by default
//! todo --drain 15                # after SIGTERM, go on serving for 15 s first, as under Kubernetes; 0 by default
//! todo --log /var/log/todo.log   # the rolling log file; logs/todo.log by default
//! TODO_LOG=debug,keratine=warn todo        # log levels, info by default
//! ```
//!
//! The database is a URL, from `--db` or else `DATABASE_URL`, and the code is the same for each: only the table's
//! definition differs, in `schema.rs`, whose scripts run at the start if they haven't yet.
//!
//! Without `--otel`, OpenTelemetry's environment variables decide: `OTEL_EXPORTER_OTLP_ENDPOINT` turns tracing on,
//! and `OTEL_SERVICE_NAME` renames the service from `todo`.
//!
//! It logs to standard error and to a file that rolls each day and at 10 MiB, keeping 30 archives.
//! With tracing on, records also go to the collector's `/v1/logs`, each with the trace of the request it was made in,
//! and the file's lines show that trace's id.
//!
//! SIGTERM, which `docker stop`, Cloud Run and Kubernetes send, or Ctrl-C stops it gracefully: the ports close, the
//! requests in hand finish within 5 seconds, the traces and logs that wait are sent, and it exits 0. A second signal
//! ends it at once. With `--drain`, it first goes on accepting and serving for that long, each response telling its
//! client to go elsewhere, and a second signal ends the drain. `/ready` answers 503 from the drain's start, for a
//! readiness probe, while `/health` stays 200.

mod repository;
mod routes;
mod schema;
mod templates;
mod todo;

use std::error::Error;
use std::time::Duration;

use kera_log::{error, info, Async, Console, Logger, Pattern, RollingFile};
use kera_otlp::Endpoint;
use keratine::{Listen, ServerConfig, Shutdown};
use keratine_db::{scheme_of, Drivers, PoolConfig};
use keratine_libsql::LibsqlDriver;
use keratine_migrate::MigrateError;
use keratine_mysql::MySqlDriver;
use keratine_otel::{Otel, OtelConfig};
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;
use keratine_tls::Tls;

use repository::TodoRepository;

/// How long, in milliseconds, each of the traces and the log records that wait may take to reach the collector once
/// the server has stopped, and then the logs to reach the console and the file: with `stop_timeout`'s 5 seconds, the
/// program ends within 8, inside the 10 that Cloud Run gives it after SIGTERM, and `--drain` comes before all of it,
/// so that `--drain 15` ends within 23 of the 30 that Kubernetes gives. Milliseconds, since a `Duration` constant would
/// need `const_eval`.
const FLUSH_MILLIS: u64 = 1000;

struct Settings {
    port: u16,
    db_url: String,
    otel_url: Option<String>,
    workers: Option<usize>,
    /// How long it goes on serving after SIGTERM, before it stops.
    drain: Duration,
    log_path: String,
    /// HTTPS's port, and the certificate chain and its key in PEM files; HTTPS is served only with both files.
    https_port: u16,
    cert: Option<String>,
    key: Option<String>,
}

fn read_settings() -> Result<Settings, String> {
    let mut settings = Settings {
        port: 8080,
        db_url: std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:todo.db".to_string()),
        otel_url: None,
        workers: None,
        drain: Duration::ZERO,
        log_path: "logs/todo.log".to_string(),
        https_port: 8443,
        cert: None,
        key: None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1).cloned();
        match (args[i].as_str(), value) {
            ("--port", Some(port)) => settings.port = port.parse().map_err(|_| format!("not a port: {}", port))?,
            ("--db", Some(url)) => settings.db_url = url,
            ("--otel", Some(url)) => settings.otel_url = Some(url),
            ("--log", Some(path)) => settings.log_path = path,
            ("--https-port", Some(port)) => settings.https_port = port.parse().map_err(|_| format!("not a port: {}", port))?,
            ("--cert", Some(path)) => settings.cert = Some(path),
            ("--key", Some(path)) => settings.key = Some(path),
            ("--workers", Some(count)) => {
                settings.workers = Some(count.parse().ok().filter(|&count| count > 0).ok_or(format!("not a count: {}", count))?)
            }
            ("--drain", Some(seconds)) => {
                settings.drain = Duration::from_secs(seconds.parse().map_err(|_| format!("not a count of seconds: {}", seconds))?)
            }
            (other, _) => return Err(format!("unknown or incomplete option: {}", other)),
        }
        i += 2;
    }
    if settings.cert.is_some() != settings.key.is_some() {
        return Err("--cert and --key go together".to_string());
    }
    Ok(settings)
}

/// The todos in the database that the URL names, whose schema is brought up to date first; a bare path is an SQLite file.
///
/// The pool has a connection for each worker, so that no handler waits for one, whatever `--workers` says (#66).
fn open_repository(settings: &Settings, otel: Option<&Otel>) -> Result<TodoRepository, MigrateError> {
    let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver).with(LibsqlDriver);
    let url = match scheme_of(&settings.db_url) {
        Some(_) => settings.db_url.clone(),
        None => format!("sqlite:{}", settings.db_url),
    };
    let workers = settings.workers.unwrap_or(ServerConfig::default().workers);
    let mut db = drivers.open(&url, PoolConfig { max_connections: workers, ..PoolConfig::default() })?;
    if let Some(otel) = otel {
        db = db.observed(otel.clone());
    }
    TodoRepository::create(db)
}

/// Where to listen: HTTP on `--port`, and HTTPS on `--https-port` with `--cert` and `--key`, whose mistakes are
/// found here, before either port is open.
fn listens(settings: &Settings) -> Result<Vec<Listen>, String> {
    let mut listens = vec![Listen::plain(&format!("0.0.0.0:{}", settings.port))];
    if let (Some(cert), Some(key)) = (&settings.cert, &settings.key) {
        let tls = Tls::from_pem_files(cert, key).map_err(|error| error.to_string())?;
        listens.push(Listen::tls(&format!("0.0.0.0:{}", settings.https_port), tls));
    }
    Ok(listens)
}

/// Tracing, if `--otel` or the environment asks for it.
fn start_tracing(settings: &Settings) -> Result<Option<Otel>, String> {
    match &settings.otel_url {
        Some(url) => Ok(Some(Otel::start(OtelConfig::new("todo", Endpoint::base(url)?)))),
        None => Otel::from_env("todo"),
    }
}

/// The logger, as a `logback.xml` would set it up: the console, and a file that rolls each day and at 10 MiB, and
/// the collector if tracing is on.
///
/// The console and the file are written from threads of their own, so a request's line costs its worker a copy into
/// a queue; a burst that fills a queue drops request lines rather than slow the server, and warnings wait for room.
/// `Logger::flush` writes what is queued, which the program calls before it exits.
fn build_logger(settings: &Settings, otel: Option<&Otel>) -> Result<Logger, String> {
    let levels = std::env::var("TODO_LOG").unwrap_or_else(|_| "info".to_string());
    let mut builder = Logger::builder()
        .spec(&levels)?
        .appender(Async::new(Console::new()))
        .appender(Async::new(
            RollingFile::new(&settings.log_path)
                .daily()
                .max_size(10 << 20)
                .keep(30)
                .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} %X{trace_id} - %msg%n")?),
        ));
    if let Some(otel) = otel {
        builder = builder.appender(otel.clone()).context(otel.clone());
    }
    Ok(builder.build())
}

/// What has to hold before the server can start: the signals, the settings, tracing and the logger. An error here has no
/// logger to go to.
fn prepare() -> Result<(Shutdown, Settings, Option<Otel>, Logger), Box<dyn Error>> {
    // First, before anything starts a thread: from here on SIGTERM and SIGINT wait for `stop_on`, in `serve`.
    let shutdown = Shutdown::subscribe().map_err(|error| format!("cannot take signals: {}", error))?;
    let settings = read_settings()?;
    // Tracing starts before the logger, which sends to it.
    let otel = start_tracing(&settings).map_err(|error| format!("cannot trace: {}", error))?;
    let root = build_logger(&settings, otel.as_ref()).map_err(|error| format!("cannot log: {}", error))?;
    Ok((shutdown, settings, otel, root))
}

/// Serves until SIGTERM or SIGINT, then for `--drain` more, then stops within `stop_timeout`.
fn serve(shutdown: Shutdown, settings: &Settings, otel: Option<&Otel>, root: &Logger) -> Result<(), Box<dyn Error>> {
    let repository = open_repository(settings, otel).map_err(|error| format!("cannot open the database: {}", error))?;
    let mut app = routes::build(repository);
    // Nothing in front of it compresses when it runs alone, as on a developer's machine or on Cloud Run.
    app.after(keratine_gzip::filter);
    app.logger(root.clone());
    app.log_requests();
    if let Some(otel) = otel {
        app.observe(otel.clone());
    }
    // HTTP/2 beside HTTP/1.1: by ALPN over TLS, for a browser, and with prior knowledge in cleartext, for a proxy in
    // front or `curl --http2-prior-knowledge`.
    let defaults = ServerConfig { http2: true, ..ServerConfig::default() };
    app.config(ServerConfig { workers: settings.workers.unwrap_or(defaults.workers), drain_after_signal: settings.drain, ..defaults });
    let listens = listens(settings).map_err(|error| format!("cannot serve HTTPS: {}", error))?;
    let server = app.serve(listens).map_err(|error| format!("cannot start: {}", error))?;
    let stopped = server.stop_on(shutdown);
    info!(root.named("todo"), "Todo stopped in {} ms", stopped.took.as_millis());
    Ok(())
}

/// Reports what `prepare` and `serve` pass on: 2 is the exit status for settings that it can't run with, on standard
/// error alone, and 1 for a start that failed, in the log.
///
/// Its own messages go to standard error with `writeln!`, whose failure is ignored, never with `eprintln!`, which panics
/// when standard error can't be written, as on a full disk, and a panic ends the process with SIGILL (#74).
fn main() {
    let (shutdown, settings, otel, root) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{}", error);
            std::process::exit(2);
        }
    };
    if let Err(error) = serve(shutdown, &settings, otel.as_ref(), &root) {
        error!(root.named("todo"), "{}", error);
        // Before the exit, which runs no destructor, the logger writes what it holds, this error too.
        root.flush(Duration::from_millis(FLUSH_MILLIS));
        std::process::exit(1);
    }
    // Then what waits to be sent. The traces and metrics are no logger's, so `Otel::flush` sends them, with the log
    // records queued so far.
    if let Some(otel) = &otel {
        if !otel.flush(Duration::from_millis(FLUSH_MILLIS)) {
            let _ = writeln!(std::io::stderr(), "some traces or log records didn't reach the collector");
        }
    }
    // Last, every appender: the console and the file, which write from threads of their own and hold "stopped", and the
    // collector's, whose own flush sends what it has (#81), so a program without `otel.flush` loses spans, not records.
    if !root.flush(Duration::from_millis(FLUSH_MILLIS)) {
        let _ = writeln!(std::io::stderr(), "some log records weren't written");
    }
}

#[cfg(test)]
mod tests;
