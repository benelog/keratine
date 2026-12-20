//! A server for `stop_test.sh`, which sends it signals as a container's runtime does.
//!
//! `serve STOP_TIMEOUT_MILLIS [DRAIN_MILLIS]` prints its port on standard output and serves `/slow/{millis}`, which
//! answers `slow` after that long, over HTTP/1.1 and over HTTP/2 with prior knowledge, until SIGTERM or SIGINT; then it
//! drains for `drain_after_signal`, zero by default, stops within the timeout and exits 0.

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
    let mut app = App::new();
    app.get("/slow/{millis}", |req: &Request| {
        let millis = req.path_param_i64("millis")?.clamp(0, 60_000) as u64;
        std::thread::sleep(Duration::from_millis(millis));
        Ok(Response::text("slow"))
    });
    app.config(ServerConfig {
        workers: 2,
        http2: true,
        stop_timeout: Duration::from_millis(stop_millis),
        drain_after_signal: Duration::from_millis(drain_millis),
        ..ServerConfig::default()
    });
    let server = match app.start_at("127.0.0.1:0") {
        Ok(server) => server,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "cannot listen: {}", error);
            std::process::exit(1);
        }
    };
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", server.port());
    let _ = out.flush();
    let stopped = server.stop_on(shutdown);
    let _ = writeln!(std::io::stderr(), "stopped in {} ms, cut {}", stopped.took.as_millis(), stopped.cut);
}
