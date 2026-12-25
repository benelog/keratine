use std::fmt;

/// What sort of failure a `DbError` is, as far as the application might act on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The connection couldn't be made, or broke; the pool drops it. The same call may work later.
    Connection,
    /// A UNIQUE or PRIMARY KEY constraint refused a row.
    UniqueViolation,
    /// A FOREIGN KEY constraint refused a change.
    ForeignKeyViolation,
    /// The transaction lost to another one: the database chose it as a deadlock's victim, couldn't order it with
    /// the others at its isolation level, or gave up waiting for a lock. Nothing is wrong with the statement, and the
    /// whole transaction, run again, may pass. Spring's `ConcurrencyFailureException`.
    Concurrency,
    /// The pool had no connection to give in time.
    PoolTimeout,
    /// A column's value didn't convert to the type asked for, or a named column doesn't exist.
    Conversion,
    /// The database refused the statement for another reason, such as a right that the role lacks.
    Statement,
    /// The program asked for something that can't be done, and nothing was sent to a database: a `:name` with no
    /// value, a URL that no driver reads, an option with a bad value. It is a bug or a bad configuration, as
    /// Spring's `InvalidDataAccessApiUsageException` is, and trying again changes nothing.
    Usage,
}

/// A failure from the database or from reading its results.
#[derive(Clone, Debug)]
pub struct DbError {
    kind: ErrorKind,
    message: String,
    code: Option<i64>,
    sql_state: Option<String>,
}

impl DbError {
    pub fn new(kind: ErrorKind, message: &str) -> DbError {
        DbError { kind, message: String::from(message), code: None, sql_state: None }
    }

    /// A failure that the database reported with its own error code, and an SQLSTATE if it has one.
    pub fn from_database(kind: ErrorKind, code: i64, sql_state: Option<&str>, message: &str) -> DbError {
        DbError { kind, message: String::from(message), code: Some(code), sql_state: sql_state.map(|s| String::from(s)) }
    }

    /// A failure that the database reported by its SQLSTATE alone, as PostgreSQL does.
    pub fn with_sql_state(kind: ErrorKind, sql_state: &str, message: &str) -> DbError {
        DbError { kind, message: String::from(message), code: None, sql_state: Some(String::from(sql_state)) }
    }

    pub fn connection(message: &str) -> DbError {
        DbError::new(ErrorKind::Connection, message)
    }

    pub fn conversion(message: &str) -> DbError {
        DbError::new(ErrorKind::Conversion, message)
    }

    pub fn statement(message: &str) -> DbError {
        DbError::new(ErrorKind::Statement, message)
    }

    pub fn usage(message: &str) -> DbError {
        DbError::new(ErrorKind::Usage, message)
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// The database's own error number, such as SQLite's extended result code or MySQL's error code.
    pub fn code(&self) -> Option<i64> {
        self.code
    }

    pub fn sql_state(&self) -> Option<&str> {
        match &self.sql_state {
            Some(state) => Some(state),
            None => None,
        }
    }

    pub fn is_unique_violation(&self) -> bool {
        self.kind == ErrorKind::UniqueViolation
    }

    /// Whether the transaction lost to another one, so that running the whole of it again may pass.
    pub fn is_concurrency_failure(&self) -> bool {
        self.kind == ErrorKind::Concurrency
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.code, &self.sql_state) {
            (Some(code), Some(state)) => write!(f, "{} (code {}, SQLSTATE {})", self.message, code, state),
            (Some(code), None) => write!(f, "{} (code {})", self.message, code),
            _ => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for DbError {}
