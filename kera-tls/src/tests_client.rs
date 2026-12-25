//! `ClientConnection`, with its bytes cut at every place in both directions, against a server that sends any message at
//! any time, and in what it owes to the server.
//!
//! `tests.rs` and `tests_server.rs` run the same client through `TlsStream`.

use std::io::{Read, Write};
use std::sync::Arc;

use crate::cipher::Protection;
use crate::codec::{handshake_message, put_extension, put_u16, put_u24, put_vec16, put_vec8};
use crate::error::*;
use crate::handshake::{
    ClientSecrets, CERTIFICATE, CERTIFICATE_REQUEST, CERTIFICATE_VERIFY, ECDSA_SECP256R1_SHA256, ENCRYPTED_EXTENSIONS, FINISHED,
    KEY_SHARE, KEY_UPDATE, NEW_SESSION_TICKET, RETRY_RANDOM, SECP256R1, SERVER_HELLO, SUPPORTED_VERSIONS, X25519,
};
use crate::record::{ALERT, APPLICATION_DATA, CHANGE_CIPHER_SPEC, HANDSHAKE};
use crate::schedule::{derive_secret, finished_data, Hash, Schedule};
use crate::server::ServerSecrets;
use crate::stream::connect_with;
use crate::tests_server::{alert_record, client_config, forgeries, record, server_config};
use crate::*;

fn client_secrets() -> Box<ClientSecrets> {
    Box::new(ClientSecrets {
        random: [1; 32],
        session_id: vec![2; 32],
        key_share_secret: [3; 32],
        p256_secret: [4; 32],
        hellos: Vec::new(),
    })
}

fn client(config: &TlsConfig) -> ClientConnection {
    ClientConnection::with_secrets(config, client_secrets()).unwrap()
}

fn server(config: &Arc<ServerConfig>) -> ServerConnection {
    ServerConnection::with_secrets(config, ServerSecrets { random: [5; 32], x25519_secret: [6; 32], p256_secret: [7; 32] })
}

/// Everything that `connection` has to read.
fn read_all(connection: &mut ClientConnection) -> Vec<u8> {
    let mut data = vec![0u8; connection.buffered()];
    assert_eq!(connection.read(&mut data), data.len());
    assert_eq!(connection.buffered(), 0);
    data
}

/// A whole connection's bytes, as each side sent them when none was cut.
struct Exchange {
    config: Arc<ServerConfig>,
    from_client: Vec<u8>,
    from_server: Vec<u8>,
    /// How many of the server's bytes are its handshake.
    server_handshake: usize,
}

const FROM_SERVER: &[u8] = b"before the update, and after it";
const FROM_CLIENT: &[u8] = b"under the new key";

/// A handshake, then from the server data, a KeyUpdate that asks for the client's, more data and close_notify, and from
/// the client its KeyUpdate, data and close_notify.
fn exchange(config: ServerConfig, client_config: &TlsConfig) -> Exchange {
    let config = Arc::new(config);
    let mut client = client(client_config);
    let mut server = server(&config);
    let mut from_client = Vec::new();
    let mut from_server = Vec::new();
    while client.is_handshaking() {
        let output = client.take_output();
        assert!(!output.is_empty());
        from_client.extend_from_slice(&output);
        server.received(&output).unwrap();
        let output = server.take_output();
        from_server.extend_from_slice(&output);
        client.received(&output).unwrap();
    }
    let output = client.take_output();
    from_client.extend_from_slice(&output);
    server.received(&output).unwrap();
    assert!(!server.is_handshaking());
    let server_handshake = from_server.len();

    server.write(&FROM_SERVER[..18]).unwrap();
    server.key_update(true).unwrap();
    server.write(&FROM_SERVER[18..]).unwrap();
    server.close();
    let output = server.take_output();
    from_server.extend_from_slice(&output);
    client.received(&output).unwrap();
    assert_eq!(read_all(&mut client), FROM_SERVER);
    assert!(client.received_close());
    client.write(FROM_CLIENT).unwrap();
    client.close();
    let output = client.take_output();
    from_client.extend_from_slice(&output);
    server.received(&output).unwrap();
    let mut buffer = [0u8; 64];
    let count = server.read(&mut buffer);
    assert_eq!(&buffer[..count], FROM_CLIENT);
    assert!(server.received_close());
    Exchange { config, from_client, from_server, server_handshake }
}

impl Exchange {
    /// Gives a new client the server's bytes in these pieces, and checks that it says and reads what it did when they
    /// came whole.
    fn check_client<'p>(&self, config: &TlsConfig, pieces: impl Iterator<Item = &'p [u8]>) {
        let mut client = client(config);
        let mut sent = client.take_output();
        let mut read = Vec::new();
        for piece in pieces {
            client.received(piece).unwrap();
            sent.extend_from_slice(&client.take_output());
            read.extend_from_slice(&read_all(&mut client));
        }
        assert!(!client.is_handshaking() && client.received_close() && !client.is_mid_record());
        assert_eq!(read, FROM_SERVER);
        client.write(FROM_CLIENT).unwrap();
        client.close();
        sent.extend_from_slice(&client.take_output());
        assert!(sent == self.from_client);
        client.received_end().unwrap();
    }

    /// The same for a new server and the client's bytes.
    fn check_server<'p>(&self, pieces: impl Iterator<Item = &'p [u8]>) {
        let mut server = server(&self.config);
        let mut sent = Vec::new();
        let mut read = Vec::new();
        let mut buffer = [0u8; 64];
        for piece in pieces {
            server.received(piece).unwrap();
            sent.extend_from_slice(&server.take_output());
            let count = server.read(&mut buffer);
            read.extend_from_slice(&buffer[..count]);
        }
        assert!(server.received_close());
        assert_eq!(read, FROM_CLIENT);
        assert!(sent == self.from_server[..self.server_handshake].to_vec());
    }
}

fn cut_at(bytes: &[u8], at: usize) -> impl Iterator<Item = &[u8]> {
    [&bytes[..at], &bytes[at..]].into_iter()
}

fn retrying() -> ServerConfig {
    server_config().key_exchange_groups(&[NamedGroup::Secp256r1])
}

#[test]
fn a_client_takes_its_bytes_cut_at_every_place() {
    let config = client_config();
    let whole = exchange(server_config(), &config);
    for at in 0..=whole.from_server.len() {
        whole.check_client(&config, cut_at(&whole.from_server, at));
    }
}

#[test]
fn a_client_takes_its_bytes_cut_at_every_place_through_a_retry() {
    let config = client_config();
    let whole = exchange(retrying(), &config);
    assert!(whole.from_server.windows(32).any(|window| window == &RETRY_RANDOM[..]));
    for at in 0..=whole.from_server.len() {
        whole.check_client(&config, cut_at(&whole.from_server, at));
    }
}

#[test]
fn a_server_takes_a_clients_bytes_cut_at_every_place() {
    for server in [server_config(), retrying()] {
        let whole = exchange(server, &client_config());
        for at in 0..=whole.from_client.len() {
            whole.check_server(cut_at(&whole.from_client, at));
        }
    }
}

#[test]
fn both_sides_take_their_bytes_one_at_a_time_over_each_suite() {
    for suite in [CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256, CipherSuite::Aes256GcmSha384] {
        for server in [server_config(), retrying()] {
            let config = client_config().cipher_suites(&[suite]);
            let whole = exchange(server, &config);
            whole.check_client(&config, whole.from_server.chunks(1));
            whole.check_server(whole.from_client.chunks(1));
        }
    }
}

#[test]
fn a_stream_that_ends_at_any_place_before_close_notify_is_an_error() {
    let config = client_config().insecure_skip_verification();
    let whole = exchange(server_config(), &config);
    let mut seen: Vec<String> = Vec::new();
    for at in 0..whole.from_server.len() {
        let mut client = client(&config);
        client.received(&whole.from_server[..at]).unwrap();
        client.take_output();
        let was_handshaking = client.is_handshaking();
        let expected = match (client.is_mid_record(), was_handshaking) {
            (true, _) => "the stream ended in the middle of a TLS record",
            (false, true) => "the server closed the connection during the handshake",
            (false, false) => "the server closed the connection without close_notify",
        };
        assert_eq!(was_handshaking, at < whole.server_handshake);
        let error = client.received_end().unwrap_err();
        assert_eq!(error, TlsError::Io(String::from(expected)));
        if !seen.contains(&String::from(expected)) {
            seen.push(String::from(expected));
        }
        // It is over: nothing is sent for it, and whatever is asked gives the error.
        assert!(client.output().is_empty() && !client.is_handshaking());
        assert_eq!(client.failure(), Some(&error));
        assert_eq!(client.received(&whole.from_server[at..]), Err(error.clone()));
        assert_eq!(client.received_end(), Err(error.clone()));
        assert_eq!(client.write(b"late"), Err(error));
    }
    assert_eq!(seen.len(), 3);
}

#[test]
fn what_a_client_owes_goes_on_where_a_send_stopped() {
    let config = client_config().insecure_skip_verification();
    let whole = exchange(server_config(), &config);
    let (handshake, rest) = whole.from_server.split_at(whole.server_handshake);
    let begin = || {
        let mut client = client(&config);
        client.take_output();
        client.received(handshake).unwrap();
        client
    };
    // ChangeCipherSpec and Finished are owed as the handshake ends; then data, the answer to KeyUpdate and close_notify
    // go behind them, wherever the send had stopped.
    let run = |at: usize| {
        let mut client = begin();
        let mut sent = client.output()[..at].to_vec();
        client.output_sent(at);
        client.write(b"first").unwrap();
        client.received(rest).unwrap();
        client.write(b"second").unwrap();
        client.close();
        sent.extend_from_slice(client.output());
        sent
    };
    let owed = begin().output().len();
    assert_eq!(owed, 6 + 5 + 36 + 1 + 16);
    let uncut = run(0);
    for at in 1..=owed {
        assert!(run(at) == uncut);
    }
    // And a send that takes what is owed a few bytes at a time gives the same.
    let mut client = begin();
    client.write(b"first").unwrap();
    client.received(rest).unwrap();
    client.write(b"second").unwrap();
    client.close();
    let mut sent = Vec::new();
    while !client.output().is_empty() {
        let count = client.output().len().min(7);
        sent.extend_from_slice(&client.output()[..count]);
        client.output_sent(count);
    }
    assert!(sent == uncut);
    client.output_sent(1);
    assert!(client.output().is_empty());

    let mut server = server(&whole.config);
    let mut hello = ClientConnection::with_secrets(&config, client_secrets()).unwrap();
    server.received(&hello.take_output()).unwrap();
    server.received(&uncut).unwrap();
    let mut buffer = [0u8; 64];
    let count = server.read(&mut buffer);
    assert_eq!(&buffer[..count], b"firstsecond");
    assert!(server.received_close());
}

#[test]
fn a_client_can_go_to_another_thread() {
    fn goes<T: Send + 'static>(_: T) {}
    goes(client(&client_config()));
}

#[test]
fn a_new_client_has_its_hello_to_send_and_nothing_else() {
    let mut client = ClientConnection::new(&client_config()).unwrap();
    assert!(client.is_handshaking());
    assert_eq!(client.output()[..3].to_vec(), vec![HANDSHAKE, 0x03, 0x01]);
    let hello = client.output().to_vec();
    assert_eq!(client.write(b"early"), Err(TlsError::Handshaking));
    assert_eq!(client.key_update(false), Err(TlsError::Handshaking));
    assert_eq!(client.output(), &hello[..]);
    assert!(client.cipher_suite().is_none() && client.peer_certificates().is_empty() && client.alpn_protocol().is_none());
    assert_eq!(client.read(&mut [0u8; 8]), 0);
    assert!(client.failure().is_none());

    let error = ClientConnection::new(&client_config().alpn_protocols(&[b""])).err().unwrap();
    assert_eq!(error.alert(), Some(INTERNAL_ERROR));
}

#[test]
fn says_what_the_handshake_settled_once_it_is_over() {
    let config = Arc::new(server_config().alpn_protocols(&[b"h2"]).unwrap());
    let mut server = server(&config);
    let mut client = ClientConnection::new(&client_config().alpn_protocols(&[b"h2"])).unwrap();
    server.received(&client.take_output()).unwrap();
    let flight = server.take_output();
    let last = flight.len() - 1;
    client.received(&flight[..last]).unwrap();
    assert!(client.cipher_suite().is_none() && client.peer_certificates().is_empty() && client.alpn_protocol().is_none());
    client.received(&flight[last..]).unwrap();
    assert_eq!(client.cipher_suite(), Some(CipherSuite::Aes128GcmSha256));
    assert_eq!(client.peer_certificates().len(), 2);
    assert_eq!(client.alpn_protocol(), Some(&b"h2"[..]));
    let times = client.handshake_times();
    assert!(times.key_exchange + times.certificate_chain + times.certificate_verify + times.key_schedule <= times.total);
}

// ---- A server by hand, which sends any message at any time.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Extensions,
    Request,
    Certificate,
    Verify,
    Finished,
    Ticket,
}

use Part::*;

const REQUEST_CONTEXT: &[u8] = b"which certificate";

/// A server that has read a client's hello and computes each message over the transcript that it has by then, so that a
/// message out of place is wrong for its place alone.
struct ByHand {
    config: ServerConfig,
    transcript: Vec<u8>,
    schedule: Schedule,
    protection: Protection,
    server_hello: Vec<u8>,
}

fn hello_message(random: &[u8; 32], session_id: &[u8], suite: u16, extensions: &[u8]) -> Vec<u8> {
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(random);
    put_vec8(&mut body, session_id);
    put_u16(&mut body, suite);
    body.push(0);
    put_vec16(&mut body, extensions);
    handshake_message(SERVER_HELLO, &body)
}

/// supported_versions with TLS 1.3, and key_share with `share`.
fn hello_extensions(share: &[u8]) -> Vec<u8> {
    let mut extensions = Vec::new();
    put_extension(&mut extensions, SUPPORTED_VERSIONS, &[0x03, 0x04]);
    put_extension(&mut extensions, KEY_SHARE, share);
    extensions
}

fn server_share() -> Vec<u8> {
    let mut share = Vec::new();
    put_u16(&mut share, X25519);
    put_vec16(&mut share, &kera_ecc::x25519_public_key(&[6; 32]));
    share
}

/// The share of a retry: a group alone.
fn asks_for(group: u16) -> Vec<u8> {
    hello_extensions(&group.to_be_bytes())
}

impl ByHand {
    /// The server of a client whose output is its first hello, which this takes.
    fn answering(client: &mut ClientConnection) -> ByHand {
        let hello = client.take_output();
        let mut transcript = hello[5..].to_vec();
        let server_hello = hello_message(&[5; 32], &[2; 32], 0x1301, &hello_extensions(&server_share()));
        transcript.extend_from_slice(&server_hello);
        let shared = kera_ecc::x25519_shared_secret(&[6; 32], &kera_ecc::x25519_public_key(&[3; 32])).unwrap();
        let schedule = Schedule::handshake(Hash::Sha256, &shared, &Hash::Sha256.digest(&transcript)).unwrap();
        let protection = Protection::new(CipherSuite::Aes128GcmSha256, schedule.server_handshake.bytes()).unwrap();
        ByHand { config: server_config(), transcript, schedule, protection, server_hello }
    }

    fn message(&mut self, part: Part) -> Vec<u8> {
        let hash = Hash::Sha256.digest(&self.transcript);
        let message = match part {
            Extensions => handshake_message(ENCRYPTED_EXTENSIONS, &[0, 0]),
            Request => {
                let mut body = Vec::new();
                put_vec8(&mut body, REQUEST_CONTEXT);
                put_vec16(&mut body, &[]);
                handshake_message(CERTIFICATE_REQUEST, &body)
            }
            Certificate => {
                let mut list = Vec::new();
                for certificate in &self.config.chain {
                    put_u24(&mut list, certificate.as_ref().len());
                    list.extend_from_slice(certificate.as_ref());
                    put_u16(&mut list, 0);
                }
                let mut body = vec![0];
                put_u24(&mut body, list.len());
                body.extend_from_slice(&list);
                handshake_message(CERTIFICATE, &body)
            }
            Verify => {
                let mut content = vec![0x20u8; 64];
                content.extend_from_slice(b"TLS 1.3, server CertificateVerify\x00");
                content.extend_from_slice(&hash);
                let mut body = Vec::new();
                put_u16(&mut body, ECDSA_SECP256R1_SHA256);
                put_vec16(&mut body, &self.config.key.sign_sha256(&content).to_der());
                handshake_message(CERTIFICATE_VERIFY, &body)
            }
            Finished => {
                let verify_data = finished_data(Hash::Sha256, self.schedule.server_handshake.bytes(), &hash).unwrap();
                handshake_message(FINISHED, &verify_data)
            }
            Ticket => handshake_message(NEW_SESSION_TICKET, &[0; 13]),
        };
        self.transcript.extend_from_slice(&message);
        message
    }

    fn sealed(&mut self, content_type: u8, content: &[u8]) -> Vec<u8> {
        self.protection.seal(content_type, content).unwrap()
    }

    /// ServerHello, then `parts`, each in a record of its own.
    fn records(&mut self, parts: &[Part]) -> Vec<u8> {
        let mut out = record(HANDSHAKE, &self.server_hello.clone());
        for part in parts {
            let message = self.message(*part);
            out.extend_from_slice(&self.sealed(HANDSHAKE, &message));
        }
        out
    }

    /// The protection of what the client sends under its handshake key.
    fn from_client(&self) -> Protection {
        Protection::new(CipherSuite::Aes128GcmSha256, self.schedule.client_handshake.bytes()).unwrap()
    }
}

#[test]
fn answers_a_certificate_request_with_no_certificate() {
    let mut client = client(&client_config());
    let mut server = ByHand::answering(&mut client);
    let bytes = server.records(&[Extensions, Request, Certificate, Verify, Finished]);
    for byte in bytes.chunks(1) {
        client.received(byte).unwrap();
    }
    assert!(!client.is_handshaking());
    // ChangeCipherSpec, then Certificate and Finished in one record.
    let output = client.take_output();
    assert_eq!(output[..6].to_vec(), record(CHANGE_CIPHER_SPEC, &[1]));
    let (content_type, content) = server.from_client().open(&output[6..11], &output[11..]).unwrap();
    assert_eq!(content_type, HANDSHAKE);
    let mut body = Vec::new();
    put_vec8(&mut body, REQUEST_CONTEXT);
    put_u24(&mut body, 0);
    let mut expected = handshake_message(CERTIFICATE, &body);
    server.transcript.extend_from_slice(&expected);
    let hash = Hash::Sha256.digest(&server.transcript);
    let verify_data = finished_data(Hash::Sha256, server.schedule.client_handshake.bytes(), &hash).unwrap();
    expected.extend_from_slice(&handshake_message(FINISHED, &verify_data));
    assert_eq!(content, expected);
}

/// Feeds a new client `ServerHello` and these messages, which it has to refuse at the last of them, not before, with
/// `reason` and an unexpected_message alert, alone, under its handshake key.
fn expect_out_of_place(config: &TlsConfig, parts: &[Part], reason: &str) {
    let mut client = client(config);
    let mut server = ByHand::answering(&mut client);
    let before = server.records(&parts[..parts.len() - 1]);
    client.received(&before).unwrap();
    assert!(client.output().is_empty() && client.is_handshaking(), "{:?}", parts);
    let message = server.message(parts[parts.len() - 1]);
    let last = server.sealed(HANDSHAKE, &message);
    let error = match client.received(&last) {
        Ok(()) => panic!("{:?} was taken", parts),
        Err(error) => error,
    };
    match &error {
        TlsError::Protocol { alert, reason: given } => assert_eq!((*alert, *given), (UNEXPECTED_MESSAGE, reason), "{:?}", parts),
        other => panic!("{:?} gave {:?}", parts, other),
    }
    assert!(!client.is_handshaking());
    assert_eq!(client.failure(), Some(&error));
    // Nothing goes behind the alert, whatever is asked.
    client.close();
    assert_eq!(client.write(b"data"), Err(error.clone()));
    assert_eq!(client.received(&last), Err(error));
    let output = client.take_output();
    let (content_type, content) = server.from_client().open(&output[..5], &output[5..]).unwrap();
    assert_eq!((content_type, content), (ALERT, vec![2, UNEXPECTED_MESSAGE]));
}

#[test]
fn refuses_each_message_out_of_its_place() {
    const NO_EXTENSIONS: &str = "EncryptedExtensions is missing";
    const NO_CERTIFICATE: &str = "the server sent no Certificate";
    const NO_VERIFY: &str = "the server sent no CertificateVerify";
    const NO_FINISHED: &str = "the server sent no Finished";
    let states: [(&[Part], &[Part], &str); 6] = [
        // What came, what may not come next, and what the client says.
        (&[], &[Request, Certificate, Verify, Finished, Ticket], NO_EXTENSIONS),
        (&[Extensions], &[Extensions, Verify, Finished, Ticket], NO_CERTIFICATE),
        (&[Extensions, Request], &[Extensions, Request, Verify, Finished, Ticket], NO_CERTIFICATE),
        (&[Extensions, Certificate], &[Extensions, Request, Certificate, Finished, Ticket], NO_VERIFY),
        (&[Extensions, Request, Certificate], &[Request, Certificate, Finished], NO_VERIFY),
        (&[Extensions, Certificate, Verify], &[Extensions, Request, Certificate, Verify, Ticket], NO_FINISHED),
    ];
    for config in [client_config(), client_config().insecure_skip_verification()] {
        for (came, wrong, reason) in states {
            for part in wrong {
                let mut parts = came.to_vec();
                parts.push(*part);
                expect_out_of_place(&config, &parts, reason);
            }
        }
    }
}

#[test]
fn refuses_a_handshake_message_before_the_server_hello_and_after_the_handshake() {
    let mut early = client(&client_config());
    early.take_output();
    let error = early.received(&record(HANDSHAKE, &handshake_message(FINISHED, &[0; 32]))).unwrap_err();
    assert_eq!(error.alert(), Some(UNEXPECTED_MESSAGE));
    assert_eq!(early.take_output(), alert_record(UNEXPECTED_MESSAGE));

    let mut client = client(&client_config());
    let mut server = ByHand::answering(&mut client);
    let bytes = server.records(&[Extensions, Certificate, Verify, Finished]);
    client.received(&bytes).unwrap();
    let mut keys = application(&server, b"s ap traffic");
    let finished = server.message(Finished);
    // A ticket is ignored there, and a second Finished isn't.
    let ticket = server.message(Ticket);
    client.received(&keys.seal(HANDSHAKE, &ticket).unwrap()).unwrap();
    let error = client.received(&keys.seal(HANDSHAKE, &finished).unwrap()).unwrap_err();
    assert_eq!(error.alert(), Some(UNEXPECTED_MESSAGE));
}

/// The protection of application data, once the server's Finished is the transcript's last message.
fn application(server: &ByHand, label: &[u8]) -> Protection {
    let master = server.schedule.master().unwrap();
    let secret = derive_secret(Hash::Sha256, master.bytes(), label, &Hash::Sha256.digest(&server.transcript)).unwrap();
    Protection::new(CipherSuite::Aes128GcmSha256, &secret).unwrap()
}

#[test]
fn refuses_what_is_no_handshake_message_in_each_state() {
    let states: [&[Part]; 5] = [
        &[],
        &[Extensions],
        &[Extensions, Request],
        &[Extensions, Certificate],
        &[Extensions, Certificate, Verify],
    ];
    for came in states {
        let begin = || {
            let mut client = client(&client_config());
            let mut server = ByHand::answering(&mut client);
            let bytes = server.records(came);
            client.received(&bytes).unwrap();
            (client, server)
        };
        let (mut client, mut server) = begin();
        // ChangeCipherSpec means nothing, and changes nothing.
        client.received(&record(CHANGE_CIPHER_SPEC, &[1])).unwrap();
        assert!(client.is_handshaking() && client.output().is_empty());
        let data = server.sealed(APPLICATION_DATA, b"early");
        let error = client.received(&data).unwrap_err();
        assert_eq!(error, TlsError::protocol(UNEXPECTED_MESSAGE, "application data during the handshake"));
        assert_eq!(client.buffered(), 0);

        // An alert ends the handshake whatever it says, close_notify included, and isn't answered.
        for alert in [CLOSE_NOTIFY, USER_CANCELED, HANDSHAKE_FAILURE] {
            let (mut client, mut server) = begin();
            let bytes = server.sealed(ALERT, &[1, alert]);
            assert_eq!(client.received(&bytes), Err(TlsError::AlertReceived(alert)));
            assert!(client.output().is_empty() && !client.received_close());
        }
        // One in the clear is no better once there are keys (#103).
        for (forged, expected) in forgeries() {
            let (mut client, _) = begin();
            assert_eq!(client.received(&forged), Err(expected), "{:?}", forged);
            assert!(!client.received_close());
        }
        let (mut client, _) = begin();
        let error = client.received(&record(CHANGE_CIPHER_SPEC, &[2])).unwrap_err();
        assert_eq!(error, TlsError::protocol(UNEXPECTED_MESSAGE, "a malformed ChangeCipherSpec"));
    }
}

#[test]
fn refuses_a_message_that_spans_a_change_of_keys() {
    let spans = TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys");
    let mut early = client(&client_config());
    let server = ByHand::answering(&mut early);
    let mut content = server.server_hello.clone();
    content.push(ENCRYPTED_EXTENSIONS);
    assert_eq!(early.received(&record(HANDSHAKE, &content)), Err(spans.clone()));
    // No key was taken, so the alert is in the clear.
    assert_eq!(early.take_output(), alert_record(UNEXPECTED_MESSAGE));

    let mut client = client(&client_config());
    let mut server = ByHand::answering(&mut client);
    let bytes = server.records(&[Extensions, Certificate, Verify]);
    client.received(&bytes).unwrap();
    let mut content = server.message(Finished);
    content.push(NEW_SESSION_TICKET);
    let last = server.sealed(HANDSHAKE, &content);
    assert_eq!(client.received(&last), Err(spans));
}

#[test]
fn refuses_a_second_retry_and_a_hello_that_differs_from_the_retry() {
    let retried = || {
        let mut client = client(&client_config());
        client.take_output();
        client.received(&record(HANDSHAKE, &hello_message(&RETRY_RANDOM, &[2; 32], 0x1301, &asks_for(SECP256R1)))).unwrap();
        // ChangeCipherSpec and the second hello.
        assert_eq!(client.output()[..6].to_vec(), record(CHANGE_CIPHER_SPEC, &[1]));
        assert_eq!(client.output()[6], HANDSHAKE);
        client.take_output();
        client
    };
    let refuse = |message: Vec<u8>, expected: TlsError| {
        let mut client = retried();
        assert_eq!(client.received(&record(HANDSHAKE, &message)), Err(expected.clone()));
        assert_eq!(client.take_output(), alert_record(expected.alert().unwrap()));
    };
    let mut share = Vec::new();
    put_u16(&mut share, SECP256R1);
    put_vec16(&mut share, &kera_ecc::p256_public_key(&[7; 32]).unwrap());
    refuse(
        hello_message(&RETRY_RANDOM, &[2; 32], 0x1301, &asks_for(SECP256R1)),
        TlsError::protocol(UNEXPECTED_MESSAGE, "a second HelloRetryRequest"),
    );
    refuse(
        hello_message(&[5; 32], &[2; 32], 0x1303, &hello_extensions(&share)),
        TlsError::protocol(ILLEGAL_PARAMETER, "the ServerHello's suite differs from the HelloRetryRequest's"),
    );
    refuse(
        hello_message(&[5; 32], &[2; 32], 0x1301, &hello_extensions(&server_share())),
        TlsError::protocol(ILLEGAL_PARAMETER, "the server's key share is not in the group offered"),
    );
    // The right one is taken.
    let mut client = retried();
    client.received(&record(HANDSHAKE, &hello_message(&[5; 32], &[2; 32], 0x1301, &hello_extensions(&share)))).unwrap();
    assert!(client.is_handshaking() && client.output().is_empty());
}

#[test]
fn a_handshake_closed_in_the_middle_is_over() {
    let mut client = client(&client_config());
    let mut server = ByHand::answering(&mut client);
    let bytes = server.records(&[Extensions]);
    client.received(&bytes).unwrap();
    client.close();
    client.close();
    assert!(!client.is_handshaking());
    let output = client.take_output();
    let (content_type, content) = server.from_client().open(&output[..5], &output[5..]).unwrap();
    assert_eq!((content_type, content), (ALERT, vec![1, CLOSE_NOTIFY]));
    // No Finished goes behind close_notify, whatever comes.
    let message = server.message(Certificate);
    let next = server.sealed(HANDSHAKE, &message);
    assert_eq!(client.received(&next), Err(TlsError::Closed));
    assert_eq!(client.write(b"data"), Err(TlsError::Closed));
    assert!(client.output().is_empty());
}

// ---- After the handshake.

/// A client and a server whose handshake is over, with nothing owed.
fn established() -> (ClientConnection, ServerConnection) {
    let mut client = client(&client_config());
    let mut server = server(&Arc::new(server_config()));
    server.received(&client.take_output()).unwrap();
    client.received(&server.take_output()).unwrap();
    server.received(&client.take_output()).unwrap();
    assert!(!client.is_handshaking() && !server.is_handshaking());
    (client, server)
}

const KEY_UPDATE_RECORD: usize = 5 + 5 + 1 + 16;

#[test]
fn one_answer_stands_for_every_key_update_that_came_before_it_went() {
    let (mut client, mut server) = established();
    for _ in 0..100 {
        server.key_update(true).unwrap();
        client.received(&server.take_output()).unwrap();
    }
    assert_eq!(client.output().len(), KEY_UPDATE_RECORD);
    // Once a part of it has gone, the next request gets an answer of its own.
    server.received(&client.output()[..1]).unwrap();
    client.output_sent(1);
    server.key_update(true).unwrap();
    client.received(&server.take_output()).unwrap();
    assert_eq!(client.output().len(), 2 * KEY_UPDATE_RECORD - 1);
    // So does one that comes after data, which is not under the key that it asks for.
    client.write(b"data").unwrap();
    let length = client.output().len();
    server.key_update(true).unwrap();
    client.received(&server.take_output()).unwrap();
    assert_eq!(client.output().len(), length + KEY_UPDATE_RECORD);
    client.write(b" and more").unwrap();
    server.received(&client.take_output()).unwrap();
    let mut buffer = [0u8; 32];
    let count = server.read(&mut buffer);
    assert_eq!(&buffer[..count], b"data and more");
    // And each that comes after the answer was taken whole.
    for _ in 0..2 {
        server.key_update(true).unwrap();
        client.received(&server.take_output()).unwrap();
        assert_eq!(client.output().len(), KEY_UPDATE_RECORD);
        server.received(&client.take_output()).unwrap();
    }
}

#[test]
fn a_client_updates_its_key_and_asks_for_the_servers() {
    let (mut client, mut server) = established();
    client.key_update(true).unwrap();
    client.write(b"under the next key").unwrap();
    server.received(&client.take_output()).unwrap();
    let mut buffer = [0u8; 32];
    let count = server.read(&mut buffer);
    assert_eq!(&buffer[..count], b"under the next key");
    server.write(b"and back").unwrap();
    client.received(&server.take_output()).unwrap();
    assert_eq!(read_all(&mut client), b"and back");
    // The server's KeyUpdate asked for nothing, and got nothing.
    assert!(client.output().is_empty());

    client.close();
    assert_eq!(client.key_update(false), Err(TlsError::Closed));
    client.take_output();
    // A request that comes after close_notify went is taken, and not answered.
    server.key_update(true).unwrap();
    server.write(b"still read").unwrap();
    client.received(&server.take_output()).unwrap();
    assert_eq!(read_all(&mut client), b"still read");
    assert!(client.output().is_empty());
}

#[test]
fn refuses_a_key_update_that_breaks_the_rules() {
    let mut whole = handshake_message(KEY_UPDATE, &[0]);
    whole.push(KEY_UPDATE);
    let cases = [
        (handshake_message(KEY_UPDATE, &[2]), ILLEGAL_PARAMETER),
        (handshake_message(KEY_UPDATE, &[]), DECODE_ERROR),
        (handshake_message(KEY_UPDATE, &[0, 0]), DECODE_ERROR),
        (whole, UNEXPECTED_MESSAGE),
    ];
    for (content, alert) in cases {
        let mut client = client(&client_config());
        let mut server = ByHand::answering(&mut client);
        let bytes = server.records(&[Extensions, Certificate, Verify, Finished]);
        client.received(&bytes).unwrap();
        let mut keys = application(&server, b"s ap traffic");
        client.take_output();
        let error = client.received(&keys.seal(HANDSHAKE, &content).unwrap()).unwrap_err();
        assert_eq!(error.alert(), Some(alert));
        let output = client.take_output();
        let (content_type, content) = application(&server, b"c ap traffic").open(&output[..5], &output[5..]).unwrap();
        assert_eq!((content_type, content), (ALERT, vec![2, alert]));
    }
}

#[test]
fn refuses_a_change_cipher_spec_after_the_handshake() {
    let (mut client, _) = established();
    let error = client.received(&record(CHANGE_CIPHER_SPEC, &[1])).unwrap_err();
    assert_eq!(error, TlsError::protocol(UNEXPECTED_MESSAGE, "ChangeCipherSpec after the handshake"));
}

#[test]
fn a_fatal_alert_ends_the_connection() {
    let (mut client, mut server) = established();
    let mut bad = client.output().to_vec();
    bad.extend_from_slice(&record(APPLICATION_DATA, &[0; 40]));
    server.received(&bad).unwrap_err();
    let error = client.received(&server.take_output()).unwrap_err();
    assert_eq!(error, TlsError::AlertReceived(BAD_RECORD_MAC));
    assert!(client.output().is_empty());
    assert_eq!(client.write(b"late"), Err(error));
}

#[test]
fn data_that_came_before_a_bad_record_can_be_read() {
    let (mut client, mut server) = established();
    server.write(b"good").unwrap();
    let mut bytes = server.take_output();
    server.write(b"bad").unwrap();
    bytes.extend_from_slice(&server.take_output());
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let error = client.received(&bytes).unwrap_err();
    assert_eq!(error.alert(), Some(BAD_RECORD_MAC));
    assert_eq!(read_all(&mut client), b"good");
    // The alert alone, with no close_notify behind it (#141).
    client.close();
    let alert = client.take_output();
    assert_eq!(server.received(&alert), Err(TlsError::AlertReceived(BAD_RECORD_MAC)));
    assert_eq!(alert.len(), 5 + 2 + 1 + 16);
}

#[test]
fn reads_data_in_pieces_as_more_comes() {
    let (mut client, mut server) = established();
    server.write(b"abcdef").unwrap();
    client.received(&server.take_output()).unwrap();
    let mut buffer = [0u8; 4];
    assert_eq!(client.read(&mut buffer), 4);
    assert_eq!(&buffer, b"abcd");
    server.write(b"ghi").unwrap();
    server.close();
    client.received(&server.take_output()).unwrap();
    assert_eq!(client.buffered(), 5);
    assert_eq!(read_all(&mut client), b"efghi");
    // What comes after close_notify is ignored, and the client may still write.
    client.received(b"anything").unwrap();
    client.received_end().unwrap();
    client.write(b"late").unwrap();
    server.received(&client.take_output()).unwrap();
    assert_eq!(server.read(&mut buffer), 4);
    assert_eq!(&buffer, b"late");
}

#[test]
fn a_large_write_is_whole() {
    let (mut client, mut server) = established();
    let data: Vec<u8> = (0..70_000usize).map(|i| (i % 251) as u8).collect();
    client.write(&data).unwrap();
    server.received(&client.take_output()).unwrap();
    let mut received = vec![0u8; data.len()];
    assert_eq!(server.read(&mut received), data.len());
    assert!(received == data);
}

// ---- Over a stream.

/// A stream that gives `input` and keeps what is written.
struct Given {
    input: Vec<u8>,
    at: usize,
    written: Vec<u8>,
}

impl Read for Given {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(self.input.len() - self.at);
        buffer[..count].copy_from_slice(&self.input[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl Write for Given {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.written.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_stream_is_read_no_further_than_the_record_that_is_needed() {
    let config = client_config();
    let whole = exchange(server_config(), &config);
    let stream = Given { input: whole.from_server.clone(), at: 0, written: Vec::new() };
    let mut tls = connect_with(stream, &config, &client_secrets()).unwrap();
    assert_eq!(tls.get_ref().at, whole.server_handshake);
    let mut buffer = [0u8; 64];
    assert_eq!(tls.read(&mut buffer).unwrap(), 18);
    assert_eq!(tls.get_ref().at, whole.server_handshake + 5 + 18 + 1 + 16);
    assert_eq!(tls.read(&mut buffer).unwrap(), FROM_SERVER.len() - 18);
    assert_eq!(tls.read(&mut buffer).unwrap(), 0);
    tls.write_all(FROM_CLIENT).unwrap();
    tls.close().unwrap();
    assert!(tls.get_ref().written == whole.from_client);
}

#[test]
fn a_configuration_that_cannot_be_offered_sends_an_alert_alone() {
    let mut stream = Given { input: Vec::new(), at: 0, written: Vec::new() };
    let error = connect(&mut stream, &client_config().alpn_protocols(&[b""])).err().unwrap();
    assert_eq!(error.alert(), Some(INTERNAL_ERROR));
    assert_eq!(stream.written, vec![ALERT, 0x03, 0x01, 0x00, 0x02, 2, INTERNAL_ERROR]);
}
