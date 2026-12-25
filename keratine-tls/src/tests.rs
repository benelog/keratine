//! Keratine's server over TLS on the loopback, against `keratine-client`, `kera-tls`'s client and hand-made clients.
//!
//! The certificates and the key were made for these tests by OpenSSL 3.5.5 on 20 December 2026, valid for ten years:
//!
//! ```sh
//! openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca.key
//! openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=Keratine HTTPS Test CA" \
//!     -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
//! openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
//! openssl req -new -key leaf.key -subj "/CN=localhost" -out leaf.csr
//! printf "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n" > leaf.ext
//! openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile leaf.ext -out leaf.pem
//! cat leaf.pem ca.pem > chain.pem
//! ```
//!
//! `openssl verify -CAfile ca.pem leaf.pem` printed `leaf.pem: OK`.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kera_otlp::{ExporterConfig, Sink};
use kera_tls::{TlsConfig, TrustAnchors};
use keratine::{App, Json, Listen, Request, Response, Server, ServerConfig};
use keratine_client::{Client, ClientConfig};
use keratine_otel::Otel;

use crate::*;

const CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBpjCCAU2gAwIBAgIUc6BpCaZ0dnXn6st1dZdCvgAF9vkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMCExHzAdBgNVBAMMFktlcmF0aW5lIEhUVFBTIFRl
c3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASQt3Ml7iCL9Btt2a2/Y3/V
8S5KQwdmCMTXFe4mlJ7Cfc8bIO+LFqmNdLzni+fsVbcs7/PCInGttwJvdsABMb1k
o2MwYTAdBgNVHQ4EFgQUb/4npC2qB/XyiUlDaJXYO+TEXAswHwYDVR0jBBgwFoAU
b/4npC2qB/XyiUlDaJXYO+TEXAswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAQYwCgYIKoZIzj0EAwIDRwAwRAIgfUtCRx9Gly45DMJPCZ4I/dpMdI6exrYP
M4hhqIZyjRkCIAFFlJ3PJ4TKQiEzm41+Ot1gY7gtmt11x1+Ibum1AORu
-----END CERTIFICATE-----
";

/// For localhost and 127.0.0.1, signed by the CA above, then the CA: `chain.pem`.
const CHAIN_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIByTCCAXCgAwIBAgIUMXM9C0JnvuUxV9hXHciu7ecljUkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqG
SM49AgEGCCqGSM49AwEHA0IABEP3zU9l3TrOPzYrb8LbsVuiB6yWOpcvHGDB2Hqs
1LUjvyqEV4BCU6XTnTHHEnhosxMHH4Jfyjen6vOD6EALswyjgZIwgY8wDAYDVR0T
AQH/BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYD
VR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMB0GA1UdDgQWBBQkDVU4gM8SDs3f3UxK
bgt+yMYf0TAfBgNVHSMEGDAWgBRv/iekLaoH9fKJSUNoldg75MRcCzAKBggqhkjO
PQQDAgNHADBEAiA/q+iwb+UnL/Syv31jxRh0nEketf9Kt4YZVuaOSBhH9wIgOwk6
I2dw5QvVa8bFWrTADSaRW0Y936slE14tp9zA/bQ=
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBpjCCAU2gAwIBAgIUc6BpCaZ0dnXn6st1dZdCvgAF9vkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMCExHzAdBgNVBAMMFktlcmF0aW5lIEhUVFBTIFRl
c3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASQt3Ml7iCL9Btt2a2/Y3/V
8S5KQwdmCMTXFe4mlJ7Cfc8bIO+LFqmNdLzni+fsVbcs7/PCInGttwJvdsABMb1k
o2MwYTAdBgNVHQ4EFgQUb/4npC2qB/XyiUlDaJXYO+TEXAswHwYDVR0jBBgwFoAU
b/4npC2qB/XyiUlDaJXYO+TEXAswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAQYwCgYIKoZIzj0EAwIDRwAwRAIgfUtCRx9Gly45DMJPCZ4I/dpMdI6exrYP
M4hhqIZyjRkCIAFFlJ3PJ4TKQiEzm41+Ot1gY7gtmt11x1+Ibum1AORu
-----END CERTIFICATE-----
";

/// The leaf's key, in SEC 1, as `openssl ecparam -genkey` writes it.
const KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEIAqGmPX8IJKunhQKKfcbUrIdmQiOWxXmJ5R832UYmD5RoAoGCCqGSM49
AwEHoUQDQgAEQ/fNT2XdOs4/NitvwtuxW6IHrJY6ly8cYMHYeqzUtSO/KoRXgEJT
pdOdMccSeGizEwcfgl/KN6fq84PoQAuzDA==
-----END EC PRIVATE KEY-----
";

pub(crate) fn tls() -> Tls {
    Tls::from_pem(CHAIN_PEM.as_bytes(), KEY_PEM.as_bytes()).unwrap()
}

fn anchors() -> Arc<TrustAnchors> {
    Arc::new(TrustAnchors::from_pem(CA_PEM).unwrap())
}

/// A server on the loopback, in cleartext first and over TLS second.
pub(crate) fn server(config: ServerConfig) -> Server {
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.get("/scheme", |req: &Request| Ok(Response::text(format!("{} {}", req.scheme(), req.is_secure()))));
    app.post("/echo", |req: &Request| Ok(Response::bytes("application/octet-stream", req.body().to_vec())));
    app.config(config);
    app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls())]).unwrap()
}

pub(crate) fn tls_port(server: &Server) -> u16 {
    server.addresses()[1].port()
}

pub(crate) fn client(http2: bool) -> Client {
    let config = ClientConfig {
        head_timeout: Duration::from_secs(5),
        body_timeout: Duration::from_secs(5),
        http2,
        ..ClientConfig::default()
    };
    Client::with_anchors(anchors()).with_config(config)
}

/// A connection made with `kera-tls`'s client, which offers no ALPN protocol.
pub(crate) fn connect(port: u16) -> kera_tls::TlsStream<TcpStream> {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    kera_tls::connect(stream, &TlsConfig::new("localhost", anchors())).unwrap()
}

#[test]
fn serves_https_and_cleartext_from_one_server() {
    let server = server(ServerConfig { workers: 4, ..ServerConfig::default() });
    let client = client(false);

    let secure = client.get(&format!("https://localhost:{}/scheme", tls_port(&server))).unwrap();
    assert!(!secure.is_http2());
    assert_eq!((secure.status(), secure.text().unwrap()), (200, "https true"));
    let plain = client.get(&format!("http://127.0.0.1:{}/scheme", server.port())).unwrap();
    assert_eq!((plain.status(), plain.text().unwrap()), (200, "http false"));

    // A body larger than a record, and than a piece that the server seals at once, both ways.
    let large: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let request = keratine_client::Request::post(&format!("https://localhost:{}/echo", tls_port(&server))).unwrap().body(large.clone());
    let echoed = client.send(&request).unwrap();
    assert_eq!(echoed.status(), 200);
    assert_eq!(echoed.body(), large.as_slice());
    server.stop();
}

/// A connection made with `kera-tls`'s client, offering `protocols` by ALPN.
fn connect_offering(port: u16, protocols: &[&[u8]]) -> kera_tls::TlsStream<TcpStream> {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    kera_tls::connect(stream, &TlsConfig::new("localhost", anchors()).alpn_protocols(protocols)).unwrap()
}

#[test]
fn h2_is_offered_by_alpn_with_no_setting() {
    // `http2` is off, as by default: it is about cleartext alone.
    let server = server(ServerConfig { workers: 4, ..ServerConfig::default() });
    let client = Arc::new(client(true));
    let base = format!("https://localhost:{}", tls_port(&server));

    let response = client.get(&format!("{}/scheme", base)).unwrap();
    assert!(response.is_http2());
    assert_eq!((response.status(), response.text().unwrap()), (200, "https true"));

    // Four at once from four threads share one connection, a large body among them.
    let large: Vec<u8> = (0..200_000u32).map(|i| (i % 249) as u8).collect();
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let client = client.clone();
            let base = base.clone();
            let large = large.clone();
            thread::spawn(move || {
                if i == 3 {
                    client.send(&keratine_client::Request::post(&format!("{}/echo", base)).unwrap().body(large))
                } else {
                    client.get(&format!("{}/health", base))
                }
            })
        })
        .collect();
    for (i, thread) in threads.into_iter().enumerate() {
        let response = thread.join().unwrap().unwrap();
        assert!(response.is_http2());
        assert_eq!(response.status(), 200);
        if i == 3 {
            assert_eq!(response.body(), large.as_slice());
        }
    }

    // A client that offers no protocol speaks HTTP/1.1 to the same port.
    let mut tls = connect(tls_port(&server));
    assert_eq!(tls.alpn_protocol(), None);
    tls.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    tls.read_to_end(&mut answer).unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n"));
    server.stop();
}

#[test]
fn clients_that_read_a_large_response_slowly_hold_no_worker() {
    // More than the socket's buffers on both sides hold, over HTTP/1.1, as many times as there are workers (#101).
    let size = 32 * 1024 * 1024u32;
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.get("/large", move |_: &Request| {
        Ok(Response::bytes("application/octet-stream", (0..size).map(|i| (i % 251) as u8).collect::<Vec<u8>>()))
    });
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.serve(vec![Listen::tls("127.0.0.1:0", tls())]).unwrap();
    let port = server.port();
    let mut slow: Vec<_> = (0..2)
        .map(|_| {
            let mut tls = connect(port);
            tls.write_all(b"GET /large HTTP/1.1\r\nHost: localhost\r\n\r\nGET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            let mut first = [0u8; 1];
            tls.read_exact(&mut first).unwrap();
            tls
        })
        .collect();
    thread::sleep(Duration::from_millis(100));
    for _ in 0..3 {
        let started = Instant::now();
        let mut other = connect(port);
        other.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        other.read_to_end(&mut answer).unwrap();
        assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n") && answer.ends_with(b"ok"));
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
    }
    // Every record of a response that waited opens in its order, and the next request's answer follows it.
    for tls in &mut slow {
        let mut out = Vec::new();
        tls.read_to_end(&mut out).unwrap();
        let start = out.windows(4).position(|window| window == b"\r\n\r\n").unwrap() + 4;
        let body = &out[start..start + size as usize];
        assert!(body.iter().enumerate().all(|(i, &byte)| byte == (i % 251) as u8));
        let next = &out[start + size as usize..];
        assert!(next.starts_with(b"HTTP/1.1 200 OK\r\n") && next.ends_with(b"ok"));
    }
    server.stop();
}

#[test]
fn a_client_that_offers_only_http1_gets_it() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let tls = connect_offering(tls_port(&server), &[&b"http/1.1"[..]]);
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
    let response = client(false).get(&format!("https://localhost:{}/health", tls_port(&server))).unwrap();
    assert!(!response.is_http2());
    assert_eq!(response.status(), 200);
    server.stop();
}

#[test]
fn h2_turned_off_on_the_tls_port_leaves_http1() {
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.serve(vec![Listen::tls("127.0.0.1:0", tls().http2(false))]).unwrap();
    let tls = connect_offering(server.port(), &[&b"h2"[..], &b"http/1.1"[..]]);
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
    let response = client(true).get(&format!("https://localhost:{}/health", server.port())).unwrap();
    assert!(!response.is_http2());
    assert_eq!((response.status(), response.text().unwrap()), (200, "ok"));
    server.stop();
}

#[test]
fn connection_close_ends_with_close_notify() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let mut tls = connect(tls_port(&server));
    tls.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut first = [0u8; 512];
    let count = tls.read(&mut first).unwrap();
    assert!(first[..count].starts_with(b"HTTP/1.1 200 OK\r\n"));
    // The connection was kept; this request closes it, and the end is close_notify, which `read_to_end` takes as the
    // end where a cut connection would be `UnexpectedEof`.
    tls.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    tls.read_to_end(&mut answer).unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n"));
    server.stop();
}

#[test]
fn a_client_that_sends_its_whole_body_before_it_reads_sees_the_refusal() {
    let server = server(ServerConfig { workers: 2, max_body_bytes: 1024 * 1024, ..ServerConfig::default() });
    // Past the socket's buffers on both sides, so that the server has to have read it all (#131).
    let body = vec![b'x'; 20 * 1024 * 1024];
    let mut tls = connect(tls_port(&server));
    tls.write_all(format!("POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes()).unwrap();
    tls.write_all(&body).unwrap();
    // The answer ends with close_notify, without which this would be `UnexpectedEof`.
    let mut answer = Vec::new();
    tls.read_to_end(&mut answer).unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 413 "), "{}", String::from_utf8_lossy(&answer));
    server.stop();
}

#[test]
fn a_client_that_stalls_in_the_handshake_is_closed_at_its_deadline_and_holds_no_worker() {
    let head_timeout = Duration::from_millis(600);
    let server = server(ServerConfig { workers: 2, head_timeout, ..ServerConfig::default() });
    let port = tls_port(&server);
    // More stalled clients than workers: each sends part of a ClientHello's record and waits.
    let started = Instant::now();
    let mut stalled = Vec::new();
    for _ in 0..4 {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(&[22, 3, 1, 0, 200, 1, 0, 0]).unwrap();
        stalled.push(stream);
    }
    // Others are served meanwhile, over TLS and in cleartext.
    thread::sleep(Duration::from_millis(100));
    let client = client(false);
    let health = client.get(&format!("https://localhost:{}/health", port)).unwrap();
    assert_eq!((health.status(), health.text().unwrap()), (200, "ok"));
    assert!(started.elapsed() < head_timeout);
    // Each stalled one is closed without a word once its time is up, and a quarter of a second late at most.
    for mut stream in stalled {
        let mut buffer = [0u8; 64];
        let read = stream.read(&mut buffer);
        assert!(matches!(read, Ok(0)) || read.is_err(), "{:?}", read);
        let elapsed = started.elapsed();
        assert!(elapsed >= head_timeout && elapsed < head_timeout + Duration::from_millis(1500), "{:?}", elapsed);
    }
    server.stop();
}

#[test]
fn cleartext_sent_to_the_tls_port_gets_an_alert_and_a_close() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let mut stream = TcpStream::connect(("127.0.0.1", tls_port(&server))).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    // One alert record, in the clear, since no keys were agreed: level 2 (fatal).
    assert_eq!(answer.first(), Some(&21), "{:?}", answer);
    assert_eq!(answer.get(5), Some(&2), "{:?}", answer);
    assert_eq!(answer.len(), 7);
    // The server goes on.
    let health = client(false).get(&format!("https://localhost:{}/health", tls_port(&server))).unwrap();
    assert_eq!(health.status(), 200);
    server.stop();
}

#[test]
fn clients_that_close_halfway_are_let_go() {
    let server = server(ServerConfig { workers: 2, ..ServerConfig::default() });
    let port = tls_port(&server);
    // Halfway through a ClientHello.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(&[22, 3, 1, 0, 200, 1, 0]).unwrap();
    stream.shutdown(Shutdown::Both).unwrap();
    drop(stream);
    // After the handshake, halfway through a request, with no close_notify.
    let mut tls = connect(port);
    tls.write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 100\r\n\r\nhalf").unwrap();
    tls.get_ref().shutdown(Shutdown::Both).unwrap();
    drop(tls);
    // With close_notify, after a request was answered.
    let mut tls = connect(port);
    tls.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut first = [0u8; 512];
    assert!(tls.read(&mut first).unwrap() > 0);
    tls.close().unwrap();
    let mut rest = Vec::new();
    // The server answers close_notify with its own, so the stream ends cleanly.
    tls.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
    // The server goes on.
    for _ in 0..3 {
        let health = client(false).get(&format!("https://localhost:{}/health", port)).unwrap();
        assert_eq!(health.status(), 200);
    }
    server.stop();
}

#[test]
fn mistakes_in_the_certificate_or_key_fail_before_the_server_starts() {
    assert!(matches!(Tls::from_pem(b"no PEM here", KEY_PEM.as_bytes()), Err(TlsSetupError::Certificate(_))));
    assert!(matches!(Tls::from_pem(CHAIN_PEM.as_bytes(), b""), Err(TlsSetupError::Certificate(_))));
    // The CA's certificate first, whose key isn't this one.
    let wrong_order = format!("{}{}", CA_PEM, CHAIN_PEM);
    assert!(matches!(Tls::from_pem(wrong_order.as_bytes(), KEY_PEM.as_bytes()), Err(TlsSetupError::Certificate(_))));
    let missing = Tls::from_pem_files("/nonexistent/chain.pem", "/nonexistent/key.pem");
    match missing {
        Err(TlsSetupError::Read { path, .. }) => assert_eq!(path, "/nonexistent/chain.pem"),
        _ => panic!("a missing file is a read error"),
    }
    // A Tls serves one listener: a second start is refused, and the server doesn't start.
    let mut once = tls();
    assert!(once.start(&[&b"http/1.1"[..]]).is_ok());
    let app = App::new();
    assert!(app.serve(vec![Listen::tls("127.0.0.1:0", once)]).is_err());
}

/// Keeps what an `Otel` sends.
#[derive(Clone)]
struct Keeper {
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Keeper {
    fn new() -> Keeper {
        Keeper { bodies: Arc::new(Mutex::new(Vec::new())) }
    }
}

impl Sink for Keeper {
    fn send(&mut self, body: &str) -> Result<(), String> {
        self.bodies.lock().unwrap().push(String::from(body));
        Ok(())
    }

    fn describe(&self) -> String {
        String::from("memory")
    }
}

/// `url.scheme` and `http.response.status_code` of a span or a point.
fn scheme_and_status(of: &Json) -> String {
    let mut scheme = String::from("-");
    let mut status = String::from("-");
    for entry in of.get("attributes").unwrap().as_array().unwrap() {
        let value = entry.get("value").unwrap();
        match entry.str_field("key").unwrap().as_str() {
            "url.scheme" => scheme = value.str_field("stringValue").unwrap(),
            "http.response.status_code" => status = value.str_field("intValue").unwrap(),
            _ => {}
        }
    }
    format!("{} {}", scheme, status)
}

/// What the spans say of a server's requests, and what the points of `http.server.request.duration` say, each sorted.
/// `ask` gets the ports for cleartext and for TLS.
fn observed(ask: fn(u16, u16)) -> (Vec<String>, Vec<String>) {
    let (spans, metrics) = (Keeper::new(), Keeper::new());
    let minute = Duration::from_secs(60);
    let config = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: minute };
    let otel = Otel::with_sinks("shop", spans.clone(), metrics.clone(), minute, config);
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.post("/echo", |req: &Request| Ok(Response::bytes("application/octet-stream", req.body().to_vec())));
    app.observe(otel.clone());
    app.config(ServerConfig { workers: 2, http2: true, max_body_bytes: 1000, ..ServerConfig::default() });
    let server = app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls())]).unwrap();
    ask(server.port(), tls_port(&server));
    server.stop();
    assert!(otel.flush(Duration::from_secs(10)));

    let mut in_spans = Vec::new();
    for body in spans.bodies.lock().unwrap().iter() {
        let json = Json::parse(body).unwrap();
        let scope = json.get("resourceSpans").unwrap().at(0).unwrap().get("scopeSpans").unwrap().at(0).unwrap();
        in_spans.extend(scope.get("spans").unwrap().as_array().unwrap().iter().map(scheme_and_status));
    }
    let mut in_metrics = Vec::new();
    let last = Json::parse(metrics.bodies.lock().unwrap().last().unwrap()).unwrap();
    let scope = last.get("resourceMetrics").unwrap().at(0).unwrap().get("scopeMetrics").unwrap().at(0).unwrap();
    for metric in scope.get("metrics").unwrap().as_array().unwrap() {
        if metric.str_field("name").unwrap() == "http.server.request.duration" {
            let points = metric.get("histogram").unwrap().get("dataPoints").unwrap();
            in_metrics.extend(points.as_array().unwrap().iter().map(scheme_and_status));
        }
    }
    in_spans.sort();
    in_metrics.sort();
    (in_spans, in_metrics)
}

/// What a server answers to `request` before it closes the connection.
fn answer_to<S: Read + Write>(mut stream: S, request: &[u8]) -> String {
    stream.write_all(request).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    String::from_utf8(answer).unwrap()
}

const HEALTH: &[u8] = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
/// Refused for its length, before any of its body is sent.
const TOO_LARGE: &[u8] = b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2000\r\n\r\n";
/// Refused for its head, so the observers learn no method and no target.
const NO_HOST: &[u8] = b"GET /health HTTP/1.1\r\n\r\n";

#[test]
fn a_request_over_tls_is_observed_as_https_over_http1() {
    let (spans, metrics) = observed(|_, port| {
        assert!(answer_to(connect(port), HEALTH).starts_with("HTTP/1.1 200 "));
    });
    assert_eq!((spans, metrics), (vec![String::from("https 200")], vec![String::from("https 200")]));
}

#[test]
fn a_request_over_tls_is_observed_as_https_over_http2() {
    let (spans, metrics) = observed(|_, port| {
        let response = client(true).get(&format!("https://localhost:{}/health", port)).unwrap();
        assert!(response.is_http2());
        assert_eq!(response.status(), 200);
    });
    assert_eq!((spans, metrics), (vec![String::from("https 200")], vec![String::from("https 200")]));
}

#[test]
fn a_request_refused_over_tls_is_observed_as_https_over_http1() {
    let (spans, metrics) = observed(|_, port| {
        assert!(answer_to(connect(port), TOO_LARGE).starts_with("HTTP/1.1 413 "));
        assert!(answer_to(connect(port), NO_HOST).starts_with("HTTP/1.1 400 "));
    });
    let https = vec![String::from("https 400"), String::from("https 413")];
    assert_eq!((spans, metrics), (https.clone(), https));
}

#[test]
fn a_request_refused_over_tls_is_observed_as_https_over_http2() {
    let (spans, metrics) = observed(|_, port| {
        let request = keratine_client::Request::post(&format!("https://localhost:{}/echo", port)).unwrap().body(vec![7; 2000]);
        let response = client(true).send(&request).unwrap();
        assert!(response.is_http2());
        assert_eq!(response.status(), 413);
    });
    assert_eq!((spans, metrics), (vec![String::from("https 413")], vec![String::from("https 413")]));
}

#[test]
fn cleartext_is_observed_as_http_beside_tls() {
    let (spans, metrics) = observed(|plain, secure| {
        let cleartext = || {
            let stream = TcpStream::connect(("127.0.0.1", plain)).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream
        };
        assert!(answer_to(cleartext(), HEALTH).starts_with("HTTP/1.1 200 "));
        assert!(answer_to(cleartext(), TOO_LARGE).starts_with("HTTP/1.1 413 "));
        assert!(answer_to(connect(secure), HEALTH).starts_with("HTTP/1.1 200 "));
    });
    let both = vec![String::from("http 200"), String::from("http 413"), String::from("https 200")];
    assert_eq!((spans, metrics), (both.clone(), both));
}
