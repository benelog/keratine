use std::time::Duration;

use kera_async::Reactor;
use keratine_db::{AsyncConnect, AsyncConnection, Connect, Connection, Database, DbError, DbTarget, DbUrl, Driver, Limit, PoolConfig, Waiting};
use keratine_db_wire::CaFile;

use crate::{AsyncPostgresConnection, PostgresConnection};

/// Whether a connection uses TLS, by the names of libpq's `sslmode`.
///
/// Every mode that uses TLS checks the server's certificate chain, against `sslrootcert` or the system's bundle, since
/// a connection that encrypts to whoever answers protects nothing; unlike libpq's, `prefer` and `require` check the
/// host name too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SslMode {
    /// Plain TCP. The default, as for MySQL.
    Disable,
    /// TLS if the server agrees to it, plain TCP if it refuses. Whoever sits on the network can make it refuse.
    Prefer,
    /// TLS, with the chain and the host name checked.
    Require,
    /// TLS, with the chain checked but not the host name.
    VerifyCa,
    /// TLS, with the chain and the host name checked: the same as `Require` here.
    VerifyFull,
}

/// Where a PostgreSQL server is and how to log in.
#[derive(Clone)]
pub struct PostgresOptions {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) user: String,
    pub(crate) password: String,
    pub(crate) database: Option<String>,
    pub(crate) application_name: String,
    pub(crate) connect_timeout: Duration,
    pub(crate) read_timeout: Option<Duration>,
    pub(crate) ssl_mode: SslMode,
    pub(crate) ssl_root_cert: CaFile,
    pub(crate) statement_cache: usize,
    pub(crate) fetch_size: Option<u32>,
    pub(crate) rewrite_batched_inserts: bool,
}

// The password stays out of logs.
impl std::fmt::Debug for PostgresOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PostgresOptions {{ host: {:?}, port: {}, user: {:?}, database: {:?}, ssl_mode: {:?} }}",
            self.host, self.port, self.user, self.database, self.ssl_mode
        )
    }
}

fn bad_option(key: &str, what: &str) -> DbError {
    DbError::usage(&format!("{} in a PostgreSQL URL is {}", key, what))
}

/// A number of seconds up to `u32::MAX`, since Linux reads one past `i64::MAX` as no time at all.
fn seconds(key: &str, value: &str) -> Result<u64, DbError> {
    match value.parse::<u32>() {
        Ok(seconds) => Ok(seconds as u64),
        Err(_) => Err(bad_option(key, "a number of seconds")),
    }
}

impl PostgresOptions {
    pub fn new(host: &str, port: u16, user: &str, password: &str) -> PostgresOptions {
        PostgresOptions {
            host: String::from(host),
            port,
            user: String::from(user),
            password: String::from(password),
            database: None,
            application_name: String::from("keratine"),
            connect_timeout: Duration::from_secs(10),
            read_timeout: None,
            ssl_mode: SslMode::Disable,
            ssl_root_cert: CaFile::system(),
            statement_cache: 64,
            fetch_size: None,
            rewrite_batched_inserts: false,
        }
    }

    /// Reads `postgres://user:password@host:port/database` (or `postgresql://`). The port defaults to 5432, the
    /// database to the user's name as the server has it, and the user and password may be percent-encoded. These
    /// options may follow a `?`, joined by `&`:
    ///
    /// - `sslmode=disable`, `prefer`, `require`, `verify-ca` or `verify-full`;
    /// - `sslrootcert=PATH`, a PEM file of the certificates to trust; the system's bundle by default; an error without an
    ///   `sslmode` that uses TLS, since the connection would be in plain text;
    /// - `application_name=NAME`, what the server shows in `pg_stat_activity`; `keratine` by default;
    /// - `connect_timeout=SECONDS`, how long to wait for the server each time while connecting and logging in; 10 by
    ///   default, and 0 is read as 1;
    /// - `read_timeout=SECONDS`, how long a statement may wait for the server each time that it reads, and each time that
    ///   the server takes no more of what it writes; without it, or with 0, for ever (see `read_timeout` for what becomes
    ///   of the statement, and why a web application should set it);
    /// - `statement_cache=N`, how many parsed statements each connection keeps (64 by default, 0 for none);
    /// - `fetch_size=N`, how many rows `query_each` asks for at a time; without it, or with 0, the server sends the
    ///   whole result, which the driver still reads a row at a time; it works outside a transaction too;
    /// - `rewrite_batched_inserts=true`, to send an INSERT batch of `execute_many` as statements of many rows, as
    ///   PostgreSQL's JDBC driver does with `reWriteBatchedInserts=true`.
    ///
    /// Any other option is an error that names it, and so is one with no `=`, since a misspelt `sslmode` that was
    /// ignored would connect in plain text. A URL copied from elsewhere drops libpq's other options, such as
    /// `channel_binding=require`, which this driver can't promise.
    pub fn from_url(url: &str) -> Result<PostgresOptions, DbError> {
        let parts = DbUrl::parse(url)?;
        if parts.scheme != "postgres" && parts.scheme != "postgresql" {
            return Err(DbError::usage("a PostgreSQL URL looks like postgres://user:password@host:5432/database"));
        }
        if parts.user.is_empty() {
            return Err(DbError::usage("a PostgreSQL URL names its user, as postgres://user:password@host/database"));
        }
        let mut options = PostgresOptions::new(&parts.host, parts.port.unwrap_or(5432), &parts.user, &parts.password);
        options.database = parts.database.clone();
        for (key, value) in &parts.options {
            if value.is_empty() && parts.valueless_option() == Some(key.as_str()) {
                return Err(DbError::usage(&format!("{} in a PostgreSQL URL has no value; an option is written name=value", key)));
            }
            match key.as_str() {
                "sslmode" => {
                    options.ssl_mode = match value.as_str() {
                        "disable" => SslMode::Disable,
                        "prefer" => SslMode::Prefer,
                        "require" => SslMode::Require,
                        "verify-ca" => SslMode::VerifyCa,
                        "verify-full" => SslMode::VerifyFull,
                        _ => return Err(bad_option(key, "disable, prefer, require, verify-ca or verify-full")),
                    }
                }
                "sslrootcert" => options.ssl_root_cert = CaFile::named(value),
                "application_name" => options.application_name = value.clone(),
                "connect_timeout" => options.connect_timeout = Duration::from_secs(seconds(key, value)?.max(1)),
                "read_timeout" => options = options.read_timeout(Duration::from_secs(seconds(key, value)?)),
                "statement_cache" => options.statement_cache = value.parse().map_err(|_| bad_option(key, "a count"))?,
                "fetch_size" => options.fetch_size = Some(value.parse().map_err(|_| bad_option(key, "a count"))?),
                "rewrite_batched_inserts" => {
                    options.rewrite_batched_inserts = match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err(bad_option(key, "true or false")),
                    }
                }
                // Its value stays out of the message, since it may be a secret, and so may what follows an `&` in it, which
                // is why the first option that is wrong is the one named.
                _ => return Err(DbError::usage(&format!("a PostgreSQL URL has no option {}; PostgresOptions::from_url lists those it has", key))),
            }
        }
        // After them all, since the mode may come behind the file (#161).
        if options.ssl_root_cert.path().is_some() && options.ssl_mode == SslMode::Disable {
            return Err(DbError::usage("sslrootcert in a PostgreSQL URL needs an sslmode that uses TLS, such as sslmode=verify-full"));
        }
        Ok(options)
    }

    /// The database to connect to; the user's name by default.
    pub fn database(mut self, name: &str) -> PostgresOptions {
        self.database = Some(String::from(name));
        self
    }

    pub fn application_name(mut self, name: &str) -> PostgresOptions {
        self.application_name = String::from(name);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> PostgresOptions {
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
    pub fn read_timeout(mut self, timeout: Duration) -> PostgresOptions {
        self.read_timeout = if timeout.is_zero() { None } else { Some(timeout) };
        self
    }

    /// Whether to use TLS; `SslMode::Disable` by default.
    pub fn ssl_mode(mut self, mode: SslMode) -> PostgresOptions {
        self.ssl_mode = mode;
        self
    }

    /// A PEM file of the certificates that the server's chain has to lead to. Without one, the system's bundle is used.
    /// With one and no `ssl_mode` that uses TLS, `open` is an error of kind `Usage`.
    ///
    /// The file is read at the first login over TLS, and again at the next one after it has changed, so a rotated CA takes no
    /// restart; the options' clones, a pool's among them, share what was read. A file that is missing or wrong fails the
    /// login, with an error of kind `Connection`.
    pub fn ssl_root_cert(mut self, path: &str) -> PostgresOptions {
        self.ssl_root_cert = CaFile::named(path);
        self
    }

    /// How many parsed statements each connection keeps for their next use, by their SQL text; 64 by default, and 0
    /// parses each statement again for every use.
    pub fn statement_cache(mut self, count: usize) -> PostgresOptions {
        self.statement_cache = count;
        self
    }

    /// How many rows `query_each` asks the server for at a time, so that the server stops between them and a slow
    /// reader holds no more than that in the socket; 0, the default, has the server send the whole result at once.
    pub fn fetch_size(mut self, rows: u32) -> PostgresOptions {
        self.fetch_size = if rows == 0 { None } else { Some(rows) };
        self
    }

    /// Whether `execute_many` sends an INSERT of one row as statements of up to 128 rows, `VALUES (…), (…)`, in sizes
    /// that are powers of two, as PostgreSQL's JDBC driver does with `reWriteBatchedInserts=true`; off by default.
    /// The batch already goes in a few round trips without it; with it, the server also runs fewer statements.
    pub fn rewrite_batched_inserts(mut self, rewrites: bool) -> PostgresOptions {
        self.rewrite_batched_inserts = rewrites;
        self
    }

    pub fn open(&self) -> Result<PostgresConnection, DbError> {
        self.open_within(Limit::ConnectTimeout(self.connect_timeout))
    }

    fn open_within(&self, limit: Limit) -> Result<PostgresConnection, DbError> {
        self.check()?;
        PostgresConnection::open(self, limit)
    }

    /// `open` as a future, for a connection whose calls are futures that wait on `reactor`. Dropped, it closes what it has
    /// opened.
    pub async fn open_async(&self, reactor: &Reactor) -> Result<AsyncPostgresConnection, DbError> {
        self.check()?;
        AsyncPostgresConnection::open(reactor, self, Limit::ConnectTimeout(self.connect_timeout)).await
    }

    fn check(&self) -> Result<(), DbError> {
        if self.ssl_root_cert.path().is_some() && self.ssl_mode == SslMode::Disable {
            return Err(DbError::usage("ssl_root_cert needs an ssl_mode that uses TLS, such as SslMode::VerifyFull"));
        }
        Ok(())
    }

    pub fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections, ..PoolConfig::default() })
    }
}

impl Connect for PostgresOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()?))
    }

    fn connect_within(&self, limit: Duration) -> Result<Box<dyn Connection>, DbError> {
        // The error of one that runs out names the shorter of the two, which was in force.
        let limit = if limit < self.connect_timeout { Limit::AcquireTimeout(limit) } else { Limit::ConnectTimeout(self.connect_timeout) };
        Ok(Box::new(self.open_within(limit)?))
    }

    fn target(&self) -> DbTarget {
        DbTarget {
            system: String::from("postgresql"),
            namespace: Some(self.database.clone().unwrap_or_else(|| self.user.clone())),
            host: Some(self.host.clone()),
            port: Some(self.port),
        }
    }
}

impl AsyncConnect for PostgresOptions {
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        Box::pin(async move {
            let connection: Box<dyn AsyncConnection> = Box::new(self.open_async(reactor).await?);
            Ok(connection)
        })
    }
}

static SCHEMES: [&str; 2] = ["postgres", "postgresql"];

/// The driver for `postgres://` and `postgresql://` URLs, for `keratine_db::Drivers`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PostgresDriver;

impl Driver for PostgresDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &SCHEMES
    }

    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        Ok(Box::new(PostgresOptions::from_url(url)?))
    }

    fn async_connector(&self, url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        Ok(Box::new(PostgresOptions::from_url(url)?))
    }
}
