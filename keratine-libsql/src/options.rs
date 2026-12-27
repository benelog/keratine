//! Where a libSQL server is, the token it asks for, and the client that reaches it.

use std::fmt;
use std::future::ready;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use kera_async::Reactor;
use kera_tls::CaFile;
use keratine_client::{Client, ClientConfig};
use keratine_db::{AsyncConnect, AsyncConnection, AsyncDatabase, Connect, Connection, Database, DbError, DbTarget, DbUrl, Driver, PoolConfig, Waiting};

use crate::async_connection::AsyncLibsqlConnection;
use crate::connection::LibsqlConnection;
use crate::endings::Endings;

/// Where a libSQL server is, and the token it asks for. A clone shares the HTTP client, and with it the kept
/// connections.
#[derive(Clone)]
pub struct LibsqlOptions {
    /// `https://host` or `http://host:port`, with no path.
    pub(crate) base: String,
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
    pub(crate) token: Option<String>,
    /// The file of what a server's chain has to lead to, over `https://`; kept for the client that `read_timeout` makes.
    pub(crate) ca: Option<CaFile>,
    pub(crate) client: Arc<Client>,
    /// The transactions that dropped futures left behind.
    pub(crate) endings: Arc<Endings>,
}

// The token stays out of logs.
impl fmt::Debug for LibsqlOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LibsqlOptions {{ base: {:?}, token: {} }}", self.base, if self.token.is_some() { "given" } else { "none" })
    }
}

/// How long the server is waited for unless `read_timeout` says otherwise, in seconds.
const READ_TIMEOUT_SECONDS: u64 = 20;

/// The longest wait there is, in seconds, and what no limit comes to: 136 years, which a clock can still add to now.
const NO_LIMIT_SECONDS: u64 = u32::MAX as u64;

fn client(ca: Option<&CaFile>, read_timeout: Duration) -> Arc<Client> {
    let client = match ca {
        Some(ca) => Client::with_ca_file(ca.clone()),
        None => Client::new(),
    };
    Arc::new(client.with_config(client_config(read_timeout)))
}

fn client_config(read_timeout: Duration) -> ClientConfig {
    ClientConfig {
        connect_timeout: Duration::from_secs(5),
        write_timeout: read_timeout,
        head_timeout: read_timeout,
        body_timeout: read_timeout,
        user_agent: String::from("keratine-libsql"),
        // Turso closes a connection that has rested for between four and five seconds (measured in December 2026).
        // A kept connection is used again only well inside that, so that one taken from the pool is not one that the
        // server is closing: a write that meets a closed connection fails, since it can't be sent twice.
        idle_timeout: Duration::from_secs(3),
        ..ClientConfig::default()
    }
}

/// A number of seconds up to `u32::MAX`, as the other drivers take one.
fn seconds(key: &str, value: &str) -> Result<Duration, DbError> {
    match value.parse::<u32>() {
        Ok(seconds) => Ok(Duration::from_secs(seconds as u64)),
        Err(_) => Err(DbError::usage(&format!("{} in a libSQL URL is a number of seconds", key))),
    }
}

/// Whether `host` is this machine, where a token may go without TLS.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().map(|address| address.is_loopback()).unwrap_or(false)
}

impl LibsqlOptions {
    /// Reads a server's URL:
    ///
    /// - `libsql://host`, as Turso gives it, and `https://host[:port]`, over TLS 1.3 with the server's chain checked
    ///   against the system's CA bundle, or against `tls_ca=PATH`, a PEM file of the certificates to trust;
    /// - `http://host:port`, in plain text, as `sqld` serves by default, where `tls_ca` is an error;
    /// - `wss://` and `ws://`, which libSQL's own clients use for WebSocket, read as `https://` and `http://`, since this
    ///   driver speaks Hrana over HTTP alone.
    ///
    /// The file of `tls_ca`, or the system's bundle, is read here, where one that can't be used is an error of kind `Usage`, and
    /// again at the next new HTTP connection after it has changed, so a rotated CA takes no restart. One that has gone or gone
    /// wrong by then is an error of kind `Connection`, and nothing was run. A connection that is open stays.
    ///
    /// `?authToken=…` gives the token, as libSQL's own clients read it, and `auth_token` sets it without putting it in a
    /// URL. A token goes as `Authorization: Bearer`, and only over TLS or to this machine, since it is a password.
    /// `?read_timeout=SECONDS` says how long a statement may wait for the server, 20 by default, and with 0 for ever; see
    /// `read_timeout` for what becomes of the statement.
    ///
    /// User information and a path are refused, since nothing would read them, and so is any other option, by its name
    /// unless it follows the token, and one with no `=`: a misspelt `tls_ca` that was ignored would check the server against
    /// other certificates. A URL copied from elsewhere drops what isn't one of the three.
    pub fn from_url(url: &str) -> Result<LibsqlOptions, DbError> {
        let parsed = DbUrl::parse(url)?;
        let is_https = match parsed.scheme.to_ascii_lowercase().as_str() {
            "libsql" | "https" | "wss" => true,
            "http" | "ws" => false,
            other => return Err(DbError::usage(&format!("a libSQL URL starts with libsql://, https:// or http://, not {}://", other))),
        };
        if !parsed.user.is_empty() || !parsed.password.is_empty() {
            return Err(DbError::usage("a libSQL URL has no user or password; its token goes in ?authToken= or through auth_token"));
        }
        if parsed.database.is_some() {
            return Err(DbError::usage("a libSQL URL has no path; the server's host names its database"));
        }
        let mut has_token = false;
        let mut read_timeout = None;
        for (key, value) in &parsed.options {
            // Its value stays out of the message, since it may be the token, and so does its name behind the token, since
            // it may be the rest of one that has an `&` (#160).
            if key != "authToken" && key != "tls_ca" && key != "read_timeout" {
                return Err(DbError::usage(&if has_token {
                    String::from("what follows authToken in a libSQL URL is no option that it has, which are tls_ca and read_timeout; an & in a token is written %26")
                } else {
                    format!("a libSQL URL has no option {}; it has authToken, tls_ca and read_timeout", key)
                }));
            }
            if value.is_empty() && parsed.valueless_option() == Some(key.as_str()) {
                return Err(DbError::usage(&format!("{} in a libSQL URL has no value; an option is written name=value", key)));
            }
            if key == "read_timeout" {
                read_timeout = Some(seconds(key, value)?);
            }
            has_token = has_token || key == "authToken";
        }
        if !is_https && parsed.option("tls_ca").is_some() {
            return Err(DbError::usage("tls_ca in a libSQL URL needs TLS, as https:// or libsql:// in place of http://"));
        }
        let host = if parsed.host.contains(':') { format!("[{}]", parsed.host) } else { parsed.host.clone() };
        let authority = match parsed.port {
            Some(port) => format!("{}:{}", host, port),
            None => host,
        };
        let ca = if is_https {
            let ca = match parsed.option("tls_ca") {
                Some(path) => CaFile::named(path),
                None => CaFile::system(),
            };
            // Looked at here, so that a wrong path is found as the URL is read.
            ca.anchors().map_err(|error| DbError::usage(&format!("cannot read the certificates to trust: {}", error)))?;
            Some(ca)
        } else {
            None
        };
        let options = LibsqlOptions {
            base: format!("{}://{}", if is_https { "https" } else { "http" }, authority),
            host: parsed.host.clone(),
            port: parsed.port,
            token: None,
            client: client(ca.as_ref(), Duration::from_secs(READ_TIMEOUT_SECONDS)),
            ca,
            endings: Arc::new(Endings::default()),
        };
        let options = match read_timeout {
            Some(timeout) => options.read_timeout(timeout),
            None => options,
        };
        options.auth_token(parsed.option("authToken").unwrap_or(""))
    }

    /// The token sent as `Authorization: Bearer`; an empty one sends none. Over `http://` it is refused unless the host
    /// is this machine.
    pub fn auth_token(mut self, token: &str) -> Result<LibsqlOptions, DbError> {
        if token.is_empty() {
            self.token = None;
            return Ok(self);
        }
        if token.bytes().any(|byte| byte <= b' ' || byte >= 0x7f) {
            return Err(DbError::usage("a libSQL token is visible ASCII"));
        }
        if self.base.starts_with("http://") && !is_loopback(&self.host) {
            return Err(DbError::usage("a libSQL token goes only over https://, or over http:// to this machine"));
        }
        self.token = Some(String::from(token));
        Ok(self)
    }

    /// How long a statement may wait for the server, 20 seconds by default: for its answer to begin, then for the whole of
    /// it, and each time that the server takes no more of a large request. Zero waits for ever.
    ///
    /// The server answers once a statement, a script or a request of `execute_many` is done, so it has to be longer than
    /// the slowest takes. When it runs out, the caller gets `ErrorKind::Connection`, but the server may not notice: it may
    /// still finish the statement, and outside a transaction keep what it changed, while an open transaction is rolled
    /// back. Whatever it is, the server ends a transaction that has held the write lock for about five seconds once
    /// another writer waits for it.
    ///
    /// The options that this returns, and their clones, have an HTTP client of their own, so they share no kept connection
    /// with a clone that was made before.
    pub fn read_timeout(mut self, timeout: Duration) -> LibsqlOptions {
        let longest = Duration::from_secs(NO_LIMIT_SECONDS);
        self.client = client(self.ca.as_ref(), if timeout.is_zero() { longest } else { timeout.min(longest) });
        self
    }

    /// A connection, which holds no socket until a statement needs one.
    pub fn open(&self) -> LibsqlConnection {
        LibsqlConnection::new(self.clone())
    }

    /// A pool over this server. A connection holds no socket, so the size only bounds how many statements run at once.
    pub fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections, ..PoolConfig::default() })
    }

    /// `pool` for `async fn`s, whose exchanges wait on `reactor`. Over a clone of the same options, it shares the kept HTTP
    /// connections with a `Database`.
    pub fn async_pool(self, reactor: &Reactor, max_connections: usize) -> AsyncDatabase {
        AsyncDatabase::new(self, reactor, PoolConfig { max_connections, ..PoolConfig::default() })
    }
}

impl Connect for LibsqlOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()))
    }

    /// `sqlite`, since the SQL is SQLite's and that is what an application branches on, with the server's host and port.
    fn target(&self) -> DbTarget {
        DbTarget { host: Some(self.host.clone()), port: self.port, ..DbTarget::new("sqlite") }
    }
}

impl AsyncConnect for LibsqlOptions {
    /// Ready at once, since a connection holds no socket until a statement needs one.
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        let connection: Box<dyn AsyncConnection> = Box::new(AsyncLibsqlConnection::new(self.clone(), reactor.clone()));
        Box::pin(ready(Ok(connection)))
    }
}

static SCHEMES: [&str; 5] = ["libsql", "https", "http", "wss", "ws"];

/// The driver for `libsql://`, `https://` and `http://` URLs, for `keratine_db::Drivers`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LibsqlDriver;

impl Driver for LibsqlDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &SCHEMES
    }

    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        Ok(Box::new(LibsqlOptions::from_url(url)?))
    }

    fn async_connector(&self, url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        Ok(Box::new(LibsqlOptions::from_url(url)?))
    }
}
