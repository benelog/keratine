//! Which certificates a new connection to the server is checked against, as the file of `tls_ca` changes.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use kera_tls::ServerConfig;
use keratine_db::{Connection, DbError, ErrorKind};
use keratine_db_testing::certificate::{CA_PEM, LEAF_KEY_PEM, LEAF_PEM, OTHER_CA_PEM};

use crate::tests::{find, opened_awaited, opened_blocking, INSERT, INSERTED};
use crate::LibsqlOptions;

/// A file of the test's own, with `text`, in place of the one that was there, if any.
pub(crate) fn replace_file(name: &str, text: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-libsql-{}-{}.pem", base, name, std::process::id());
    std::fs::write(format!("{}.new", path), text).unwrap();
    std::fs::rename(format!("{}.new", path), &path).unwrap();
    path
}

/// A server over TLS, whose CA is `CA_PEM`, that says of each request that it inserted a row.
fn serve_over_tls() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            let config = config.clone();
            thread::spawn(move || answer(stream, &config));
        }
    });
    port
}

fn answer(stream: TcpStream, config: &Arc<ServerConfig>) {
    // A client that doesn't trust the certificate ends the handshake.
    let Ok(mut tls) = kera_tls::accept(stream, config) else { return };
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(count) = tls.read(&mut buffer) {
        if count == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..count]);
        // The driver's body is JSON on one line, which ends with the pipeline's last bracket.
        if find(&request, b"\r\n\r\n").is_some() && request.ends_with(b"]}") {
            request.clear();
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", INSERTED.len(), INSERTED);
            tls.write_all(response.as_bytes()).unwrap();
        }
    }
}

fn a_new_connection_sees_a_ca_file_that_was_replaced(name: &str, open: fn(LibsqlOptions) -> Box<dyn Connection>) {
    let port = serve_over_tls();
    let path = replace_file(name, OTHER_CA_PEM);
    // The client is one that `read_timeout` made.
    let options = LibsqlOptions::from_url(&format!("https://localhost:{}?tls_ca={}&read_timeout=60", port, path)).unwrap();
    let ca = options.ca.clone().unwrap();
    let mut connection = open(options.clone());
    let mut insert = || -> Result<u64, DbError> {
        // Not over a connection that is kept, which stays trusted.
        options.client.close_idle();
        connection.execute(INSERT, &[])
    };
    let refused = |outcome: Result<u64, DbError>, why: &str| {
        let refused = outcome.unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Connection);
        // Nothing was run, so nothing is said of what may have been.
        let start = format!("cannot reach the libSQL server at https://localhost:{}: ", port);
        assert!(refused.message().starts_with(&start) && refused.message().contains(why), "{}", refused);
    };
    refused(insert(), "UnknownIssuer");
    // Read as the URL was, and not again.
    assert_eq!(ca.reads(), 1);
    // The server's CA is added, and later taken out.
    replace_file(name, &format!("{}{}", OTHER_CA_PEM, CA_PEM));
    assert_eq!((insert().unwrap(), insert().unwrap(), ca.reads()), (1, 1, 2));
    replace_file(name, OTHER_CA_PEM);
    refused(insert(), "UnknownIssuer");
    // A file that has gone is said, whatever was read before, until there is one again.
    std::fs::remove_file(&path).unwrap();
    refused(insert(), &format!(": cannot read the certificates to trust: cannot read {}: ", path));
    replace_file(name, CA_PEM);
    assert_eq!((insert().unwrap(), ca.reads()), (1, 5));
}

#[test]
fn a_new_connection_of_a_thread_sees_a_ca_file_that_was_replaced() {
    a_new_connection_sees_a_ca_file_that_was_replaced("blocking", opened_blocking);
}

#[test]
fn a_new_connection_of_a_future_sees_a_ca_file_that_was_replaced() {
    a_new_connection_sees_a_ca_file_that_was_replaced("awaited", opened_awaited);
}
