//! The client's side of one connection, as a state machine that doesn't block.
//!
//! `ClientConnection` holds no stream. It is given the bytes that arrived, with `received`, and gives the bytes to
//! send, with `output`; it reads and writes nothing itself, so that a future may wait for the socket between two calls
//! and be dropped there. `connect` in `stream.rs` runs it over a stream that blocks, and `handshake.rs` has the
//! handshake's messages.

use std::time::Instant;

use pki_types::CertificateDer;

use crate::cipher::{CipherSuite, Protection, MAX_PLAINTEXT};
use crate::codec::{handshake_message, Reader};
use crate::error::*;
use crate::handshake::{alert_error, Client, ClientSecrets, KEY_UPDATE, NEW_SESSION_TICKET};
use crate::record::{RecordLayer, ALERT, APPLICATION_DATA, CHANGE_CIPHER_SPEC, HANDSHAKE};
use crate::schedule::{next_traffic_secret, Secret};
use crate::{HandshakeTimes, TlsConfig};

/// What a record adds to its plaintext: the header, the content type and the tag.
const RECORD_OVERHEAD: usize = 5 + 1 + 16;

/// The client's side of one TLS 1.3 connection, fed the bytes that arrive and giving the bytes to send.
///
/// It begins with a ClientHello in its output. Send the output, feed what comes, and go on so until `is_handshaking`
/// is false; what is in the output then, the client's Finished, goes before or with the first data.
///
/// The output holds bytes that are owed to the server, in their order: they stay until `output_sent` says that they
/// have gone, so a caller that gave up in the middle of a send goes on from where it was. Bytes of any later call come
/// after them.
///
/// Every error that the client detects puts its alert into the output, under the keys of the moment, before the
/// error is returned; the connection then refuses everything, and the caller sends the output and closes.
/// Dropping the connection, at any point, wipes its secrets and sends nothing.
pub struct ClientConnection {
    layer: RecordLayer,
    output: Vec<u8>,
    /// Whether the output ends with a KeyUpdate that answers the server's and of which nothing has gone yet.
    answer_waits: bool,
    /// The handshake, until it is over or has failed.
    handshake: Option<Box<Client>>,
    started: Instant,
    suite: Option<CipherSuite>,
    client_secret: Secret,
    server_secret: Secret,
    certificates: Vec<CertificateDer<'static>>,
    alpn_protocol: Option<Vec<u8>>,
    times: HandshakeTimes,
    plaintext: Vec<u8>,
    taken: usize,
    received_close: bool,
    sent_close: bool,
    failure: Option<TlsError>,
}

impl ClientConnection {
    /// A connection as `config` says, with random values from the kernel, whose ClientHello is in the output.
    ///
    /// It fails if the configuration names an ALPN protocol that can't be sent, or if the kernel gives no random
    /// numbers; nothing has to be sent then.
    pub fn new(config: &TlsConfig) -> Result<ClientConnection, TlsError> {
        let started = Instant::now();
        let secrets = ClientSecrets::generate()?;
        let generated = started.elapsed();
        let mut connection = ClientConnection::with_secrets(config, secrets)?;
        connection.started = started;
        connection.times.key_exchange = generated;
        Ok(connection)
    }

    pub(crate) fn with_secrets(config: &TlsConfig, secrets: Box<ClientSecrets>) -> Result<ClientConnection, TlsError> {
        let started = Instant::now();
        let mut layer = RecordLayer::new();
        let mut output = Vec::new();
        let handshake = Client::begin(config, secrets, &mut layer, &mut output)?;
        Ok(ClientConnection {
            layer,
            output,
            answer_waits: false,
            handshake: Some(Box::new(handshake)),
            started,
            suite: None,
            client_secret: Secret::new(Vec::new()),
            server_secret: Secret::new(Vec::new()),
            certificates: Vec::new(),
            alpn_protocol: None,
            times: HandshakeTimes::default(),
            plaintext: Vec::new(),
            taken: 0,
            received_close: false,
            sent_close: false,
            failure: None,
        })
    }

    /// Takes bytes that arrived from the server, in pieces of any size, and handles every record that they make
    /// whole: the handshake's messages, whose answers go to the output, application data, which `read` gives, and
    /// alerts. Bytes after the server's close_notify are ignored.
    ///
    /// On an error, its alert is in the output, and every later call gives the error again. Data that came before
    /// what was wrong can still be read.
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

    /// Takes that the stream has ended, and nothing more comes. That is right after the server's close_notify; before
    /// it, the data could have been cut short, or the handshake isn't over, so it is an error that ends the connection.
    pub fn received_end(&mut self) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.received_close {
            return Ok(());
        }
        let message = if self.layer.has_incoming() {
            "the stream ended in the middle of a TLS record"
        } else if self.handshake.is_some() {
            "the server closed the connection during the handshake"
        } else {
            "the server closed the connection without close_notify"
        };
        Err(self.fail(TlsError::Io(String::from(message))))
    }

    /// The bytes to send to the server, in order; `output_sent` says how many have gone.
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Drops the first `count` bytes of the output, which have been sent.
    pub fn output_sent(&mut self, count: usize) {
        let count = count.min(self.output.len());
        if count > 0 {
            self.answer_waits = false;
            self.output.drain(..count);
        }
    }

    /// Takes the whole output.
    pub fn take_output(&mut self) -> Vec<u8> {
        self.answer_waits = false;
        std::mem::take(&mut self.output)
    }

    /// Whether the handshake is still going: it isn't once it is done or has failed.
    pub fn is_handshaking(&self) -> bool {
        self.handshake.is_some()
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

    /// How many bytes of application data have arrived and not been read. A caller that reuses the connection for
    /// another exchange can tell by this that the server sent more than the last one held.
    pub fn buffered(&self) -> usize {
        self.plaintext.len() - self.taken
    }

    /// Whether part of a record has come and the rest hasn't.
    pub fn is_mid_record(&self) -> bool {
        self.layer.has_incoming()
    }

    /// Seals `data` as application data into the output, once the handshake is done. It takes all of it, so a caller
    /// with much to send gives it in pieces and sends the output between them.
    pub fn write(&mut self, data: &[u8]) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.sent_close {
            return Err(TlsError::Closed);
        }
        if self.is_handshaking() {
            return Err(TlsError::Handshaking);
        }
        if data.is_empty() {
            return Ok(());
        }
        self.answer_waits = false;
        let records = data.len() / MAX_PLAINTEXT + 1;
        self.output.reserve(data.len() + records * RECORD_OVERHEAD);
        match self.layer.seal(APPLICATION_DATA, data, &mut self.output) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// Puts close_notify into the output, once, unless an alert for an error is there; nothing is written after it.
    /// The server's own close_notify is then what is left to come. A handshake that isn't over ends by it.
    pub fn close(&mut self) {
        if self.sent_close {
            return;
        }
        self.sent_close = true;
        let _ = self.layer.seal(ALERT, &[1, CLOSE_NOTIFY], &mut self.output);
        if self.handshake.take().is_some() {
            self.failure = Some(TlsError::Closed);
        }
    }

    /// Whether the server has sent close_notify, after which nothing more comes from it.
    pub fn received_close(&self) -> bool {
        self.received_close
    }

    /// The error that ended the connection, if one did.
    pub fn failure(&self) -> Option<&TlsError> {
        self.failure.as_ref()
    }

    /// Sends KeyUpdate (RFC 8446, 4.6.3) and changes the client's key; with `request_peer`, the server is asked to
    /// change its own, which it does by its own KeyUpdate.
    pub fn key_update(&mut self, request_peer: bool) -> Result<(), TlsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.sent_close {
            return Err(TlsError::Closed);
        }
        if self.is_handshaking() {
            return Err(TlsError::Handshaking);
        }
        self.answer_waits = false;
        match self.send_key_update(request_peer) {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// The suite that the server chose, once the handshake is over.
    pub fn cipher_suite(&self) -> Option<CipherSuite> {
        self.suite
    }

    /// The certificates that the server presented, its own first, as DER; none until the handshake is over.
    pub fn peer_certificates(&self) -> &[CertificateDer<'static>] {
        &self.certificates
    }

    /// The application protocol that the server chose by ALPN, one of `TlsConfig::alpn_protocols`, once the handshake
    /// is over; `None` if none was offered or the server chose none, which RFC 7301 lets it do.
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        match &self.alpn_protocol {
            Some(protocol) => Some(protocol.as_slice()),
            None => None,
        }
    }

    /// How long the parts of the handshake took, once it is over. `total` ends as the client's Finished is put into
    /// the output.
    pub fn handshake_times(&self) -> HandshakeTimes {
        self.times
    }

    /// How many more bytes the next record needs before it is whole, for a caller that takes no more than that from
    /// its stream.
    pub(crate) fn wanted(&self) -> usize {
        self.layer.wanted()
    }

    /// Ends the handshake's time now, for a caller that has sent the client's Finished.
    pub(crate) fn finished_sent(&mut self) {
        self.times.total = self.started.elapsed();
    }

    /// Remembers an error, the stream's or its own, puts its alert into the output if it has one and nothing has
    /// closed the connection, and gives it back. A handshake is over by it, and its secrets are wiped.
    pub(crate) fn fail(&mut self, error: TlsError) -> TlsError {
        if let Some(alert) = error.alert() {
            if !self.sent_close {
                let _ = self.layer.seal(ALERT, &[2, alert], &mut self.output);
                self.sent_close = true;
            }
        }
        self.handshake = None;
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
                    // A server in middlebox compatibility mode sends one after its first message (RFC 8446, D.4).
                    if !self.is_handshaking() {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "ChangeCipherSpec after the handshake"));
                    }
                    if record.content.len() != 1 || record.content[0] != 1 {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a malformed ChangeCipherSpec"));
                    }
                }
                ALERT => {
                    // During the handshake every alert ends it, whatever it says.
                    if !self.is_handshaking() && record.content.len() == 2 {
                        if record.content[1] == CLOSE_NOTIFY {
                            self.received_close = true;
                            return Ok(());
                        }
                        if record.content[1] == USER_CANCELED {
                            continue;
                        }
                    }
                    return Err(alert_error(&record.content));
                }
                APPLICATION_DATA => {
                    if self.is_handshaking() {
                        return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "application data during the handshake"));
                    }
                    if self.buffered() == 0 {
                        self.plaintext = record.content;
                        self.taken = 0;
                    } else {
                        self.plaintext.extend_from_slice(&record.content);
                    }
                }
                _ => return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a record of an unknown type")),
            }
        }
        Ok(())
    }

    fn handshake_message(&mut self, message: &[u8]) -> Result<(), TlsError> {
        let established = match &mut self.handshake {
            Some(handshake) => handshake.message(message, &mut self.layer, &mut self.output)?,
            None => return self.post_handshake(message),
        };
        if let Some(established) = established {
            // The scalars, the schedule's secrets and the transcript go with the handshake.
            self.handshake = None;
            self.suite = Some(established.suite);
            self.client_secret = established.client_secret;
            self.server_secret = established.server_secret;
            self.certificates = established.certificates;
            self.alpn_protocol = established.alpn_protocol;
            let generated = self.times.key_exchange;
            self.times = established.times;
            self.times.key_exchange += generated;
            self.times.total = self.started.elapsed();
        }
        Ok(())
    }

    /// NewSessionTicket is ignored, since this client doesn't resume; KeyUpdate changes the server's key, and ours
    /// too if the server asks (RFC 8446, 4.6.3).
    fn post_handshake(&mut self, message: &[u8]) -> Result<(), TlsError> {
        match message.first() {
            Some(&NEW_SESSION_TICKET) => Ok(()),
            Some(&KEY_UPDATE) => {
                let mut reader = Reader::new(&message[4..]);
                let request = reader.u8()?;
                reader.finish()?;
                if request > 1 {
                    return Err(TlsError::protocol(ILLEGAL_PARAMETER, "a KeyUpdate request that is neither 0 nor 1"));
                }
                if self.layer.has_partial_handshake() {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
                }
                let suite = self.established_suite()?;
                self.server_secret = next_traffic_secret(suite.hash(), self.server_secret.bytes())?;
                self.layer.read = Some(Protection::new(suite, self.server_secret.bytes())?);
                // One answer stands for every request that came before it went, so a server that asks and doesn't read
                // can't have the output grow.
                if request == 1 && !self.sent_close && !self.answer_waits {
                    self.send_key_update(false)?;
                    self.answer_waits = true;
                }
                Ok(())
            }
            _ => Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message after the handshake")),
        }
    }

    /// KeyUpdate under the client's key, then the next key.
    fn send_key_update(&mut self, request_peer: bool) -> Result<(), TlsError> {
        let suite = self.established_suite()?;
        self.layer.seal(HANDSHAKE, &handshake_message(KEY_UPDATE, &[request_peer as u8]), &mut self.output)?;
        self.client_secret = next_traffic_secret(suite.hash(), self.client_secret.bytes())?;
        self.layer.write = Some(Protection::new(suite, self.client_secret.bytes())?);
        Ok(())
    }

    fn established_suite(&self) -> Result<CipherSuite, TlsError> {
        match self.suite {
            Some(suite) => Ok(suite),
            None => Err(TlsError::internal("a KeyUpdate before the handshake was over")),
        }
    }
}
