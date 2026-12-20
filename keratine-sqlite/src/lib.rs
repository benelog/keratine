//! A `keratine_db` driver for SQLite, which is linked into the program from source.
//!
//! SQLite is C, so its calls are foreign: a verified program takes their contracts as axioms, and names this crate in
//! its `axioms`. The C side (`c/keratine_sqlite.c`) hands out handles as integers and copies text into slices, so
//! this side holds no raw pointer.

mod ffi;

use std::sync::Arc;
use std::time::Duration;

use keratine_db::{percent_decode, Connect, Connection, Database, DbError, DbTarget, Driver, ErrorKind, Fetch, PoolConfig, Row, TransactionOptions, Value};

const SQLITE_OK: i32 = 0;
const SQLITE_ROW: i32 = 100;
const SQLITE_DONE: i32 = 101;

const SQLITE_INTEGER: i32 = 1;
const SQLITE_FLOAT: i32 = 2;
const SQLITE_TEXT: i32 = 3;
const SQLITE_BLOB: i32 = 4;

/// Where a database is and how each connection to it is set up.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    path: String,
    busy_timeout: Duration,
    setup: Vec<String>,
}

impl SqliteOptions {
    /// A database file, created if it is missing, in WAL mode with foreign keys enforced.
    pub fn file(path: &str) -> SqliteOptions {
        SqliteOptions {
            path: path.to_string(),
            busy_timeout: Duration::from_secs(5),
            setup: vec!["PRAGMA journal_mode = WAL".to_string(), "PRAGMA foreign_keys = ON".to_string()],
        }
    }

    /// A private in-memory database. Each connection has its own, so a pool over it has one connection.
    pub fn memory() -> SqliteOptions {
        SqliteOptions { path: ":memory:".to_string(), busy_timeout: Duration::from_secs(5), setup: vec!["PRAGMA foreign_keys = ON".to_string()] }
    }

    /// How long a statement waits for another connection's lock before it fails with SQLITE_BUSY.
    pub fn busy_timeout(mut self, timeout: Duration) -> SqliteOptions {
        self.busy_timeout = timeout;
        self
    }

    /// A statement, such as a PRAGMA, that runs on each new connection.
    pub fn setup(mut self, sql: &str) -> SqliteOptions {
        self.setup.push(sql.to_string());
        self
    }

    pub fn open(&self) -> Result<SqliteConnection, DbError> {
        let mut code: i32 = 0;
        let handle = ffi::ksq_open(self.path.as_bytes(), &mut code);
        if code != SQLITE_OK || handle == 0 {
            let message = if handle == 0 { "out of memory".to_string() } else { error_message(handle) };
            if handle != 0 {
                ffi::ksq_close(handle);
            }
            return Err(DbError::from_database(ErrorKind::Connection, code as i64, None, &format!("cannot open {}: {}", self.path, message)));
        }
        let millis = self.busy_timeout.as_millis().min(i32::MAX as u128) as i32;
        ffi::ksq_busy_timeout(handle, millis);
        let mut connection = SqliteConnection { handle, query_only: false };
        for sql in &self.setup {
            connection.execute_batch(sql)?;
        }
        Ok(connection)
    }

    /// Reads `sqlite:PATH`, `sqlite://PATH` or `sqlite::memory:`. The path is relative to the working directory
    /// unless it starts with `/`, as in `sqlite:///var/db/todo.db`, and may be percent-encoded.
    pub fn from_url(url: &str) -> Result<SqliteOptions, DbError> {
        let rest = match url.split_once(':') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sqlite") => rest,
            _ => return Err(DbError::usage("an SQLite URL looks like sqlite:todo.db, sqlite:///var/db/todo.db or sqlite::memory:")),
        };
        let path = rest.strip_prefix("//").unwrap_or(rest);
        if path.is_empty() {
            return Err(DbError::usage("an SQLite URL names a file, as sqlite:todo.db, or sqlite::memory:"));
        }
        let path = percent_decode(path)?;
        Ok(if path == ":memory:" { SqliteOptions::memory() } else { SqliteOptions::file(&path) })
    }

    /// A pool over this database: one connection for `memory()`, and `max_connections` for a file.
    pub fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections, ..PoolConfig::default() })
    }
}

static SCHEMES: [&str; 1] = ["sqlite"];

/// The driver for `sqlite:` URLs, for `keratine_db::Drivers`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SqliteDriver;

impl Driver for SqliteDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &SCHEMES
    }

    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        Ok(Box::new(SqliteOptions::from_url(url)?))
    }
}

impl Connect for SqliteOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()?))
    }

    fn target(&self) -> DbTarget {
        DbTarget { namespace: Some(self.path.clone()), ..DbTarget::new("sqlite") }
    }

    /// A private in-memory database is one per connection, so a pool over it has one.
    fn connection_limit(&self) -> Option<usize> {
        if self.path == ":memory:" { Some(1) } else { None }
    }
}

/// One connection to an SQLite database.
pub struct SqliteConnection {
    handle: usize,
    /// A read-only transaction is open, so `PRAGMA query_only` is on until it ends.
    query_only: bool,
}

impl Drop for SqliteConnection {
    fn drop(&mut self) {
        ffi::ksq_close(self.handle);
    }
}

fn error_message(handle: usize) -> String {
    let mut buffer = vec![0u8; 512];
    let length = ffi::ksq_errmsg(handle, &mut buffer);
    buffer.truncate(length.min(512));
    String::from_utf8_lossy(&buffer).to_string()
}

fn kind_of(code: i32) -> ErrorKind {
    match code {
        // SQLITE_CONSTRAINT_UNIQUE and SQLITE_CONSTRAINT_PRIMARYKEY
        2067 | 1555 => ErrorKind::UniqueViolation,
        // SQLITE_CONSTRAINT_FOREIGNKEY
        787 => ErrorKind::ForeignKeyViolation,
        // SQLITE_BUSY and SQLITE_LOCKED, with their extended codes such as SQLITE_BUSY_SNAPSHOT: another connection
        // holds the lock, and held it for longer than the busy timeout.
        _ if code & 0xff == 5 || code & 0xff == 6 => ErrorKind::Concurrency,
        // SQLITE_CANTOPEN, SQLITE_NOTADB, SQLITE_IOERR
        14 | 26 => ErrorKind::Connection,
        _ if code & 0xff == 10 => ErrorKind::Connection,
        _ => ErrorKind::Statement,
    }
}

/// A prepared statement, finalized when dropped, on every path out.
struct Statement {
    handle: usize,
}

impl Drop for Statement {
    fn drop(&mut self) {
        ffi::ksq_finalize(self.handle);
    }
}

fn is_blank(sql: &str) -> bool {
    sql.trim().trim_matches(';').trim().is_empty()
}

impl SqliteConnection {
    fn failure(&self) -> DbError {
        let code = ffi::ksq_extended_errcode(self.handle);
        DbError::from_database(kind_of(code), code as i64, None, &error_message(self.handle))
    }

    /// Prepares the first statement of `sql`, and returns how many bytes it took. `None` if there was none.
    fn prepare(&self, sql: &str) -> Result<(Option<Statement>, usize), DbError> {
        let mut consumed: usize = 0;
        let mut code: i32 = 0;
        let handle = ffi::ksq_prepare(self.handle, sql.as_bytes(), &mut consumed, &mut code);
        if code != SQLITE_OK {
            if handle != 0 {
                ffi::ksq_finalize(handle);
            }
            return Err(self.failure());
        }
        let statement = if handle == 0 { None } else { Some(Statement { handle }) };
        Ok((statement, consumed.min(sql.len())))
    }

    /// Prepares the one statement of `sql` and binds `params` to it.
    fn prepare_one(&self, sql: &str, params: &[Value]) -> Result<Statement, DbError> {
        let (statement, consumed) = self.prepare(sql)?;
        let statement = match statement {
            Some(statement) => statement,
            None => return Err(DbError::statement("the SQL holds no statement")),
        };
        if !sql.is_char_boundary(consumed) || !is_blank(&sql[consumed..]) {
            return Err(DbError::statement("the SQL holds more than one statement; use execute_batch for a script"));
        }
        let expected = ffi::ksq_bind_parameter_count(statement.handle);
        if expected as usize != params.len() {
            return Err(DbError::statement(&format!("the statement has {} parameters, but {} were given", expected, params.len())));
        }
        for (i, param) in params.iter().enumerate() {
            let index = (i + 1) as i32;
            let code = match param {
                Value::Null => ffi::ksq_bind_null(statement.handle, index),
                Value::Int(value) => ffi::ksq_bind_int64(statement.handle, index, *value),
                Value::Float(value) => ffi::ksq_bind_double(statement.handle, index, *value),
                Value::Text(value) => ffi::ksq_bind_text(statement.handle, index, value.as_bytes()),
                Value::Blob(value) => ffi::ksq_bind_blob(statement.handle, index, value),
            };
            if code != SQLITE_OK {
                return Err(self.failure());
            }
        }
        Ok(statement)
    }

    fn step(&self, statement: &Statement) -> Result<bool, DbError> {
        match ffi::ksq_step(statement.handle) {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            _ => Err(self.failure()),
        }
    }

    fn column_names(&self, statement: &Statement) -> Vec<String> {
        let count = ffi::ksq_column_count(statement.handle);
        let mut names = Vec::with_capacity(count.max(0) as usize);
        for column in 0..count {
            let length = ffi::ksq_column_name(statement.handle, column, &mut []);
            let mut buffer = vec![0u8; length];
            ffi::ksq_column_name(statement.handle, column, &mut buffer);
            names.push(String::from_utf8_lossy(&buffer).to_string());
        }
        names
    }

    fn column_value(&self, statement: &Statement, column: i32) -> Value {
        match ffi::ksq_column_type(statement.handle, column) {
            SQLITE_INTEGER => Value::Int(ffi::ksq_column_int64(statement.handle, column)),
            SQLITE_FLOAT => Value::Float(ffi::ksq_column_double(statement.handle, column)),
            SQLITE_TEXT => {
                let length = ffi::ksq_column_text(statement.handle, column, &mut []);
                let mut buffer = vec![0u8; length];
                ffi::ksq_column_text(statement.handle, column, &mut buffer);
                match String::from_utf8(buffer) {
                    Ok(text) => Value::Text(text),
                    Err(error) => Value::Blob(error.into_bytes()),
                }
            }
            SQLITE_BLOB => {
                let length = ffi::ksq_column_blob(statement.handle, column, &mut []);
                let mut buffer = vec![0u8; length];
                ffi::ksq_column_blob(statement.handle, column, &mut buffer);
                Value::Blob(buffer)
            }
            _ => Value::Null,
        }
    }
}

fn starts_with_keyword(sql: &str, keyword: &str) -> bool {
    let trimmed = sql.trim_start();
    trimmed.len() >= keyword.len() && trimmed[..keyword.len()].eq_ignore_ascii_case(keyword)
}

impl SqliteConnection {
    /// Ends a transaction with `sql`, and lets the connection write again if the transaction was read-only.
    fn end(&mut self, sql: &str) -> Result<(), DbError> {
        let ended = self.execute_batch(sql);
        if self.query_only {
            self.query_only = false;
            self.execute_batch("PRAGMA query_only = OFF")?;
        }
        ended
    }
}

impl Connection for SqliteConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        let statement = self.prepare_one(sql, params)?;
        while self.step(&statement)? {}
        drop(statement);
        Ok(ffi::ksq_changes(self.handle).max(0) as u64)
    }

    /// The key is the row id that SQLite reports for the connection's last INSERT, whatever `key` names: an
    /// `INTEGER PRIMARY KEY` column is the row id under another name.
    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        let inserts = starts_with_keyword(sql, "INSERT") || starts_with_keyword(sql, "REPLACE");
        if !inserts {
            return Err(DbError::usage("insert takes an INSERT or a REPLACE, whose new row has the key"));
        }
        if self.execute(sql, params)? == 0 {
            return Err(DbError::statement("the INSERT added no row"));
        }
        Ok(ffi::ksq_last_insert_rowid(self.handle))
    }

    /// SQLite runs every transaction as serializable, so each isolation level is already met. A read-only one turns
    /// `PRAGMA query_only` on until it ends, which makes SQLite refuse every change on this connection.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        if !options.read_only {
            return self.execute_batch("BEGIN");
        }
        self.execute_batch("PRAGMA query_only = ON")?;
        self.query_only = true;
        let begun = self.execute_batch("BEGIN");
        if begun.is_err() {
            self.query_only = false;
            self.execute_batch("PRAGMA query_only = OFF")?;
        }
        begun
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.end("COMMIT")
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.end("ROLLBACK")
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        let statement = self.prepare_one(sql, params)?;
        let columns = Arc::new(self.column_names(&statement));
        let count = columns.len() as i32;
        let mut rows = Vec::new();
        while self.step(&statement)? {
            let mut values = Vec::with_capacity(columns.len());
            for column in 0..count {
                values.push(self.column_value(&statement, column));
            }
            rows.push(Row::new(columns.clone(), values));
        }
        Ok(rows)
    }

    /// SQLite runs in the process, so every way of fetching is the same: a row is read from the statement when it is
    /// handed over, and none are kept.
    fn query_each(&mut self, sql: &str, params: &[Value], _fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        let statement = self.prepare_one(sql, params)?;
        let columns = Arc::new(self.column_names(&statement));
        let count = columns.len() as i32;
        let mut rows = 0u64;
        while self.step(&statement)? {
            let mut values = Vec::with_capacity(columns.len());
            for column in 0..count {
                values.push(self.column_value(&statement, column));
            }
            rows += 1;
            each(&Row::new(columns.clone(), values))?;
        }
        Ok(rows)
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut rest = sql;
        while !is_blank(rest) {
            let (statement, consumed) = self.prepare(rest)?;
            if let Some(statement) = statement {
                while self.step(&statement)? {}
            }
            if consumed == 0 || !rest.is_char_boundary(consumed) {
                break;
            }
            rest = &rest[consumed..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
