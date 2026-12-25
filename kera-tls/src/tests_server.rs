//! The server, tested against this crate's client over every suite and both groups, and against hand-made clients
//! for each refusal, with the alert that it sends.
//!
//! The certificates and keys were made for these tests by OpenSSL 3.5.5 on 20 December 2026, valid for ten years:
//!
//! ```sh
//! openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca.key
//! openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=Keratine Test CA" \
//!     -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
//! openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
//! openssl req -new -key leaf.key -subj "/CN=localhost" -out leaf.csr
//! printf "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n" > leaf.ext
//! openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile leaf.ext -out leaf.pem
//! openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out other.key
//! openssl genpkey -algorithm ED25519 -out ed.key
//! ```
//!
//! `openssl verify -CAfile ca.pem leaf.pem` printed `leaf.pem: OK`.

use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::cipher::Protection;
use crate::client_hello::EARLY_DATA;
use crate::codec::{handshake_message, put_extension, put_u16, put_vec16, put_vec8};
use crate::error::*;
use crate::handshake::{
    ALPN, CLIENT_HELLO, FINISHED, KEY_SHARE, RETRY_RANDOM, SECP256R1, SIGNATURE_ALGORITHMS, SUPPORTED_GROUPS,
    SUPPORTED_VERSIONS, X25519,
};
use crate::record::{APPLICATION_DATA, CHANGE_CIPHER_SPEC, HANDSHAKE};
use crate::schedule::{derive_secret, finished_data, Hash, Schedule};
use crate::server::ServerSecrets;
use crate::server_stream::{accept_with_secrets, from_connection};
use crate::*;

pub(crate) const CA_PEM: &str = "\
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

/// For localhost and 127.0.0.1, signed by the CA above.
pub(crate) const LEAF_PEM: &str = "\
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

/// The leaf's key, in SEC 1, as `openssl ecparam -genkey` writes it.
pub(crate) const LEAF_KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEINYnv9F/H/YkZIsQ4FMwdctx3NnTB0Rt3djDy1BpvaFJoAoGCCqGSM49
AwEHoUQDQgAEfy2cU8in8PWEGH8A6ULLSiOX6P9erqy4RHs/A+yXsu0bfAR09ro8
4PPf/Qa849b7HSZy/VRIicLFVwgmPZkq0w==
-----END EC PRIVATE KEY-----
";

/// The CA's key, in PKCS #8, as `openssl genpkey` writes it.
const CA_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgu7JADE0ky0n8sB4p
wQemmbhHPL5pGlHfWo2NSEQBQvyhRANCAARv4n3Ovbj3PXmuvTkkKDlprgOsyAqp
1xQhXdW+uTgowzUZQTsKRgFhVoDXNZi4EKS4GEqV0IYDwpWP8X28Wdp3
-----END PRIVATE KEY-----
";

/// A P-256 key of no certificate here.
const OTHER_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQga2JvmNAjai222TXO
zetu4BYLm+nEnH+JkUt/4/snURGhRANCAARG/Ka/3GK0NxeNasUJolh/I12z4bVO
7W03vq8VK376wF9xfhj0BVyD53XW7VFrQATu0ZpTmoYOZcn/2IjSQHTk
-----END PRIVATE KEY-----
";

const ED25519_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIFpd3TATJfqOED6dx0zf0FLy+tiSQV9Cky3uTsg1yDqm
-----END PRIVATE KEY-----
";

/// 1 June 2027, inside the certificates' dates.
pub(crate) const JUNE_2027: i64 = 1811808000;

const ALL_SUITES: [CipherSuite; 3] = [CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256, CipherSuite::Aes256GcmSha384];

fn chain_pem() -> String {
    format!("{}{}", LEAF_PEM, CA_PEM)
}

pub(crate) fn server_config() -> ServerConfig {
    ServerConfig::from_pem(chain_pem().as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap()
}

pub(crate) fn client_config() -> TlsConfig {
    let anchors = TrustAnchors::from_pem(CA_PEM).unwrap();
    TlsConfig::new("localhost", Arc::new(anchors)).time(JUNE_2027)
}

/// A stream whose other end is a `ServerConnection`, answering at once: what the client writes is fed to the server,
/// and the server's output is what the client reads next.
struct Loop {
    server: ServerConnection,
    to_client: Vec<u8>,
    /// Everything the server sent, for looking at afterwards.
    sent: Vec<u8>,
    at: usize,
    error: Option<TlsError>,
    /// When set, what the client writes is kept here and not fed to the server.
    captured: Option<Vec<u8>>,
}

impl Loop {
    fn new(config: ServerConfig) -> Loop {
        Loop::with(ServerConnection::new(&Arc::new(config)).unwrap())
    }

    fn with(server: ServerConnection) -> Loop {
        Loop { server, to_client: Vec::new(), sent: Vec::new(), at: 0, error: None, captured: None }
    }

    /// Moves what the server has to send to the client.
    fn pump(&mut self) {
        let output = self.server.take_output();
        self.sent.extend_from_slice(&output);
        self.to_client.extend_from_slice(&output);
    }
}

impl Read for Loop {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(self.to_client.len() - self.at);
        buffer[..count].copy_from_slice(&self.to_client[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl Write for Loop {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if let Some(captured) = &mut self.captured {
            captured.extend_from_slice(data);
            return Ok(data.len());
        }
        if let Err(error) = self.server.received(data) {
            if self.error.is_none() {
                self.error = Some(error);
            }
        }
        self.pump();
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The client's and the server's ends after a handshake that succeeded.
fn handshake(server: ServerConfig, client: &TlsConfig) -> TlsStream<Loop> {
    match connect(Loop::new(server), client) {
        Ok(tls) => tls,
        Err(error) => panic!("the handshake failed: {}", error),
    }
}

/// Sends a few bytes each way and checks that they arrive.
fn exchange(tls: &mut TlsStream<Loop>) {
    tls.write_all(b"ping").unwrap();
    let mut buffer = [0u8; 16];
    let count = tls.get_mut().server.read(&mut buffer);
    assert_eq!(&buffer[..count], b"ping");
    tls.get_mut().server.write(b"pong").unwrap();
    tls.get_mut().pump();
    let mut received = [0u8; 4];
    tls.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"pong");
}

#[test]
fn serves_this_crates_client_over_each_suite_with_x25519() {
    for suite in ALL_SUITES {
        let mut tls = handshake(server_config(), &client_config().cipher_suites(&[suite]));
        assert_eq!(tls.cipher_suite(), suite);
        let server = &tls.get_ref().server;
        assert_eq!(server.cipher_suite(), Some(suite));
        assert_eq!(server.key_exchange_group(), Some(NamedGroup::X25519));
        assert!(!server.is_handshaking());
        assert_eq!(server.server_name(), Some("localhost"));
        // The client checked the chain, the name and CertificateVerify, and both checked Finished.
        assert_eq!(tls.peer_certificates().len(), 2);
        assert!(!contains(&tls.get_ref().sent, &RETRY_RANDOM));
        exchange(&mut tls);
    }
}

#[test]
fn serves_this_crates_client_over_each_suite_with_p256_through_a_retry() {
    for suite in ALL_SUITES {
        let server = server_config().key_exchange_groups(&[NamedGroup::Secp256r1]);
        let mut tls = handshake(server, &client_config().cipher_suites(&[suite]));
        assert_eq!(tls.cipher_suite(), suite);
        assert_eq!(tls.get_ref().server.key_exchange_group(), Some(NamedGroup::Secp256r1));
        // The client offered X25519's share alone, so the server asked for P-256's.
        assert!(contains(&tls.get_ref().sent, &RETRY_RANDOM));
        exchange(&mut tls);
    }
}

#[test]
fn chooses_the_suite_in_the_servers_order() {
    let server = server_config().cipher_suites(&[CipherSuite::Aes256GcmSha384, CipherSuite::Aes128GcmSha256]);
    let tls = handshake(server, &client_config());
    assert_eq!(tls.cipher_suite(), CipherSuite::Aes256GcmSha384);
}

#[test]
fn chooses_the_first_alpn_protocol_of_the_servers_that_the_client_offers() {
    let server = server_config().alpn_protocols(&[b"h2", b"http/1.1"]).unwrap();
    let tls = handshake(server, &client_config().alpn_protocols(&[b"http/1.1", b"h2"]));
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    assert_eq!(tls.get_ref().server.alpn_protocol(), Some(&b"h2"[..]));

    let server = server_config().alpn_protocols(&[b"h2", b"http/1.1"]).unwrap();
    let tls = handshake(server, &client_config().alpn_protocols(&[b"http/1.1"]));
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
}

#[test]
fn chooses_no_alpn_protocol_when_one_side_has_none() {
    let server = server_config().alpn_protocols(&[b"h2"]).unwrap();
    let tls = handshake(server, &client_config());
    assert_eq!(tls.alpn_protocol(), None);
    assert_eq!(tls.get_ref().server.alpn_protocol(), None);

    let tls = handshake(server_config(), &client_config().alpn_protocols(&[b"h2"]));
    assert_eq!(tls.alpn_protocol(), None);
}

#[test]
fn refuses_a_client_with_no_alpn_protocol_in_common() {
    let server = server_config().alpn_protocols(&[b"h2"]).unwrap();
    let mut stream = Loop::new(server);
    let error = match connect(&mut stream, &client_config().alpn_protocols(&[b"http/1.1"])) {
        Ok(_) => panic!("the handshake should fail"),
        Err(error) => error,
    };
    assert_eq!(error, TlsError::AlertReceived(NO_APPLICATION_PROTOCOL));
    assert_eq!(stream.error.as_ref().and_then(TlsError::alert), Some(NO_APPLICATION_PROTOCOL));
    assert_eq!(stream.sent, alert_record(NO_APPLICATION_PROTOCOL));
}

#[test]
fn updates_keys_both_ways_and_closes() {
    let mut tls = handshake(server_config(), &client_config());
    exchange(&mut tls);
    // The server changes its key and asks the client to change its own; the client answers when it next reads.
    tls.get_mut().server.key_update(true).unwrap();
    tls.get_mut().server.write(b"after the update").unwrap();
    tls.get_mut().pump();
    let mut received = [0u8; 16];
    tls.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"after the update");
    // The client's KeyUpdate has reached the server, which reads the next record under the client's new key.
    tls.write_all(b"under the new key").unwrap();
    let mut buffer = [0u8; 32];
    let count = tls.get_mut().server.read(&mut buffer);
    assert_eq!(&buffer[..count], b"under the new key");
    assert!(tls.get_ref().error.is_none());

    tls.get_mut().server.close();
    tls.get_mut().pump();
    assert_eq!(tls.read(&mut buffer).unwrap(), 0);
    assert_eq!(tls.get_mut().server.write(b"late"), Err(TlsError::Closed));
    tls.close().unwrap();
    assert!(tls.get_ref().server.received_close());
}

#[test]
fn refuses_to_write_before_the_handshake_is_over() {
    let mut server = ServerConnection::new(&Arc::new(server_config())).unwrap();
    assert!(server.is_handshaking());
    assert_eq!(server.write(b"early"), Err(TlsError::Handshaking));
    assert_eq!(server.key_update(false), Err(TlsError::Handshaking));
    assert!(server.output().is_empty());
}

#[test]
fn takes_bytes_one_at_a_time() {
    // The server answers once a record is whole, however the bytes come.
    let mut stream = Loop::new(server_config());
    let hello = Hello::standard().record();
    for byte in &hello[..hello.len() - 1] {
        stream.server.received(&[*byte]).unwrap();
        assert!(stream.server.output().is_empty());
    }
    stream.server.received(&hello[hello.len() - 1..]).unwrap();
    assert_eq!(stream.server.output()[0], HANDSHAKE);
    let length = stream.server.output().len();
    stream.server.output_sent(5);
    assert_eq!(stream.server.output().len(), length - 5);
}

// A pipe between two threads, for `accept` over a stream that blocks.
struct Pipe {
    incoming: Receiver<Vec<u8>>,
    outgoing: Sender<Vec<u8>>,
    pending: Vec<u8>,
    at: usize,
}

fn pipe() -> (Pipe, Pipe) {
    let (to_server, from_client) = channel();
    let (to_client, from_server) = channel();
    let client = Pipe { incoming: from_server, outgoing: to_server, pending: Vec::new(), at: 0 };
    let server = Pipe { incoming: from_client, outgoing: to_client, pending: Vec::new(), at: 0 };
    (client, server)
}

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.pending.len() {
            match self.incoming.recv() {
                Ok(bytes) => {
                    self.pending = bytes;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.pending.len() - self.at);
        buffer[..count].copy_from_slice(&self.pending[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        match self.outgoing.send(data.to_vec()) {
            Ok(()) => Ok(data.len()),
            Err(_) => Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the other end is gone")),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn accepts_over_a_stream_that_blocks() {
    let (client_end, server_end) = pipe();
    let config = Arc::new(server_config().alpn_protocols(&[b"http/1.1"]).unwrap());
    let server = std::thread::spawn(move || -> Result<(String, Vec<u8>), TlsError> {
        let mut tls = accept(server_end, &config)?;
        let mut request = [0u8; 5];
        tls.read_exact(&mut request).map_err(|error| TlsError::Io(format!("{}", error)))?;
        tls.write_all(b"world").map_err(|error| TlsError::Io(format!("{}", error)))?;
        tls.close()?;
        let mut rest = Vec::new();
        tls.read_to_end(&mut rest).map_err(|error| TlsError::Io(format!("{}", error)))?;
        let name = tls.server_name().unwrap_or("").to_string();
        Ok((name, request.to_vec()))
    });
    let mut tls = connect(client_end, &client_config().alpn_protocols(&[b"http/1.1"])).unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
    tls.write_all(b"hello").unwrap();
    let mut response = Vec::new();
    tls.read_to_end(&mut response).unwrap();
    assert_eq!(response, b"world");
    tls.close().unwrap();
    let (name, request) = server.join().unwrap().unwrap();
    assert_eq!(name, "localhost");
    assert_eq!(request, b"hello");
}

#[test]
fn accept_sends_the_alert_of_a_refusal() {
    let (mut client_end, server_end) = pipe();
    let config = Arc::new(server_config());
    let secrets = ServerSecrets { random: [7u8; 32], x25519_secret: [9u8; 32], p256_secret: [1u8; 32] };
    let server = std::thread::spawn(move || accept_with_secrets(server_end, &config, secrets).err());
    let mut hello = Hello::standard();
    hello.versions = Some(vec![0x0303]);
    client_end.write_all(&hello.record()).unwrap();
    let mut alert = [0u8; 7];
    client_end.read_exact(&mut alert).unwrap();
    assert_eq!(alert.to_vec(), alert_record(PROTOCOL_VERSION));
    assert_eq!(server.join().unwrap().and_then(|error| error.alert()), Some(PROTOCOL_VERSION));
}

#[test]
fn reads_the_chain_and_either_form_of_key() {
    let config = server_config();
    assert_eq!(config.certificate_chain().len(), 2);
    // The CA's own certificate with its PKCS #8 key is its key, but its key usage allows no signature of a
    // handshake, which a client would refuse.
    let refused = ServerConfig::from_pem(CA_PEM.as_bytes(), CA_KEY_PEM.as_bytes()).err();
    assert_eq!(refused, Some(ServerConfigError::Certificate(webpki::Error::KeyUsageMissingDigitalSignature)));
    // Debug prints the public key, not the scalar.
    let printed = format!("{:?}", server_config());
    assert!(printed.contains("P256PrivateKey"));
    assert!(!printed.contains("secret"));
}

#[test]
fn refuses_a_configuration_that_cannot_serve() {
    let refuse = |chain: &str, key: &str| match ServerConfig::from_pem(chain.as_bytes(), key.as_bytes()) {
        Ok(_) => panic!("the configuration should be refused"),
        Err(error) => error,
    };
    assert_eq!(refuse("", LEAF_KEY_PEM), ServerConfigError::NoCertificate);
    assert_eq!(refuse(&chain_pem(), OTHER_KEY_PEM), ServerConfigError::KeyMismatch);
    assert_eq!(refuse(&chain_pem(), ED25519_KEY_PEM), ServerConfigError::Key(kera_ecc::EccError::UnsupportedKey));
    assert_eq!(refuse(&chain_pem(), CA_PEM), ServerConfigError::NoPrivateKey);
    assert_eq!(refuse(&chain_pem(), "-----BEGIN PRIVATE KEY-----\n!!!!\n-----END PRIVATE KEY-----\n"), ServerConfigError::KeyPem);
    assert!(matches!(refuse("-----BEGIN CERTIFICATE-----\nMIIB\n", LEAF_KEY_PEM), ServerConfigError::Pem(_)));
    assert_eq!(server_config().alpn_protocols(&[b""]).err(), Some(ServerConfigError::AlpnProtocol));
    let long = [b'a'; 256];
    assert_eq!(server_config().alpn_protocols(&[&long]).err(), Some(ServerConfigError::AlpnProtocol));
    let key = kera_ecc::P256PrivateKey::from_bytes(&[1u8; 32]).unwrap();
    assert_eq!(ServerConfig::new(Vec::new(), key).err(), Some(ServerConfigError::NoCertificate));
}

// Hand-made clients.

/// An unprotected fatal alert record, as the server sends before it has keys.
pub(crate) fn alert_record(alert: u8) -> Vec<u8> {
    vec![21, 0x03, 0x03, 0x00, 0x02, 2, alert]
}

pub(crate) fn record(content_type: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![content_type, 0x03, 0x03, (content.len() >> 8) as u8, content.len() as u8];
    out.extend_from_slice(content);
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The X25519 scalar of the hand-made clients.
const CLIENT_SCALAR: [u8; 32] = [0x42; 32];

/// A ClientHello whose parts a test changes.
struct Hello {
    session_id: Vec<u8>,
    suites: Vec<u16>,
    compression: Vec<u8>,
    versions: Option<Vec<u16>>,
    groups: Option<Vec<u16>>,
    shares: Option<Vec<(u16, Vec<u8>)>>,
    schemes: Option<Vec<u16>>,
    alpn: Option<Vec<Vec<u8>>>,
    early_data: bool,
}

impl Hello {
    /// What this crate's client sends, less server_name: TLS 1.3, AES-128-GCM, X25519 with a share, and P-256.
    fn standard() -> Hello {
        Hello {
            session_id: Vec::new(),
            suites: vec![0x1301],
            compression: vec![0],
            versions: Some(vec![0x0304]),
            groups: Some(vec![X25519, SECP256R1]),
            shares: Some(vec![(X25519, kera_ecc::x25519_public_key(&CLIENT_SCALAR).to_vec())]),
            schemes: Some(vec![0x0403, 0x0804]),
            alpn: None,
            early_data: false,
        }
    }

    fn message(&self) -> Vec<u8> {
        let mut body = Vec::new();
        put_u16(&mut body, 0x0303);
        body.extend_from_slice(&[0x11; 32]);
        put_vec8(&mut body, &self.session_id);
        let mut suites = Vec::new();
        for suite in &self.suites {
            put_u16(&mut suites, *suite);
        }
        put_vec16(&mut body, &suites);
        put_vec8(&mut body, &self.compression);
        let mut extensions = Vec::new();
        if let Some(versions) = &self.versions {
            let mut list = Vec::new();
            for version in versions {
                put_u16(&mut list, *version);
            }
            let mut data = Vec::new();
            put_vec8(&mut data, &list);
            put_extension(&mut extensions, SUPPORTED_VERSIONS, &data);
        }
        for (extension, values) in [(SUPPORTED_GROUPS, &self.groups), (SIGNATURE_ALGORITHMS, &self.schemes)] {
            if let Some(values) = values {
                let mut list = Vec::new();
                for value in values {
                    put_u16(&mut list, *value);
                }
                let mut data = Vec::new();
                put_vec16(&mut data, &list);
                put_extension(&mut extensions, extension, &data);
            }
        }
        if let Some(protocols) = &self.alpn {
            let mut names = Vec::new();
            for protocol in protocols {
                put_vec8(&mut names, protocol);
            }
            let mut data = Vec::new();
            put_vec16(&mut data, &names);
            put_extension(&mut extensions, ALPN, &data);
        }
        if self.early_data {
            put_extension(&mut extensions, EARLY_DATA, &[]);
        }
        if let Some(shares) = &self.shares {
            let mut entries = Vec::new();
            for (group, key) in shares {
                put_u16(&mut entries, *group);
                put_vec16(&mut entries, key);
            }
            let mut data = Vec::new();
            put_vec16(&mut data, &entries);
            put_extension(&mut extensions, KEY_SHARE, &data);
        }
        put_vec16(&mut body, &extensions);
        handshake_message(CLIENT_HELLO, &body)
    }

    fn record(&self) -> Vec<u8> {
        record(HANDSHAKE, &self.message())
    }
}

fn fresh_server(config: ServerConfig) -> ServerConnection {
    ServerConnection::new(&Arc::new(config)).unwrap()
}

/// Feeds `bytes` to a new server, expects a refusal with `alert`, and checks that the unprotected alert is all that
/// went out after `before` bytes of the server's output.
fn expect_refusal(server: &mut ServerConnection, bytes: &[u8], alert: u8) {
    let error = match server.received(bytes) {
        Ok(()) => panic!("the server should refuse"),
        Err(error) => error,
    };
    assert_eq!(error.alert(), Some(alert), "{}", error);
    let output = server.take_output();
    assert!(output.ends_with(&alert_record(alert)), "the server sent {:?}", output);
    // Every call after a failure fails the same way, and sends nothing more.
    assert_eq!(server.received(&Hello::standard().record()), Err(error));
    assert!(server.output().is_empty());
}

#[test]
fn refuses_a_client_without_tls13() {
    let mut hello = Hello::standard();
    hello.versions = None;
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), PROTOCOL_VERSION);
    hello.versions = Some(vec![0x0303, 0x0302]);
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), PROTOCOL_VERSION);
}

#[test]
fn refuses_a_client_with_no_suite_in_common() {
    let mut hello = Hello::standard();
    hello.suites = vec![0x1304, 0xc02f];
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), HANDSHAKE_FAILURE);
    // Nor when the server is configured with a suite that the client lacks.
    let config = server_config().cipher_suites(&[CipherSuite::ChaCha20Poly1305Sha256]);
    expect_refusal(&mut fresh_server(config), &Hello::standard().record(), HANDSHAKE_FAILURE);
}

#[test]
fn refuses_a_client_with_no_group_in_common() {
    let mut hello = Hello::standard();
    hello.groups = Some(vec![0x0018, 0x0019]);
    hello.shares = Some(vec![(0x0018, vec![4; 97])]);
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), HANDSHAKE_FAILURE);
}

#[test]
fn refuses_a_client_with_no_signature_scheme_in_common() {
    let mut hello = Hello::standard();
    hello.schemes = Some(vec![0x0804, 0x0503]);
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), HANDSHAKE_FAILURE);
}

#[test]
fn refuses_a_client_hello_without_the_extensions_tls13_needs() {
    let mut hello = Hello::standard();
    hello.schemes = None;
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), MISSING_EXTENSION);
    let mut hello = Hello::standard();
    hello.shares = None;
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), MISSING_EXTENSION);
}

#[test]
fn refuses_a_client_hello_that_is_malformed() {
    let mut hello = Hello::standard();
    hello.compression = vec![1, 0];
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), ILLEGAL_PARAMETER);
    let mut hello = Hello::standard();
    hello.shares = Some(vec![(X25519, vec![9; 31])]);
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), ILLEGAL_PARAMETER);
    let mut message = Hello::standard().message();
    message.push(0);
    message[3] += 1;
    expect_refusal(&mut fresh_server(server_config()), &record(HANDSHAKE, &message), DECODE_ERROR);
    let mut hello = Hello::standard();
    hello.alpn = Some(vec![Vec::new()]);
    expect_refusal(&mut fresh_server(server_config()), &hello.record(), DECODE_ERROR);
}

#[test]
fn refuses_records_out_of_place() {
    // A ChangeCipherSpec before the ClientHello, and application data before keys.
    expect_refusal(&mut fresh_server(server_config()), &record(CHANGE_CIPHER_SPEC, &[1]), UNEXPECTED_MESSAGE);
    expect_refusal(&mut fresh_server(server_config()), &record(APPLICATION_DATA, &[1, 2, 3]), UNEXPECTED_MESSAGE);
    // A message that isn't ClientHello.
    expect_refusal(&mut fresh_server(server_config()), &record(HANDSHAKE, &handshake_message(FINISHED, &[0; 32])), UNEXPECTED_MESSAGE);
}

#[test]
fn refuses_a_record_too_long() {
    // The header alone is enough: the body isn't waited for.
    let header = [HANDSHAKE, 0x03, 0x03, 0x40, 0x01];
    expect_refusal(&mut fresh_server(server_config()), &header, RECORD_OVERFLOW);
}

#[test]
fn refuses_a_client_hello_too_long() {
    let mut server = fresh_server(server_config());
    // A handshake message of 64 KiB and one byte, announced by its header in the first record.
    let mut message = vec![CLIENT_HELLO, 0x01, 0x00, 0x01];
    message.extend_from_slice(&[0u8; 100]);
    expect_refusal(&mut server, &record(HANDSHAKE, &message), DECODE_ERROR);
}

#[test]
fn asks_for_a_share_once_and_refuses_a_second_hello_that_differs() {
    let mut first = Hello::standard();
    first.shares = Some(Vec::new());
    first.session_id = vec![5; 32];
    let mut server = fresh_server(server_config());
    server.received(&first.record()).unwrap();
    let retry = server.take_output();
    assert!(contains(&retry, &RETRY_RANDOM));
    // A client in compatibility mode gets a ChangeCipherSpec after the HelloRetryRequest.
    assert!(retry.ends_with(&[CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01]));
    let mut second = Hello::standard();
    second.session_id = vec![5; 32];
    second.suites = vec![0x1301, 0x1303];
    expect_refusal(&mut server, &second.record(), ILLEGAL_PARAMETER);

    // A second hello whose share is in another group than the one asked for.
    let mut server = fresh_server(server_config().key_exchange_groups(&[NamedGroup::Secp256r1]));
    server.received(&Hello::standard().record()).unwrap();
    assert!(contains(&server.take_output(), &RETRY_RANDOM));
    expect_refusal(&mut server, &Hello::standard().record(), ILLEGAL_PARAMETER);

    // A ClientHello with no share and no group of the server's gets no retry.
    let mut hello = Hello::standard();
    hello.groups = Some(vec![X25519]);
    hello.shares = Some(Vec::new());
    expect_refusal(&mut fresh_server(server_config().key_exchange_groups(&[NamedGroup::Secp256r1])), &hello.record(), HANDSHAKE_FAILURE);
}

/// What a hand-made client learns from the server's flight.
struct ByHand {
    server: ServerConnection,
    schedule: Schedule,
    transcript: Vec<u8>,
}

/// Sends `hello`, whose X25519 share is `CLIENT_SCALAR`'s, and reads the server's flight with the handshake keys
/// of TLS_AES_128_GCM_SHA256.
fn flight_by_hand(config: ServerConfig, hello: &Hello) -> ByHand {
    let mut server = fresh_server(config);
    let client_hello = hello.message();
    server.received(&record(HANDSHAKE, &client_hello)).unwrap();
    let output = server.take_output();
    let length = (output[3] as usize) << 8 | output[4] as usize;
    let server_hello = &output[5..5 + length];
    // The server's share: key_share's group and length, then the 32 bytes.
    let at = server_hello.windows(4).position(|window| window == &[0x00u8, 0x1d, 0x00, 0x20][..]).unwrap() + 4;
    let mut share = [0u8; 32];
    share.copy_from_slice(&server_hello[at..at + 32]);
    let shared = kera_ecc::x25519_shared_secret(&CLIENT_SCALAR, &share).unwrap();
    let mut transcript = client_hello.clone();
    transcript.extend_from_slice(server_hello);
    let schedule = Schedule::handshake(Hash::Sha256, &shared, &Hash::Sha256.digest(&transcript)).unwrap();
    let mut protection = Protection::new(CipherSuite::Aes128GcmSha256, schedule.server_handshake.bytes()).unwrap();
    let mut at = 5 + length;
    while at < output.len() {
        let length = (output[at + 3] as usize) << 8 | output[at + 4] as usize;
        let (content_type, content) = protection.open(&output[at..at + 5], &output[at + 5..at + 5 + length]).unwrap();
        assert_eq!(content_type, HANDSHAKE);
        transcript.extend_from_slice(&content);
        at += 5 + length;
    }
    ByHand { server, schedule, transcript }
}

impl ByHand {
    /// A Finished whose verify_data is `verify_data`, sealed under the client's handshake key.
    fn finished_record(&self, verify_data: &[u8]) -> Vec<u8> {
        let mut protection = Protection::new(CipherSuite::Aes128GcmSha256, self.schedule.client_handshake.bytes()).unwrap();
        protection.seal(HANDSHAKE, &handshake_message(FINISHED, verify_data)).unwrap()
    }

    fn right_verify_data(&self) -> Vec<u8> {
        finished_data(Hash::Sha256, self.schedule.client_handshake.bytes(), &Hash::Sha256.digest(&self.transcript)).unwrap()
    }

    /// The server's application traffic protection, which it writes under once its Finished has gone.
    fn server_application(&self) -> Protection {
        let master = self.schedule.master().unwrap();
        let secret = derive_secret(Hash::Sha256, master.bytes(), b"s ap traffic", &Hash::Sha256.digest(&self.transcript)).unwrap();
        Protection::new(CipherSuite::Aes128GcmSha256, &secret).unwrap()
    }
}

#[test]
fn completes_a_handshake_by_hand() {
    let mut client = flight_by_hand(server_config(), &Hello::standard());
    let finished = client.finished_record(&client.right_verify_data());
    client.server.received(&finished).unwrap();
    assert!(!client.server.is_handshaking());
    assert!(client.server.failure().is_none());
}

#[test]
fn refuses_a_wrong_finished() {
    let mut client = flight_by_hand(server_config(), &Hello::standard());
    let mut verify_data = client.right_verify_data();
    verify_data[31] ^= 1;
    let finished = client.finished_record(&verify_data);
    let error = client.server.received(&finished).unwrap_err();
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));
    // The alert goes under the server's application key, which it writes under after its Finished.
    let output = client.server.take_output();
    let (content_type, content) = client.server_application().open(&output[..5], &output[5..]).unwrap();
    assert_eq!((content_type, content), (21, vec![2, DECRYPT_ERROR]));
}

#[test]
fn drops_early_data_that_it_cannot_open() {
    let mut hello = Hello::standard();
    hello.early_data = true;
    let mut client = flight_by_hand(server_config(), &hello);
    // Two records under early data keys, which the server doesn't have, then the Finished.
    client.server.received(&record(APPLICATION_DATA, &[0x5a; 100])).unwrap();
    client.server.received(&record(APPLICATION_DATA, &[0xa5; 40])).unwrap();
    let finished = client.finished_record(&client.right_verify_data());
    client.server.received(&finished).unwrap();
    assert!(!client.server.is_handshaking());

    // Without early_data, such a record ends the handshake.
    let client = flight_by_hand(server_config(), &Hello::standard());
    let mut server = client.server;
    expect_refusal_under_keys(&mut server, &record(APPLICATION_DATA, &[0x5a; 100]), BAD_RECORD_MAC);
}

/// As `expect_refusal`, for an error after the keys changed, whose alert is protected.
fn expect_refusal_under_keys(server: &mut ServerConnection, bytes: &[u8], alert: u8) {
    let error = server.received(bytes).unwrap_err();
    assert_eq!(error.alert(), Some(alert), "{}", error);
    let output = server.take_output();
    assert_eq!(output[0], APPLICATION_DATA);
    assert_eq!(output.len(), 5 + 2 + 1 + 16);
}

#[test]
fn refuses_a_message_that_spans_the_change_of_keys() {
    // The ClientHello and the start of another message in one record.
    let mut content = Hello::standard().message();
    content.extend_from_slice(&[FINISHED, 0, 0]);
    let mut server = fresh_server(server_config());
    let error = server.received(&record(HANDSHAKE, &content)).unwrap_err();
    assert_eq!(error.alert(), Some(UNEXPECTED_MESSAGE));
}

/// The client's records, read by a `ServerStream` from a stream that has no bytes yet, by `WouldBlock`, once at each
/// of `pauses`.
struct Paused {
    input: Vec<u8>,
    at: usize,
    pauses: Vec<usize>,
}

impl Read for Paused {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut end = self.input.len();
        if let Some(&pause) = self.pauses.first() {
            if self.at == pause {
                self.pauses.remove(0);
                return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "no bytes yet".to_string()));
            }
            end = pause;
        }
        let count = buffer.len().min(end - self.at);
        buffer[..count].copy_from_slice(&self.input[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl Write for Paused {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_server_read_that_the_stream_stops_goes_on_where_it_stopped() {
    let mut tls = handshake(server_config(), &client_config());
    tls.get_mut().captured = Some(Vec::new());
    tls.write_all(b"first").unwrap();
    tls.write_all(b"second").unwrap();
    let records = tls.get_mut().captured.take().unwrap();
    let first_record = 5 + 5 + 1 + 16;
    let connection = std::mem::replace(&mut tls.get_mut().server, fresh_server(server_config()));
    // In the middle of the first record, between the two, and in the middle of the second.
    let stream = Paused { input: records, at: 0, pauses: vec![10, first_record, first_record + 7] };
    let mut server = from_connection(stream, connection);
    let mut received = Vec::new();
    let mut stops = Vec::new();
    let mut buffer = [0u8; 64];
    while received.len() < 11 {
        match server.read(&mut buffer) {
            Ok(count) => received.extend_from_slice(&buffer[..count]),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                stops.push(server.is_mid_record());
            }
        }
    }
    assert_eq!(stops, vec![true, false, true]);
    assert_eq!(received, b"firstsecond");
    assert!(!server.is_mid_record());
    server.write_all(b"still writes").unwrap();
}

/// An unprotected alert record that says `alert` as a warning, as anyone on the path could write it.
fn forged_alert(alert: u8) -> Vec<u8> {
    vec![21, 0x03, 0x03, 0x00, 0x02, 1, alert]
}

/// The errors that unprotected alerts give once the read keys are there, by what the alert says: close_notify and
/// user_canceled would end a connection or pass as nothing, so they are errors of their own.
pub(crate) fn forgeries() -> Vec<(Vec<u8>, TlsError)> {
    let refused = TlsError::protocol(UNEXPECTED_MESSAGE, "an unprotected alert after the keys changed");
    vec![
        (forged_alert(CLOSE_NOTIFY), refused.clone()),
        (forged_alert(USER_CANCELED), refused.clone()),
        (record(21, &[1]), refused.clone()),
        (record(21, &[]), refused),
        (alert_record(ILLEGAL_PARAMETER), TlsError::AlertReceived(ILLEGAL_PARAMETER)),
    ]
}

#[test]
fn a_client_refuses_an_unprotected_alert_after_the_handshake() {
    for (forged, expected) in forgeries() {
        let mut tls = handshake(server_config(), &client_config());
        exchange(&mut tls);
        tls.get_mut().to_client.extend_from_slice(&forged);
        // What the server says next is not read.
        tls.get_mut().server.write(b"more").unwrap();
        tls.get_mut().pump();
        let mut buffer = [0u8; 16];
        for _ in 0..2 {
            let error = match tls.read(&mut buffer) {
                Ok(count) => panic!("{:?} gave {} bytes", forged, count),
                Err(error) => error,
            };
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), expected.to_string());
        }
        assert!(tls.write(b"late").is_err());
    }
}

#[test]
fn a_server_refuses_an_unprotected_alert_after_the_handshake() {
    for (forged, expected) in forgeries() {
        let mut tls = handshake(server_config(), &client_config());
        exchange(&mut tls);
        let server = &mut tls.get_mut().server;
        assert_eq!(server.received(&forged), Err(expected.clone()), "{:?}", forged);
        assert!(!server.received_close());
        assert_eq!(server.failure(), Some(&expected));
        assert_eq!(server.write(b"late"), Err(expected));
    }
}

#[test]
fn a_server_refuses_an_unprotected_alert_once_it_has_the_handshake_keys() {
    for (forged, expected) in forgeries() {
        let mut client = flight_by_hand(server_config(), &Hello::standard());
        assert_eq!(client.server.received(&forged), Err(expected), "{:?}", forged);
    }
}
