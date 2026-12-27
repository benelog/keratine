//! A server for `stop_test.sh`, which sends it signals as a container's runtime does.
//!
//! `serve STOP_TIMEOUT_MILLIS [DRAIN_MILLIS [DIR]]` prints its port on standard output and serves two routes, over
//! HTTP/1.1 and over HTTP/2 with prior knowledge, until SIGTERM or SIGINT; then it drains for `drain_after_signal`, zero
//! by default, stops within the timeout and exits 0. The routes let the test wait for what it needs, not for a time:
//! `/held` makes the file `DIR/held` once its handler has the request, and answers `held` once there is a `DIR/go`, and
//! `/state` answers `serving`, or `draining` once the server has begun to drain.

use std::io::Write;
use std::time::Duration;

use keratine::{App, Request, Response, ServerConfig, Shutdown};

fn main() {
    let shutdown = match Shutdown::subscribe() {
        Ok(shutdown) => shutdown,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{}", error);
            std::process::exit(2);
        }
    };
    let stop_millis = std::env::args().nth(1).and_then(|arg| arg.parse::<u64>().ok()).unwrap_or(5000);
    let drain_millis = std::env::args().nth(2).and_then(|arg| arg.parse::<u64>().ok()).unwrap_or(0);
    let dir = std::env::args().nth(3).unwrap_or_else(|| String::from("."));
    let mut app = App::new();
    app.get("/held", move |_req: &Request| {
        std::fs::write(format!("{}/held", dir), b"")?;
        let go = format!("{}/go", dir);
        while std::fs::metadata(&go).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Response::text("held"))
    });
    let draining = app.draining();
    app.get("/state", move |_req: &Request| Ok(Response::text(if draining.is_on() { "draining" } else { "serving" })));
    app.config(ServerConfig {
        workers: 2,
        http2: true,
        stop_timeout: Duration::from_millis(stop_millis),
        drain_after_signal: Duration::from_millis(drain_millis),
        // Longer than the test waits for anything, so that a connection which the stop forgot isn't closed by these.
        head_timeout: Duration::from_secs(60),
        idle_timeout: Duration::from_secs(60),
        ..ServerConfig::default()
    });
    let server = match app.start_at("127.0.0.1:0") {
        Ok(server) => server,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{}", error);
            std::process::exit(1);
        }
    };
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", server.port());
    let _ = out.flush();
    let stopped = server.stop_on(shutdown);
    let _ = writeln!(std::io::stderr(), "stopped in {} ms, cut {}", stopped.took.as_millis(), stopped.cut);
}
