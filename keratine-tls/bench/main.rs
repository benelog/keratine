//! A load test for the server over TLS: GETs of one path with `CONNECTIONS` threads, first in cleartext and then
//! over TLS 1.3 on kept-alive connections, each sending its requests one after another, then over TLS with a new
//! connection, and so a full handshake, for each request. Every response has to be a 200.
//!
//! ```sh
//! bazel run //keratine-tls/bench:load -- $PWD/ca.pem 127.0.0.1:8080 localhost:8443 /health 10 50
//! ```
//!
//! The client is `kera-tls`'s, on the same machine, so a handshake's rate counts the client's key exchange and
//! check of the certificate as well as the server's.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kera_tls::{TlsConfig, TrustAnchors};

struct Tally {
    done: u64,
    failed: u64,
    latencies: Vec<Duration>,
}

#[derive(Clone, Copy)]
enum Mode {
    Cleartext,
    Kept,
    Handshakes,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: load CA_PEM HOST:PORT HOST:TLS_PORT PATH [SECONDS] [CONNECTIONS]");
        std::process::exit(2);
    }
    let anchors = match TrustAnchors::from_pem_file(&args[1]) {
        Ok(anchors) => Arc::new(anchors),
        Err(error) => {
            eprintln!("cannot read {}: {}", args[1], error);
            std::process::exit(2);
        }
    };
    let plain = args[2].clone();
    let secure = args[3].clone();
    let path = args[4].clone();
    let seconds: u64 = args.get(5).and_then(|value| value.parse().ok()).unwrap_or(10);
    let connections: usize = args.get(6).and_then(|value| value.parse().ok()).unwrap_or(50);
    let host = secure.rsplit_once(':').map(|(host, _)| host.to_string()).unwrap_or_else(|| secure.clone());
    let config = Arc::new(TlsConfig::new(&host, anchors));
    let length = Duration::from_secs(seconds);
    report("HTTP/1.1, cleartext, kept alive", &run(Mode::Cleartext, connections, length, &plain, &path, &config), length);
    report("HTTP/1.1, TLS 1.3, kept alive", &run(Mode::Kept, connections, length, &secure, &path, &config), length);
    report("HTTP/1.1, TLS 1.3, a handshake each", &run(Mode::Handshakes, connections, length, &secure, &path, &config), length);
}

fn run(mode: Mode, connections: usize, length: Duration, address: &str, path: &str, config: &Arc<TlsConfig>) -> Tally {
    let mut threads = Vec::new();
    for _ in 0..connections {
        let address = address.to_string();
        let path = path.to_string();
        let config = config.clone();
        threads.push(thread::spawn(move || match mode {
            Mode::Cleartext => kept(&address, &path, length, None),
            Mode::Kept => kept(&address, &path, length, Some(&config)),
            Mode::Handshakes => handshakes(&address, &path, length, &config),
        }));
    }
    let mut all = Tally { done: 0, failed: 0, latencies: Vec::new() };
    for thread in threads {
        if let Ok(tally) = thread.join() {
            all.done += tally.done;
            all.failed += tally.failed;
            all.latencies.extend(tally.latencies);
        }
    }
    all
}

fn report(name: &str, tally: &Tally, length: Duration) {
    let mut latencies = tally.latencies.clone();
    latencies.sort();
    let at = |share: f64| -> f64 {
        if latencies.is_empty() {
            return 0.0;
        }
        let index = ((latencies.len() as f64 - 1.0) * share) as usize;
        latencies[index].as_secs_f64() * 1000.0
    };
    println!(
        "{}: {} requests, {:.0}/s, p50 {:.2} ms, p99 {:.2} ms, {} failed",
        name,
        tally.done,
        tally.done as f64 / length.as_secs_f64(),
        at(0.5),
        at(0.99),
        tally.failed
    );
}

/// A connection, in cleartext or over TLS.
enum Stream {
    Plain(TcpStream),
    Tls(Box<kera_tls::TlsStream<TcpStream>>),
}

impl Stream {
    fn open(address: &str, config: Option<&TlsConfig>) -> Option<Stream> {
        let stream = TcpStream::connect(address).ok()?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        match config {
            None => Some(Stream::Plain(stream)),
            Some(config) => Some(Stream::Tls(Box::new(kera_tls::connect(stream, config).ok()?))),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.write_all(bytes),
            Stream::Tls(stream) => stream.write_all(bytes),
        }
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.read(buffer),
            Stream::Tls(stream) => stream.read(buffer),
        }
    }
}

fn kept(address: &str, path: &str, length: Duration, config: Option<&TlsConfig>) -> Tally {
    let mut tally = Tally { done: 0, failed: 0, latencies: Vec::new() };
    let Some(mut stream) = Stream::open(address, config) else {
        tally.failed += 1;
        return tally;
    };
    let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\n\r\n", path, address);
    let started = Instant::now();
    let mut buffer: Vec<u8> = Vec::new();
    while started.elapsed() < length {
        let sent = Instant::now();
        if stream.write_all(request.as_bytes()).is_err() {
            tally.failed += 1;
            return tally;
        }
        match read_response(&mut stream, &mut buffer) {
            Some(200) => {
                tally.done += 1;
                tally.latencies.push(sent.elapsed());
            }
            _ => {
                tally.failed += 1;
                return tally;
            }
        }
    }
    tally
}

fn handshakes(address: &str, path: &str, length: Duration, config: &TlsConfig) -> Tally {
    let mut tally = Tally { done: 0, failed: 0, latencies: Vec::new() };
    let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", path, address);
    let started = Instant::now();
    while started.elapsed() < length {
        let sent = Instant::now();
        let Some(mut stream) = Stream::open(address, Some(config)) else {
            tally.failed += 1;
            continue;
        };
        let mut buffer: Vec<u8> = Vec::new();
        let status = if stream.write_all(request.as_bytes()).is_ok() { read_response(&mut stream, &mut buffer) } else { None };
        match status {
            Some(200) => {
                tally.done += 1;
                tally.latencies.push(sent.elapsed());
            }
            _ => tally.failed += 1,
        }
    }
    tally
}

/// Reads one response with a `Content-Length`, and gives its status.
fn read_response(stream: &mut Stream, buffer: &mut Vec<u8>) -> Option<u16> {
    let mut chunk = [0u8; 16384];
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).to_string();
            let status: u16 = head.get(9..12)?.parse().ok()?;
            let length: usize = head
                .lines()
                .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|value| value.trim().to_string()))
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while buffer.len() < end + 4 + length {
                let count = stream.read(&mut chunk).ok()?;
                if count == 0 {
                    return None;
                }
                buffer.extend_from_slice(&chunk[..count]);
            }
            buffer.drain(..end + 4 + length);
            return Some(status);
        }
        let count = stream.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..count]);
    }
}
