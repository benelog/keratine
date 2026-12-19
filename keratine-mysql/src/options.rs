use std::time::Duration;

use keratine_db::{Connect, Connection, Database, DbError, PoolConfig};

use crate::MySqlConnection;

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
}

// The password stays out of logs.
impl std::fmt::Debug for MySqlOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MySqlOptions {{ host: {:?}, port: {}, user: {:?}, database: {:?} }}", self.host, self.port, self.user, self.database)
    }
}

impl MySqlOptions {
    pub fn new(host: &str, port: u16, user: &str, password: &str) -> MySqlOptions {
        MySqlOptions {
            host: host.to_string(),
            port,
            user: user.to_string(),
            password: password.to_string(),
            database: None,
            connect_timeout: Duration::from_secs(10),
            read_timeout: None,
            server_public_key: None,
            allow_public_key_retrieval: false,
        }
    }

    /// Reads `mysql://user:password@host:port/database`. The port defaults to 3306, and the user and password may be
    /// percent-encoded. `?allow_public_key_retrieval=true` sets that option.
    pub fn from_url(url: &str) -> Result<MySqlOptions, DbError> {
        let bad = || DbError::connection("a MySQL URL looks like mysql://user:password@host:3306/database");
        let rest = url.strip_prefix("mysql://").ok_or_else(bad)?;
        let (rest, query) = match rest.find('?') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, ""),
        };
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
        for pair in query.split('&') {
            if pair == "allow_public_key_retrieval=true" {
                options.allow_public_key_retrieval = true;
            }
        }
        Ok(options)
    }

    pub fn database(mut self, name: &str) -> MySqlOptions {
        self.database = Some(name.to_string());
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> MySqlOptions {
        self.connect_timeout = timeout;
        self
    }

    /// How long a read may wait for the server; none by default, since a query may run long.
    pub fn read_timeout(mut self, timeout: Duration) -> MySqlOptions {
        self.read_timeout = Some(timeout);
        self
    }

    /// The server's RSA public key, in PEM, for `caching_sha2_password`'s full authentication without TLS.
    pub fn server_public_key(mut self, pem: &str) -> MySqlOptions {
        self.server_public_key = Some(pem.to_string());
        self
    }

    /// Lets the driver ask the server for its RSA key. Whoever answers on the network can then read the password,
    /// so this is for a trusted network, such as a local container.
    pub fn allow_public_key_retrieval(mut self, is_allowed: bool) -> MySqlOptions {
        self.allow_public_key_retrieval = is_allowed;
        self
    }

    pub fn open(&self) -> Result<MySqlConnection, DbError> {
        MySqlConnection::open(self)
    }

    pub fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections: max_connections.max(1), ..PoolConfig::default() })
    }
}

impl Connect for MySqlOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()?))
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
                _ => return Err(DbError::connection("bad percent escape in the MySQL URL")),
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| DbError::connection("the MySQL URL is not UTF-8"))
}
