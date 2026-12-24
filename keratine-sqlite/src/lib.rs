//! A `keratine_db` driver for SQLite, which is linked into the program from source.
//!
//! SQLite is C, so its calls are foreign: a verified program takes their contracts as axioms, and names this crate in
//! its `axioms`. The C side (`c/keratine_sqlite.c`) hands out handles as integers and copies text into slices, so
//! this side holds no raw pointer.
//!
//! Each connection keeps the statements it prepared, by their SQL text, with the names of their columns, so a
//! statement used again isn't parsed again; `statement_cache=0` in the URL turns that off.
//!
//! The connections that one `SqliteOptions` opens on a file take turns to write, in Rattle, before SQLite's own lock:
//! a writer waits on a condition variable and is woken when the writer before it commits, rather than sleeping in
//! SQLite's busy handler and trying again.

mod ffi;

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use keratine_db::{percent_decode, Connect, Connection, Database, DbError, DbTarget, Driver, ErrorKind, Fetch, Lock, PoolConfig, Row, TransactionOptions, Value};
use keratine_sqlite_sql::{holds_no_statement, may_update, refused_key, returning_integer, returning_rowid, starts_with_keyword};

const SQLITE_OK: i32 = 0;
/// SQL that SQLite can't prepare, and an error that an expression raises as it runs.
const SQLITE_ERROR: i64 = 1;
const SQLITE_ROW: i32 = 100;
const SQLITE_DONE: i32 = 101;

const SQLITE_INTEGER: i32 = 1;
const SQLITE_FLOAT: i32 = 2;
const SQLITE_TEXT: i32 = 3;
const SQLITE_BLOB: i32 = 4;

const SQLITE_BUSY: i32 = 5;
const SQLITE_TXN_WRITE: i32 = 2;

/// How long a new connection waits before it tries again to put a file in WAL mode that another is doing it to.
const WAL_RETRY_MILLIS: u64 = 1;

/// Where a database is and how each connection to it is set up.
///
/// The connections that these options open on a file, and on their clones, share one turn to write: a pool's
/// connections take turns, while connections from options made apart, or from another process, wait for each other
/// in SQLite's busy handler.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    path: String,
    busy_timeout: Duration,
    /// Whether each new connection puts the database in WAL mode, before `setup`.
    wal: bool,
    setup: Vec<String>,
    statement_cache: usize,
    /// `None` for a private in-memory database, which each connection has to itself.
    turn: Option<Arc<WriteTurn>>,
}

impl SqliteOptions {
    /// A database file, created if it is missing, in WAL mode with foreign keys enforced.
    pub fn file(path: &str) -> SqliteOptions {
        SqliteOptions {
            path: String::from(path),
            busy_timeout: Duration::from_secs(5),
            wal: true,
            setup: vec![String::from("PRAGMA foreign_keys = ON")],
            statement_cache: 64,
            turn: Some(Arc::new(WriteTurn::default())),
        }
    }

    /// A private in-memory database. Each connection has its own, so a pool over it has one connection.
    pub fn memory() -> SqliteOptions {
        SqliteOptions {
            path: String::from(":memory:"),
            busy_timeout: Duration::from_secs(5),
            wal: false,
            setup: vec![String::from("PRAGMA foreign_keys = ON")],
            statement_cache: 64,
            turn: None,
        }
    }

    /// How long a statement that writes waits for the turn to write, which another connection of these options holds
    /// until it commits, and then how long it waits for the lock of a connection from elsewhere, before it fails with
    /// SQLITE_BUSY, as `ErrorKind::Concurrency`.
    pub fn busy_timeout(mut self, timeout: Duration) -> SqliteOptions {
        self.busy_timeout = timeout;
        self
    }

    /// How many prepared statements each connection keeps, by their SQL text, for their next use: 64 by default, and 0
    /// to finalize each statement after its one use; `statement_cache=N` in a URL says the same.
    pub fn statement_cache(mut self, count: usize) -> SqliteOptions {
        self.statement_cache = count;
        self
    }

    /// A statement, such as a PRAGMA, that runs on each new connection.
    pub fn setup(mut self, sql: &str) -> SqliteOptions {
        self.setup.push(String::from(sql));
        self
    }

    pub fn open(&self) -> Result<SqliteConnection, DbError> {
        let mut code: i32 = 0;
        let handle = ffi::ksq_open(self.path.as_bytes(), &mut code);
        if code != SQLITE_OK || handle == 0 {
            let message = if handle == 0 { String::from("out of memory") } else { error_message(handle) };
            if handle != 0 {
                ffi::ksq_close(handle);
            }
            return Err(DbError::from_database(ErrorKind::Connection, code as i64, None, &format!("cannot open {}: {}", self.path, message)));
        }
        set_busy_timeout(handle, self.busy_timeout);
        let mut connection = SqliteConnection {
            handle,
            query_only: false,
            statements: Statements::new(self.statement_cache),
            prepares: 0,
            turn: self.turn.clone(),
            holds_turn: false,
            turn_timeout: self.busy_timeout,
        };
        if self.wal {
            connection.use_wal()?;
        }
        for sql in &self.setup {
            connection.execute_batch(sql)?;
        }
        Ok(connection)
    }

    /// Reads `sqlite:PATH`, `sqlite://PATH` or `sqlite::memory:`. The path is relative to the working directory
    /// unless it starts with `/`, as in `sqlite:///var/db/todo.db`, and may be percent-encoded, as `%3F` for a `?` in
    /// it. These options may follow a `?`, joined by `&`:
    ///
    /// - `statement_cache=N`, how many prepared statements each connection keeps (64 by default, 0 for none).
    ///
    /// A path that is one of SQLite's URI names, `file:` and the rest, as `sqlite:file:todo.db?mode=ro`, goes to SQLite
    /// as it was written, escapes and all, with every other option in its order, since SQLite reads that query itself:
    /// `mode`, `cache`, `immutable` and the like. With a plain name or `:memory:`, another option is an error, rather
    /// than ignored, so that a `mode=ro` meant for SQLite never opens a database to write; a URL copied from elsewhere
    /// drops it, or names its file with `file:`.
    pub fn from_url(url: &str) -> Result<SqliteOptions, DbError> {
        let rest = match url.split_once(':') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sqlite") => rest,
            _ => return Err(DbError::usage("an SQLite URL looks like sqlite:todo.db, sqlite:///var/db/todo.db or sqlite::memory:")),
        };
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let (path, query) = match rest.split_once('?') {
            Some((path, query)) => (path, query),
            None => (rest, ""),
        };
        if path.is_empty() {
            return Err(DbError::usage("an SQLite URL names a file, as sqlite:todo.db, or sqlite::memory:"));
        }
        // SQLite decodes the escapes of a URI name, its path and its query, itself, so one goes as it was written.
        let uri = path.get(..5).map_or(false, |start| start.eq_ignore_ascii_case("file:"));
        let mut name = if uri { String::from(path) } else { percent_decode(path)? };
        let mut statement_cache = None;
        let mut separator = '?';
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = match pair.split_once('=') {
                Some((key, value)) => (key, value),
                None => (pair, ""),
            };
            if key == "statement_cache" {
                let count = percent_decode(value)?.parse().map_err(|_| DbError::usage("statement_cache in an SQLite URL is a count"))?;
                statement_cache = Some(count);
            } else if uri {
                name.push(separator);
                name.push_str(pair);
                separator = '&';
            } else {
                return Err(DbError::usage(&format!("{} in an SQLite URL needs a file: name, as sqlite:file:todo.db?mode=ro", key)));
            }
        }
        let mut options = if name == ":memory:" { SqliteOptions::memory() } else { SqliteOptions::file(&name) };
        if let Some(count) = statement_cache {
            options.statement_cache = count;
        }
        Ok(options)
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
    /// The statements kept prepared on this connection, which only it runs.
    statements: Statements,
    /// How many times this connection has called `sqlite3_prepare`.
    prepares: u64,
    /// The turn to write that it shares with the other connections of its options, if the database has one.
    turn: Option<Arc<WriteTurn>>,
    /// It holds the turn: from the start of a statement that writes until no write transaction is open.
    holds_turn: bool,
    /// How long it waits for the turn: the busy timeout.
    turn_timeout: Duration,
}

impl Drop for SqliteConnection {
    /// Finalizes the statements it keeps, and then closes the connection that they belong to, which rolls back a
    /// transaction left open, and then gives back the turn to write if it held it.
    fn drop(&mut self) {
        self.statements.clear();
        ffi::ksq_close(self.handle);
        if self.holds_turn {
            self.holds_turn = false;
            if let Some(turn) = &self.turn {
                turn.give_back();
            }
        }
    }
}

/// The turn to write to one database file, which its connections take one at a time (#72).
///
/// SQLite lets one connection write at a time, and one that finds the database locked sleeps in its busy handler,
/// for 1 to 100 ms at a time, before it tries again; so with many connections, a write waited for milliseconds after
/// the one before it had finished. A connection takes this turn before it runs a statement that writes, holds it until
/// its write transaction has ended, and the next writer is woken when it gives it back.
///
/// SQLite's lock is still the one that keeps the database whole: the turn only orders the writers that share it, so
/// that they seldom meet that lock held.
#[derive(Debug, Default)]
struct WriteTurn {
    taken: Mutex<bool>,
    given_back: Condvar,
}

impl WriteTurn {
    /// Waits for the turn for at most `timeout`, and takes it; a writer that comes when it is free takes it at once,
    /// even before one that has been woken, so the turn is fast rather than fair.
    ///
    /// The lock's `unwrap`s can't fail: a lock is poisoned only by a panic that unwinds, and Rattle has no unwinding.
    fn take(&self, timeout: Duration) -> Result<(), DbError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut taken = self.taken.lock().unwrap();
        while *taken {
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                return Err(DbError::from_database(
                    ErrorKind::Concurrency,
                    SQLITE_BUSY as i64,
                    None,
                    "database is locked: another connection held the turn to write for longer than the busy timeout",
                ));
            }
            taken = self.given_back.wait_timeout(taken, left).unwrap().0;
        }
        *taken = true;
        Ok(())
    }

    /// Gives the turn back and wakes one writer that waits for it.
    fn give_back(&self) {
        *self.taken.lock().unwrap() = false;
        self.given_back.notify_one();
    }
}

/// Has SQLite's busy handler wait for another connection's lock for at most `timeout`.
fn set_busy_timeout(handle: usize, timeout: Duration) {
    ffi::ksq_busy_timeout(handle, timeout.as_millis().min(i32::MAX as u128) as i32);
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
///
/// It keeps the names of its columns, which every row of its results shares, from its first row on, and reads them
/// again only once SQLite has prepared it again for a new schema.
struct Statement {
    handle: usize,
    /// The names of the columns, once a run has stood on a row.
    columns: Option<Arc<Vec<String>>>,
    /// How many times SQLite had prepared the statement again when `columns` were read.
    reprepares: i32,
    /// How many times SQLite had prepared the statement again when `insert` found that its table has a rowid; `None`
    /// before it has.
    rowid_seen: Option<i32>,
}

impl Statement {
    fn new(handle: usize) -> Statement {
        Statement { handle, columns: None, reprepares: 0, rowid_seen: None }
    }

    /// The names of the columns, read from SQLite at a statement's first row and after SQLite has prepared it again,
    /// which `sqlite3_step` does by itself when the schema changed (SQLITE_SCHEMA): a column may have been added or
    /// renamed. A step has to have run, so that such a change has been taken in.
    fn columns(&mut self) -> Arc<Vec<String>> {
        let reprepares = ffi::ksq_stmt_reprepares(self.handle);
        if let Some(names) = &self.columns {
            if self.reprepares == reprepares {
                return names.clone();
            }
        }
        let names = Arc::new(column_names(self.handle));
        self.columns = Some(names.clone());
        self.reprepares = reprepares;
        names
    }
}

fn column_names(statement: usize) -> Vec<String> {
    let count = ffi::ksq_column_count(statement);
    let mut names = Vec::with_capacity(count.max(0) as usize);
    for column in 0..count {
        let length = ffi::ksq_column_name(statement, column, &mut []);
        let mut buffer = vec![0u8; length];
        ffi::ksq_column_name(statement, column, &mut buffer);
        names.push(String::from_utf8_lossy(&buffer).to_string());
    }
    names
}

/// SQLITE_CONSTRAINT, the primary code of a unique, primary key, foreign key, NOT NULL or CHECK violation.
const SQLITE_CONSTRAINT: i64 = 19;

/// Whether a failed run leaves its statement fit to keep: a constraint violation does, since it is the data's
/// failure, which SQLite reports at a step and undoes, and the statement is sound once reset.
fn keeps_statement(error: &DbError) -> bool {
    error.code().map_or(false, |code| code & 0xff == SQLITE_CONSTRAINT)
}

impl Drop for Statement {
    fn drop(&mut self) {
        ffi::ksq_finalize(self.handle);
    }
}

/// The statements that a connection keeps prepared, by their SQL text, so that a statement used again isn't parsed
/// again. At most `capacity` are kept, and the one used longest ago is finalized to make room.
///
/// A statement is taken out while it runs and put back, reset, once its run has succeeded or broken a constraint, so
/// one whose step failed otherwise is finalized rather than kept. The SQL text may come from input, so the map's
/// hasher has a random key.
struct Statements {
    by_sql: HashMap<String, Kept, RandomState>,
    capacity: usize,
    clock: u64,
}

struct Kept {
    statement: Statement,
    used: u64,
}

impl Statements {
    fn new(capacity: usize) -> Statements {
        Statements { by_sql: HashMap::with_hasher(RandomState::new()), capacity, clock: 0 }
    }

    /// Takes the statement kept for `sql` out of the cache, with its key, for one run.
    fn take(&mut self, sql: &str) -> Option<(String, Statement)> {
        let (key, kept) = self.by_sql.remove_entry(sql)?;
        Some((key, kept.statement))
    }

    /// Keeps `statement` for `sql`, finalizing the one used longest ago if the cache is full, or `statement` itself if
    /// the cache keeps none.
    fn keep(&mut self, sql: String, statement: Statement) {
        if self.capacity == 0 {
            return;
        }
        if self.by_sql.len() >= self.capacity {
            let oldest = self.by_sql.iter().min_by_key(|(_, kept)| kept.used).map(|(sql, _)| sql.clone());
            if let Some(oldest) = oldest {
                self.by_sql.remove(&oldest);
            }
        }
        self.clock += 1;
        self.by_sql.insert(sql, Kept { statement, used: self.clock });
    }

    /// Finalizes every statement kept.
    fn clear(&mut self) {
        self.by_sql.clear();
    }
}

/// Whether nothing but spaces, comments and `;` is left. Spaces that SQLite doesn't know, such as U+00A0, count at the
/// ends of the text.
fn is_blank(sql: &str) -> bool {
    holds_no_statement(sql.trim())
}

impl SqliteConnection {
    fn failure(&self) -> DbError {
        let code = ffi::ksq_extended_errcode(self.handle);
        DbError::from_database(kind_of(code), code as i64, None, &error_message(self.handle))
    }

    /// Prepares the first statement of `sql`, and returns how many bytes it took. `None` if there was none.
    /// `persistent` tells SQLite that the statement will be kept and used again.
    fn prepare(&mut self, sql: &str, persistent: bool) -> Result<(Option<Statement>, usize), DbError> {
        let mut consumed: usize = 0;
        let mut code: i32 = 0;
        self.prepares += 1;
        let handle = ffi::ksq_prepare(self.handle, sql.as_bytes(), persistent, &mut consumed, &mut code);
        if code != SQLITE_OK {
            if handle != 0 {
                ffi::ksq_finalize(handle);
            }
            return Err(self.failure());
        }
        let statement = if handle == 0 { None } else { Some(Statement::new(handle)) };
        Ok((statement, consumed.min(sql.len())))
    }

    /// Takes the statement kept for `sql`, or prepares it if none is kept, and binds `params` to it.
    /// The key comes with a statement that was kept, for `keep` to put it back under.
    fn prepare_one(&mut self, sql: &str, params: &[Value]) -> Result<(Statement, Option<String>), DbError> {
        let (statement, key) = match self.statements.take(sql) {
            Some((key, statement)) => (statement, Some(key)),
            None => (self.prepare_new(sql)?, None),
        };
        self.bind(&statement, params)?;
        Ok((statement, key))
    }

    /// Prepares the one statement of `sql`.
    fn prepare_new(&mut self, sql: &str) -> Result<Statement, DbError> {
        let persistent = self.statements.capacity > 0;
        let (statement, consumed) = self.prepare(sql, persistent)?;
        let statement = match statement {
            Some(statement) => statement,
            None => return Err(DbError::statement("the SQL holds no statement")),
        };
        if !sql.is_char_boundary(consumed) || !is_blank(&sql[consumed..]) {
            return Err(DbError::statement("the SQL holds more than one statement; use execute_batch for a script"));
        }
        Ok(statement)
    }

    /// Resets a statement whose run succeeded or broke a constraint, which ends its read of the database and lets go
    /// of its parameters, and keeps it for the next run of `sql`.
    fn keep(&mut self, sql: &str, key: Option<String>, statement: Statement) {
        if self.statements.capacity == 0 {
            return;
        }
        ffi::ksq_reset(statement.handle);
        self.statements.keep(key.unwrap_or_else(|| String::from(sql)), statement);
    }

    fn bind(&self, statement: &Statement, params: &[Value]) -> Result<(), DbError> {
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
        Ok(())
    }

    fn step(&self, statement: &Statement) -> Result<bool, DbError> {
        match ffi::ksq_step(statement.handle) {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            _ => Err(self.failure()),
        }
    }

    /// Steps `statement` through its rows to its end, reading none.
    fn step_to_end(&self, statement: &Statement) -> Result<(), DbError> {
        while self.step(statement)? {}
        Ok(())
    }

    /// Puts the database in WAL mode, if it can be and isn't yet, without the turn to write (#111).
    ///
    /// `sqlite3_stmt_readonly` says that this PRAGMA may write, but on a database in WAL mode already, as all but the
    /// first connection to it finds it, it writes nothing and takes no lock, so it doesn't wait for a writer.
    /// On a new file it takes SQLite's own lock. Of two connections that do so at once, from this process or another,
    /// one can fail with SQLITE_BUSY without a wait in the busy handler, since both hold a lock to read that neither
    /// can raise while the other does; it lets go of its own as it fails, and tries again until the busy timeout.
    fn use_wal(&mut self) -> Result<(), DbError> {
        let started = Instant::now();
        loop {
            match self.set_wal() {
                Err(error) if error.is_concurrency_failure() && started.elapsed() < self.turn_timeout => {
                    std::thread::sleep(Duration::from_millis(WAL_RETRY_MILLIS));
                }
                result => return result,
            }
        }
    }

    fn set_wal(&mut self) -> Result<(), DbError> {
        match self.prepare("PRAGMA journal_mode = WAL", false)?.0 {
            Some(statement) => self.step_to_end(&statement),
            None => Ok(()),
        }
    }

    /// Takes the turn to write before `statement` runs, if the database has one, this connection doesn't hold it, and
    /// the statement may write, as INSERT, UPDATE, DELETE, DDL and `BEGIN IMMEDIATE` may and SELECT, `BEGIN` and
    /// `COMMIT` don't, by `sqlite3_stmt_readonly`.
    fn take_turn_for(&mut self, statement: &Statement) -> Result<(), DbError> {
        if self.holds_turn || ffi::ksq_stmt_readonly(statement.handle) != 0 {
            return Ok(());
        }
        if let Some(turn) = &self.turn {
            turn.take(self.turn_timeout)?;
            self.holds_turn = true;
        }
        Ok(())
    }

    /// Gives the turn back once the connection holds no write transaction, as `sqlite3_txn_state` says: after a
    /// statement that wrote outside a transaction, after COMMIT or ROLLBACK, and after a write that failed before it
    /// took SQLite's lock. A transaction that wrote keeps it until it ends.
    fn give_turn_back(&mut self) {
        if !self.holds_turn || ffi::ksq_txn_state(self.handle) == SQLITE_TXN_WRITE {
            return;
        }
        self.holds_turn = false;
        if let Some(turn) = &self.turn {
            turn.give_back();
        }
    }

    /// Runs `sql` once with `params`: takes its statement, and the turn if it may write, and hands it to `body`, which
    /// steps it. A statement that `body` ran to a sound end, `Ok` whatever the caller's result inside, is kept, and so
    /// is one whose step broke a constraint; one whose step failed otherwise is finalized. Then the turn goes back,
    /// unless a write transaction is still open.
    fn run_statement<T, F>(&mut self, sql: &str, params: &[Value], body: F) -> Result<T, DbError>
    where
        F: FnOnce(&mut SqliteConnection, &mut Statement) -> Result<Result<T, DbError>, DbError>,
    {
        let (mut statement, key) = self.prepare_one(sql, params)?;
        if let Err(error) = self.take_turn_for(&statement) {
            self.keep(sql, key, statement);
            return Err(error);
        }
        let ran = body(self, &mut statement);
        let keeps = match &ran {
            Ok(_) => true,
            Err(error) => keeps_statement(error),
        };
        if keeps {
            self.keep(sql, key, statement);
        } else {
            drop(statement);
        }
        self.give_turn_back();
        match ran {
            Ok(result) => result,
            Err(error) => Err(error),
        }
    }

    /// The row that `statement` stands on. The columns' names are taken at the first row, once `sqlite3_step` has
    /// prepared a kept statement again if the schema changed, from those the statement keeps, and shared by the rows
    /// after it.
    fn row(&self, statement: &mut Statement, columns: &mut Option<Arc<Vec<String>>>) -> Row {
        let names = match columns {
            Some(names) => names.clone(),
            None => {
                let names = statement.columns();
                *columns = Some(names.clone());
                names
            }
        };
        let mut values = Vec::with_capacity(names.len());
        for column in 0..names.len() as i32 {
            values.push(self.column_value(statement, column));
        }
        Row::new(names, values)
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

impl SqliteConnection {
    /// How many times this connection has prepared a statement; a statement that it kept is run again without one.
    pub fn statements_prepared(&self) -> u64 {
        self.prepares
    }

    /// How many statements this connection keeps prepared now; at most `statement_cache`.
    pub fn cached_statements(&self) -> usize {
        self.statements.by_sql.len()
    }

    /// Runs one statement with no parameters and no rows, such as `BEGIN` or `SAVEPOINT keratine_1`, keeping it
    /// prepared for the next time.
    fn run(&mut self, sql: &str) -> Result<(), DbError> {
        self.run_statement(sql, &[], |connection, statement| connection.step_to_end(statement).map(Ok))
    }

    /// Whether the table of the INSERT `sql` has a rowid, as SQLite says by preparing it with its rowid returned.
    /// Nothing runs.
    fn sets_rowid(&mut self, sql: &str) -> Result<bool, DbError> {
        match self.prepare(&returning_rowid(sql), false) {
            Ok(_) => Ok(true),
            Err(error) if error.code() == Some(SQLITE_ERROR) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Runs the INSERT `sql` and returns the row id that SQLite reports, or `None`, with nothing run, if its table has
    /// no rowid, since SQLite would go on reporting an earlier insert's.
    ///
    /// A kept statement is asked about once. If the schema has changed since, SQLite prepares the statement again only
    /// inside its first step, so the table is asked about again after the run, when a row may be written already.
    fn insert_with_rowid(&mut self, sql: &str, params: &[Value]) -> Result<Option<i64>, DbError> {
        self.run_statement(sql, params, |connection, statement| {
            if statement.rowid_seen.is_none() {
                match connection.sets_rowid(sql) {
                    Ok(true) => statement.rowid_seen = Some(ffi::ksq_stmt_reprepares(statement.handle)),
                    Ok(false) => return Ok(Ok(None)),
                    Err(error) => return Ok(Err(error)),
                }
            }
            connection.step_to_end(statement)?;
            if ffi::ksq_changes(connection.handle) <= 0 {
                return Ok(Err(DbError::statement("the INSERT added no row")));
            }
            let id = ffi::ksq_last_insert_rowid(connection.handle);
            let reprepares = ffi::ksq_stmt_reprepares(statement.handle);
            if statement.rowid_seen != Some(reprepares) {
                statement.rowid_seen = None;
                match connection.sets_rowid(sql) {
                    Ok(true) => statement.rowid_seen = Some(reprepares),
                    Ok(false) => return Ok(Err(DbError::statement("the row was added, but its table has just been made again with no rowid, so its key isn't known"))),
                    Err(error) => return Ok(Err(error)),
                }
            }
            Ok(Ok(Some(id)))
        })
    }

    /// Runs the INSERT `sql` with its key returned, and gives the last row's; of its rows, none is an error. If the key is
    /// no integer or no column, SQLite undoes the statement.
    fn insert_returning(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let mut last = None;
        let ran = self.query_each(&returning_integer(sql, key), params, Fetch::Configured, &mut |row| {
            last = Some(row.get_at::<i64>(row.len().saturating_sub(1)));
            Ok(())
        });
        if let Err(error) = ran {
            return Err(match refused_key(error.message(), key) {
                Some(message) => DbError::from_database(error.kind(), error.code().unwrap_or(SQLITE_ERROR), None, &message),
                None => error,
            });
        }
        match last {
            Some(id) => id,
            None => Err(DbError::statement("the INSERT added no row")),
        }
    }

    /// Ends a transaction with `sql`, and lets the connection write again if the transaction was read-only.
    /// A ROLLBACK with no transaction open, after `INSERT OR ROLLBACK` ended it, has nothing to run and is no error, as
    /// on the other databases.
    fn end(&mut self, sql: &str) -> Result<(), DbError> {
        let is_over = sql == "ROLLBACK" && ffi::ksq_autocommit(self.handle) != 0;
        let ended = if is_over { Ok(()) } else { self.run(sql) };
        if self.query_only {
            self.query_only = false;
            self.run("PRAGMA query_only = OFF")?;
        }
        ended
    }
}

impl Connection for SqliteConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        self.run_statement(sql, params, |connection, statement| connection.step_to_end(statement).map(Ok))?;
        Ok(ffi::ksq_changes(self.handle).max(0) as u64)
    }

    /// The key is the row id that SQLite reports for the connection's last INSERT, whatever `key` names: an
    /// `INTEGER PRIMARY KEY` column is the row id under another name. Comments may stand before the INSERT.
    ///
    /// Two kinds of INSERT ask for the column `key` with `RETURNING` instead, since the last insert id then stays at an
    /// earlier insert's: one that may update a row in place of adding one, `ON CONFLICT … DO UPDATE` (#110), and one
    /// into a `WITHOUT ROWID` table (#120). Neither writes a row if the key is no integer or no column (#128).
    /// Of several rows, each way gives the last one's.
    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let inserts = starts_with_keyword(sql, "INSERT") || starts_with_keyword(sql, "REPLACE");
        if !inserts {
            return Err(DbError::usage("insert takes an INSERT or a REPLACE, whose new row has the key"));
        }
        if may_update(sql) {
            return self.insert_returning(sql, params, key);
        }
        if let Some(id) = self.insert_with_rowid(sql, params)? {
            return Ok(id);
        }
        self.insert_returning(sql, params, key)
    }

    /// SQLite runs every transaction as serializable, so each isolation level is already met.
    ///
    /// One that may write starts with `BEGIN IMMEDIATE`, which takes the turn to write and SQLite's write lock at
    /// once, and holds both until it ends, so that its first write never finds that another connection wrote since it
    /// began, which SQLite would refuse with SQLITE_BUSY at once, busy timeout or not.
    /// A read-only one starts with a plain `BEGIN`, which takes neither, and runs beside the writer in WAL mode; it
    /// turns `PRAGMA query_only` on until it ends, which makes SQLite refuse every change on this connection.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        if !options.read_only {
            return self.run("BEGIN IMMEDIATE");
        }
        self.run("PRAGMA query_only = ON")?;
        self.query_only = true;
        let begun = self.run("BEGIN");
        if begun.is_err() {
            self.query_only = false;
            self.run("PRAGMA query_only = OFF")?;
        }
        begun
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.end("COMMIT")
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.end("ROLLBACK")
    }

    /// `sqlite3_get_autocommit`, which knows of a transaction from its BEGIN on, where `sqlite3_txn_state` knows of it
    /// only once it has read or written.
    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(Some(ffi::ksq_autocommit(self.handle) == 0))
    }

    /// SQLite has no lock by name, so the lock is its write transaction, which shuts out every writer, in this process
    /// and others, whatever the name, and which SQLite rolls back when the process dies. It waits for the turn to write
    /// and then for SQLite's lock for `limit` in all, in place of the busy timeout.
    fn lock(&mut self, _name: &str, limit: Duration) -> Result<Lock, DbError> {
        let started = Instant::now();
        if let (Some(turn), false) = (&self.turn, self.holds_turn) {
            if turn.take(limit).is_err() {
                return Ok(Lock::Busy);
            }
            self.holds_turn = true;
        }
        set_busy_timeout(self.handle, limit.saturating_sub(started.elapsed()));
        let begun = self.run("BEGIN IMMEDIATE");
        set_busy_timeout(self.handle, self.turn_timeout);
        self.give_turn_back();
        match begun {
            Ok(()) => Ok(Lock::HeldByTransaction),
            Err(error) if error.is_concurrency_failure() => Ok(Lock::Busy),
            Err(error) => Err(error),
        }
    }

    /// The savepoints' statements are kept as any statement, by their SQL text, which holds the name that the pool
    /// gives each depth (`keratine_1`, `keratine_2`, …), so a connection keeps three of them for each depth it uses.
    fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.run(&format!("SAVEPOINT {}", name))
    }

    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.run(&format!("ROLLBACK TO SAVEPOINT {}", name))?;
        self.release_savepoint(name)
    }

    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.run(&format!("RELEASE SAVEPOINT {}", name))
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.run_statement(sql, params, |connection, statement| {
            let mut columns = None;
            let mut rows = Vec::new();
            while connection.step(statement)? {
                rows.push(connection.row(statement, &mut columns));
            }
            Ok(Ok(rows))
        })
    }

    /// SQLite runs in the process, so every way of fetching is the same: a row is read from the statement when it is
    /// handed over, and none are kept. A callback that stops the rows leaves the statement fit to keep.
    fn query_each(&mut self, sql: &str, params: &[Value], _fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        self.run_statement(sql, params, |connection, statement| {
            let mut columns = None;
            let mut rows = 0u64;
            while connection.step(statement)? {
                rows += 1;
                if let Err(error) = each(&connection.row(statement, &mut columns)) {
                    return Ok(Err(error));
                }
            }
            Ok(Ok(rows))
        })
    }

    /// A script's statements are prepared for one use each, and none is kept. Each takes the turn to write as it
    /// comes to it, if it may write, and a transaction that the script opens and writes in holds it until it ends.
    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut rest = sql;
        while !is_blank(rest) {
            let (statement, consumed) = self.prepare(rest, false)?;
            if let Some(statement) = statement {
                self.take_turn_for(&statement)?;
                let stepped = self.step_to_end(&statement);
                drop(statement);
                self.give_turn_back();
                stepped?;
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
