//! Connects to an HTTPS server, trusting the system's CA bundle, sends `GET /`, and prints the status line and how
//! long the handshake's parts took: `live_check HOST [PORT] [SUITE] [--connections N]`, where SUITE is one of the
//! names that RFC 8446 gives, to offer that one alone, and N connections are made one after another with the same
//! configuration. It exits with 1 on any failure.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kera_tls::{connect, CipherSuite, HandshakeTimes, TlsConfig, TrustAnchors, SYSTEM_BUNDLE};

fn suite_named(name: &str) -> Option<CipherSuite> {
    [CipherSuite::Aes128GcmSha256, CipherSuite::Aes256GcmSha384, CipherSuite::ChaCha20Poly1305Sha256]
        .into_iter()
        .find(|suite| suite.name() == name)
}

fn milliseconds(duration: Duration) -> String {
    format!("{}.{:02}", duration.as_millis(), (duration.as_micros() % 1000) / 10)
}

fn describe(times: &HandshakeTimes) -> String {
    format!(
        "key exchange {} ms, chain {} ms, CertificateVerify {} ms, key schedule {} ms, handshake {} ms in all",
        milliseconds(times.key_exchange),
        milliseconds(times.certificate_chain),
        milliseconds(times.certificate_verify),
        milliseconds(times.key_schedule),
        milliseconds(times.total)
    )
}

fn check(host: &str, port: u16, suite: Option<CipherSuite>, connections: usize) -> Result<(), String> {
    let anchors = TrustAnchors::system().map_err(|e| format!("{}", e))?;
    println!("{} trust anchors read from {}, {} skipped; rustls-webpki checks the chain with kera_webpki_algs", anchors.len(), SYSTEM_BUNDLE, anchors.skipped());
    let mut config = TlsConfig::new(host, Arc::new(anchors)).alpn_protocols(&[b"http/1.1"]);
    if let Some(suite) = suite {
        config = config.cipher_suites(&[suite]);
    }
    for _ in 0..connections {
        fetch(host, port, &config)?;
    }
    Ok(())
}

fn fetch(host: &str, port: u16, config: &TlsConfig) -> Result<(), String> {
    let address = match (host, port).to_socket_addrs().map_err(|e| format!("cannot resolve {}: {}", host, e))?.next() {
        Some(address) => address,
        None => return Err(format!("no address for {}", host)),
    };
    let socket = TcpStream::connect_timeout(&address, Duration::from_secs(10)).map_err(|e| format!("cannot connect to {}: {}", address, e))?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(30)));
    let started = Instant::now();
    let mut tls = connect(socket, config).map_err(|e| format!("{}", e))?;
    println!(
        "connected to {} ({}): {}, ALPN {}, {} certificates, handshake in {} ms",
        host,
        address,
        tls.cipher_suite().name(),
        match tls.alpn_protocol() {
            Some(protocol) => String::from_utf8_lossy(protocol).to_string(),
            None => "not chosen".to_string(),
        },
        tls.peer_certificates().len(),
        started.elapsed().as_millis()
    );
    println!("{}", describe(&tls.handshake_times()));
    let request = format!("GET / HTTP/1.1\r\nHost: {}\r\nUser-Agent: kera-tls-live-check\r\nConnection: close\r\n\r\n", host);
    tls.write_all(request.as_bytes()).map_err(|e| format!("cannot send the request: {}", e))?;
    let mut response = Vec::new();
    let mut buffer = [0u8; 16384];
    let ending = loop {
        match tls.read(&mut buffer) {
            Ok(0) => break "close_notify".to_string(),
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(error) => break format!("{}", error),
        }
    };
    let text = String::from_utf8_lossy(&response).to_string();
    let status = text.lines().next().unwrap_or("").to_string();
    println!("{} bytes received, ended by {}", response.len(), ending);
    println!("status line: {}", status);
    let _ = tls.close();
    if !status.starts_with("HTTP/1.1 ") {
        return Err("the response has no HTTP/1.1 status line".to_string());
    }
    Ok(())
}

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    let mut connections = 1;
    if let Some(at) = args.iter().position(|arg| arg == "--connections") {
        connections = match args.get(at + 1).map(|count| count.parse::<usize>()) {
            Some(Ok(count)) if count > 0 => count,
            _ => {
                println!("--connections takes a number above 0");
                std::process::exit(1);
            }
        };
        args.drain(at..at + 2);
    }
    let host = match args.get(1) {
        Some(host) => host.clone(),
        None => {
            println!("usage: live_check HOST [PORT] [SUITE] [--connections N]");
            std::process::exit(1);
        }
    };
    let port = match args.get(2) {
        Some(port) => match port.parse::<u16>() {
            Ok(port) => port,
            Err(_) => {
                println!("the port is not a number");
                std::process::exit(1);
            }
        },
        None => 443,
    };
    let suite = match args.get(3) {
        Some(name) => match suite_named(name) {
            Some(suite) => Some(suite),
            None => {
                println!("unknown suite {}", name);
                std::process::exit(1);
            }
        },
        None => None,
    };
    match check(&host, port, suite, connections) {
        Ok(()) => println!("live check passed"),
        Err(error) => {
            println!("live check failed: {}", error);
            std::process::exit(1);
        }
    }
}
