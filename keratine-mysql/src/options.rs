use std::time::Duration;

use kera_async::Reactor;
use keratine_db::{split_options, AsyncConnect, AsyncConnection, Connect, Connection, Database, DbError, DbTarget, Driver, Limit, PoolConfig, Waiting};
use keratine_db_wire::CaFile;

use crate::{AsyncMySqlConnection, MySqlConnection};

/// Whether a connection uses TLS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    /// Never: the connection is plain TCP. The default, as before TLS existed here.
    Off,
    /// If the server offers it, with the same checks as `Required`; a plain connection if it doesn't.
    /// Whoever sits on the network can strip the offer, so this guards only against those who only listen.
    Preferred,
    /// Always: a server that doesn't offer TLS is refused.
    Required,
}

/// Where a MySQL server is and how to log in.
#[derive(Clone)]
pub struct MySqlOptions {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) user: String,
    pub(crate) password: String,
    pub(crate) database: Option<String>,
    pub(crate) connect_timeout: Duration,
    pub(crate) read_timeout: Option<Duration>,
    pub(crate) server_public_key: Option<String>,
    pub(crate) allow_public_key_retrieval: bool,
    pub(crate) tls: TlsMode,
    pub(crate) tls_ca: CaFile,
    pub(crate) tls_verify_host: bool,
    pub(crate) statement_cache: usize,
    pub(crate) fetch_size: Option<u32>,
    pub(crate) rewrite_batched_statements: bool,
}

// The password stays out of logs.
impl std::fmt::Debug for MySqlOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MySqlOptions {{ host: {:?}, port: {}, user: {:?}, database: {:?}, tls: {:?} }}",
            self.host, self.port, self.user, self.database, self.tls
        )
    }
}

impl MySqlOptions {
    pub fn new(host: &str, port: u16, user: &str, password: &str) -> MySqlOptions {
        MySqlOptions {
            host: String::from(host),
            port,
            user: String::from(user),
            password: String::from(password),
            database: None,
            connect_timeout: Duration::from_secs(10),
            read_timeout: None,
            server_public_key: None,
            allow_public_key_retrieval: false,
            tls: TlsMode::Off,
            tls_ca: CaFile::system(),
            tls_verify_host: true,
            statement_cache: 64,
            fetch_size: None,
            rewrite_batched_statements: false,
        }
    }

    /// Reads `mysql://user:password@host:port/database`. The port defaults to 3306, and the user and password may be
    /// percent-encoded. These options may follow a `?`, joined by `&`:
    ///
    /// - `allow_public_key_retrieval=true`;
    /// - `tls=off`, `tls=preferred` or `tls=required`;
    /// - `tls_ca=PATH`, a PEM file of the certificates to trust, percent-encoded; the system's bundle by default;
    /// - `tls_verify_host=false`, to check the server's chain but not that its certificate names the host; this and
    ///   `tls_ca` are an error without a `tls` that uses TLS, since the connection would be in plain text;
    /// - `connect_timeout=SECONDS`, how long to wait for the server each time while connecting and logging in; 10 by
    ///   default, and 0 is read as 1;
    /// - `read_timeout=SECONDS`, how long a statement may wait for the server each time that it reads, and each time that
    ///   the server takes no more of what it writes; without it, or with 0, for ever (see `read_timeout` for what becomes
    ///   of the statement, and why a web application should set it);
    /// - `statement_cache=N`, how many prepared statements each connection keeps (64 by default, 0 for none);
    /// - `fetch_size=N`, how many rows `query_each` fetches at a time from a server-side cursor; without it, or with 0,
    ///   it streams the whole result, as Connector/J's `useCursorFetch=true&defaultFetchSize=N` and
    ///   `setFetchSize(Integer.MIN_VALUE)` do;
    /// - `rewrite_batched_statements=true`, to send an INSERT batch of `execute_many` as statements of many rows.
    ///
    /// Any other option is an error that names it, and so is one with no `=`, since a misspelt `tls` that was ignored
    /// would connect in plain text. A URL copied from elsewhere drops what this driver doesn't have, such as
    /// `ssl-mode=REQUIRED` or PostgreSQL's `sslmode`, and says it as `tls=required`.
    pub fn from_url(url: &str) -> Result<MySqlOptions, DbError> {
        let bad = || DbError::usage("a MySQL URL looks like mysql://user:password@host:3306/database");
        let rest = url.strip_prefix("mysql://").ok_or_else(bad)?;
        let (rest, query) = split_options(rest)?;
        let (credentials, location) = match rest.rfind('@') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => ("", rest),
        };
        let (user, password) = match credentials.find(':') {
            Some(at) => (decode(&credentials[..at])?, decode(&credentials[at + 1..])?),
            None => (decode(credentials)?, String::new()),
        };
        let (address, database) = match location.find('/') {
            Some(at) => (&location[..at], Some(decode(&location[at + 1..])?)),
            None => (location, None),
        };
        let (host, port) = match address.rfind(':') {
            Some(at) => (&address[..at], address[at + 1..].parse::<u16>().map_err(|_| bad())?),
            None => (address, 3306),
        };
        if host.is_empty() || user.is_empty() {
            return Err(bad());
        }
        let mut options = MySqlOptions::new(host, port, &user, &password);
        options.database = database.filter(|name| !name.is_empty());
        let mut needs_tls = None;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = match pair.split_once('=') {
                Some((key, value)) => (key, value),
                None => return Err(DbError::usage(&format!("{} in a MySQL URL has no value; an option is written name=value", pair))),
            };
            match key {
                "allow_public_key_retrieval" => options.allow_public_key_retrieval = flag(key, value)?,
                "tls" => {
                    options.tls = match value {
                        "off" => TlsMode::Off,
                        "preferred" => TlsMode::Preferred,
                        "required" => TlsMode::Required,
                        _ => return Err(DbError::usage("tls in a MySQL URL is off, preferred or required")),
                    }
                }
                "connect_timeout" => options.connect_timeout = Duration::from_secs(seconds(key, value)?.max(1)),
                "read_timeout" => options = options.read_timeout(Duration::from_secs(seconds(key, value)?)),
                "tls_ca" => {
                    options.tls_ca = CaFile::named(&decode(value)?);
                    needs_tls = Some(key);
                }
                "tls_verify_host" => {
                    options.tls_verify_host = flag(key, value)?;
                    needs_tls = Some(key);
                }
                "fetch_size" => {
                    options.fetch_size = Some(value.parse().map_err(|_| DbError::usage("fetch_size in a MySQL URL is a count"))?)
                }
                "rewrite_batched_statements" => options.rewrite_batched_statements = flag(key, value)?,
                "statement_cache" => {
                    options.statement_cache =
                        value.parse().map_err(|_| DbError::usage("statement_cache in a MySQL URL is a count"))?
                }
                // Its value stays out of the message, since it may be a secret, and so may what follows an `&` in it, which
                // is why the first option that is wrong is the one named.
                _ => return Err(DbError::usage(&format!("a MySQL URL has no option {}; MySqlOptions::from_url lists those it has", key))),
            }
        }
        // After them all, since `tls` may come behind the others (#161).
        match needs_tls {
            Some(key) if options.tls == TlsMode::Off => {
                Err(DbError::usage(&format!("{} in a MySQL URL needs TLS, as tls=required", key)))
            }
            _ => Ok(options),
        }
    }

    pub fn database(mut self, name: &str) -> MySqlOptions {
        self.database = Some(String::from(name));
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> MySqlOptions {
        self.connect_timeout = timeout;
        self
    }

    /// How long a statement may wait for the server each time that it reads or writes; without one, or with zero, for
    /// ever, since a query may run long.
    ///
    /// A web application should set it, longer than its slowest statement: a server that goes silent otherwise holds the
    /// caller, which is one of the web server's workers, for ever. When it runs out, the caller gets
    /// `ErrorKind::Connection` and the pool closes the connection, but the server may not notice: it may still finish the
    /// statement, and outside a transaction keep what it changed, while an open transaction is rolled back. The limit is
    /// for each read, so a result that keeps coming may take longer.
    ///
    /// It bounds a write too, which waits once the server takes no more bytes and the socket's buffers are full, as they
    /// are in the middle of a large parameter or a batch: each 64 KiB has to go within the limit. The server never gets
    /// the whole of a statement whose write ran out, so it doesn't run that one.
    pub fn read_timeout(mut self, timeout: Duration) -> MySqlOptions {
        self.read_timeout = if timeout.is_zero() { None } else { Some(timeout) };
        self
    }

    /// The server's RSA public key, in PEM, for `caching_sha2_password`'s full authentication without TLS.
    pub fn server_public_key(mut self, pem: &str) -> MySqlOptions {
        self.server_public_key = Some(String::from(pem));
        self
    }

    /// Lets the driver ask the server for its RSA key. Whoever answers on the network can then read the password,
    /// so this is for a trusted network, such as a local container.
    pub fn allow_public_key_retrieval(mut self, is_allowed: bool) -> MySqlOptions {
        self.allow_public_key_retrieval = is_allowed;
        self
    }

    /// Whether to use TLS; `TlsMode::Off` by default.
    pub fn tls(mut self, mode: TlsMode) -> MySqlOptions {
        self.tls = mode;
        self
    }

    /// A PEM file of the certificates that the server's chain has to lead to, such as the `ca.pem` that MySQL makes
    /// for itself. Without one, the system's bundle (`kera_tls::SYSTEM_BUNDLE`) is used. With one and
    /// `TlsMode::Off`, the default, `open` is an error of kind `Usage`.
    ///
    /// The file is read at the first login over TLS, and again at the next one after it has changed, so a rotated CA takes no
    /// restart; the options' clones, a pool's among them, share what was read. A file that is missing or wrong fails the
    /// login, with an error of kind `Connection`.
    pub fn tls_ca_file(mut self, path: &str) -> MySqlOptions {
        self.tls_ca = CaFile::named(path);
        self
    }

    /// Whether the server's certificate has to name the host; on by default. MySQL's own generated certificates
    /// name no host, so a server that uses them needs this off, and then any certificate from the CA is accepted.
    pub fn tls_verify_host(mut self, verifies: bool) -> MySqlOptions {
        self.tls_verify_host = verifies;
        self
    }

    /// How many prepared statements each connection keeps for their next use, by their SQL text; 64 by default.
    /// The server's `max_prepared_stmt_count` bounds it too, and 0 closes each statement after its one use.
    pub fn statement_cache(mut self, count: usize) -> MySqlOptions {
        self.statement_cache = count;
        self
    }

    /// How many rows `query_each` fetches at a time from a server-side cursor, which MySQL keeps in a temporary table;
    /// 0, the default, streams the whole result instead, a row at a time, holding its locks until the last is read.
    pub fn fetch_size(mut self, rows: u32) -> MySqlOptions {
        self.fetch_size = if rows == 0 { None } else { Some(rows) };
        self
    }

    /// Whether `execute_many` sends an INSERT or REPLACE of one row as statements of many rows, `VALUES (…), (…)`,
    /// each as large as the server's max_allowed_packet takes; off by default. One statement of many rows takes
    /// longer to run and to replicate than one row, and the server reports no id for each row.
    pub fn rewrite_batched_statements(mut self, rewrites: bool) -> MySqlOptions {
        self.rewrite_batched_statements = rewrites;
        self
    }

    pub fn open(&self) -> Result<MySqlConnection, DbError> {
        self.open_within(Limit::ConnectTimeout(self.connect_timeout))
    }

    fn open_within(&self, limit: Limit) -> Result<MySqlConnection, DbError> {
        self.check()?;
        MySqlConnection::open(self, limit)
    }

    /// `open` as a future, for a connection whose calls are futures that wait on `reactor`. Dropped, it closes what it has
    /// opened.
    pub async fn open_async(&self, reactor: &Reactor) -> Result<AsyncMySqlConnection, DbError> {
        self.check()?;
        AsyncMySqlConnection::open(reactor, self, Limit::ConnectTimeout(self.connect_timeout)).await
    }

    fn check(&self) -> Result<(), DbError> {
        if self.tls_ca.path().is_some() && self.tls == TlsMode::Off {
            return Err(DbError::usage("tls_ca_file needs TLS, as tls(TlsMode::Required)"));
        }
        Ok(())
    }

    pub fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections: max_connections.max(1), ..PoolConfig::default() })
    }
}

impl Connect for MySqlOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()?))
    }

    fn connect_within(&self, limit: Duration) -> Result<Box<dyn Connection>, DbError> {
        // The error of one that runs out names the shorter of the two, which was in force.
        let limit = if limit < self.connect_timeout { Limit::AcquireTimeout(limit) } else { Limit::ConnectTimeout(self.connect_timeout) };
        Ok(Box::new(self.open_within(limit)?))
    }

    fn target(&self) -> DbTarget {
        DbTarget { system: String::from("mysql"), namespace: self.database.clone(), host: Some(self.host.clone()), port: Some(self.port) }
    }
}

impl AsyncConnect for MySqlOptions {
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        Box::pin(async move {
            let connection: Box<dyn AsyncConnection> = Box::new(self.open_async(reactor).await?);
            Ok(connection)
        })
    }
}

/// A number of seconds up to `u32::MAX`, since Linux reads one past `i64::MAX` as no time at all.
fn seconds(key: &str, value: &str) -> Result<u64, DbError> {
    match value.parse::<u32>() {
        Ok(seconds) => Ok(seconds as u64),
        Err(_) => Err(DbError::usage(&format!("{} in a MySQL URL is a number of seconds", key))),
    }
}

fn flag(key: &str, value: &str) -> Result<bool, DbError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(DbError::usage(&format!("{} in a MySQL URL is true or false", key))),
    }
}

fn decode(text: &str) -> Result<String, DbError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let high = (bytes[i + 1] as char).to_digit(16);
            let low = (bytes[i + 2] as char).to_digit(16);
            match (high, low) {
                (Some(high), Some(low)) => out.push((high * 16 + low) as u8),
                _ => return Err(DbError::usage("bad percent escape in the MySQL URL")),
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| DbError::usage("the MySQL URL is not UTF-8"))
}

static SCHEMES: [&str; 2] = ["mysql", "mariadb"];

/// The driver for `mysql://` URLs, and `mariadb://` ones, for `keratine_db::Drivers`.
#[derive(Clone, Copy, Debug, Default)]
pub struct MySqlDriver;

/// The options that `url` gives, by either of the schemes.
fn read_url(url: &str) -> Result<MySqlOptions, DbError> {
    match url.strip_prefix("mariadb://") {
        Some(rest) => MySqlOptions::from_url(&format!("mysql://{}", rest)),
        None => MySqlOptions::from_url(url),
    }
}

impl Driver for MySqlDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &SCHEMES
    }

    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        Ok(Box::new(read_url(url)?))
    }

    fn async_connector(&self, url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        Ok(Box::new(read_url(url)?))
    }
}
