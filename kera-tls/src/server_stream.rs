//! The server's connection over a stream that blocks: `accept` runs the handshake, and `ServerStream` reads and
//! writes application data.

use std::io::{self, Read, Write};
use std::sync::Arc;

use crate::cipher::{CipherSuite, MAX_PLAINTEXT};
use crate::error::TlsError;
use crate::server::{ServerConnection, ServerSecrets};
use crate::server_config::{NamedGroup, ServerConfig};
use crate::stream::io_error;

/// A server's TLS 1.3 connection over a stream, which reads and writes application data.
///
/// `read` gives 0 once the client has sent close_notify; a stream that ends without it is an error of kind
/// `UnexpectedEof`. `close` sends close_notify. Dropping the stream sends nothing.
///
/// A `read` that the stream underneath stops with `WouldBlock`, as a non-blocking socket or a read timeout does,
/// gives that error and leaves the connection usable: what came of a record is kept, and the next `read` goes on from
/// it, as `TlsStream`'s does. Any other error from the stream is given as it is, and an error of TLS fails the
/// connection for good.
pub struct ServerStream<S> {
    stream: S,
    connection: ServerConnection,
}

/// Runs the server's side of a TLS 1.3 handshake over `stream`, as `config` says, and gives the connection.
///
/// It blocks until the client's Finished has come; a deadline for a client that stalls is the stream's to keep, as a
/// read timeout, and an error from the stream, `WouldBlock` too, ends the handshake. A server that parks connections
/// feeds a `ServerConnection` instead. On failure, the alert for the error is sent to the client, if the stream still
/// works.
pub fn accept<S: Read + Write>(stream: S, config: &Arc<ServerConfig>) -> Result<ServerStream<S>, TlsError> {
    accept_with(stream, ServerConnection::new(config)?)
}

#[cfg(test)]
pub(crate) fn accept_with_secrets<S: Read + Write>(
    stream: S,
    config: &Arc<ServerConfig>,
    secrets: ServerSecrets,
) -> Result<ServerStream<S>, TlsError> {
    accept_with(stream, ServerConnection::with_secrets(config, secrets))
}

/// A stream over a connection whose handshake is done, for tests that feed its reads by hand.
#[cfg(test)]
pub(crate) fn from_connection<S: Read + Write>(stream: S, connection: ServerConnection) -> ServerStream<S> {
    ServerStream { stream, connection }
}

fn accept_with<S: Read + Write>(stream: S, connection: ServerConnection) -> Result<ServerStream<S>, TlsError> {
    let mut server = ServerStream { stream, connection };
    let mut buffer = [0u8; 4096];
    while server.connection.is_handshaking() {
        let read = server.stream.read(&mut buffer).map_err(|error| TlsError::Io(format!("{}", error)))?;
        if read == 0 {
            return Err(TlsError::Io("the client closed the connection during the handshake".to_string()));
        }
        let handled = server.connection.received(&buffer[..read]);
        let sent = server.send_output();
        handled?;
        sent?;
    }
    Ok(server)
}

impl<S: Read + Write> ServerStream<S> {
    /// Writes what the connection has to send.
    fn send_output(&mut self) -> Result<(), TlsError> {
        if self.connection.output().is_empty() {
            return Ok(());
        }
        let output = self.connection.take_output();
        let written = self.stream.write_all(&output).and_then(|_| self.stream.flush());
        written.map_err(|error| TlsError::Io(format!("{}", error)))
    }

    /// The suite chosen.
    pub fn cipher_suite(&self) -> Option<CipherSuite> {
        self.connection.cipher_suite()
    }

    /// The group of the key exchange.
    pub fn key_exchange_group(&self) -> Option<NamedGroup> {
        self.connection.key_exchange_group()
    }

    /// The host name that the client asked for by server_name (SNI), if it asked for one.
    pub fn server_name(&self) -> Option<&str> {
        self.connection.server_name()
    }

    /// The application protocol chosen by ALPN, if one was.
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.connection.alpn_protocol()
    }

    /// How many bytes of application data have been decrypted and not yet read.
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

    /// Sends KeyUpdate, and with `request_peer` asks the client to change its key too.
    pub fn key_update(&mut self, request_peer: bool) -> Result<(), TlsError> {
        let updated = self.connection.key_update(request_peer);
        let sent = self.send_output();
        updated?;
        sent
    }

    /// Sends close_notify, once. The client's own close_notify is then what `read` waits for.
    pub fn close(&mut self) -> Result<(), TlsError> {
        self.connection.close();
        self.send_output()
    }
}

impl<S: Read + Write> Read for ServerStream<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut incoming = [0u8; 4096];
        loop {
            if self.connection.buffered() > 0 {
                return Ok(self.connection.read(buffer));
            }
            if let Some(error) = self.connection.failure() {
                return Err(io_error(error));
            }
            if self.connection.received_close() {
                return Ok(0);
            }
            let read = self.stream.read(&mut incoming)?;
            if read == 0 {
                return Err(io_error(&TlsError::Io("the client closed the connection without close_notify".to_string())));
            }
            let handled = self.connection.received(&incoming[..read]);
            // KeyUpdate's answer, or the alert for an error, goes out before the error is given.
            let sent = self.send_output();
            if let Err(error) = handled {
                return Err(io_error(&error));
            }
            if let Err(error) = sent {
                return Err(io_error(&error));
            }
        }
    }
}

impl<S: Read + Write> Write for ServerStream<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let count = data.len().min(4 * MAX_PLAINTEXT);
        let sealed = self.connection.write(&data[..count]);
        let sent = self.send_output();
        if let Err(error) = sealed {
            return Err(io_error(&error));
        }
        if let Err(error) = sent {
            return Err(io_error(&error));
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
