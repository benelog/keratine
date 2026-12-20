//! A load test for the server: GETs of one path, first over HTTP/1.1 with `CONNECTIONS` kept-alive connections,
//! each sending its requests one after another, then over HTTP/2 with prior knowledge on as many connections, each
//! with `STREAMS` requests open at once. Each connection is a thread; every response has to be a 200.
//!
//! ```sh
//! bazel run //keratine-core/bench:load -- 127.0.0.1:8080 /health 10 50 10
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use kera_h2::{Config, Connection, Field};

struct Tally {
    done: u64,
    failed: u64,
    latencies: Vec<Duration>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: load HOST:PORT PATH [SECONDS] [CONNECTIONS] [STREAMS]");
        std::process::exit(2);
    }
    let address = args[1].clone();
    let path = args[2].clone();
    let seconds: u64 = args.get(3).and_then(|value| value.parse().ok()).unwrap_or(10);
    let connections: usize = args.get(4).and_then(|value| value.parse().ok()).unwrap_or(50);
    let streams: usize = args.get(5).and_then(|value| value.parse().ok()).unwrap_or(10);
    let length = Duration::from_secs(seconds);
    report("HTTP/1.1", &run(connections, length, &address, &path, 0), length);
    report(&format!("HTTP/2 x{}", streams), &run(connections, length, &address, &path, streams), length);
}

fn run(connections: usize, length: Duration, address: &str, path: &str, streams: usize) -> Tally {
    let mut threads = Vec::new();
    for _ in 0..connections {
        let address = address.to_string();
        let path = path.to_string();
        threads.push(thread::spawn(move || if streams == 0 { http1(&address, &path, length) } else { http2(&address, &path, length, streams) }));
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

fn http1(address: &str, path: &str, length: Duration) -> Tally {
    let mut tally = Tally { done: 0, failed: 0, latencies: Vec::new() };
    let Ok(mut stream) = TcpStream::connect(address) else {
        tally.failed += 1;
        return tally;
    };
    let _ = stream.set_nodelay(true);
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

/// Reads one response with a `Content-Length`, and gives its status.
fn read_response(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<u16> {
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

fn http2(address: &str, path: &str, length: Duration, streams: usize) -> Tally {
    let mut tally = Tally { done: 0, failed: 0, latencies: Vec::new() };
    let Ok(mut stream) = TcpStream::connect(address) else {
        tally.failed += 1;
        return tally;
    };
    let _ = stream.set_nodelay(true);
    let fields = vec![Field::new(":method", "GET"), Field::new(":scheme", "http"), Field::new(":authority", address), Field::new(":path", path)];
    let mut h2 = Connection::new(Config::default());
    let mut open: Vec<(u32, Instant, bool)> = Vec::new();
    let started = Instant::now();
    let mut chunk = [0u8; 65536];
    loop {
        while started.elapsed() < length && open.len() < streams && h2.can_open_stream() {
            match h2.open_stream(&fields, true) {
                Ok(id) => open.push((id, Instant::now(), true)),
                Err(_) => break,
            }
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
                    let is_ok = open[at].2 && progress.head.map_or(true, |head| head.status == 200);
                    if is_ok {
                        tally.done += 1;
                        tally.latencies.push(sent.elapsed());
                    } else {
                        tally.failed += 1;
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
