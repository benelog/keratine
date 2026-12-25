//! The client's side of the full handshake (RFC 8446, 2 and 4), with HelloRetryRequest, one message at a time.
//!
//! `Client` does no IO and waits for nothing: `ClientConnection` in `client.rs` gives it each whole message as it
//! comes, and what it answers goes into the connection's output.

use std::fs::File;
use std::io::Read;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use pki_types::{CertificateDer, ServerName, UnixTime};
use webpki::{EndEntityCert, ExtendedKeyUsage, PathBuilder};

use crate::cipher::{CipherSuite, Protection};
use crate::codec::{handshake_message, put_extension, put_u16, put_u24, put_vec16, put_vec8, Reader};
use crate::error::*;
use crate::record::{RecordLayer, CHANGE_CIPHER_SPEC_RECORD, HANDSHAKE};
use crate::schedule::{derive_secret, finished_data, Hash, Schedule, Secret};
use crate::config::Algorithms;
use crate::{HandshakeTimes, TlsConfig};

pub(crate) const CLIENT_HELLO: u8 = 1;
pub(crate) const SERVER_HELLO: u8 = 2;
pub(crate) const NEW_SESSION_TICKET: u8 = 4;
pub(crate) const ENCRYPTED_EXTENSIONS: u8 = 8;
pub(crate) const CERTIFICATE: u8 = 11;
pub(crate) const CERTIFICATE_REQUEST: u8 = 13;
pub(crate) const CERTIFICATE_VERIFY: u8 = 15;
pub(crate) const FINISHED: u8 = 20;
pub(crate) const KEY_UPDATE: u8 = 24;
pub(crate) const MESSAGE_HASH: u8 = 254;

pub(crate) const SERVER_NAME: u16 = 0;
pub(crate) const SUPPORTED_GROUPS: u16 = 10;
pub(crate) const SIGNATURE_ALGORITHMS: u16 = 13;
pub(crate) const ALPN: u16 = 16;
pub(crate) const SUPPORTED_VERSIONS: u16 = 43;
pub(crate) const COOKIE: u16 = 44;
pub(crate) const KEY_SHARE: u16 = 51;

pub(crate) const X25519: u16 = 0x001d;
pub(crate) const SECP256R1: u16 = 0x0017;
pub(crate) const TLS13: u16 = 0x0304;

pub(crate) const ECDSA_SECP256R1_SHA256: u16 = 0x0403;
pub(crate) const ECDSA_SECP384R1_SHA384: u16 = 0x0503;
pub(crate) const RSA_PSS_RSAE_SHA256: u16 = 0x0804;
pub(crate) const RSA_PSS_RSAE_SHA384: u16 = 0x0805;
const RSA_PKCS1_SHA256: u16 = 0x0401;
const RSA_PKCS1_SHA384: u16 = 0x0501;

/// The most certificates that a server may present, its own included; webpki bounds its path search on its own.
const MAX_PRESENTED: usize = 16;

/// The schemes offered in signature_algorithms. PKCS #1 v1.5 is only for signatures in certificates: RFC 8446 (4.2.3)
/// lets a client list it for them, and a CertificateVerify by it is refused.
const OFFERED_SCHEMES: [u16; 6] = [
    ECDSA_SECP256R1_SHA256,
    ECDSA_SECP384R1_SHA384,
    RSA_PSS_RSAE_SHA256,
    RSA_PSS_RSAE_SHA384,
    RSA_PKCS1_SHA256,
    RSA_PKCS1_SHA384,
];

/// ServerHello.random of a HelloRetryRequest: SHA-256 of "HelloRetryRequest" (RFC 8446, 4.1.3).
pub(crate) const RETRY_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11, 0x16,
    0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// The client's random values. Tests give fixed ones; `generate` reads them from the kernel.
#[cfg_attr(test, derive(Clone))]
pub(crate) struct ClientSecrets {
    pub(crate) random: [u8; 32],
    /// legacy_session_id: 32 random bytes for middlebox compatibility mode, or empty for none.
    pub(crate) session_id: Vec<u8>,
    /// The X25519 scalar of the first ClientHello's key share.
    pub(crate) key_share_secret: [u8; 32],
    /// The P-256 scalar, in [1, n - 1], for a HelloRetryRequest that asks for secp256r1.
    pub(crate) p256_secret: [u8; 32],
    /// ClientHellos to send as they are in place of those built here, the first and the one after a retry, for
    /// RFC 8448's traces. They have to offer these key shares and session id, and suites from the configuration.
    pub(crate) hellos: Vec<Vec<u8>>,
}

pub(crate) fn random_bytes(out: &mut [u8]) -> Result<(), TlsError> {
    let mut source = File::open("/dev/urandom").map_err(|_| TlsError::internal("cannot open /dev/urandom"))?;
    source.read_exact(out).map_err(|_| TlsError::internal("cannot read /dev/urandom"))
}

/// The scalars are wiped when the handshake is over.
impl Drop for ClientSecrets {
    fn drop(&mut self) {
        kera_wipe::wipe(&mut self.key_share_secret);
        kera_wipe::wipe(&mut self.p256_secret);
    }
}

impl ClientSecrets {
    /// The scalars are read straight into the struct, so that its `Drop` wipes them on every way out, a failed read
    /// of the kernel's random numbers included, and the struct is on the heap before they are, so that no move of
    /// what holds it leaves a copy of them behind.
    pub(crate) fn generate() -> Result<Box<ClientSecrets>, TlsError> {
        let mut secrets = Box::new(ClientSecrets {
            random: [0u8; 32],
            session_id: vec![0u8; 32],
            key_share_secret: [0u8; 32],
            p256_secret: [0u8; 32],
            hellos: Vec::new(),
        });
        random_bytes(&mut secrets.random)?;
        random_bytes(&mut secrets.session_id)?;
        random_bytes(&mut secrets.key_share_secret)?;
        // A random 256-bit number is at least P-256's order with a chance of about 2^-32, and then drawn again. The
        // range is checked by comparison alone: the public key is computed only if a HelloRetryRequest asks for it.
        for _ in 0..8 {
            random_bytes(&mut secrets.p256_secret)?;
            if kera_ecc::p256_secret_is_valid(&secrets.p256_secret) {
                return Ok(secrets);
            }
        }
        Err(TlsError::internal("the kernel's random numbers gave no P-256 scalar"))
    }
}

/// What a finished handshake leaves for the connection.
pub(crate) struct Established {
    pub(crate) suite: CipherSuite,
    pub(crate) client_secret: Secret,
    pub(crate) server_secret: Secret,
    pub(crate) certificates: Vec<CertificateDer<'static>>,
    /// The application protocol that the server chose by ALPN, one of those offered.
    pub(crate) alpn_protocol: Option<Vec<u8>>,
    pub(crate) times: HandshakeTimes,
}

/// ServerHello or HelloRetryRequest, read.
struct ServerHello {
    is_retry: bool,
    session_id: Vec<u8>,
    suite: CipherSuite,
    /// The group of key_share, and in a ServerHello the server's share.
    group: Option<u16>,
    share: Vec<u8>,
    cookie: Option<Vec<u8>>,
}

/// The message that the client waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Awaited {
    /// ServerHello or HelloRetryRequest.
    ServerHello,
    /// ServerHello, after a HelloRetryRequest, which may come once.
    RetriedServerHello,
    EncryptedExtensions,
    /// CertificateRequest, or Certificate from a server that asks for none.
    CertificateOrRequest,
    Certificate,
    CertificateVerify,
    Finished,
}

/// What the ServerHello settled: the suite, and the handshake's secrets.
struct Keys {
    suite: CipherSuite,
    schedule: Schedule,
}

/// A handshake that isn't over. Dropping it, at its end or in the middle, wipes the scalars and the schedule's
/// secrets.
pub(crate) struct Client {
    config: TlsConfig,
    secrets: Box<ClientSecrets>,
    awaited: Awaited,
    /// The group of the key share offered, and the client's public share.
    group: u16,
    public_key: Vec<u8>,
    hellos_sent: usize,
    /// The suite of the HelloRetryRequest, once one has come, which the ServerHello has to repeat.
    retried: Option<CipherSuite>,
    /// Every handshake message so far, which the transcript hash covers. A handshake is a few kilobytes, so it is
    /// kept whole and hashed when a hash is needed.
    transcript: Vec<u8>,
    hash: Hash,
    sent_change_cipher_spec: bool,
    keys: Option<Keys>,
    alpn_protocol: Option<Vec<u8>>,
    /// The context of a CertificateRequest, if the server sent one.
    certificate_request: Option<Vec<u8>>,
    /// The server's certificates, whose chain has been checked.
    certificates: Vec<CertificateDer<'static>>,
    times: HandshakeTimes,
}

/// The error for an alert record that the peer sent.
pub(crate) fn alert_error(content: &[u8]) -> TlsError {
    if content.len() != 2 {
        return TlsError::decode("a malformed alert");
    }
    TlsError::AlertReceived(content[1])
}

fn bad_share(_error: kera_ecc::EccError) -> TlsError {
    TlsError::protocol(ILLEGAL_PARAMETER, "the server's key share is not a valid point")
}

/// A message's type and body, with the four-byte header checked.
pub(crate) fn body_of<'m>(message: &'m [u8], expected: u8, name: &'static str) -> Result<&'m [u8], TlsError> {
    if message.len() < 4 || message[0] != expected {
        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, name));
    }
    Ok(&message[4..])
}

fn parse_server_hello(message: &[u8]) -> Result<ServerHello, TlsError> {
    let mut reader = Reader::new(body_of(message, SERVER_HELLO, "the server's first message is not ServerHello")?);
    if reader.u16()? != 0x0303 {
        return Err(TlsError::protocol(PROTOCOL_VERSION, "the server's legacy_version is not TLS 1.2's"));
    }
    let is_retry = reader.take(32)? == &RETRY_RANDOM[..];
    let session_id = reader.vec8()?.to_vec();
    let suite = match CipherSuite::from_code(reader.u16()?) {
        Some(suite) => suite,
        None => return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server chose a cipher suite that wasn't offered")),
    };
    if reader.u8()? != 0 {
        return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server chose compression"));
    }
    let mut extensions = Reader::new(reader.vec16()?);
    reader.finish()?;
    let mut hello = ServerHello { is_retry, session_id, suite, group: None, share: Vec::new(), cookie: None };
    let mut seen: Vec<u16> = Vec::new();
    let mut version = None;
    while !extensions.is_empty() {
        let extension_type = extensions.u16()?;
        let mut data = Reader::new(extensions.vec16()?);
        if seen.contains(&extension_type) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server sent an extension twice"));
        }
        seen.push(extension_type);
        match extension_type {
            SUPPORTED_VERSIONS => version = Some(data.u16()?),
            KEY_SHARE => {
                hello.group = Some(data.u16()?);
                if !is_retry {
                    hello.share = data.vec16()?.to_vec();
                }
            }
            COOKIE if is_retry => {
                let cookie = data.vec16()?;
                if cookie.is_empty() {
                    return Err(TlsError::decode("an empty cookie"));
                }
                hello.cookie = Some(cookie.to_vec());
            }
            _ => return Err(TlsError::protocol(UNSUPPORTED_EXTENSION, "the server sent an extension that wasn't offered")),
        }
        data.finish()?;
    }
    if version != Some(TLS13) {
        return Err(TlsError::protocol(PROTOCOL_VERSION, "the server does not speak TLS 1.3"));
    }
    Ok(hello)
}

impl Client {
    /// Begins a handshake, and puts its ClientHello into `output`. A configuration that can't be offered is an error,
    /// with nothing in `output`.
    pub(crate) fn begin(config: &TlsConfig, secrets: Box<ClientSecrets>, layer: &mut RecordLayer, output: &mut Vec<u8>) -> Result<Client, TlsError> {
        if config.cipher_suites.is_empty() {
            return Err(TlsError::internal("no cipher suite is configured"));
        }
        let names: usize = config.alpn_protocols.iter().map(|protocol| protocol.len() + 1).sum();
        if config.alpn_protocols.iter().any(|protocol| protocol.is_empty() || protocol.len() > 255) || names > 0xff00 {
            return Err(TlsError::internal("an ALPN protocol name is empty or longer than 255 bytes, or there are too many"));
        }
        let started = Instant::now();
        let public_key = kera_ecc::x25519_public_key(&secrets.key_share_secret).to_vec();
        let mut client = Client {
            config: config.clone(),
            secrets,
            awaited: Awaited::ServerHello,
            group: X25519,
            public_key,
            hellos_sent: 0,
            retried: None,
            transcript: Vec::new(),
            hash: Hash::Sha256,
            sent_change_cipher_spec: false,
            keys: None,
            alpn_protocol: None,
            certificate_request: None,
            certificates: Vec::new(),
            times: HandshakeTimes::default(),
        };
        client.times.key_exchange = started.elapsed();
        let hello = client.client_hello(None)?;
        client.transcript.extend_from_slice(&hello);
        layer.seal(HANDSHAKE, &hello, output)?;
        Ok(client)
    }

    /// Takes the server's next handshake message, whole and with its header. What the client answers goes into
    /// `output`, and the keys into `layer` as they change. The last message, the server's Finished, gives what the
    /// handshake established; after an error the handshake is over, and the caller drops it.
    pub(crate) fn message(&mut self, message: &[u8], layer: &mut RecordLayer, output: &mut Vec<u8>) -> Result<Option<Established>, TlsError> {
        match self.awaited {
            Awaited::ServerHello | Awaited::RetriedServerHello => self.read_server_hello(message, layer, output)?,
            Awaited::EncryptedExtensions => self.read_server_parameters(message)?,
            Awaited::CertificateOrRequest if message.first() == Some(&CERTIFICATE_REQUEST) => self.read_certificate_request(message)?,
            Awaited::CertificateOrRequest | Awaited::Certificate => self.read_certificate(message)?,
            Awaited::CertificateVerify => self.read_certificate_verify(message)?,
            Awaited::Finished => {
                self.read_server_finished(message, layer)?;
                return Ok(Some(self.send_client_finished(layer, output)?));
            }
        }
        Ok(None)
    }

    /// ServerHello, which settles the suite and the keys, or a HelloRetryRequest, which is answered.
    fn read_server_hello(&mut self, message: &[u8], layer: &mut RecordLayer, output: &mut Vec<u8>) -> Result<(), TlsError> {
        let hello = parse_server_hello(message)?;
        if let Some(suite) = self.retried {
            if hello.is_retry {
                return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a second HelloRetryRequest"));
            }
            if hello.suite != suite {
                return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the ServerHello's suite differs from the HelloRetryRequest's"));
            }
        }
        self.check_server_hello(&hello)?;
        if hello.is_retry {
            return self.retry(message, &hello, layer, output);
        }
        self.hash = hello.suite.hash();
        self.transcript.extend_from_slice(message);
        self.key_exchange(&hello, layer)?;
        self.awaited = Awaited::EncryptedExtensions;
        Ok(())
    }

    /// ClientHello, with the cookie of a HelloRetryRequest if there was one.
    fn client_hello(&mut self, cookie: Option<&[u8]>) -> Result<Vec<u8>, TlsError> {
        self.hellos_sent += 1;
        if !self.secrets.hellos.is_empty() {
            return match self.secrets.hellos.get(self.hellos_sent - 1) {
                Some(hello) => Ok(hello.clone()),
                None => Err(TlsError::internal("no fixed ClientHello for this retry")),
            };
        }
        let mut body = Vec::with_capacity(512);
        put_u16(&mut body, 0x0303);
        body.extend_from_slice(&self.secrets.random);
        put_vec8(&mut body, &self.secrets.session_id);
        let mut suites = Vec::new();
        for suite in &self.config.cipher_suites {
            put_u16(&mut suites, suite.code());
        }
        put_vec16(&mut body, &suites);
        put_vec8(&mut body, &[0]);

        let mut extensions = Vec::with_capacity(256);
        let name = self.config.server_name.trim_end_matches('.');
        if name.parse::<IpAddr>().is_err() && !name.is_empty() && name.len() < 256 {
            // server_name: a list of one host_name (RFC 6066, 3). An IP address is never sent.
            let mut entry = vec![0u8];
            put_vec16(&mut entry, name.as_bytes());
            let mut list = Vec::new();
            put_vec16(&mut list, &entry);
            put_extension(&mut extensions, SERVER_NAME, &list);
        }
        let mut groups = Vec::new();
        put_vec16(&mut groups, &[0x00, 0x1d, 0x00, 0x17]);
        put_extension(&mut extensions, SUPPORTED_GROUPS, &groups);
        let mut schemes = Vec::new();
        for scheme in OFFERED_SCHEMES {
            put_u16(&mut schemes, scheme);
        }
        let mut algorithms = Vec::new();
        put_vec16(&mut algorithms, &schemes);
        put_extension(&mut extensions, SIGNATURE_ALGORITHMS, &algorithms);
        put_extension(&mut extensions, SUPPORTED_VERSIONS, &[2, 0x03, 0x04]);
        if !self.config.alpn_protocols.is_empty() {
            // A ProtocolNameList of one-byte-length names (RFC 7301, 3.1); `begin` checked their lengths.
            let mut names = Vec::new();
            for protocol in &self.config.alpn_protocols {
                put_vec8(&mut names, protocol);
            }
            let mut list = Vec::new();
            put_vec16(&mut list, &names);
            put_extension(&mut extensions, ALPN, &list);
        }
        let mut share = Vec::new();
        put_u16(&mut share, self.group);
        put_vec16(&mut share, &self.public_key);
        let mut shares = Vec::new();
        put_vec16(&mut shares, &share);
        put_extension(&mut extensions, KEY_SHARE, &shares);
        if let Some(cookie) = cookie {
            let mut data = Vec::new();
            put_vec16(&mut data, cookie);
            put_extension(&mut extensions, COOKIE, &data);
        }
        put_vec16(&mut body, &extensions);
        Ok(handshake_message(CLIENT_HELLO, &body))
    }

    fn check_server_hello(&self, hello: &ServerHello) -> Result<(), TlsError> {
        if hello.session_id != self.secrets.session_id {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server did not echo the session id"));
        }
        if !self.config.cipher_suites.contains(&hello.suite) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server chose a cipher suite that wasn't offered"));
        }
        if !hello.is_retry && hello.group != Some(self.group) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server's key share is not in the group offered"));
        }
        Ok(())
    }

    /// Answers a HelloRetryRequest with a second ClientHello.
    ///
    /// This client offers X25519, with a share, and secp256r1, without one, so a retry may ask for secp256r1's
    /// share, for a cookie, or for both (RFC 8446, 4.1.4).
    fn retry(&mut self, message: &[u8], retry: &ServerHello, layer: &mut RecordLayer, output: &mut Vec<u8>) -> Result<(), TlsError> {
        match retry.group {
            Some(SECP256R1) if self.group == X25519 => {
                self.group = SECP256R1;
                let started = Instant::now();
                let public_key = kera_ecc::p256_public_key(&self.secrets.p256_secret)
                    .map_err(|_| TlsError::internal("the P-256 scalar is out of range"))?;
                self.public_key = public_key.to_vec();
                self.times.key_exchange += started.elapsed();
            }
            Some(_) => return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the HelloRetryRequest asks for a group that wasn't offered, or that has a share")),
            None if retry.cookie.is_none() => {
                return Err(TlsError::protocol(ILLEGAL_PARAMETER, "a HelloRetryRequest that changes nothing"))
            }
            None => {}
        }
        // The transcript starts again with the hash of the first ClientHello (RFC 8446, 4.4.1).
        let hash = retry.suite.hash();
        let mut transcript = handshake_message(MESSAGE_HASH, &hash.digest(&self.transcript));
        transcript.extend_from_slice(message);
        self.transcript = transcript;
        self.send_change_cipher_spec(output);
        let cookie = match &retry.cookie {
            Some(cookie) => Some(cookie.as_slice()),
            None => None,
        };
        let second_hello = self.client_hello(cookie)?;
        self.transcript.extend_from_slice(&second_hello);
        layer.seal(HANDSHAKE, &second_hello, output)?;
        self.retried = Some(retry.suite);
        self.awaited = Awaited::RetriedServerHello;
        Ok(())
    }

    fn send_change_cipher_spec(&mut self, output: &mut Vec<u8>) {
        if !self.secrets.session_id.is_empty() && !self.sent_change_cipher_spec {
            output.extend_from_slice(&CHANGE_CIPHER_SPEC_RECORD);
            self.sent_change_cipher_spec = true;
        }
    }

    fn keys(&self) -> Result<&Keys, TlsError> {
        match &self.keys {
            Some(keys) => Ok(keys),
            None => Err(TlsError::internal("a message under the handshake's keys before there are any")),
        }
    }

    fn transcript_hash(&self) -> Vec<u8> {
        self.hash.digest(&self.transcript)
    }

    /// The shared secret with the server's share.
    fn shared_secret(&self, share: &[u8]) -> Result<Secret, TlsError> {
        if self.group == SECP256R1 {
            let peer = kera_ecc::P256PublicKey::from_sec1(share).map_err(bad_share)?;
            let mut shared = kera_ecc::p256_shared_secret(&self.secrets.p256_secret, &peer).map_err(bad_share)?;
            let secret = Secret::new(shared.to_vec());
            kera_wipe::wipe(&mut shared);
            return Ok(secret);
        }
        if share.len() != 32 {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server's X25519 share is not 32 bytes"));
        }
        let mut peer = [0u8; 32];
        peer.copy_from_slice(share);
        let mut shared = kera_ecc::x25519_shared_secret(&self.secrets.key_share_secret, &peer).map_err(bad_share)?;
        let secret = Secret::new(shared.to_vec());
        kera_wipe::wipe(&mut shared);
        Ok(secret)
    }

    /// (EC)DHE with the server's share, the handshake secrets, and protection of what the server sends next.
    fn key_exchange(&mut self, hello: &ServerHello, layer: &mut RecordLayer) -> Result<(), TlsError> {
        let started = Instant::now();
        let shared = self.shared_secret(&hello.share)?;
        let exchanged = Instant::now();
        self.times.key_exchange += exchanged - started;
        let schedule = Schedule::handshake(self.hash, shared.bytes(), &self.transcript_hash())?;
        if layer.has_partial_handshake() {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
        }
        layer.read = Some(Protection::new(hello.suite, schedule.server_handshake.bytes())?);
        // From here the client's records, an alert or its Finished, are under its handshake key; ChangeCipherSpec
        // alone goes unprotected.
        layer.write = Some(Protection::new(hello.suite, schedule.client_handshake.bytes())?);
        self.keys = Some(Keys { suite: hello.suite, schedule });
        self.times.key_schedule += exchanged.elapsed();
        Ok(())
    }

    /// EncryptedExtensions, from which ALPN's answer is read, as `read_encrypted_extensions` says.
    fn read_server_parameters(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let body = body_of(message, ENCRYPTED_EXTENSIONS, "EncryptedExtensions is missing")?;
        self.alpn_protocol = read_encrypted_extensions(body, &self.config.alpn_protocols)?;
        self.transcript.extend_from_slice(message);
        self.awaited = Awaited::CertificateOrRequest;
        Ok(())
    }

    /// CertificateRequest, whose context goes back with the client's empty Certificate.
    fn read_certificate_request(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let mut reader = Reader::new(body_of(message, CERTIFICATE_REQUEST, "CertificateRequest is malformed")?);
        let context = reader.vec8()?.to_vec();
        reader.vec16()?;
        reader.finish()?;
        self.certificate_request = Some(context);
        self.transcript.extend_from_slice(message);
        self.awaited = Awaited::Certificate;
        Ok(())
    }

    /// Certificate, whose chain webpki checks against the configuration.
    fn read_certificate(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let started = Instant::now();
        let mut reader = Reader::new(body_of(message, CERTIFICATE, "the server sent no Certificate")?);
        if !reader.vec8()?.is_empty() {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server's Certificate has a request context"));
        }
        let mut list = Reader::new(reader.vec24()?);
        reader.finish()?;
        let mut certificates: Vec<CertificateDer<'static>> = Vec::new();
        while !list.is_empty() {
            if certificates.len() >= MAX_PRESENTED {
                return Err(TlsError::protocol(BAD_CERTIFICATE, "the server presented more certificates than this client checks"));
            }
            let der = list.vec24()?;
            list.vec16()?;
            certificates.push(CertificateDer::from(der.to_vec()));
        }
        let (first, intermediates) = match certificates.split_first() {
            Some(split) => split,
            None => return Err(TlsError::protocol(DECODE_ERROR, "the server's Certificate is empty")),
        };
        let leaf = EndEntityCert::try_from(first).map_err(TlsError::Certificate)?;
        if self.config.verifies_chain {
            verify_chain(&leaf, intermediates, &self.config)?;
        }
        self.certificates = certificates;
        self.transcript.extend_from_slice(message);
        self.awaited = Awaited::CertificateVerify;
        self.times.certificate_chain += started.elapsed();
        Ok(())
    }

    /// CertificateVerify: the signature over the transcript, by the key of the server's own certificate.
    fn read_certificate_verify(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let started = Instant::now();
        let mut reader = Reader::new(body_of(message, CERTIFICATE_VERIFY, "the server sent no CertificateVerify")?);
        let scheme = reader.u16()?;
        let signature = reader.vec16()?;
        reader.finish()?;
        let leaf = match self.certificates.first() {
            Some(first) => EndEntityCert::try_from(first).map_err(TlsError::Certificate)?,
            None => return Err(TlsError::internal("a CertificateVerify before a Certificate")),
        };
        verify_certificate_verify(&leaf, &self.config.algorithms, scheme, signature, &self.transcript_hash())?;
        self.transcript.extend_from_slice(message);
        self.awaited = Awaited::Finished;
        self.times.certificate_verify += started.elapsed();
        Ok(())
    }

    /// The server's Finished, compared in constant time, after which the server's next records are under its
    /// application traffic key.
    fn read_server_finished(&mut self, message: &[u8], layer: &RecordLayer) -> Result<(), TlsError> {
        let verify_data = body_of(message, FINISHED, "the server sent no Finished")?;
        let started = Instant::now();
        let expected = finished_data(self.hash, self.keys()?.schedule.server_handshake.bytes(), &self.transcript_hash())?;
        self.times.key_schedule += started.elapsed();
        if !kera_aead::equal_in_constant_time(verify_data, &expected) {
            return Err(TlsError::protocol(DECRYPT_ERROR, "the server's Finished is wrong"));
        }
        self.transcript.extend_from_slice(message);
        if layer.has_partial_handshake() {
            return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
        }
        Ok(())
    }

    /// The application secrets, then the client's flight: ChangeCipherSpec in compatibility mode, an empty
    /// Certificate if the server asked for one, and Finished.
    fn send_client_finished(&mut self, layer: &mut RecordLayer, output: &mut Vec<u8>) -> Result<Established, TlsError> {
        let started = Instant::now();
        let keys = self.keys()?;
        let suite = keys.suite;
        let master = keys.schedule.master()?;
        let hello_to_server_finished = self.transcript_hash();
        let client_secret = Secret::new(derive_secret(self.hash, master.bytes(), b"c ap traffic", &hello_to_server_finished)?);
        let server_secret = Secret::new(derive_secret(self.hash, master.bytes(), b"s ap traffic", &hello_to_server_finished)?);
        layer.read = Some(Protection::new(suite, server_secret.bytes())?);
        self.times.key_schedule += started.elapsed();

        self.send_change_cipher_spec(output);
        let mut flight = Vec::new();
        if let Some(context) = self.certificate_request.take() {
            // No client certificate: an empty list (RFC 8446, 4.4.2).
            let mut body = Vec::new();
            put_vec8(&mut body, &context);
            put_u24(&mut body, 0);
            let message = handshake_message(CERTIFICATE, &body);
            self.transcript.extend_from_slice(&message);
            flight.extend_from_slice(&message);
        }
        let started = Instant::now();
        let verify_data = finished_data(self.hash, self.keys()?.schedule.client_handshake.bytes(), &self.transcript_hash())?;
        self.times.key_schedule += started.elapsed();
        let finished = handshake_message(FINISHED, &verify_data);
        self.transcript.extend_from_slice(&finished);
        flight.extend_from_slice(&finished);
        layer.seal(HANDSHAKE, &flight, output)?;
        let started = Instant::now();
        layer.write = Some(Protection::new(suite, client_secret.bytes())?);
        self.times.key_schedule += started.elapsed();
        Ok(Established {
            suite,
            client_secret,
            server_secret,
            certificates: std::mem::take(&mut self.certificates),
            alpn_protocol: self.alpn_protocol.take(),
            times: self.times,
        })
    }
}

/// Reads EncryptedExtensions' body and gives the protocol that the server chose by ALPN, if it chose one.
///
/// An extension may come once. ALPN's answer names exactly one protocol (RFC 7301, 3.1), which has to be one of
/// `offered`, and comes only if some were offered. The other extensions are checked for form and otherwise ignored:
/// this client offers no other that a server answers there, and a server that used server_name sends it back empty.
pub(crate) fn read_encrypted_extensions(body: &[u8], offered: &[Vec<u8>]) -> Result<Option<Vec<u8>>, TlsError> {
    let mut reader = Reader::new(body);
    let mut extensions = Reader::new(reader.vec16()?);
    reader.finish()?;
    let mut seen: Vec<u16> = Vec::new();
    let mut chosen = None;
    while !extensions.is_empty() {
        let extension_type = extensions.u16()?;
        let data = extensions.vec16()?;
        if seen.contains(&extension_type) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server sent an extension twice"));
        }
        seen.push(extension_type);
        if extension_type != ALPN {
            continue;
        }
        if offered.is_empty() {
            return Err(TlsError::protocol(UNSUPPORTED_EXTENSION, "the server answered ALPN, which wasn't offered"));
        }
        let mut data = Reader::new(data);
        let mut list = Reader::new(data.vec16()?);
        data.finish()?;
        let protocol = list.vec8()?;
        list.finish()?;
        if protocol.is_empty() {
            return Err(TlsError::decode("the server chose an empty ALPN protocol"));
        }
        if !offered.iter().any(|name| name.as_slice() == protocol) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the server chose an ALPN protocol that wasn't offered"));
        }
        chosen = Some(protocol.to_vec());
    }
    Ok(chosen)
}

/// Checks the server's chain with webpki: a path from `leaf` through some of `intermediates` to one of the
/// configuration's anchors, each certificate in its dates at the configuration's time, the leaf for serverAuth if it
/// says what it is for, and, unless host names are off, the leaf for the server's name.
fn verify_chain(leaf: &EndEntityCert<'_>, intermediates: &[CertificateDer<'static>], config: &TlsConfig) -> Result<(), TlsError> {
    let now = UnixTime::since_unix_epoch(Duration::from_secs(config.now().max(0) as u64));
    let algorithms = (config.algorithms.all)();
    let sources = [intermediates];
    let usage = ExtendedKeyUsage::server_auth();
    PathBuilder::new(&sources, None, &usage, &algorithms, config.anchors.as_slice())
        .build(leaf, now)
        .map_err(TlsError::Certificate)?;
    if config.verifies_host {
        let name = match ServerName::try_from(config.server_name.trim_end_matches('.')) {
            Ok(name) => name,
            Err(_) => return Err(TlsError::internal("the server's name is neither a DNS name nor an IP address")),
        };
        leaf.verify_is_valid_for_subject_name(&name).map_err(TlsError::Certificate)?;
    }
    Ok(())
}

/// Checks CertificateVerify's signature (RFC 8446, 4.4.3) over 64 spaces, the context string, a zero byte and the
/// transcript hash, with one of the schemes offered for it. An ECDSA scheme in TLS 1.3 names the curve as well as
/// the hash, so the leaf's key has to be on that curve, and an RSASSA-PSS one with rsae needs an rsaEncryption key:
/// webpki refuses an algorithm whose key doesn't match the leaf's.
pub(crate) fn verify_certificate_verify(
    leaf: &EndEntityCert<'_>,
    algorithms: &Algorithms,
    scheme: u16,
    signature: &[u8],
    transcript_hash: &[u8],
) -> Result<(), TlsError> {
    let algorithm = match (algorithms.for_scheme)(scheme) {
        Some(algorithm) => algorithm,
        None => return Err(TlsError::protocol(ILLEGAL_PARAMETER, "CertificateVerify uses a scheme that wasn't offered for it")),
    };
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(transcript_hash);
    match leaf.verify_signature(algorithm, &content, signature) {
        Ok(()) => Ok(()),
        Err(webpki::Error::UnsupportedSignatureAlgorithmForPublicKey(_)) => {
            Err(TlsError::protocol(ILLEGAL_PARAMETER, "CertificateVerify's scheme doesn't fit the leaf's key"))
        }
        // RFC 8446 (4.4.2.2): a leaf's KeyUsage, if it has one, allows digitalSignature, which webpki checks here.
        Err(error @ webpki::Error::KeyUsageMissingDigitalSignature) => Err(TlsError::Certificate(error)),
        Err(_) => Err(TlsError::protocol(DECRYPT_ERROR, "the server's CertificateVerify does not verify")),
    }
}
