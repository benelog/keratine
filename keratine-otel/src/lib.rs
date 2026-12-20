//! OpenTelemetry tracing and logs for a Keratine application.
//!
//! One `Otel` observes both tiers: each request that `keratine` serves becomes a server span, and each statement
//! that `keratine_db` runs while serving it becomes a client span under it. With a metrics endpoint it also sends
//! the durations of requests and statements as histograms, and the state of each pool it observes. The spans follow OpenTelemetry's
//! semantic conventions for HTTP and databases, so a collector or a viewer that knows them reads them as it reads a
//! Java agent's:
//!
//! ```ignore
//! let otel = Otel::from_env("todo")?;          // None unless OTEL_EXPORTER_OTLP_ENDPOINT is set
//! let db = SqliteOptions::file("todo.db").pool(10);
//! let db = match &otel { Some(otel) => db.observed(otel.clone()), None => db };
//! let mut app = routes::build(db);
//! if let Some(otel) = &otel { app.observe(otel.clone()); }
//! ```
//!
//! An `Otel` is also a `kera_log` appender and context: records go to `/v1/logs` with the trace and span of the request
//! they were made in, and a pattern can print `%X{trace_id}`:
//!
//! ```ignore
//! let log = Logger::builder().appender(Console::new()).appender(otel.clone()).context(otel.clone()).build();
//! ```
//!
//! Nothing is instrumented behind the application's back: what is traced is what it hands an `Otel` to.

mod metrics;
mod sql;
mod trace;

pub use trace::{Otel, OtelConfig};

#[cfg(test)]
mod tests;
