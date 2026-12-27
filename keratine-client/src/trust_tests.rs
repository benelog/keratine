//! Which certificates a new connection is checked against, as their file changes.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use kera_async::{block_on, Reactor};
use kera_tls::{AnchorsError, CaFile, TlsError};

use crate::tests::{find, CA_PEM};
use crate::tests_async::tls_config;
use crate::*;

/// A CA that signed none of the tests' certificates, from `keratine-db/testing/src/certificate.rs`.
const OTHER_CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBqDCCAU2gAwIBAgIUdAC3lXgYnWGVV0XDhUYJR+hrgogwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgT3RoZXIgVGVzdCBDQTAeFw0yNjEyMjcwNjU1
MzRaFw0zNjEyMjQwNjU1MzRaMCExHzAdBgNVBAMMFktlcmF0aW5lIE90aGVyIFRl
c3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASjsA/qS8A1bNT6N2Zgprst
HchKqC2kRp/LXLtHkV8k/eqdUOqlzKSHGl7plJH4laptJHfi9IyOxcEUdjP/Zwwj
o2MwYTAdBgNVHQ4EFgQUX6M9pE6RY7FSFu4vG4T/srqmZ2UwHwYDVR0jBBgwFoAU
X6M9pE6RY7FSFu4vG4T/srqmZ2UwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAQYwCgYIKoZIzj0EAwIDSQAwRgIhAOxGE5jfmd8gi0tyOVDC2jS90lcsEO1M
YWdeHFfA8hobAiEA1lWyoFnvMKv8iF3y/Vjj2FiyYrjJk62THrXUKHhzpis=
-----END CERTIFICATE-----
";

/// A file of the test's own, with `text`, in place of the one that was there, if any.
fn replace_file(name: &str, text: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-client-{}-{}.pem", base, name, std::process::id());
    std::fs::write(format!("{}.new", path), text).unwrap();
    std::fs::rename(format!("{}.new", path), &path).unwrap();
    path
}

/// A server over TLS that answers every request on every connection, whose CA is `CA_PEM`; with how many connected.
fn serve_over_tls() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connected = Arc::new(AtomicUsize::new(0));
    let count = connected.clone();
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            count.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || answer(stream));
        }
    });
    (port, connected)
}

fn answer(stream: TcpStream) {
    // A client that doesn't trust the certificate ends the handshake.
    let Ok(mut tls) = kera_tls::accept(stream, &tls_config()) else { return };
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(count) = tls.read(&mut buffer) {
        if count == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..count]);
        if find(&request, b"\r\n\r\n").is_some() {
            request.clear();
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        }
    }
}

fn is_refused(outcome: Result<Response, ClientError>) -> bool {
    matches!(outcome, Err(ClientError::Tls(TlsError::Certificate(_))))
}

/// `get` is one of the two halves.
fn a_new_connection_sees_a_ca_file_that_was_replaced(get: impl Fn(&Client, &str) -> Result<Response, ClientError>) {
    let (port, connected) = serve_over_tls();
    let url = format!("https://localhost:{}/", port);
    let path = replace_file("rotated", OTHER_CA_PEM);
    let ca = CaFile::named(&path);
    let client = Client::with_ca_file(ca.clone());
    assert_eq!(ca.reads(), 0);
    assert!(is_refused(get(&client, &url)) && is_refused(get(&client, &url)));
    assert_eq!(ca.reads(), 1);
    // The server's CA is added.
    replace_file("rotated", &format!("{}{}", OTHER_CA_PEM, CA_PEM));
    assert!(!get(&client, &url).unwrap().reused_connection());
    client.close_idle();
    assert!(!get(&client, &url).unwrap().reused_connection());
    assert_eq!((ca.reads(), connected.load(Ordering::SeqCst)), (2, 4));
    // And taken out again, which a kept connection doesn't ask about.
    replace_file("rotated", OTHER_CA_PEM);
    assert!(get(&client, &url).unwrap().reused_connection());
    assert_eq!(ca.reads(), 2);
    client.close_idle();
    assert!(is_refused(get(&client, &url)));
    assert_eq!((ca.reads(), connected.load(Ordering::SeqCst)), (3, 5));
    // A file that has gone is said before anything connects, whatever was read before, until there is one again.
    std::fs::remove_file(&path).unwrap();
    let gone = get(&client, &url).unwrap_err();
    assert!(matches!(&gone, ClientError::CaFile(AnchorsError::Io(_))), "{:?}", gone);
    assert!(gone.to_string().starts_with(&format!("cannot read the certificates to trust: cannot read {}: ", path)), "{}", gone);
    assert_eq!(connected.load(Ordering::SeqCst), 5);
    replace_file("rotated", CA_PEM);
    assert_eq!(get(&client, &url).unwrap().body(), b"ok");
    assert_eq!(ca.reads(), 5);
}

#[test]
fn a_new_connection_of_a_thread_sees_a_ca_file_that_was_replaced() {
    a_new_connection_sees_a_ca_file_that_was_replaced(|client, url| client.get(url));
}

#[test]
fn a_new_connection_of_a_future_sees_a_ca_file_that_was_replaced() {
    let reactor = Reactor::start().unwrap();
    a_new_connection_sees_a_ca_file_that_was_replaced(|client, url| block_on(client.get_async(&reactor, url)));
}

#[test]
fn a_ca_file_that_has_gone_stops_https_alone() {
    let client = Client::with_ca_file(CaFile::named("/nonexistent/ca.pem"));
    let (port, server) = crate::tests::serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"], std::time::Duration::ZERO);
    assert_eq!(client.get(&crate::tests::url(port, "/")).unwrap().body(), b"ok");
    server.join().unwrap();
    // Nobody listens there, and nobody is asked.
    for _ in 0..2 {
        assert!(matches!(client.get("https://127.0.0.1:1/"), Err(ClientError::CaFile(AnchorsError::Io(_)))));
    }
}
