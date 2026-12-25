//! The client's connection over a stream that blocks, or that says `WouldBlock` when it has no bytes yet: `connect`
//! runs the handshake, and `TlsStream` reads and writes application data.

use std::io::{self, Read, Write};

use pki_types::CertificateDer;

use crate::cipher::{CipherSuite, MAX_PLAINTEXT};
use crate::client::ClientConnection;
use crate::error::TlsError;
use crate::record::{RecordLayer, ALERT};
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
    stream: S,
    connection: ClientConnection,
    suite: CipherSuite,
}

/// Runs a TLS 1.3 handshake over `stream`, as `config` says, and gives the connection.
///
/// On failure, the alert for the error is sent to the server, if the stream still works.
pub fn connect<S: Read + Write>(stream: S, config: &TlsConfig) -> Result<TlsStream<S>, TlsError> {
    connect_over(stream, ClientConnection::new(config))
}

/// As `connect`, with the random values that a test gives.
#[cfg(test)]
pub(crate) fn connect_with<S: Read + Write>(
    stream: S,
    config: &TlsConfig,
    secrets: &crate::handshake::ClientSecrets,
) -> Result<TlsStream<S>, TlsError> {
    connect_over(stream, ClientConnection::with_secrets(config, Box::new(secrets.clone())))
}

fn connect_over<S: Read + Write>(stream: S, connection: Result<ClientConnection, TlsError>) -> Result<TlsStream<S>, TlsError> {
    let mut stream = stream;
    let mut connection = match connection {
        Ok(connection) => connection,
        Err(error) => {
            // There is no connection to say so, and no ClientHello has gone: the alert is all that the server gets.
            if let Some(alert) = error.alert() {
                let mut output = Vec::new();
                if RecordLayer::new().seal(ALERT, &[2, alert], &mut output).is_ok() {
                    let _ = stream.write_all(&output).and_then(|_| stream.flush());
                }
            }
            return Err(error);
        }
    };
    let mut buffer = [0u8; 4096];
    send_output(&mut stream, &mut connection)?;
    while connection.is_handshaking() {
        match feed(&mut stream, &mut connection, &mut buffer) {
            Ok(()) => {}
            Err(Stop::NoBytesYet(error)) | Err(Stop::Failed(error)) => return Err(error),
        }
    }
    connection.finished_sent();
    match connection.cipher_suite() {
        Some(suite) => Ok(TlsStream { stream, connection, suite }),
        None => Err(TlsError::internal("a handshake that is over without a suite")),
    }
}

/// Why `feed` gave nothing.
enum Stop {
    /// The stream has no bytes yet, by `WouldBlock`; what came of a record waits in the connection.
    NoBytesYet(TlsError),
    Failed(TlsError),
}

fn stream_error(error: io::Error) -> TlsError {
    TlsError::Io(format!("{}", error))
}

/// Writes what the connection has to send.
fn send_output<S: Write>(stream: &mut S, connection: &mut ClientConnection) -> Result<(), TlsError> {
    if connection.output().is_empty() {
        return Ok(());
    }
    let output = connection.take_output();
    stream.write_all(&output).and_then(|_| stream.flush()).map_err(stream_error)
}

/// Reads once from the stream and gives the connection what came, and sends what it answers, or the alert for what
/// was wrong.
///
/// It reads no more than the next record needs, so nothing after that is taken from the stream.
fn feed<S: Read + Write>(stream: &mut S, connection: &mut ClientConnection, buffer: &mut [u8]) -> Result<(), Stop> {
    let wanted = connection.wanted().min(buffer.len());
    let count = match stream.read(&mut buffer[..wanted]) {
        Ok(count) => count,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(Stop::NoBytesYet(stream_error(error))),
        Err(error) => return Err(Stop::Failed(stream_error(error))),
    };
    let handled = if count == 0 { connection.received_end() } else { connection.received(&buffer[..count]) };
    let sent = send_output(stream, connection);
    handled.and(sent).map_err(Stop::Failed)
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
        self.connection.peer_certificates()
    }

    /// The application protocol that the server chose by ALPN, one of `TlsConfig::alpn_protocols`; `None` if none
    /// was offered or the server chose none, which RFC 7301 lets it do.
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.connection.alpn_protocol()
    }

    /// How long the parts of the handshake took.
    pub fn handshake_times(&self) -> HandshakeTimes {
        self.connection.handshake_times()
    }

    /// How many bytes of application data have been decrypted and not yet read. A caller that reuses the connection
    /// for another exchange can tell by this that the peer sent more than the last one held.
    pub fn buffered(&self) -> usize {
        self.connection.buffered()
    }

    /// Whether part of a record has come and the rest hasn't, after a `read` that stopped with `WouldBlock`.
    pub fn is_mid_record(&self) -> bool {
        self.connection.is_mid_record()
    }

    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Sends close_notify, once. The server's own close_notify is then what `read` waits for.
    pub fn close(&mut self) -> Result<(), TlsError> {
        self.connection.close();
        send_output(&mut self.stream, &mut self.connection)
    }
}

impl<S: Read + Write> Read for TlsStream<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(error) = self.connection.failure() {
            return Err(io_error(error));
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.connection.buffered() == 0 {
            let mut incoming = [0u8; 4096];
            while self.connection.buffered() == 0 {
                if self.connection.received_close() {
                    return Ok(0);
                }
                match feed(&mut self.stream, &mut self.connection, &mut incoming) {
                    Ok(()) => {}
                    // What came of a record waits for the next read.
                    Err(Stop::NoBytesYet(_)) => {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, "no whole TLS record has come yet".to_string()));
                    }
                    Err(Stop::Failed(error)) => return Err(io_error(&self.connection.fail(error))),
                }
            }
        }
        Ok(self.connection.read(buffer))
    }
}

impl<S: Read + Write> Write for TlsStream<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let count = data.len().min(4 * MAX_PLAINTEXT);
        let sealed = self.connection.write(&data[..count]);
        let sent = send_output(&mut self.stream, &mut self.connection);
        if let Err(error) = sealed {
            return Err(io_error(&error));
        }
        match sent {
            Ok(()) => Ok(count),
            Err(error) => Err(io_error(&self.connection.fail(error))),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
