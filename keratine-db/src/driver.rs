use std::fmt;

use kera_async::Reactor;

use crate::{AsyncConnect, AsyncDatabase, Connect, Database, DbError, PoolConfig};

/// What turns a database URL into a connector, as a JDBC driver does: `keratine_sqlite::SqliteDriver` for
/// `sqlite:todo.db`, `keratine_mysql::MySqlDriver` for `mysql://…` and `keratine_postgres::PostgresDriver` for
/// `postgres://…`.
pub trait Driver: Send + Sync {
    /// The schemes of the URLs it reads, such as `["postgres", "postgresql"]`.
    fn schemes(&self) -> &'static [&'static str];

    /// The connector for `url`, whose scheme is one of `schemes`; the URL's options are the driver's to read.
    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError>;

    /// `connector` for an `AsyncDatabase`, from the same URL with the same options. The default refuses, for a driver with
    /// no async half.
    fn async_connector(&self, url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        let _ = url;
        Err(DbError::usage(&format!("the driver of {}: URLs has no async half; use a Database", self.schemes().first().copied().unwrap_or("these"))))
    }
}

/// The drivers that a program links, chosen among by a URL's scheme, so that moving to another database changes a
/// URL in the configuration and not the code:
///
/// ```ignore
/// let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver);
/// let db = drivers.open(&url, PoolConfig::default())?;   // sqlite:todo.db, mysql://…, postgres://…
/// ```
///
/// The program names every driver in code; the URL only picks one of those, as a path picks one of an app's routes.
#[derive(Default)]
pub struct Drivers {
    drivers: Vec<Box<dyn Driver>>,
}

impl Drivers {
    pub fn new() -> Drivers {
        Drivers { drivers: Vec::new() }
    }

    /// These drivers and `driver`, which takes the schemes it names from any driver added before it.
    pub fn with<D: Driver + 'static>(mut self, driver: D) -> Drivers {
        self.drivers.push(Box::new(driver));
        self
    }

    /// The schemes that some driver here reads, in the order the drivers were added.
    pub fn schemes(&self) -> Vec<&'static str> {
        let mut all = Vec::new();
        for driver in &self.drivers {
            for scheme in driver.schemes() {
                all.push(*scheme);
            }
        }
        all
    }

    fn driver_for(&self, scheme: &str) -> Option<&dyn Driver> {
        let mut found: Option<&dyn Driver> = None;
        for driver in &self.drivers {
            if driver.schemes().iter().any(|name| name.eq_ignore_ascii_case(scheme)) {
                found = Some(driver.as_ref());
            }
        }
        found
    }

    /// The driver that reads `url`, by its scheme.
    fn driver_of(&self, url: &str) -> Result<&dyn Driver, DbError> {
        let scheme = match scheme_of(url) {
            Some(scheme) => scheme,
            None => return Err(DbError::usage("a database URL starts with its scheme, such as sqlite:, mysql:// or postgres://")),
        };
        match self.driver_for(scheme) {
            Some(driver) => Ok(driver),
            None => Err(DbError::usage(&format!(
                "no driver reads {}: URLs; this program has drivers for {}",
                scheme,
                self.schemes().iter().map(|name| format!("{}:", name)).collect::<Vec<String>>().join(", ")
            ))),
        }
    }

    /// The connector for `url`, from the driver of its scheme.
    pub fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        self.driver_of(url)?.connector(url)
    }

    /// The connector for an `AsyncDatabase` over `url`; an error if its driver has no async half.
    pub fn async_connector(&self, url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        self.driver_of(url)?.async_connector(url)
    }

    /// A pool over the database that `url` names.
    pub fn open(&self, url: &str, config: PoolConfig) -> Result<Database, DbError> {
        Ok(Database::new(self.connector(url)?, config))
    }

    /// `open` for `async fn`s: a pool whose connections wait on `reactor`.
    pub fn open_async(&self, url: &str, reactor: &Reactor, config: PoolConfig) -> Result<AsyncDatabase, DbError> {
        Ok(AsyncDatabase::new(self.async_connector(url)?, reactor, config))
    }
}

/// The scheme of `url`: what comes before its first `:`, if that is a letter followed by letters, digits, `+`, `-`
/// or `.`, as RFC 3986 has it.
pub fn scheme_of(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') {
        Some(scheme)
    } else {
        None
    }
}

/// A server's URL taken apart, for a driver to read: `scheme://user:password@host:port/database?key=value&…`.
///
/// The user, the password, the database and the options' values are percent-decoded. A host may be an IPv6 address
/// in brackets, as `[::1]`.
#[derive(Clone, PartialEq, Eq)]
pub struct DbUrl {
    pub scheme: String,
    pub user: String,
    pub password: String,
    pub host: String,
    pub port: Option<u16>,
    pub database: Option<String>,
    /// The options after `?`, in order; one that came with no `=` has an empty value.
    pub options: Vec<(String, String)>,
    /// The first option that came with no `=`.
    valueless: Option<String>,
}

// The password and the options stay out of logs. An option's value may be a secret, as libSQL's token is, and so may its
// name be, where an `&` that wasn't escaped has cut one in two (#160).
impl fmt::Debug for DbUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "DbUrl {{ scheme: {:?}, user: {:?}, host: {:?}, port: {:?}, database: {:?}, options: {} }}",
            self.scheme, self.user, self.host, self.port, self.database, self.options.len()
        )
    }
}

impl DbUrl {
    /// Takes `url` apart. An error quotes nothing of it, since a password that isn't escaped may have been cut anywhere.
    pub fn parse(url: &str) -> Result<DbUrl, DbError> {
        let bad = |why: &str| DbError::usage(&format!("{}; a database URL looks like scheme://user:password@host:port/database", why));
        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) if scheme_of(url) == Some(scheme) => (scheme, rest),
            _ => return Err(bad("the URL has no scheme://")),
        };
        let (rest, query) = split_options(rest)?;
        let (credentials, location) = match rest.rfind('@') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => ("", rest),
        };
        let (user, password) = match credentials.split_once(':') {
            Some((user, password)) => (percent_decode(user)?, percent_decode(password)?),
            None => (percent_decode(credentials)?, String::new()),
        };
        let (address, database) = match location.split_once('/') {
            Some((address, database)) => (address, Some(percent_decode(database)?).filter(|name| !name.is_empty())),
            None => (location, None),
        };
        let (host, port) = if let Some(bracketed) = address.strip_prefix('[') {
            match bracketed.split_once(']') {
                Some((host, "")) => (host, None),
                Some((host, port)) => match port.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    None => return Err(bad("an IPv6 host is followed by its port after a colon")),
                },
                None => return Err(bad("an IPv6 host has no closing bracket")),
            }
        } else {
            match address.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (address, None),
            }
        };
        let port = match port {
            Some(port) => match port.parse::<u16>() {
                Ok(port) => Some(port),
                Err(_) => return Err(bad("the port is not a number up to 65535")),
            },
            None => None,
        };
        if host.is_empty() {
            return Err(bad("the URL names no host"));
        }
        let mut options = Vec::new();
        let mut valueless = None;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            match pair.split_once('=') {
                Some((key, value)) => options.push((String::from(key), percent_decode(value)?)),
                None => {
                    options.push((String::from(pair), String::new()));
                    if valueless.is_none() {
                        valueless = Some(String::from(pair));
                    }
                }
            }
        }
        Ok(DbUrl { scheme: String::from(scheme), user, password, host: String::from(host), port, database, options, valueless })
    }

    /// The first option that came with no `=`, as `flag` in `?flag&key=value`, for a driver whose options all have
    /// values to refuse.
    pub fn valueless_option(&self) -> Option<&str> {
        self.valueless.as_deref()
    }

    /// The value of the option `key`, the last if it is given more than once.
    pub fn option(&self, key: &str) -> Option<&str> {
        let mut found = None;
        for (name, value) in &self.options {
            if name == key {
                found = Some(value.as_str());
            }
        }
        found
    }
}

/// A database URL before its first `?`, and the options after it, for a driver that takes its URL apart itself.
///
/// An `@` after the `?` has to be escaped, so that a password with a `?` that isn't, as in `user:pa?ss@host`, is told
/// from options: it would be cut at the `?`, and its pieces taken for the host, the port and an option's name, which
/// messages quote.
pub fn split_options(url: &str) -> Result<(&str, &str), DbError> {
    let (address, options) = url.split_once('?').unwrap_or((url, ""));
    if options.contains('@') {
        return Err(DbError::usage(
            "a database URL has an @ after its first ?; write a ? in the user or the password as %3F, and an @ in an option as %40",
        ));
    }
    Ok((address, options))
}

/// Decodes `%XX` escapes; the result has to be UTF-8.
pub fn percent_decode(text: &str) -> Result<String, DbError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = bytes.get(i + 1).and_then(|&b| (b as char).to_digit(16));
            let low = bytes.get(i + 2).and_then(|&b| (b as char).to_digit(16));
            match (high, low) {
                (Some(high), Some(low)) => out.push((high * 16 + low) as u8),
                _ => return Err(DbError::usage("bad percent escape in the database URL")),
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| DbError::usage("the database URL is not UTF-8"))
}
