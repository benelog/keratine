//! HTTPS for Keratine's server: TLS 1.3 from `kera-tls` under a listener, with `h2` and `http/1.1` offered by ALPN.
//!
//! ```ignore
//! let tls = keratine_tls::Tls::from_pem_files("chain.pem", "key.pem")?;
//! app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", tls)])?.join();
//! ```
//!
//! keratine-core knows no TLS: it offers `Secure`, a layer that a listener puts under its connections, and this crate
//! is the one that knows both, so a program that serves no HTTPS builds and proves none of the TLS stack.
//! `notes/decisions/https.md` ("HTTPS: TLS from a crate beside the server (#39)") says why, and what bounds
//! handshakes.
//!
//! The certificate is P-256, with its chain, as `kera_tls::ServerConfig` takes it. ALPN offers `h2` and then
//! `http/1.1`, in that order, so a browser gets HTTP/2 with no setting; `Tls::http2(false)` offers `http/1.1` alone.
//! A client that offers neither gets no_application_protocol, and one that offers nothing speaks HTTP/1.1.
//! `ServerConfig::http2`, which serves HTTP/2 with prior knowledge in cleartext, has no say here.

use std::fmt;
use std::io;
use std::sync::Arc;

use kera_tls::{ServerConfig, ServerConfigError, ServerConnection};
use keratine::{Secure, SecureConnection};

/// A certificate chain and its key, for `Listen::tls`.
pub struct Tls {
    /// The configuration, until the server starts and sets its ALPN protocols.
    pending: Option<ServerConfig>,
    /// The configuration that the connections share, once the server has started.
    config: Option<Arc<ServerConfig>>,
    /// Whether ALPN offers `h2`.
    offers_h2: bool,
}

/// Why a certificate or a key couldn't be used; the server hasn't started.
#[derive(Debug)]
pub enum TlsSetupError {
    /// A file couldn't be read.
    Read { path: String, message: String },
    /// The chain or the key is wrong, as `kera_tls::ServerConfig::from_pem` says.
    Certificate(ServerConfigError),
}

impl fmt::Display for TlsSetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlsSetupError::Read { path, message } => write!(f, "cannot read {}: {}", path, message),
            TlsSetupError::Certificate(error) => write!(f, "the certificate chain or its key: {}", error),
        }
    }
}

impl std::error::Error for TlsSetupError {}

fn read_file(path: &str) -> Result<Vec<u8>, TlsSetupError> {
    std::fs::read(path).map_err(|error| TlsSetupError::Read { path: path.to_string(), message: error.to_string() })
}

impl Tls {
    /// A configuration built otherwise, such as with other suites; the server sets its ALPN protocols as it starts.
    pub fn new(config: ServerConfig) -> Tls {
        Tls { pending: Some(config), config: None, offers_h2: true }
    }

    /// Whether ALPN offers `h2` before `http/1.1`, as it does unless this turns it off.
    pub fn http2(mut self, offers: bool) -> Tls {
        self.offers_h2 = offers;
        self
    }

    /// The chain, leaf first, and its P-256 key, in PEM, as `kera_tls::ServerConfig::from_pem` reads them; every
    /// mistake in them is an error here, before the server starts.
    pub fn from_pem(chain_pem: &[u8], key_pem: &[u8]) -> Result<Tls, TlsSetupError> {
        match ServerConfig::from_pem(chain_pem, key_pem) {
            Ok(config) => Ok(Tls::new(config)),
            Err(error) => Err(TlsSetupError::Certificate(error)),
        }
    }

    /// `from_pem` over two files, such as a certificate authority's `fullchain.pem` and `privkey.pem`. The key's text
    /// is wiped once it is read.
    pub fn from_pem_files(chain_path: &str, key_path: &str) -> Result<Tls, TlsSetupError> {
        let chain = read_file(chain_path)?;
        let mut key = read_file(key_path)?;
        let made = Tls::from_pem(&chain, &key);
        kera_wipe::wipe(&mut key);
        made
    }
}

fn failed(error: kera_tls::TlsError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

impl Secure for Tls {
    fn start(&mut self, protocols: &[&[u8]]) -> io::Result<()> {
        let Some(config) = self.pending.take() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a Tls serves one listener, and this one has started"));
        };
        let offered: Vec<&[u8]> = protocols.iter().copied().filter(|protocol| self.offers_h2 || *protocol != &b"h2"[..]).collect();
        match config.alpn_protocols(&offered) {
            Ok(config) => {
                self.config = Some(Arc::new(config));
                Ok(())
            }
            Err(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error.to_string())),
        }
    }

    fn open(&self) -> io::Result<Box<dyn SecureConnection>> {
        let Some(config) = &self.config else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the server hasn't started this Tls"));
        };
        let connection = ServerConnection::new(config).map_err(failed)?;
        Ok(Box::new(Connection { connection }))
    }
}

/// One connection's TLS, which `kera_tls::ServerConnection` is: fed bytes, giving bytes, with no IO of its own.
struct Connection {
    connection: ServerConnection,
}

impl SecureConnection for Connection {
    fn received(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.connection.received(bytes).map_err(failed)
    }

    fn is_handshaking(&self) -> bool {
        self.connection.is_handshaking()
    }

    fn read(&mut self, buffer: &mut [u8]) -> usize {
        self.connection.read(buffer)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.connection.write(data).map_err(failed)
    }

    fn take_output(&mut self) -> Vec<u8> {
        self.connection.take_output()
    }

    fn close(&mut self) {
        self.connection.close();
    }

    fn has_peer_closed(&self) -> bool {
        self.connection.received_close()
    }

    fn protocol(&self) -> Option<&[u8]> {
        self.connection.alpn_protocol()
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_async;
#[cfg(test)]
mod tests_cut;
#[cfg(test)]
mod tests_key_update;
#[cfg(test)]
mod tests_late;
#[cfg(test)]
mod tests_refused;
#[cfg(test)]
mod tests_streamed;
