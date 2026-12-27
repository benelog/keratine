//! One connection to a database server, over TCP or TLS, whose waits block or are futures.

use std::io::{self, Read, Write};
use std::net::ToSocketAddrs;

use kera_async::{Reactor, TcpStream};
use kera_tls::{ClientConnection, TlsConfig, TlsError};
use keratine_db::{DbError, Limit};

use crate::now;
use crate::socket::{self, Socket};

/// How much is sealed into TLS records at a time, and sent before the next.
const PIECE: usize = 65536;

/// How many bytes one read takes from the socket under TLS.
const SCRATCH: usize = 16384;

/// The socket, which alone knows how to wait.
enum Stream {
    /// Waits inside the call.
    Blocking(Socket),
    /// Waits on a reactor.
    Waiting(TcpStream),
}

impl Stream {
    /// Whether `error`, from a wait that was held to a limit, says that the limit ran out.
    fn ran_out(&self, error: &io::Error) -> bool {
        match self {
            Stream::Blocking(_) => socket::ran_out(error),
            Stream::Waiting(_) => kera_async::ran_out(error),
        }
    }
}

/// A connection to a database server, for the driver that speaks to it.
///
/// Every method that waits is an `async fn`, whichever kind the connection is; `now` runs one on a connection that blocks.
///
/// **A future may be dropped at any wait.** A read that was dropped has taken nothing from what `read` gives next. A write
/// that was dropped may have sent a part of its bytes, as one that failed may, so each later write is refused and
/// `goodbye` sends nothing.
pub struct Wire {
    stream: Stream,
    tls: Option<Box<ClientConnection>>,
    /// The server as messages call it, such as `PostgreSQL`.
    server: &'static str,
    limit: Option<Limit>,
    /// Where bytes land that TLS has to open first; empty without it.
    scratch: Vec<u8>,
    /// What a write failed with, which every write after it gets at once: a server that takes nothing would be waited for
    /// again, and nothing that follows a part of a message would be read as what it is.
    failed: Option<DbError>,
    /// Set as a write begins and cleared as it ends, so that one that was dropped leaves it set.
    is_writing: bool,
}

impl Wire {
    /// Connects to the first address of `host` that takes the connection. With `reactor` the connection waits there, and
    /// without it blocks its caller, here too.
    ///
    /// `server` is what messages call the server, such as `PostgreSQL`. `limit` holds each wait, to look the name up on a
    /// reactor and for each address, and stays in force until `set_limit`.
    pub async fn connect(reactor: Option<&Reactor>, server: &'static str, host: &str, port: u16, limit: Limit) -> Result<Wire, DbError> {
        let addresses = match reactor {
            Some(reactor) => reactor.look_up(host, port, waiting(Some(limit))).await,
            None => (host, port).to_socket_addrs().map(|addresses| addresses.collect()),
        };
        let addresses = addresses.map_err(|e| DbError::connection(&format!("cannot resolve {}: {}", host, e)))?;
        let mut last = format!("no address for {}", host);
        for address in addresses {
            let connected = match reactor {
                Some(reactor) => match TcpStream::connect(reactor, address, waiting(Some(limit))).await {
                    Ok(stream) => {
                        let _ = stream.get_ref().set_nodelay(true);
                        Ok(Stream::Waiting(stream))
                    }
                    Err(error) => Err(error),
                },
                None => std::net::TcpStream::connect_timeout(&address, limit.length()).map(|stream| {
                    let _ = stream.set_nodelay(true);
                    Stream::Blocking(Socket::new(stream))
                }),
            };
            match connected {
                Ok(stream) => {
                    let mut wire = Wire { stream, tls: None, server, limit: None, scratch: Vec::new(), failed: None, is_writing: false };
                    wire.set_limit(Some(limit));
                    return Ok(wire);
                }
                Err(error) => last = format!("cannot connect to {}: {}", address, error),
            }
        }
        Err(DbError::connection(&last))
    }

    /// Holds each wait for the server from now on to `limit`, or to none.
    pub fn set_limit(&mut self, limit: Option<Limit>) {
        self.limit = limit;
        if let Stream::Blocking(socket) = &mut self.stream {
            socket.set_limit(limit.map(|limit| limit.length()));
        }
    }

    /// Reads up to `buffer.len()` bytes, waiting for the first, and gives their number; 0 once the server has ended the
    /// connection, which over TLS it says with close_notify.
    pub async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, DbError> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let tls = match &mut self.tls {
                Some(tls) => tls,
                None => return receive(&mut self.stream, self.server, self.limit, buffer).await,
            };
            if let Some(error) = tls.failure() {
                return Err(lost(self.server, error));
            }
            if tls.buffered() > 0 {
                return Ok(tls.read(buffer));
            }
            if tls.received_close() {
                return Ok(0);
            }
            match self.feed().await {
                Ok(()) => {}
                Err(Stop::Stream(error)) => return Err(error),
                Err(Stop::Tls(error)) => return Err(lost(self.server, &error)),
            }
        }
    }

    /// Writes all of `bytes`. If this fails, or is dropped before it is ready, a part of them may have gone.
    pub async fn write_all(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        self.check()?;
        if self.tls.is_none() {
            return self.send(bytes).await;
        }
        for piece in bytes.chunks(PIECE) {
            let sealed = match &mut self.tls {
                Some(tls) => tls.write(piece),
                None => Ok(()),
            };
            // An alert goes too, if there is one.
            let sent = self.send_output().await;
            sealed.map_err(|error| lost(self.server, &error))?;
            sent?;
        }
        Ok(())
    }

    /// Runs a TLS handshake over the connection, and has everything after it go over TLS. The driver makes sure that the
    /// server had sent nothing that is unread, since that would have come from whoever is on the network.
    pub async fn start_tls(&mut self, config: &TlsConfig) -> Result<(), DbError> {
        if self.tls.is_some() {
            return Err(DbError::connection(&format!("the {} connection already uses TLS", self.server)));
        }
        let shaken = match ClientConnection::new(config) {
            Ok(tls) => {
                self.tls = Some(Box::new(tls));
                self.scratch = vec![0u8; SCRATCH];
                self.shake_hands().await
            }
            Err(error) => Err(error.to_string()),
        };
        shaken.map_err(|why| {
            let failed = DbError::connection(&format!("the TLS handshake with the {} server failed: {}", self.server, why));
            self.failed = Some(failed.clone());
            failed
        })
    }

    /// Whether everything goes over TLS, whose handshake has passed.
    pub fn is_tls(&self) -> bool {
        self.tls_cipher_suite().is_some()
    }

    /// The suite that TLS uses, if it does.
    pub fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.tls.as_ref().and_then(|tls| tls.cipher_suite()).map(|suite| suite.name())
    }

    /// Sends the protocol's goodbye before the connection is dropped, whatever becomes of it, and nothing if an earlier
    /// write failed or was dropped. A connection that waits on a reactor sends it only if the socket takes it at once, since
    /// a drop can't wait.
    pub fn goodbye(&mut self, bytes: &[u8]) {
        if self.check().is_err() {
            return;
        }
        if let Stream::Blocking(_) = &self.stream {
            let _ = now(self.write_all(bytes));
        } else {
            let sealed = match &mut self.tls {
                Some(tls) => tls.write(bytes).map(|()| tls.take_output()),
                None => Ok(bytes.to_vec()),
            };
            if let (Stream::Waiting(stream), Ok(sealed)) = (&self.stream, sealed) {
                let _ = stream.try_write(&sealed);
            }
        }
        // Whatever the socket took of it, nothing follows it.
        self.is_writing = true;
    }

    /// An error if an earlier write failed or was dropped.
    fn check(&self) -> Result<(), DbError> {
        match &self.failed {
            Some(failed) => Err(failed.clone()),
            None if self.is_writing => Err(DbError::connection(&format!("a part of an earlier message to the {} server may have gone out, so nothing more is sent", self.server))),
            None => Ok(()),
        }
    }

    /// Sends `bytes` to the socket as they are.
    async fn send(&mut self, bytes: &[u8]) -> Result<(), DbError> {
        self.check()?;
        self.is_writing = true;
        let sent = match &mut self.stream {
            Stream::Blocking(socket) => socket.write_all(bytes).and_then(|()| socket.flush()),
            Stream::Waiting(stream) => stream.write_all(bytes, waiting(self.limit)).await,
        };
        let sent = sent.map_err(|error| match self.limit {
            Some(limit) if self.stream.ran_out(&error) => DbError::connection(&limit.took_nothing(self.server)),
            _ => lost(self.server, &error),
        });
        self.is_writing = false;
        if let Err(error) = &sent {
            self.failed = Some(error.clone());
        }
        sent
    }

    /// Sends what TLS has to send, if anything.
    async fn send_output(&mut self) -> Result<(), DbError> {
        let output = match &mut self.tls {
            Some(tls) if !tls.output().is_empty() => tls.take_output(),
            _ => return Ok(()),
        };
        self.send(&output).await
    }

    /// Reads once from the socket, gives TLS what came, and sends what it answers, or the alert for what was wrong.
    async fn feed(&mut self) -> Result<(), Stop> {
        let count = receive(&mut self.stream, self.server, self.limit, &mut self.scratch).await.map_err(Stop::Stream)?;
        let handled = match &mut self.tls {
            Some(tls) if count == 0 => tls.received_end(),
            Some(tls) => tls.received(self.scratch.get(..count).unwrap_or(&[])),
            None => Ok(()),
        };
        let sent = self.send_output().await;
        handled.map_err(Stop::Tls)?;
        sent.map_err(Stop::Stream)
    }

    /// The handshake, or why it failed.
    async fn shake_hands(&mut self) -> Result<(), String> {
        self.send_output().await.map_err(|error| String::from(error.message()))?;
        while matches!(&self.tls, Some(tls) if tls.is_handshaking()) {
            match self.feed().await {
                Ok(()) => {}
                Err(Stop::Stream(error)) => return Err(String::from(error.message())),
                Err(Stop::Tls(error)) => return Err(error.to_string()),
            }
        }
        Ok(())
    }
}

/// Why `feed` failed: the socket, or what came over it.
enum Stop {
    Stream(DbError),
    Tls(TlsError),
}

/// `limit` for a wait on a reactor.
fn waiting(limit: Option<Limit>) -> Option<kera_async::Limit> {
    limit.map(|limit| kera_async::Limit::new(limit.name(), limit.length()))
}

/// The error for a connection that failed with `error`.
fn lost<E: std::fmt::Display>(server: &str, error: &E) -> DbError {
    DbError::connection(&format!("lost the {} connection: {}", server, error))
}

/// Reads from the socket as it is, waiting for the first byte; 0 at its end.
async fn receive(stream: &mut Stream, server: &'static str, limit: Option<Limit>, buffer: &mut [u8]) -> Result<usize, DbError> {
    let read = match stream {
        Stream::Blocking(socket) => loop {
            match socket.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => break read,
            }
        },
        Stream::Waiting(stream) => stream.read(buffer, waiting(limit)).await,
    };
    read.map_err(|error| match limit {
        Some(limit) if stream.ran_out(&error) => DbError::connection(&limit.sent_nothing(server)),
        _ => lost(server, &error),
    })
}
