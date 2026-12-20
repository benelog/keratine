//! The server's side of TLS 1.3 (RFC 8446, 2 and 4): its handshake, with HelloRetryRequest and ALPN, and its
//! connection after it, as a state machine that doesn't block.
//!
//! `ServerConnection` holds no stream. It is given the bytes that arrived, with `received`, and gives the bytes to
//! send, with `output`; it reads and writes nothing itself, so a server can park a connection that waits for bytes
//! and give its thread away. `accept` in `server_stream.rs` wraps it over a stream that blocks.

use std::sync::Arc;

use crate::cipher::{CipherSuite, Protection};
use crate::client_hello::{parse_client_hello, ClientHello};
use crate::codec::{handshake_message, put_extension, put_u16, put_u24, put_vec16, put_vec8, Reader};
use crate::error::*;
use crate::handshake::{
    alert_error, body_of, random_bytes, ALPN, CERTIFICATE, CERTIFICATE_VERIFY, ECDSA_SECP256R1_SHA256, ENCRYPTED_EXTENSIONS,
    FINISHED, KEY_SHARE, KEY_UPDATE, MESSAGE_HASH, RETRY_RANDOM, SERVER_HELLO, SUPPORTED_VERSIONS, TLS13,
};
use crate::record::{RecordLayer, ALERT, APPLICATION_DATA, CHANGE_CIPHER_SPEC, CHANGE_CIPHER_SPEC_RECORD, HANDSHAKE};
use crate::schedule::{derive_secret, finished_data, next_traffic_secret, Hash, Schedule, Secret};
use crate::server_config::{NamedGroup, ServerConfig};

/// The largest ClientHello, and handshake message from a client, that the server takes. A ClientHello is a few
/// hundred bytes, and a few kilobytes with post-quantum key shares and padding; the client's bound, 256 KiB, is for
/// certificate chains, which a server never receives here.
pub(crate) const MAX_CLIENT_MESSAGE: usize = 1 << 16;

/// The most bytes of records that a client may send under early data keys before its Finished, which the server
/// drops unread, since it accepts no early data (RFC 8446, 4.2.10).
const MAX_EARLY_DATA_SKIPPED: usize = 1 << 16;

/// The server's random values. Tests give fixed ones; `generate` reads them from the kernel.
pub(crate) struct ServerSecrets {
    pub(crate) random: [u8; 32],
    /// The X25519 scalar, for a ClientHello whose share the server takes in that group.
    pub(crate) x25519_secret: [u8; 32],
    /// The P-256 scalar, drawn again in the rare case that it is out of range when it is needed.
    pub(crate) p256_secret: [u8; 32],
}

/// The scalars are wiped when the connection is dropped.
impl Drop for ServerSecrets {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.x25519_secret);
        kera_wipe::wipe(&mut self.p256_secret);
    }
}

impl ServerSecrets {
    /// The scalars are read straight into the struct, so that its `Drop` wipes them on every way out.
    pub(crate) fn generate() -> Result<ServerSecrets, TlsError> {
        let mut secrets = ServerSecrets { random: [0u8; 32], x25519_secret: [0u8; 32], p256_secret: [0u8; 32] };
        random_bytes(&mut secrets.random)?;
        random_bytes(&mut secrets.x25519_secret)?;
        random_bytes(&mut secrets.p256_secret)?;
        Ok(secrets)
    }
}

/// Where the handshake is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Waiting for the first ClientHello.
    ClientHello,
    /// A HelloRetryRequest has gone; waiting for the second ClientHello.
    RetriedClientHello,
    /// The server's flight has gone; waiting for the client's Finished.
    ClientFinished,
    /// Application data both ways.
    Established,
}

/// The server's side of one TLS 1.3 connection, fed the bytes that arrive and giving the bytes to send.
///
/// Every error that the server detects puts its alert into the output, under the keys of the moment, before the
/// error is returned; the connection then refuses everything, and the caller sends the output and closes.
pub struct ServerConnection {
    config: Arc<ServerConfig>,
    secrets: ServerSecrets,
    layer: RecordLayer,
    output: Vec<u8>,
    state: State,
    /// Every handshake message so far, which the transcript hash covers, until the client's Finished.
    transcript: Vec<u8>,
    hash: Hash,
    suite: Option<CipherSuite>,
    group: Option<NamedGroup>,
    /// The first ClientHello, kept while a HelloRetryRequest waits for the second.
    first_hello: Option<ClientHello>,
    sent_change_cipher_spec: bool,
    /// The client's handshake traffic secret, until its Finished has been checked.
    client_handshake: Secret,
    client_secret: Secret,
    server_secret: Secret,
    server_name: Option<String>,
    alpn_protocol: Option<Vec<u8>>,
    plaintext: Vec<u8>,
    taken: usize,
    received_close: bool,
    sent_close: bool,
    failure: Option<TlsError>,
}

fn bad_share(_error: kera_ecc::EccError) -> TlsError {
    TlsError::protocol(ILLEGAL_PARAMETER, "the client's key share is not a valid point")
}

impl ServerConnection {
    /// A connection that waits for a ClientHello, with random values from the kernel.
    pub fn new(config: &Arc<ServerConfig>) -> Result<ServerConnection, TlsError> {
        Ok(ServerConnection::with_secrets(config, ServerSecrets::generate()?))
    }

    pub(crate) fn with_secrets(config: &Arc<ServerConfig>, secrets: ServerSecrets) -> ServerConnection {
        ServerConnection {
            config: Arc::clone(config),
            secrets,
            layer: RecordLayer::for_server(MAX_CLIENT_MESSAGE),
            output: Vec::new(),
            state: State::ClientHello,
            transcript: Vec::new(),
            hash: Hash::Sha256,
            suite: None,
            group: None,
            first_hello: None,
            sent_change_cipher_spec: false,
            client_handshake: Secret::new(Vec::new()),
            client_secret: Secret::new(Vec::new()),
            server_secret: Secret::new(Vec::new()),
            server_name: None,
            alpn_protocol: None,
            plaintext: Vec::new(),
            taken: 0,
            received_close: false,
            sent_close: false,
            failure: None,
        }
    }

    /// Takes bytes that arrived from the client, in pieces of any size, and handles every record that they make
    /// whole: the handshake's messages, whose answers go to the output, application data, which `read` gives, and
    /// alerts. Bytes after the client's close_notify are ignored.
    ///
    /// On an error, its alert is in the output, and every later call gives the error again.
    pub fn received(&mut self, bytes: &[u8]) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.received_close {
            return Ok(());
        }
        self.layer.receive(bytes);
        match self.process() {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// The bytes to send to the client, in order; `output_sent` says how many have gone.
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Drops the first `count` bytes of the output, which have been sent.
    pub fn output_sent(&mut self, count: usize) {
        let count = count.min(self.output.len());
        self.output.drain(..count);
    }

    /// Takes the whole output.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Whether the handshake is still going: it isn't once it is done or has failed.
    pub fn is_handshaking(&self) -> bool {
        self.state != State::Established && self.failure.is_none()
    }

    /// Copies application data that has arrived into `buffer`, and gives how much; 0 if none is waiting.
    pub fn read(&mut self, buffer: &mut [u8]) -> usize {
        let count = buffer.len().min(self.plaintext.len() - self.taken);
        buffer[..count].copy_from_slice(&self.plaintext[self.taken..self.taken + count]);
        self.taken += count;
        if self.taken == self.plaintext.len() {
            self.plaintext.clear();
            self.taken = 0;
        }
        count
    }

    /// How many bytes of application data have arrived and not been read.
    pub fn buffered(&self) -> usize {
        self.plaintext.len() - self.taken
    }

    /// Whether part of a record has come and the rest hasn't, so that a caller that parks the connection knows that
    /// the client is in the middle of sending.
    pub fn is_mid_record(&self) -> bool {
        self.layer.has_incoming()
    }

    /// Seals `data` as application data into the output, once the handshake is done.
    pub fn write(&mut self, data: &[u8]) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.sent_close {
            return Err(TlsError::Closed);
        }
        if self.state != State::Established {
            return Err(TlsError::Handshaking);
        }
        if data.is_empty() {
            return Ok(());
        }
        match self.layer.seal(APPLICATION_DATA, data, &mut self.output) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// Puts close_notify into the output, once; nothing is written after it.
    pub fn close(&mut self) {
        if self.sent_close || self.failure.is_some() {
            return;
        }
        self.sent_close = true;
        let _ = self.layer.seal(ALERT, &[1, CLOSE_NOTIFY], &mut self.output);
    }

    /// Whether the client has sent close_notify, after which nothing more comes from it.
    pub fn received_close(&self) -> bool {
        self.received_close
    }

    /// The error that ended the connection, if one did.
    pub fn failure(&self) -> Option<&TlsError> {
        self.failure.as_ref()
    }

    /// Sends KeyUpdate (RFC 8446, 4.6.3) and changes the server's key; with `request_peer`, the client is asked to
    /// change its own, which it does by its own KeyUpdate.
    pub fn key_update(&mut self, request_peer: bool) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.sent_close {
            return Err(TlsError::Closed);
        }
        if self.state != State::Established {
            return Err(TlsError::Handshaking);
        }
        match self.send_key_update(request_peer) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// The suite chosen, once the ClientHello has been read.
    pub fn cipher_suite(&self) -> Option<CipherSuite> {
        self.suite
    }

    /// The group of the key exchange, once the ServerHello has gone.
    pub fn key_exchange_group(&self) -> Option<NamedGroup> {
        self.group
    }

    /// The host name that the client asked for by server_name (SNI), if it asked for one.
    pub fn server_name(&self) -> Option<&str> {
        match &self.server_name {
            Some(name) => Some(name.as_str()),
            None => None,
        }
    }

    /// The application protocol chosen by ALPN; `None` if the client offered none or the server is configured with
    /// none.
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        match &self.alpn_protocol {
            Some(protocol) => Some(protocol.as_slice()),
            None => None,
        }
    }

    /// Puts the alert for `error` into the output, if the error has one and nothing has closed the connection,
    /// remembers the error, and gives it back.
    fn fail(&mut self, error: TlsError) -> TlsError {
        if let Some(alert) = error.alert() {
            if !self.sent_close {
                let _ = self.layer.seal(ALERT, &[2, alert], &mut self.output);
                self.sent_close = true;
            }
        }
        self.failure = Some(error.clone());
        error
    }

    /// Handles every whole record that has arrived.
    fn process(&mut self) -> Result<(), TlsError> {
        while !self.received_close {
            let record = match self.layer.next_record()? {
                Some(record) => record,
                None => return Ok(()),
            };
            match record.content_type {
                HANDSHAKE => {
                    self.layer.add_handshake(&record.content)?;
                    while let Some(message) = self.layer.take_handshake()? {
                        self.handshake_message(&message)?;
                    }
                }
                CHANGE_CIPHER_SPEC => {
                    // A client in middlebox compatibility mode sends one after its first ClientHello; RFC 8446 (5)
                    // has it dropped until the client's Finished, and refused before and after.
                    if self.state == State::ClientHello || self.state == State::Established {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a ChangeCipherSpec outside the handshake"));
                    }
                    if record.content.len() != 1 || record.content[0] != 1 {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a malformed ChangeCipherSpec"));
                    }
                }
                ALERT => {
                    if record.content.len() == 2 && record.content[1] == CLOSE_NOTIFY && self.state == State::Established {
                        self.received_close = true;
                        return Ok(());
                    }
                    if record.content.len() == 2 && record.content[1] == USER_CANCELED {
                        continue;
                    }
                    return Err(alert_error(&record.content));
                }
                APPLICATION_DATA => {
                    if self.state != State::Established {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "application data during the handshake"));
                    }
                    self.plaintext.extend_from_slice(&record.content);
                }
                _ => return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a record of an unknown type")),
            }
        }
        Ok(())
    }

    fn handshake_message(&mut self, message: &[u8]) -> Result<(), TlsError> {
        match self.state {
            State::ClientHello => self.first_client_hello(message),
            State::RetriedClientHello => self.second_client_hello(message),
            State::ClientFinished => self.client_finished(message),
            State::Established => self.post_handshake(message),
        }
    }

    /// Chooses from the first ClientHello and answers with the server's flight, or with a HelloRetryRequest if the
    /// client sent no share in a group that the server takes.
    fn first_client_hello(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let hello = parse_client_hello(message)?;
        let suite = self.choose(&hello)?;
        self.server_name = hello.server_name.clone();
        self.alpn_protocol = choose_alpn(&self.config.alpn_protocols, &hello)?;
        self.suite = Some(suite);
        self.hash = suite.hash();
        self.transcript.extend_from_slice(message);
        if hello.early_data {
            // Records under the client's early keys come next; they can't be opened, and are dropped.
            self.layer.skip_unopened(MAX_EARLY_DATA_SKIPPED);
        }
        if let Some((group, share)) = self.share_taken(&hello) {
            return self.answer(&hello, suite, group, &share);
        }
        let group = match self.config.groups.iter().find(|group| hello.groups.iter().flatten().any(|code| *code == group.code())) {
            Some(group) => *group,
            None => return Err(TlsError::protocol(HANDSHAKE_FAILURE, "the client supports no group that this server takes")),
        };
        self.hello_retry_request(&hello, suite, group)?;
        self.group = Some(group);
        self.first_hello = Some(hello);
        self.state = State::RetriedClientHello;
        Ok(())
    }

    /// The checks that RFC 8446 asks of every ClientHello, and the suite chosen.
    fn choose(&self, hello: &ClientHello) -> Result<CipherSuite, TlsError> {
        match &hello.versions {
            Some(versions) if versions.contains(&TLS13) => {}
            _ => return Err(TlsError::protocol(PROTOCOL_VERSION, "the client does not offer TLS 1.3")),
        }
        let suite = match self.config.cipher_suites.iter().find(|suite| hello.suites.contains(&suite.code())) {
            Some(suite) => *suite,
            None => return Err(TlsError::protocol(HANDSHAKE_FAILURE, "the client offers no cipher suite that this server chooses")),
        };
        // Without a PSK, a TLS 1.3 ClientHello has to have these three (RFC 8446, 9.2).
        let schemes = match &hello.schemes {
            Some(schemes) => schemes,
            None => return Err(TlsError::protocol(MISSING_EXTENSION, "the ClientHello has no signature_algorithms")),
        };
        if hello.groups.is_none() || hello.shares.is_none() {
            return Err(TlsError::protocol(MISSING_EXTENSION, "the ClientHello has no supported_groups or no key_share"));
        }
        if !schemes.contains(&ECDSA_SECP256R1_SHA256) {
            return Err(TlsError::protocol(HANDSHAKE_FAILURE, "the client does not take ecdsa_secp256r1_sha256 signatures"));
        }
        Ok(suite)
    }

    /// The first group of the server's that the client sent a share in, and the share.
    fn share_taken(&self, hello: &ClientHello) -> Option<(NamedGroup, Vec<u8>)> {
        let shares = hello.shares.as_ref()?;
        for group in &self.config.groups {
            if let Some((_, share)) = shares.iter().find(|(code, _)| *code == group.code()) {
                return Some((*group, share.clone()));
            }
        }
        None
    }

    /// The second ClientHello, after a HelloRetryRequest: the same as the first but for its key share, which has to
    /// be one, in the group asked for (RFC 8446, 4.1.2).
    fn second_client_hello(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let hello = parse_client_hello(message)?;
        let (first, group, suite) = match (self.first_hello.take(), self.group, self.suite) {
            (Some(first), Some(group), Some(suite)) => (first, group, suite),
            _ => return Err(TlsError::internal("a retry without its first ClientHello")),
        };
        if hello.random != first.random
            || hello.session_id != first.session_id
            || hello.suites != first.suites
            || hello.fixed_extensions != first.fixed_extensions
        {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the second ClientHello differs from the first"));
        }
        if hello.early_data {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the second ClientHello offers early data"));
        }
        let share = match &hello.shares {
            Some(shares) if shares.len() == 1 && shares[0].0 == group.code() => shares[0].1.clone(),
            _ => return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the second ClientHello's share is not the one asked for")),
        };
        // Early data comes before the second ClientHello, if at all.
        self.layer.skip_unopened(0);
        self.transcript.extend_from_slice(message);
        self.answer(&hello, suite, group, &share)
    }

    /// HelloRetryRequest (RFC 8446, 4.1.4), which asks for a share in `group`; the transcript starts again with the
    /// hash of the first ClientHello.
    fn hello_retry_request(&mut self, hello: &ClientHello, suite: CipherSuite, group: NamedGroup) -> Result<(), TlsError> {
        let mut extensions = Vec::new();
        put_extension(&mut extensions, SUPPORTED_VERSIONS, &[0x03, 0x04]);
        let mut selected = Vec::new();
        put_u16(&mut selected, group.code());
        put_extension(&mut extensions, KEY_SHARE, &selected);
        let message = server_hello_message(&RETRY_RANDOM, &hello.session_id, suite, &extensions);
        let mut transcript = handshake_message(MESSAGE_HASH, &self.hash.digest(&self.transcript));
        transcript.extend_from_slice(&message);
        self.transcript = transcript;
        self.layer.seal(HANDSHAKE, &message, &mut self.output)?;
        self.send_change_cipher_spec(hello);
        Ok(())
    }

    /// A ChangeCipherSpec after the server's first handshake message, for a client in middlebox compatibility mode,
    /// which a session id says it is (RFC 8446, D.4).
    fn send_change_cipher_spec(&mut self, hello: &ClientHello) {
        if !hello.session_id.is_empty() && !self.sent_change_cipher_spec {
            self.output.extend_from_slice(&CHANGE_CIPHER_SPEC_RECORD);
            self.sent_change_cipher_spec = true;
        }
    }

    /// The server's key share and the shared secret with the client's share in `group`.
    fn key_exchange(&mut self, group: NamedGroup, share: &[u8]) -> Result<(Vec<u8>, Secret), TlsError> {
        match group {
            NamedGroup::X25519 => {
                if share.len() != 32 {
                    return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the client's X25519 share is not 32 bytes"));
                }
                let mut peer = [0u8; 32];
                peer.copy_from_slice(share);
                let mut shared = kera_ecc::x25519_shared_secret(&self.secrets.x25519_secret, &peer).map_err(bad_share)?;
                let secret = Secret::new(shared.to_vec());
                kera_wipe::wipe(&mut shared);
                Ok((kera_ecc::x25519_public_key(&self.secrets.x25519_secret).to_vec(), secret))
            }
            NamedGroup::Secp256r1 => {
                let peer = kera_ecc::P256PublicKey::from_sec1(share).map_err(bad_share)?;
                // A random 256-bit number is at least P-256's order with a chance of about 2^-32, and is drawn again.
                let mut public = None;
                for _ in 0..8 {
                    if let Ok(point) = kera_ecc::p256_public_key(&self.secrets.p256_secret) {
                        public = Some(point);
                        break;
                    }
                    random_bytes(&mut self.secrets.p256_secret)?;
                }
                let public = match public {
                    Some(public) => public,
                    None => return Err(TlsError::internal("the kernel's random numbers gave no P-256 scalar")),
                };
                let mut shared = kera_ecc::p256_shared_secret(&self.secrets.p256_secret, &peer).map_err(bad_share)?;
                let secret = Secret::new(shared.to_vec());
                kera_wipe::wipe(&mut shared);
                Ok((public.to_vec(), secret))
            }
        }
    }

    /// ServerHello, then under the handshake keys EncryptedExtensions, Certificate, CertificateVerify and Finished,
    /// after which the server writes under its application key and waits for the client's Finished.
    fn answer(&mut self, hello: &ClientHello, suite: CipherSuite, group: NamedGroup, share: &[u8]) -> Result<(), TlsError> {
        let (public, shared) = self.key_exchange(group, share)?;
        self.group = Some(group);
        let mut extensions = Vec::new();
        let mut entry = Vec::new();
        put_u16(&mut entry, group.code());
        put_vec16(&mut entry, &public);
        put_extension(&mut extensions, KEY_SHARE, &entry);
        put_extension(&mut extensions, SUPPORTED_VERSIONS, &[0x03, 0x04]);
        let server_hello = server_hello_message(&self.secrets.random, &hello.session_id, suite, &extensions);
        self.transcript.extend_from_slice(&server_hello);
        self.layer.seal(HANDSHAKE, &server_hello, &mut self.output)?;
        self.send_change_cipher_spec(hello);

        let schedule = Schedule::handshake(self.hash, shared.bytes(), &self.transcript_hash())?;
        if self.layer.has_partial_handshake() {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
        }
        self.layer.write = Some(Protection::new(suite, schedule.server_handshake.bytes())?);
        self.layer.read = Some(Protection::new(suite, schedule.client_handshake.bytes())?);

        let mut flight = self.encrypted_extensions();
        flight.extend_from_slice(&self.certificate());
        flight.extend_from_slice(&self.certificate_verify());
        let verify_data = finished_data(self.hash, schedule.server_handshake.bytes(), &self.transcript_hash())?;
        let finished = handshake_message(FINISHED, &verify_data);
        self.transcript.extend_from_slice(&finished);
        flight.extend_from_slice(&finished);
        self.layer.seal(HANDSHAKE, &flight, &mut self.output)?;

        let master = schedule.master()?;
        let hello_to_server_finished = self.transcript_hash();
        self.client_secret = Secret::new(derive_secret(self.hash, master.bytes(), b"c ap traffic", &hello_to_server_finished)?);
        self.server_secret = Secret::new(derive_secret(self.hash, master.bytes(), b"s ap traffic", &hello_to_server_finished)?);
        self.layer.write = Some(Protection::new(suite, self.server_secret.bytes())?);
        self.client_handshake = schedule.client_handshake;
        self.state = State::ClientFinished;
        Ok(())
    }

    /// EncryptedExtensions, with ALPN's answer if a protocol was chosen.
    fn encrypted_extensions(&mut self) -> Vec<u8> {
        let mut extensions = Vec::new();
        if let Some(protocol) = &self.alpn_protocol {
            let mut names = Vec::new();
            put_vec8(&mut names, protocol);
            let mut list = Vec::new();
            put_vec16(&mut list, &names);
            put_extension(&mut extensions, ALPN, &list);
        }
        let mut body = Vec::new();
        put_vec16(&mut body, &extensions);
        let message = handshake_message(ENCRYPTED_EXTENSIONS, &body);
        self.transcript.extend_from_slice(&message);
        message
    }

    /// Certificate (RFC 8446, 4.4.2): no request context, and the chain, each certificate with no extensions. The
    /// configuration checked that the list fits its three-byte length.
    fn certificate(&mut self) -> Vec<u8> {
        let mut list = Vec::new();
        for certificate in &self.config.chain {
            put_u24(&mut list, certificate.as_ref().len());
            list.extend_from_slice(certificate.as_ref());
            put_u16(&mut list, 0);
        }
        let mut body = Vec::with_capacity(list.len() + 4);
        put_vec8(&mut body, &[]);
        put_u24(&mut body, list.len());
        body.extend_from_slice(&list);
        let message = handshake_message(CERTIFICATE, &body);
        self.transcript.extend_from_slice(&message);
        message
    }

    /// CertificateVerify (RFC 8446, 4.4.3): ecdsa_secp256r1_sha256 over 64 spaces, the server's context string, a
    /// zero byte and the transcript hash, signed with the configuration's key.
    fn certificate_verify(&mut self) -> Vec<u8> {
        let mut content = vec![0x20u8; 64];
        content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
        content.push(0);
        content.extend_from_slice(&self.transcript_hash());
        let signature = self.config.key.sign_sha256(&content).to_der();
        let mut body = Vec::with_capacity(signature.len() + 4);
        put_u16(&mut body, ECDSA_SECP256R1_SHA256);
        put_vec16(&mut body, &signature);
        let message = handshake_message(CERTIFICATE_VERIFY, &body);
        self.transcript.extend_from_slice(&message);
        message
    }

    /// The client's Finished, compared in constant time, after which its records are under its application key.
    fn client_finished(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let suite = match self.suite {
            Some(suite) => suite,
            None => return Err(TlsError::internal("a Finished before a suite was chosen")),
        };
        let verify_data = body_of(message, FINISHED, "the client sent something other than its Finished")?;
        let expected = finished_data(self.hash, self.client_handshake.bytes(), &self.transcript_hash())?;
        if !kera_aead::equal_in_constant_time(verify_data, &expected) {
            return Err(TlsError::protocol(DECRYPT_ERROR, "the client's Finished is wrong"));
        }
        if self.layer.has_partial_handshake() {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
        }
        self.layer.read = Some(Protection::new(suite, self.client_secret.bytes())?);
        self.client_handshake = Secret::new(Vec::new());
        self.transcript = Vec::new();
        self.state = State::Established;
        Ok(())
    }

    /// KeyUpdate changes the client's key, and the server's too if the client asks (RFC 8446, 4.6.3). A client sends
    /// no other message after its Finished here, since the server asks for no certificate.
    fn post_handshake(&mut self, message: &[u8]) -> Result<(), TlsError> {
        if message.first() != Some(&KEY_UPDATE) {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message after the handshake"));
        }
        let mut reader = Reader::new(&message[4..]);
        let request = reader.u8()?;
        reader.finish()?;
        if request > 1 {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "a KeyUpdate request that is neither 0 nor 1"));
        }
        if self.layer.has_partial_handshake() {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
        }
        let suite = match self.suite {
            Some(suite) => suite,
            None => return Err(TlsError::internal("a KeyUpdate before a suite was chosen")),
        };
        self.client_secret = next_traffic_secret(self.hash, self.client_secret.bytes())?;
        self.layer.read = Some(Protection::new(suite, self.client_secret.bytes())?);
        if request == 1 && !self.sent_close {
            self.send_key_update(false)?;
        }
        Ok(())
    }

    /// KeyUpdate under the server's key, then the next key.
    fn send_key_update(&mut self, request_peer: bool) -> Result<(), TlsError> {
        let suite = match self.suite {
            Some(suite) => suite,
            None => return Err(TlsError::internal("a KeyUpdate before a suite was chosen")),
        };
        self.layer.seal(HANDSHAKE, &handshake_message(KEY_UPDATE, &[request_peer as u8]), &mut self.output)?;
        self.server_secret = next_traffic_secret(self.hash, self.server_secret.bytes())?;
        self.layer.write = Some(Protection::new(suite, self.server_secret.bytes())?);
        Ok(())
    }

    fn transcript_hash(&self) -> Vec<u8> {
        self.hash.digest(&self.transcript)
    }
}

/// ServerHello, or HelloRetryRequest with its special random: TLS 1.2 as legacy_version, the client's session id
/// echoed, the suite, null compression and `extensions`.
fn server_hello_message(random: &[u8; 32], session_id: &[u8], suite: CipherSuite, extensions: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(128 + extensions.len());
    put_u16(&mut body, 0x0303);
    body.extend_from_slice(random);
    put_vec8(&mut body, session_id);
    put_u16(&mut body, suite.code());
    body.push(0);
    put_vec16(&mut body, extensions);
    handshake_message(SERVER_HELLO, &body)
}

/// The first of the server's protocols that the client offers by ALPN (RFC 7301, 3.2); `None` if the client offers
/// none or the server has none, and no_application_protocol if both have some and none is shared.
fn choose_alpn(protocols: &[Vec<u8>], hello: &ClientHello) -> Result<Option<Vec<u8>>, TlsError> {
    let offered = match &hello.alpn {
        Some(offered) => offered,
        None => return Ok(None),
    };
    if protocols.is_empty() {
        return Ok(None);
    }
    match protocols.iter().find(|protocol| offered.contains(protocol)) {
        Some(protocol) => Ok(Some(protocol.clone())),
        None => Err(TlsError::protocol(NO_APPLICATION_PROTOCOL, "the client offers no application protocol that this server speaks")),
    }
}
