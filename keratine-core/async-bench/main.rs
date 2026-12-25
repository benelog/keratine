//! The server that #193 measured: a handler that waits, plain and async, and one that doesn't.
//!
//! `bazel run --config=release //keratine-core/async-bench:async_bench -- PORT WORKERS` serves, without a request log:
//!
//! - `/plain?ms=100`, whose handler sleeps on its worker.
//! - `/async?ms=100`, whose handler waits on a timer and holds no worker.
//! - `/ready`, an async handler that never waits, for what the future itself costs.
//! - `/health`, a plain one.

use std::io::Write;
use std::thread;
use std::time::Duration;

use keratine::{with_async, App, HandlerResult, HttpError, Request, Response, ServerConfig, Shutdown, Timer};

fn millis(req: &Request) -> Result<Duration, HttpError> {
    Ok(Duration::from_millis(req.param_as::<u64>("ms")?.unwrap_or(100).min(60_000)))
}

fn plain(req: &Request) -> HandlerResult {
    thread::sleep(millis(req)?);
    Ok(Response::text("waited"))
}

async fn later(timer: &Timer, req: &Request) -> HandlerResult {
    timer.sleep(millis(req)?).await;
    Ok(Response::text("waited"))
}

async fn ready(_: &Request) -> HandlerResult {
    Ok(Response::text("ok"))
}

fn run() -> std::io::Result<()> {
    let shutdown = Shutdown::subscribe()?;
    let mut args = std::env::args().skip(1).filter_map(|arg| arg.parse::<usize>().ok());
    let port = args.next().unwrap_or(8080);
    let workers = args.next().unwrap_or(32);
    let timer = Timer::start()?;
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.get("/plain", plain);
    app.get_async("/async", with_async(&timer, |timer: &Timer, req: &Request| Box::pin(later(timer, req))));
    app.get_async("/ready", |req: &Request| Box::pin(ready(req)));
    app.config(ServerConfig { workers, http2: true, ..ServerConfig::default() });
    app.start_at(&format!("127.0.0.1:{}", port))?.stop_on(shutdown);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "async_bench: {}", error);
        std::process::exit(1);
    }
}
