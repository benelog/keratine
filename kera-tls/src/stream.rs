//! A connection after its handshake: application data both ways, post-handshake messages, and closure.

use std::io::{self, Read, Write};
use std::time::Instant;

use pki_types::CertificateDer;

use crate::cipher::{CipherSuite, Protection, MAX_PLAINTEXT};
use crate::codec::{handshake_message, Reader};
use crate::error::*;
use crate::handshake::{alert_error, handshake, ClientSecrets, KEY_UPDATE, NEW_SESSION_TICKET};
use crate::record::{Records, ALERT, APPLICATION_DATA, CHANGE_CIPHER_SPEC, HANDSHAKE};
use crate::schedule::{next_traffic_secret, Secret};
use crate::{HandshakeTimes, TlsConfig};

/// A TLS 1.3 connection over a stream, which reads and writes application data.
///
/// `read` gives 0 once the server has sent close_notify; a stream that ends without it is an error of kind
/// `UnexpectedEof`, since the data could have been cut short. `close` sends close_notify. Dropping the stream sends
/// nothing.
///
/// A `read` that the stream underneath stops with `WouldBlock`, as a non-blocking socket or a read timeout does,
/// gives that error and leaves the connection usable: what came of a record is kept, and the next `read` goes on from
/// it. Any other error fails the connection for good.
pub struct TlsStream<S> {
    records: Records<S>,
    suite: CipherSuite,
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

/// Runs a TLS 1.3 handshake over `stream`, as `config` says, and gives the connection.
///
/// On failure, the alert for the error is sent to the server, if the stream still works.
pub fn connect<S: Read + Write>(stream: S, config: &TlsConfig) -> Result<TlsStream<S>, TlsError> {
    let started = Instant::now();
    let secrets = ClientSecrets::generate()?;
    let generated = started.elapsed();
    let mut tls = connect_with(stream, config, &secrets)?;
    tls.times.key_exchange += generated;
    tls.times.total += generated;
    Ok(tls)
}

pub(crate) fn connect_with<S: Read + Write>(stream: S, config: &TlsConfig, secrets: &ClientSecrets) -> Result<TlsStream<S>, TlsError> {
    let mut records = Records::new(stream);
    match handshake(&mut records, config, secrets) {
        Ok(established) => Ok(TlsStream {
            records,
            suite: established.suite,
            client_secret: established.client_secret,
            server_secret: established.server_secret,
            certificates: established.certificates,
            alpn_protocol: established.alpn_protocol,
            times: established.times,
            plaintext: Vec::new(),
            taken: 0,
            received_close: false,
            sent_close: false,
            failure: None,
        }),
        Err(error) => {
            if let Some(alert) = error.alert() {
                let _ = records.write_records(ALERT, &[2, alert]);
            }
            Err(error)
        }
    }
}

pub(crate) fn io_error(error: &TlsError) -> io::Error {
    let kind = match error {
        TlsError::Io(_) => io::ErrorKind::UnexpectedEof,
        TlsError::Closed => io::ErrorKind::NotConnected,
        _ => io::ErrorKind::InvalidData,
    };
    io::Error::new(kind, format!("{}", error))
}

impl<S: Read + Write> TlsStream<S> {
    /// The suite that the server chose.
    pub fn cipher_suite(&self) -> CipherSuite {
        self.suite
    }

    /// The certificates that the server presented, its own first, as DER.
    pub fn peer_certificates(&self) -> &[CertificateDer<'static>] {
        &self.certificates
    }

    /// The application protocol that the server chose by ALPN, one of `TlsConfig::alpn_protocols`; `None` if none
    /// was offered or the server chose none, which RFC 7301 lets it do.
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        match &self.alpn_protocol {
            Some(protocol) => Some(protocol.as_slice()),
            None => None,
        }
    }

    /// How long the parts of the handshake took.
    pub fn handshake_times(&self) -> HandshakeTimes {
        self.times
    }

    /// How many bytes of application data have been decrypted and not yet read. A caller that reuses the connection
    /// for another exchange can tell by this that the peer sent more than the last one held.
    pub fn buffered(&self) -> usize {
        self.plaintext.len() - self.taken
    }

    /// Whether part of a record has come and the rest hasn't, after a `read` that stopped with `WouldBlock`.
    pub fn is_mid_record(&self) -> bool {
        self.records.is_mid_record()
    }

    pub fn get_ref(&self) -> &S {
        &self.records.stream
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.records.stream
    }

    /// Sends close_notify, once. The server's own close_notify is then what `read` waits for.
    pub fn close(&mut self) -> Result<(), TlsError> {
        if self.sent_close {
            return Ok(());
        }
        self.sent_close = true;
        self.records.write_records(ALERT, &[1, CLOSE_NOTIFY])
    }

    /// Sends a fatal alert for `error`, remembers it, and gives it back.
    fn fail(&mut self, error: TlsError) -> TlsError {
        if let Some(alert) = error.alert() {
            if !self.sent_close {
                let _ = self.records.write_records(ALERT, &[2, alert]);
                self.sent_close = true;
            }
        }
        self.failure = Some(error.clone());
        error
    }

    /// Reads records until some application data or the server's close_notify has come. `Ok(false)` on
    /// close_notify.
    fn receive(&mut self) -> Result<bool, TlsError> {
        loop {
            let record = match self.records.read_record()? {
                Some(record) => record,
                None => return Err(TlsError::Io("the server closed the connection without close_notify".to_string())),
            };
            match record.content_type {
                APPLICATION_DATA => {
                    if !record.content.is_empty() {
                        self.plaintext = record.content;
                        self.taken = 0;
                        return Ok(true);
                    }
                }
                ALERT => {
                    if record.content.len() == 2 && record.content[1] == CLOSE_NOTIFY {
                        return Ok(false);
                    }
                    if record.content.len() == 2 && record.content[1] == USER_CANCELED {
                        continue;
                    }
                    return Err(alert_error(&record.content));
                }
                HANDSHAKE => {
                    self.records.add_handshake(&record.content)?;
                    while let Some(message) = self.records.take_handshake()? {
                        self.post_handshake(&message)?;
                    }
                }
                CHANGE_CIPHER_SPEC => return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "ChangeCipherSpec after the handshake")),
                _ => return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a record of an unknown type")),
            }
        }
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
                if self.records.has_partial_handshake() {
                    return Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message spans the change of keys"));
                }
                let hash = self.suite.hash();
                self.server_secret = next_traffic_secret(hash, self.server_secret.bytes())?;
                self.records.layer.read = Some(Protection::new(self.suite, self.server_secret.bytes())?);
                if request == 1 && !self.sent_close {
                    self.records.write_records(HANDSHAKE, &handshake_message(KEY_UPDATE, &[0]))?;
                    self.client_secret = next_traffic_secret(hash, self.client_secret.bytes())?;
                    self.records.layer.write = Some(Protection::new(self.suite, self.client_secret.bytes())?);
                }
                Ok(())
            }
            _ => Err(TlsError::protocol(UNEXPECTED_MESSAGE, "a handshake message after the handshake")),
        }
    }
}

impl<S: Read + Write> Read for TlsStream<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(error) = &self.failure {
            return Err(io_error(error));
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.taken >= self.plaintext.len() {
            if self.received_close {
                return Ok(0);
            }
            match self.receive() {
                Ok(true) => {}
                Ok(false) => {
                    self.received_close = true;
                    return Ok(0);
                }
                // The stream underneath has no bytes yet; what came of a record waits for the next read.
                Err(_) if self.records.stalled => {
                    self.records.stalled = false;
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "no whole TLS record has come yet".to_string()));
                }
                Err(error) => return Err(io_error(&self.fail(error))),
            }
        }
        let count = buffer.len().min(self.plaintext.len() - self.taken);
        buffer[..count].copy_from_slice(&self.plaintext[self.taken..self.taken + count]);
        self.taken += count;
        Ok(count)
    }
}

impl<S: Read + Write> Write for TlsStream<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(error) = &self.failure {
            return Err(io_error(error));
        }
        if self.sent_close {
            return Err(io_error(&TlsError::Closed));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let count = data.len().min(4 * MAX_PLAINTEXT);
        match self.records.write_records(APPLICATION_DATA, &data[..count]) {
            Ok(()) => Ok(count),
            Err(error) => Err(io_error(&self.fail(error))),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.records.stream.flush()
    }
}
