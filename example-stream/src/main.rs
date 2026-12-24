//! Responses whose bodies are made as they are sent, to watch with `curl -N`.
//!
//! `bazel run //example-stream:stream -- [PORT]` serves on the loopback, on 8080 by default, over HTTP/1.1 and over HTTP/2
//! with prior knowledge:
//!
//! - `/export?rows=5&delay=500` is a CSV file, one row at a time, each made once the client has taken the last, after a
//!   delay that stands for a query. The server pulls it, so it needs no thread of its own.
//! - `/ticks` is told the time that the program has run, once a second, by one thread for every client. A client that
//!   listens holds no worker.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use keratine::{body_channel, with, App, BodySender, HandlerResult, Request, Response, SendError, ServerConfig, Shutdown};

fn export(req: &Request) -> HandlerResult {
    let rows = req.param("rows").and_then(|rows| rows.parse::<u64>().ok()).unwrap_or(5);
    let delay = req.param("delay").and_then(|delay| delay.parse::<u64>().ok()).unwrap_or(500).min(5000);
    // Zero is the line of the columns' names.
    let mut next = 0;
    let response = Response::stream("text/csv; charset=utf-8", move || {
        if next > rows {
            return Ok(None);
        }
        let line = if next == 0 { String::from("id,square\r\n") } else { format!("{},{}\r\n", next, u128::from(next) * u128::from(next)) };
        if next > 0 {
            thread::sleep(Duration::from_millis(delay));
        }
        next += 1;
        Ok(Some(line.into_bytes()))
    });
    Ok(response.attachment("squares.csv"))
}

/// The clients of `/ticks`.
#[derive(Clone, Default)]
struct Listeners {
    senders: Arc<Mutex<Vec<BodySender>>>,
}

impl Listeners {
    fn add(&self) -> Response {
        let (sender, receiver) = body_channel(16 * 1024);
        // Before the response is returned, only `try_send`: nothing takes from the queue yet.
        let _ = sender.try_send("listening\n");
        self.senders.lock().unwrap().push(sender);
        Response::from_source("text/plain; charset=utf-8", receiver.endless())
    }

    /// Tells everyone, without waiting for a client that is slow, which misses this one, and forgets those that have gone.
    fn tell(&self, text: &str) {
        self.senders.lock().unwrap().retain(|sender| sender.try_send(text) != Err(SendError::Closed));
    }
}

fn app(listeners: &Listeners) -> App {
    let mut app = App::new();
    app.get("/export", export);
    app.get("/ticks", with(listeners, |listeners: &Listeners, _: &Request| Ok(listeners.add())));
    app.after(keratine_gzip::filter);
    app.log_requests();
    app.config(ServerConfig { http2: true, ..ServerConfig::default() });
    app
}

fn run() -> std::io::Result<()> {
    let shutdown = Shutdown::subscribe()?;
    let port = std::env::args().nth(1).unwrap_or_else(|| String::from("8080"));
    let listeners = Listeners::default();
    let server = app(&listeners).start_at(&format!("127.0.0.1:{}", port))?;
    thread::spawn(move || {
        let started = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(1));
            listeners.tell(&format!("{} s\n", started.elapsed().as_secs()));
        }
    });
    server.stop_on(shutdown);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "stream: {}", error);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keratine_test::TestClient;

    #[test]
    fn exports_every_row() {
        let app = app(&Listeners::default());
        let mut client = TestClient::new(&app);
        let export = client.get("/export?rows=3&delay=0");
        export.assert_status(200).assert_header("Content-Type", "text/csv; charset=utf-8");
        assert_eq!(export.text(), "id,square\r\n1,1\r\n2,4\r\n3,9\r\n");
    }

    #[test]
    fn tells_those_that_listen() {
        let listeners = Listeners::default();
        let app = app(&listeners);
        let mut client = TestClient::new(&app);
        let ticks = client.get("/ticks");
        assert_eq!(ticks.next_piece(), Some(b"listening\n".to_vec()));
        listeners.tell("1 s\n");
        assert_eq!(ticks.next_piece(), Some(b"1 s\n".to_vec()));
        drop(ticks);
        listeners.tell("2 s\n");
        assert!(listeners.senders.lock().unwrap().is_empty());
    }
}
