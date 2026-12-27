//! A server to load with `bench:load` for how many workers handlers that wait need (#203). `waiting PORT WORKERS` serves
//! on the loopback, over HTTP/1.1 and HTTP/2, with no request log:
//!
//! - `/health`, whose handler answers at once.
//! - `/wait?ms=100`, whose handler sleeps for so long on its worker, 100 ms if it says nothing and a minute at most, as
//!   one that waits for another service does.
//!
//! ```sh
//! bazel run --config=release //keratine-core/bench:waiting -- 8080 256
//! ```

use std::io::Write;
use std::thread;
use std::time::Duration;

use keratine::{App, HandlerResult, Request, Response, ServerConfig};

fn wait(req: &Request) -> HandlerResult {
    let millis = req.param_as::<u64>("ms")?.unwrap_or(100).min(60_000);
    thread::sleep(Duration::from_millis(millis));
    Ok(Response::text("waited"))
}

fn argument(at: usize, name: &str) -> std::io::Result<usize> {
    let given = std::env::args().nth(at).unwrap_or_default();
    given.parse().map_err(|error| std::io::Error::other(format!("{} `{}`: {}; usage: waiting PORT WORKERS", name, given, error)))
}

fn run() -> std::io::Result<()> {
    let port = argument(1, "the port")?;
    let workers = argument(2, "the workers")?;
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.get("/wait", wait);
    app.config(ServerConfig { workers, http2: true, ..ServerConfig::default() });
    app.start_at(&format!("127.0.0.1:{}", port))?.join();
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "waiting: {}", error);
        std::process::exit(1);
    }
}
