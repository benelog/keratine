//! Serves a page over TLS 1.3 on the loopback, for `openssl s_client` and `curl` to fetch:
//! `live_server CHAIN_PEM KEY_PEM [PORT] [CONNECTIONS] [ALPN]`, where ALPN is a list such as `h2,http/1.1` in the
//! server's order (by default `http/1.1`). It listens on 127.0.0.1:PORT (8443 by default), answers CONNECTIONS
//! connections (1 by default) one after another, printing what each chose, and exits with 1 if any failed.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use kera_tls::{accept, ServerConfig};

fn serve(config: &Arc<ServerConfig>, listener: &TcpListener) -> Result<(), String> {
    let (socket, peer) = listener.accept().map_err(|e| format!("cannot accept: {}", e))?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
    let mut tls = accept(socket, config).map_err(|e| format!("the handshake with {} failed: {}", peer, e))?;
    let alpn = match tls.alpn_protocol() {
        Some(protocol) => String::from_utf8_lossy(protocol).to_string(),
        None => "none".to_string(),
    };
    let suite = match tls.cipher_suite() {
        Some(suite) => suite.name(),
        None => "none",
    };
    let group = match tls.key_exchange_group() {
        Some(group) => group.name(),
        None => "none",
    };
    println!(
        "handshake with {}: {}, {}, ALPN {}, server_name {}",
        peer,
        suite,
        group,
        alpn,
        tls.server_name().unwrap_or("none")
    );
    // The request's head, up to its blank line; a client that sends nothing, as s_client given no input, closes.
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < 16384 {
        match tls.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => request.extend_from_slice(&buffer[..count]),
            Err(error) => {
                println!("the connection ended before a request: {}", error);
                return Ok(());
            }
        }
    }
    let text = String::from_utf8_lossy(&request).to_string();
    let line = text.lines().next().unwrap_or("").to_string();
    if line.is_empty() {
        println!("no request came");
        return Ok(());
    }
    println!("request line: {}", line);
    let body = format!("Hello from kera-tls: {}, {}, ALPN {}\n", suite, group, alpn);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    tls.write_all(response.as_bytes()).map_err(|e| format!("cannot send the response: {}", e))?;
    tls.close().map_err(|e| format!("cannot send close_notify: {}", e))?;
    Ok(())
}

fn run(arguments: &[String]) -> Result<(), String> {
    if arguments.len() < 3 {
        return Err("usage: live_server CHAIN_PEM KEY_PEM [PORT] [CONNECTIONS] [ALPN]".to_string());
    }
    let chain = std::fs::read(&arguments[1]).map_err(|e| format!("cannot read {}: {}", arguments[1], e))?;
    let key = std::fs::read(&arguments[2]).map_err(|e| format!("cannot read {}: {}", arguments[2], e))?;
    let port: u16 = match arguments.get(3) {
        Some(port) => port.parse().map_err(|_| format!("not a port: {}", port))?,
        None => 8443,
    };
    let connections: usize = match arguments.get(4) {
        Some(count) => count.parse().map_err(|_| format!("not a count: {}", count))?,
        None => 1,
    };
    let alpn = arguments.get(5).cloned().unwrap_or_else(|| "http/1.1".to_string());
    let protocols: Vec<&[u8]> = alpn.split(',').filter(|name| !name.is_empty()).map(|name| name.as_bytes()).collect();
    let config = ServerConfig::from_pem(&chain, &key)
        .and_then(|config| config.alpn_protocols(&protocols))
        .map_err(|e| format!("{}", e))?;
    println!("{} certificates in the chain; ALPN {}", config.certificate_chain().len(), alpn);
    let config = Arc::new(config);
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot listen on port {}: {}", port, e))?;
    println!("listening on 127.0.0.1:{}", port);
    let mut failed = 0;
    for _ in 0..connections {
        if let Err(error) = serve(&config, &listener) {
            println!("{}", error);
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("{} of {} connections failed", failed, connections));
    }
    println!("served {} connections", connections);
    Ok(())
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if let Err(error) = run(&arguments) {
        println!("{}", error);
        std::process::exit(1);
    }
}
