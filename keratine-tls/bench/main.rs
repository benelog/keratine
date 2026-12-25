//! A load test for the server over TLS: GETs of one path with `CONNECTIONS` threads, first over HTTP/1.1 in
//! cleartext and then over TLS 1.3 on kept-alive connections, each sending its requests one after another, then over
//! HTTP/2 in cleartext with prior knowledge and over TLS 1.3 with `h2` chosen by ALPN, each connection with `STREAMS`
//! requests open at once as `//keratine-core/bench:load` runs them, and last over HTTP/1.1 and TLS with a new
//! connection, and so a full handshake, for each request. Every response has to be a 200; a `STREAMS` of 0 leaves
//! HTTP/2 out.
//!
//! What it prints is counted as `//keratine-core/bench:load` counts it: the rate is of the requests answered within
//! `SECONDS`, and a run whose last answer came later says so. A client here waits 10 seconds for an answer, and then
//! counts the request as failed and leaves its connection.
//!
//! ```sh
//! bazel run //keratine-tls/bench:load -- $PWD/ca.pem 127.0.0.1:8080 localhost:8443 /health 10 50 10
//! ```
//!
//! The client is `kera-tls`'s, on the same machine, so a handshake's rate counts the client's key exchange and
//! check of the certificate as well as the server's.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Barrier, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::{Config, Connection, Field};
use kera_tls::{TlsConfig, TrustAnchors};

/// The planned seconds of a run, on one clock for all its connections.
#[derive(Clone, Copy)]
struct Plan {
    began: Instant,
    length: Duration,
}

impl Plan {
    fn is_over(&self) -> bool {
        self.began.elapsed() >= self.length
    }
}

/// Where the connections of a run wait for each other, so that its clock starts once all of them are open, or failed.
struct Start {
    ready: Barrier,
    began: OnceLock<Instant>,
    length: Duration,
}

impl Start {
    fn wait(&self) -> Plan {
        self.ready.wait();
        Plan { began: *self.began.get_or_init(Instant::now), length: self.length }
    }
}

#[derive(Default)]
struct Tally {
    done: u64,
    /// How many of `done` were answered after the planned seconds, which the rate leaves out.
    late: u64,
    /// When the last of `done` was answered, from the start of the run.
    last: Duration,
    failed: u64,
    /// How many of `failed` were answered, but with another status than a 200.
    refused: u64,
    latencies: Vec<Duration>,
}

impl Tally {
    fn answered(&mut self, plan: Plan, sent: Instant) {
        let now = Instant::now();
        let at = now.duration_since(plan.began);
        self.done += 1;
        if at > plan.length {
            self.late += 1;
        }
        self.last = self.last.max(at);
        self.latencies.push(now.duration_since(sent));
    }

    fn refused(&mut self) {
        self.failed += 1;
        self.refused += 1;
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Cleartext,
    Kept,
    Handshakes,
    /// HTTP/2 with prior knowledge in cleartext, with this many streams open on each connection.
    H2Cleartext(usize),
    /// HTTP/2 over TLS 1.3, offered by ALPN, with this many streams open on each connection.
    H2Tls(usize),
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: load CA_PEM HOST:PORT HOST:TLS_PORT PATH [SECONDS] [CONNECTIONS] [STREAMS]");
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
    let streams: usize = args.get(7).and_then(|value| value.parse().ok()).unwrap_or(10);
    let host = secure.rsplit_once(':').map(|(host, _)| host.to_string()).unwrap_or_else(|| secure.clone());
    let config = Arc::new(TlsConfig::new(&host, anchors.clone()));
    let h2_config = Arc::new(TlsConfig::new(&host, anchors).alpn_protocols(&[b"h2"]));
    let length = Duration::from_secs(seconds);
    report("HTTP/1.1, cleartext, kept alive", &run(Mode::Cleartext, connections, length, &plain, &path, &config), length);
    report("HTTP/1.1, TLS 1.3, kept alive", &run(Mode::Kept, connections, length, &secure, &path, &config), length);
    if streams > 0 {
        let name = format!("HTTP/2 x{}, cleartext", streams);
        report(&name, &run(Mode::H2Cleartext(streams), connections, length, &plain, &path, &config), length);
        let name = format!("HTTP/2 x{}, TLS 1.3", streams);
        report(&name, &run(Mode::H2Tls(streams), connections, length, &secure, &path, &h2_config), length);
    }
    report("HTTP/1.1, TLS 1.3, a handshake each", &run(Mode::Handshakes, connections, length, &secure, &path, &config), length);
}

fn run(mode: Mode, connections: usize, length: Duration, address: &str, path: &str, config: &Arc<TlsConfig>) -> Tally {
    let start = Arc::new(Start { ready: Barrier::new(connections), began: OnceLock::new(), length });
    let mut threads = Vec::new();
    for _ in 0..connections {
        let address = address.to_string();
        let path = path.to_string();
        let config = config.clone();
        let start = start.clone();
        threads.push(thread::spawn(move || match mode {
            Mode::Cleartext => kept(&address, &path, &start, None),
            Mode::Kept => kept(&address, &path, &start, Some(&config)),
            Mode::Handshakes => handshakes(&address, &path, &start, &config),
            Mode::H2Cleartext(streams) => http2(&address, &path, &start, None, streams),
            Mode::H2Tls(streams) => http2(&address, &path, &start, Some(&config), streams),
        }));
    }
    let mut all = Tally::default();
    for thread in threads {
        if let Ok(tally) = thread.join() {
            all.done += tally.done;
            all.late += tally.late;
            all.last = all.last.max(tally.last);
            all.failed += tally.failed;
            all.refused += tally.refused;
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
    let seconds = length.as_secs_f64();
    let mut line = format!(
        "{}: {} requests, {:.0}/s, p50 {:.2} ms, p99 {:.2} ms, {} failed",
        name,
        tally.done,
        (tally.done - tally.late) as f64 / seconds,
        at(0.5),
        at(0.99),
        tally.failed
    );
    if tally.refused > 0 {
        line.push_str(&format!(", {} of them answered with a status other than 200", tally.refused));
    }
    let last = tally.last.as_secs_f64();
    if last > seconds * 1.01 {
        line.push_str(&format!(
            "; {} of the requests ended after the {:.0} s and aren't in that rate: the last at {:.2} s, which with them makes {:.0}/s",
            tally.late,
            seconds,
            last,
            tally.done as f64 / last
        ));
    }
    println!("{}", line);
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

    /// Whether the connection may speak HTTP/2: in cleartext by prior knowledge, and over TLS once the server has
    /// chosen `h2` by ALPN, as RFC 9113's 3.2 requires.
    fn speaks_h2(&self) -> bool {
        match self {
            Stream::Plain(_) => true,
            Stream::Tls(stream) => stream.alpn_protocol() == Some(&b"h2"[..]),
        }
    }
}

fn kept(address: &str, path: &str, start: &Start, config: Option<&TlsConfig>) -> Tally {
    let mut tally = Tally::default();
    let opened = Stream::open(address, config);
    let plan = start.wait();
    let Some(mut stream) = opened else {
        tally.failed += 1;
        return tally;
    };
    let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\n\r\n", path, address);
    let mut buffer: Vec<u8> = Vec::new();
    while !plan.is_over() {
        let sent = Instant::now();
        if stream.write_all(request.as_bytes()).is_err() {
            tally.failed += 1;
            return tally;
        }
        match read_response(&mut stream, &mut buffer) {
            Some(200) => tally.answered(plan, sent),
            Some(_) => {
                tally.refused();
                return tally;
            }
            None => {
                tally.failed += 1;
                return tally;
            }
        }
    }
    tally
}

fn handshakes(address: &str, path: &str, start: &Start, config: &TlsConfig) -> Tally {
    let mut tally = Tally::default();
    let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", path, address);
    let plan = start.wait();
    while !plan.is_over() {
        let sent = Instant::now();
        let Some(mut stream) = Stream::open(address, Some(config)) else {
            tally.failed += 1;
            continue;
        };
        let mut buffer: Vec<u8> = Vec::new();
        let status = if stream.write_all(request.as_bytes()).is_ok() { read_response(&mut stream, &mut buffer) } else { None };
        match status {
            Some(200) => tally.answered(plan, sent),
            Some(_) => tally.refused(),
            None => tally.failed += 1,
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

/// Keeps `streams` GETs open at once on one HTTP/2 connection, in cleartext or over TLS, until `length` is over, as
/// `//keratine-core/bench:load` does, and counts each that ends with a 200.
fn http2(address: &str, path: &str, start: &Start, config: Option<&TlsConfig>, streams: usize) -> Tally {
    let mut tally = Tally::default();
    let opened = Stream::open(address, config);
    let plan = start.wait();
    let Some(mut stream) = opened else {
        tally.failed += 1;
        return tally;
    };
    if !stream.speaks_h2() {
        tally.failed += 1;
        return tally;
    }
    let scheme = if config.is_some() { "https" } else { "http" };
    let fields = [Field::new(":method", "GET"), Field::new(":scheme", scheme), Field::new(":authority", address), Field::new(":path", path)];
    let mut h2 = Connection::new(Config::default());
    let mut open: Vec<(u32, Instant, bool)> = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        while !plan.is_over() && open.len() < streams && h2.can_open_stream() {
            let id = match h2.open_stream(&fields, true) {
                Ok(id) => id,
                Err(_) => break,
            };
            open.push((id, Instant::now(), true));
        }
        if stream.write_all(&h2.take_output()).is_err() {
            tally.failed += open.len() as u64;
            return tally;
        }
        if open.is_empty() {
            return tally;
        }
        let count = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => {
                tally.failed += open.len() as u64;
                return tally;
            }
            Ok(count) => count,
        };
        if h2.receive(&chunk[..count]).is_err() {
            tally.failed += open.len() as u64;
            return tally;
        }
        let mut at = 0;
        while at < open.len() {
            let (id, sent, _) = open[at];
            if !h2.has_progress(id) {
                at += 1;
                continue;
            }
            match h2.poll(id) {
                Ok(progress) if !progress.ended => {
                    if progress.head.is_some_and(|head| head.status != 200) {
                        open[at].2 = false;
                    }
                    at += 1;
                }
                Ok(progress) => {
                    if open[at].2 && progress.head.map_or(true, |head| head.status == 200) {
                        tally.answered(plan, sent);
                    } else {
                        tally.refused();
                    }
                    h2.release(id);
                    open.remove(at);
                }
                Err(_) => {
                    tally.failed += 1;
                    h2.release(id);
                    open.remove(at);
                }
            }
        }
    }
}
