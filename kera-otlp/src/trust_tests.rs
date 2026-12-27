//! Which certificates each batch's connection is checked against, as the file of `ca_file` changes.
//!
//! The certificates are those of `keratine-db/testing/src/certificate.rs`, which says how they were made; the crate stands
//! alone, so it has its own copy.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use kera_tls::ServerConfig;

use crate::{Endpoint, HttpSink, Sink};

const CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBmzCCAUGgAwIBAgIUUZDoZEith25Q+mLuHlzT/yv2+qQwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQS2VyYXRpbmUgVGVzdCBDQTAeFw0yNjEyMjAwNTIwNDZaFw0z
NjEyMTcwNTIwNDZaMBsxGTAXBgNVBAMMEEtlcmF0aW5lIFRlc3QgQ0EwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAARv4n3Ovbj3PXmuvTkkKDlprgOsyAqp1xQhXdW+
uTgowzUZQTsKRgFhVoDXNZi4EKS4GEqV0IYDwpWP8X28Wdp3o2MwYTAdBgNVHQ4E
FgQUmPysjABA78DXGxprHckrcegcIQswHwYDVR0jBBgwFoAUmPysjABA78DXGxpr
HckrcegcIQswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZI
zj0EAwIDSAAwRQIgTQEAtUE6bJAqa7NFVNnwH2fHk7q2VOTuKVosgwjFReYCIQDL
7+3JAdYN9scQQ/pLKP3F9Md/h0lj2PjfX4/GBAEMGQ==
-----END CERTIFICATE-----
";

const LEAF_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBxDCCAWqgAwIBAgIUMXM9C0JnvuUxV9hXHciu7ecljUgwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQS2VyYXRpbmUgVGVzdCBDQTAeFw0yNjEyMjAwNTIwNDZaFw0z
NjEyMTcwNTIwNDZaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEG
CCqGSM49AwEHA0IABH8tnFPIp/D1hBh/AOlCy0ojl+j/Xq6suER7PwPsl7LtG3wE
dPa6PODz3/0GvOPW+x0mcv1USInCxVcIJj2ZKtOjgZIwgY8wDAYDVR0TAQH/BAIw
ADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMw
EYIJbG9jYWxob3N0hwR/AAABMB0GA1UdDgQWBBQsCHx/SZD9mkE8vI0RDzc6BFnX
qjAfBgNVHSMEGDAWgBSY/KyMAEDvwNcbGmsdyStx6BwhCzAKBggqhkjOPQQDAgNI
ADBFAiEApu+mKDrh/soRRYkoRE5EmKIYeXkCfdK8AS+36lin7ZQCIGd9xNZMjZZm
TyoDRLJOA9HvXsMxtxdmUkMfkrsLTgBw
-----END CERTIFICATE-----
";

const LEAF_KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEINYnv9F/H/YkZIsQ4FMwdctx3NnTB0Rt3djDy1BpvaFJoAoGCCqGSM49
AwEHoUQDQgAEfy2cU8in8PWEGH8A6ULLSiOX6P9erqy4RHs/A+yXsu0bfAR09ro8
4PPf/Qa849b7HSZy/VRIicLFVwgmPZkq0w==
-----END EC PRIVATE KEY-----
";

/// A CA that signed neither.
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
    let path = format!("{}/kera-otlp-{}-{}.pem", base, name, std::process::id());
    std::fs::write(format!("{}.new", path), text).unwrap();
    std::fs::rename(format!("{}.new", path), &path).unwrap();
    path
}

/// A collector over TLS, whose CA is `CA_PEM`, that takes every batch.
fn collect_over_tls() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            // A sink that doesn't trust the certificate ends the handshake.
            let Ok(mut tls) = kera_tls::accept(stream, &config) else { continue };
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                match tls.read(&mut buffer) {
                    Ok(count) if count > 0 => request.extend_from_slice(&buffer[..count]),
                    _ => break,
                }
            }
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            let _ = tls.close();
        }
    });
    port
}

#[test]
fn the_next_batch_sees_a_ca_file_that_was_replaced() {
    let endpoint = Endpoint::base(&format!("https://localhost:{}", collect_over_tls())).unwrap();
    let path = replace_file("rotated", OTHER_CA_PEM);
    // Longer than a loaded machine takes.
    let mut sink = HttpSink::new(endpoint).ca_file(&path).timeout(std::time::Duration::from_secs(60));
    let refused = |outcome: Result<(), String>, why: &str| {
        let said = outcome.unwrap_err();
        assert!(said.contains(why), "{}", said);
    };
    refused(sink.send("{}"), "UnknownIssuer");
    refused(sink.send("{}"), "UnknownIssuer");
    assert_eq!(sink.ca.reads(), 1);
    // The collector's CA is added, and later taken out.
    replace_file("rotated", &format!("{}{}", OTHER_CA_PEM, CA_PEM));
    sink.send("{}").unwrap();
    sink.send("{}").unwrap();
    assert_eq!(sink.ca.reads(), 2);
    replace_file("rotated", OTHER_CA_PEM);
    refused(sink.send("{}"), "UnknownIssuer");
    // A file that has gone is said, whatever was read before, until there is one again.
    std::fs::remove_file(&path).unwrap();
    refused(sink.send("{}"), &format!("cannot read the certificates to trust: cannot read {}: ", path));
    replace_file("rotated", CA_PEM);
    sink.send("{}").unwrap();
    assert_eq!(sink.ca.reads(), 5);
}
