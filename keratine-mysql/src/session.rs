//! What a connection says to the server and what it takes for the answer, once for both halves of the driver, as futures
//! that wait for nothing but the connection's `Wire`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::sync::Arc;

use kera_async::Reactor;
use kera_tls::{TlsConfig, TrustAnchors};
use keratine_db::{DbError, ErrorKind, Fetch, Limit, Lock, Row, TransactionOptions, Value};
use keratine_db_wire::Wire;

use crate::auth::{self, CACHING_SHA2};
use crate::batch;
use crate::fields::put_lenenc_bytes;
use crate::packet::{broken, Channel};
use crate::protocol::*;
use crate::replies::{self, Column, Done};
use crate::rows;
use crate::{MySqlOptions, TlsMode};

/// One session with a MySQL server: what each method of a connection sends and what it takes for the answer, for
/// `MySqlConnection`, which blocks, and `AsyncMySqlConnection`, whose calls are futures, alike.
pub(crate) struct Session {
    channel: Channel,
    capabilities: u32,
    server_version: String,
    /// The status flags of the server's last reply, or `None` after an error, which carries none.
    status: Option<u16>,
    statements: Statements,
    /// How `query_each` reads rows when its caller leaves it to the options: a cursor if `fetch_size` is set.
    fetch: Fetch,
    /// Whether `execute_many` sends an INSERT's rows as one statement.
    rewrites_batches: bool,
    /// The server's max_allowed_packet, read the first time a batch is rewritten.
    max_packet: Option<usize>,
    /// `read_timeout`, which holds each wait of a statement for the server, and which a check of the connection sets aside.
    limit: Option<Limit>,
    /// The database that the URL names, for the names of its locks.
    database: String,
}

/// ER_UNKNOWN_STMT_HANDLER: the server no longer has a statement that the cache holds.
const UNKNOWN_STATEMENT: i64 = 1243;
/// ER_NEED_REPREPARE: a statement has to be prepared again, as after its tables changed in some ways.
const NEED_REPREPARE: i64 = 1615;
/// ER_MAX_PREPARED_STMT_COUNT_REACHED: the server holds as many statements as `max_prepared_stmt_count` allows.
const TOO_MANY_STATEMENTS: i64 = 1461;

/// What one command returned: a count, or the head of a result set, whose rows went to a `Rows`.
enum Reply {
    Done(Done),
    Rows(ResultSet),
}

/// A result set's columns, and the status that ended its rows.
struct ResultSet {
    columns: Vec<Column>,
    names: Arc<Vec<String>>,
    status: u16,
}

/// Where the rows of a reply go as they are read.
///
/// It is a trait and no `dyn`, since what the plain half hands rows to need not be `Send`, and a future that holds it, as
/// the async half's does, has to be.
trait Rows {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>);

    /// Whether the rest of the rows is of no use.
    fn has_failed(&self) -> bool {
        false
    }
}

/// Read and dropped, as the results after the first are.
struct Discard;

impl Rows for Discard {
    fn take(&mut self, _names: &Arc<Vec<String>>, _values: Vec<Value>) {}
}

/// Kept, for `query`.
struct Keep {
    rows: Vec<Row>,
}

impl Rows for Keep {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>) {
        self.rows.push(Row::new(names.clone(), values));
    }
}

/// Handed to a callback one at a time and dropped, for `query_each`. After the callback's first error, the rest are read
/// and dropped, so that the connection stays in step with the server.
struct Each<F> {
    each: F,
    count: u64,
    failed: Option<DbError>,
}

impl<F: FnMut(&Row) -> Result<(), DbError>> Rows for Each<F> {
    fn take(&mut self, names: &Arc<Vec<String>>, values: Vec<Value>) {
        if self.failed.is_none() {
            self.count += 1;
            if let Err(error) = (self.each)(&Row::new(names.clone(), values)) {
                self.failed = Some(error);
            }
        }
    }

    fn has_failed(&self) -> bool {
        self.failed.is_some()
    }
}

#[derive(Clone, Copy)]
struct Prepared {
    id: u32,
    parameters: usize,
}

/// The statements that a connection keeps prepared, by their SQL text, so that a statement used again skips
/// COM_STMT_PREPARE. At most `capacity` are kept, and the one used longest ago is closed to make room.
/// The SQL text may come from input, so the map's hasher has a random key.
struct Statements {
    by_sql: HashMap<String, Kept, RandomState>,
    capacity: usize,
    clock: u64,
}

struct Kept {
    prepared: Prepared,
    used: u64,
}

impl Statements {
    fn new(capacity: usize) -> Statements {
        Statements { by_sql: HashMap::with_hasher(RandomState::new()), capacity, clock: 0 }
    }

    fn get(&mut self, sql: &str) -> Option<Prepared> {
        self.clock += 1;
        let clock = self.clock;
        let kept = self.by_sql.get_mut(sql)?;
        kept.used = clock;
        Some(kept.prepared)
    }

    /// Keeps `prepared` for `sql`, and returns the statement that it pushed out, which the server should close.
    fn keep(&mut self, sql: &str, prepared: Prepared) -> Option<Prepared> {
        let mut evicted = None;
        if self.by_sql.len() >= self.capacity {
            let oldest = self.by_sql.iter().min_by_key(|(_, kept)| kept.used).map(|(sql, _)| sql.clone());
            if let Some(oldest) = oldest {
                evicted = self.by_sql.remove(&oldest).map(|kept| kept.prepared);
            }
        }
        self.clock += 1;
        self.by_sql.insert(String::from(sql), Kept { prepared, used: self.clock });
        evicted
    }

    fn forget(&mut self, sql: &str) {
        self.by_sql.remove(sql);
    }

    /// Empties the cache, and returns the statements that the server should close.
    fn drain(&mut self) -> Vec<Prepared> {
        let all = self.by_sql.values().map(|kept| kept.prepared).collect();
        self.by_sql.clear();
        all
    }
}

struct Handshake {
    capabilities: u32,
    scramble: Vec<u8>,
    plugin: String,
    server_version: String,
}

fn parse_handshake(payload: &[u8]) -> Result<Handshake, DbError> {
    if payload.first() == Some(&0xff) {
        return Err(parse_err(payload));
    }
    let replies::Greeting { protocol, server_version, capabilities, scramble, plugin } = replies::parse_greeting(payload)?;
    if protocol != 10 {
        return Err(broken("the server speaks a MySQL protocol other than version 10"));
    }
    if capabilities & CLIENT_PROTOCOL_41 == 0 {
        return Err(broken("the server is older than MySQL 4.1"));
    }
    let plugin = match plugin {
        Some(name) => String::from_utf8_lossy(&name).to_string(),
        None => String::from(auth::NATIVE),
    };
    Ok(Handshake { capabilities, scramble, plugin, server_version: String::from_utf8_lossy(&server_version).to_string() })
}

impl Session {
    /// Connects and logs in, holding each wait on the way to `limit`: on `reactor` if there is one, and otherwise inside the
    /// call, so that this and every other future of the session is ready at its first poll.
    pub(crate) async fn open(reactor: Option<&Reactor>, options: &MySqlOptions, limit: Limit) -> Result<Session, DbError> {
        let mut channel = Channel::new(Wire::connect(reactor, "MySQL", &options.host, options.port, limit).await?);

        let handshake = parse_handshake(&channel.read_packet().await?)?;
        let mut wanted = CLIENT_LONG_PASSWORD
            | CLIENT_LONG_FLAG
            | CLIENT_PROTOCOL_41
            | CLIENT_TRANSACTIONS
            | CLIENT_SECURE_CONNECTION
            | CLIENT_MULTI_RESULTS
            | CLIENT_PS_MULTI_RESULTS
            | CLIENT_PLUGIN_AUTH
            | CLIENT_PLUGIN_AUTH_LENENC_DATA
            | CLIENT_DEPRECATE_EOF;
        if options.database.is_some() {
            wanted |= CLIENT_CONNECT_WITH_DB;
        }
        let use_tls = match options.tls {
            TlsMode::Off => false,
            TlsMode::Preferred => handshake.capabilities & CLIENT_SSL != 0,
            TlsMode::Required => {
                if handshake.capabilities & CLIENT_SSL == 0 {
                    return Err(DbError::connection("TLS is required, and the MySQL server doesn't offer it"));
                }
                true
            }
        };
        if use_tls {
            wanted |= CLIENT_SSL;
        }
        let capabilities = wanted & handshake.capabilities;
        if use_tls {
            start_tls(&mut channel, options, capabilities).await?;
        }

        let answer = auth::scramble_for(&handshake.plugin, &options.password, &handshake.scramble)?;
        let mut response = Vec::with_capacity(128);
        response.extend_from_slice(&capabilities.to_le_bytes());
        response.extend_from_slice(&0x0100_0000u32.to_le_bytes()); // the largest packet that it will send
        response.push(UTF8MB4);
        response.extend_from_slice(&[0u8; 23]);
        response.extend_from_slice(options.user.as_bytes());
        response.push(0);
        if capabilities & CLIENT_PLUGIN_AUTH_LENENC_DATA != 0 {
            put_lenenc_bytes(&mut response, &answer);
        } else {
            response.push(answer.len() as u8);
            response.extend_from_slice(&answer);
        }
        if let Some(database) = &options.database {
            if capabilities & CLIENT_CONNECT_WITH_DB != 0 {
                response.extend_from_slice(database.as_bytes());
                response.push(0);
            }
        }
        if capabilities & CLIENT_PLUGIN_AUTH != 0 {
            response.extend_from_slice(handshake.plugin.as_bytes());
            response.push(0);
        }
        channel.write_packet(&response).await?;
        let status = authenticate(&mut channel, options, handshake.plugin, handshake.scramble).await?;

        let mut session = Session {
            channel,
            capabilities,
            server_version: handshake.server_version,
            status,
            statements: Statements::new(0),
            fetch: match options.fetch_size {
                Some(rows) if rows > 0 => Fetch::Cursor(rows),
                _ => Fetch::Stream,
            },
            rewrites_batches: options.rewrite_batched_statements,
            max_packet: None,
            limit: options.read_timeout.map(Limit::ReadTimeout),
            database: options.database.clone().unwrap_or_default(),
        };
        if options.statement_cache > 0 {
            // The server holds at most max_prepared_stmt_count statements for all its connections.
            let most = session.max_prepared_statements().await?;
            session.statements = Statements::new(options.statement_cache.min(most));
        }
        // Until here every answer had `limit` to come.
        session.channel.set_limit(session.limit);
        Ok(session)
    }

    /// The server's max_prepared_stmt_count.
    async fn max_prepared_statements(&mut self) -> Result<usize, DbError> {
        match self.variable("max_prepared_stmt_count").await? {
            Some(most) => Ok(most.max(0) as usize),
            None => Err(broken("the server didn't say its max_prepared_stmt_count")),
        }
    }

    /// A numeric system variable of this session, such as `max_allowed_packet`.
    async fn variable(&mut self, name: &str) -> Result<Option<i64>, DbError> {
        let rows = self.query(&format!("SELECT @@{}", name), &[]).await?;
        Ok(match rows.first().and_then(|row| row.values().first()) {
            Some(Value::Int(value)) => Some(*value),
            Some(Value::Text(text)) => text.parse().ok(),
            _ => None,
        })
    }

    pub(crate) fn cached_statements(&self) -> usize {
        self.statements.by_sql.len()
    }

    pub(crate) fn server_version(&self) -> &str {
        &self.server_version
    }

    pub(crate) fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.channel.tls_cipher_suite()
    }

    fn deprecates_eof(&self) -> bool {
        self.capabilities & CLIENT_DEPRECATE_EOF != 0
    }

    async fn send_command(&mut self, command: u8, payload: &[u8]) -> Result<(), DbError> {
        self.channel.reset();
        let mut packet = Vec::with_capacity(payload.len() + 1);
        packet.push(command);
        packet.extend_from_slice(payload);
        self.channel.write_packet(&packet).await
    }

    /// The error that an ERR packet stands for. It doesn't say the server's status, which it may have changed: after a
    /// deadlock the server has rolled the transaction back, and a procedure that failed may have opened one.
    fn refused(&mut self, packet: &[u8]) -> DbError {
        self.status = None;
        parse_err(packet)
    }

    /// COM_PING, whose OK says the server's status.
    async fn ask_status(&mut self) -> Result<u16, DbError> {
        self.send_command(COM_PING, &[]).await?;
        let packet = self.channel.read_packet().await?;
        if packet.first() != Some(&0x00) {
            return Err(self.refused(&packet));
        }
        let status = replies::parse_ok(&packet)?.status;
        self.status = Some(status);
        Ok(status)
    }

    /// Reads the column definitions that follow a column count, and the EOF after them on an old server.
    async fn read_columns(&mut self, count: usize) -> Result<Vec<Column>, DbError> {
        // The count comes from the server, so it doesn't size the vector before the columns arrive.
        let mut columns = Vec::with_capacity(count.min(64));
        for _ in 0..count {
            columns.push(replies::parse_column(&self.channel.read_packet().await?)?);
        }
        if !self.deprecates_eof() {
            self.channel.read_packet().await?;
        }
        Ok(columns)
    }

    /// Reads one reply to a query or an execution: an OK, an ERR, or a result set, whose rows go to `sink`.
    async fn read_reply<S: Rows>(&mut self, is_binary: bool, sink: &mut S) -> Result<Reply, DbError> {
        let first = self.channel.read_packet().await?;
        match first.first() {
            Some(&0x00) => {
                let done = replies::parse_ok(&first)?;
                self.status = Some(done.status);
                return Ok(Reply::Done(done));
            }
            Some(&0xff) => return Err(self.refused(&first)),
            Some(&0xfb) => {
                // LOCAL INFILE asks for a client file; refuse by sending none, then read the server's verdict.
                self.channel.write_packet(&[]).await?;
                let verdict = self.channel.read_packet().await?;
                if verdict.first() == Some(&0xff) {
                    return Err(self.refused(&verdict));
                }
                self.status = Some(replies::parse_ok(&verdict)?.status);
                return Err(DbError::statement("LOAD DATA LOCAL INFILE is not supported"));
            }
            None => return Err(broken("the server sent an empty packet")),
            _ => {}
        }
        let count = replies::parse_column_count(&first)?;
        let columns = self.read_columns(count as usize).await?;
        let names = Arc::new(columns.iter().map(|c| String::from_utf8_lossy(&c.name).to_string()).collect::<Vec<String>>());
        let mut set = ResultSet { columns, names, status: 0 };
        set.status = self.read_rows(is_binary, &set, sink).await?;
        Ok(Reply::Rows(set))
    }

    /// Reads rows up to the packet that ends them, giving each to `sink`, and returns that packet's status.
    async fn read_rows<S: Rows>(&mut self, is_binary: bool, set: &ResultSet, sink: &mut S) -> Result<u16, DbError> {
        let kinds: Vec<u8> = set.columns.iter().map(|c| c.column_type).collect();
        loop {
            let packet = self.channel.read_packet().await?;
            match packet.first() {
                Some(&0xfe) if packet.len() < 0xff_ffff => {
                    let status = if self.deprecates_eof() { replies::parse_ok(&packet)?.status } else { replies::parse_eof_status(&packet)? };
                    self.status = Some(status);
                    return Ok(status);
                }
                Some(&0xff) => return Err(self.refused(&packet)),
                _ => {}
            }
            let values = if is_binary { binary_values(&packet, &kinds, &set.columns)? } else { text_values(&packet, &set.columns)? };
            sink.take(&set.names, values);
        }
    }

    /// Reads replies until the server says that none follow, keeping the first; the rows of the others are dropped.
    async fn read_replies<S: Rows>(&mut self, is_binary: bool, sink: &mut S) -> Result<Reply, DbError> {
        let first = self.read_reply(is_binary, sink).await?;
        let mut status = status_of(&first);
        while status & SERVER_MORE_RESULTS_EXIST != 0 {
            status = status_of(&self.read_reply(is_binary, &mut Discard).await?);
        }
        Ok(first)
    }

    async fn prepare(&mut self, sql: &str) -> Result<Prepared, DbError> {
        self.send_command(COM_STMT_PREPARE, sql.as_bytes()).await?;
        let packet = self.channel.read_packet().await?;
        if packet.first() == Some(&0xff) {
            return Err(self.refused(&packet));
        }
        let ok = replies::parse_prepare_ok(&packet)?;
        let (id, columns, parameters) = (ok.id, ok.columns as usize, ok.parameters as usize);
        if parameters > 0 {
            self.read_columns(parameters).await?;
        }
        if columns > 0 {
            self.read_columns(columns).await?;
        }
        Ok(Prepared { id, parameters })
    }

    async fn close_statement(&mut self, id: u32) -> Result<(), DbError> {
        self.send_command(COM_STMT_CLOSE, &id.to_le_bytes()).await
    }

    /// Runs `sql`: over the text protocol with no parameters, and as a prepared statement with some, which it keeps
    /// prepared for the next use if the cache has room.
    async fn run<S: Rows>(&mut self, sql: &str, params: &[Value], sink: &mut S) -> Result<Reply, DbError> {
        let before = self.status;
        let outcome = self.run_whole(sql, params, sink).await;
        self.settle(sql, before, &outcome);
        outcome
    }

    /// After a statement that failed, takes the status before it as the status still, where that is sure.
    fn settle<T>(&mut self, sql: &str, before: Option<u16>, outcome: &Result<T, DbError>) {
        if let (Err(error), Some(status), None) = (outcome, before, self.status) {
            if keeps_transaction(sql, status, error) {
                self.status = Some(status);
            }
        }
    }

    async fn run_whole<S: Rows>(&mut self, sql: &str, params: &[Value], sink: &mut S) -> Result<Reply, DbError> {
        if params.is_empty() {
            self.send_command(COM_QUERY, sql.as_bytes()).await?;
            return self.read_replies(false, sink).await;
        }
        if self.statements.capacity == 0 {
            let prepared = self.prepare(sql).await?;
            let outcome = self.execute_prepared(&prepared, params, NO_CURSOR, sink).await;
            let closed = self.close_statement(prepared.id).await;
            let reply = outcome?;
            closed?;
            return Ok(reply);
        }
        if let Some(prepared) = self.statements.get(sql) {
            match self.execute_prepared(&prepared, params, NO_CURSOR, sink).await {
                // The server has dropped the statement: prepare it again, which an execution that failed allows.
                Err(error) if matches!(error.code(), Some(UNKNOWN_STATEMENT) | Some(NEED_REPREPARE)) => {
                    self.statements.forget(sql);
                    let _ = self.close_statement(prepared.id).await;
                }
                outcome => return outcome,
            }
        }
        let prepared = self.prepare_kept(sql).await?;
        self.execute_prepared(&prepared, params, NO_CURSOR, sink).await
    }

    /// Runs `sql` as a prepared statement with a read-only cursor, and fetches its rows `rows_per_fetch` at a time
    /// with COM_STMT_FETCH, giving each to `sink`. The statement is kept for its next use if the cache has room.
    async fn run_with_cursor<S: Rows>(&mut self, sql: &str, params: &[Value], rows_per_fetch: u32, sink: &mut S) -> Result<(), DbError> {
        let before = self.status;
        let outcome = self.run_whole_with_cursor(sql, params, rows_per_fetch, sink).await;
        self.settle(sql, before, &outcome);
        outcome
    }

    async fn run_whole_with_cursor<S: Rows>(&mut self, sql: &str, params: &[Value], rows_per_fetch: u32, sink: &mut S) -> Result<(), DbError> {
        if self.statements.capacity == 0 {
            let prepared = self.prepare(sql).await?;
            let outcome = self.fetch_with_cursor(&prepared, params, rows_per_fetch, sink).await;
            let closed = self.close_statement(prepared.id).await;
            outcome?;
            return closed;
        }
        if let Some(prepared) = self.statements.get(sql) {
            match self.fetch_with_cursor(&prepared, params, rows_per_fetch, sink).await {
                Err(error) if matches!(error.code(), Some(UNKNOWN_STATEMENT) | Some(NEED_REPREPARE)) => {
                    self.statements.forget(sql);
                    let _ = self.close_statement(prepared.id).await;
                }
                outcome => return outcome,
            }
        }
        let prepared = self.prepare_kept(sql).await?;
        self.fetch_with_cursor(&prepared, params, rows_per_fetch, sink).await
    }

    async fn fetch_with_cursor<S: Rows>(&mut self, prepared: &Prepared, params: &[Value], rows_per_fetch: u32, sink: &mut S) -> Result<(), DbError> {
        let set = match self.execute_prepared(prepared, params, CURSOR_TYPE_READ_ONLY, sink).await? {
            Reply::Rows(set) => set,
            // A statement that returns no rows opens no cursor.
            Reply::Done(_) => return Ok(()),
        };
        // A server that sent the rows at once, as it may for a statement it can't keep in a cursor, opened none.
        let mut status = set.status;
        while status & SERVER_STATUS_CURSOR_EXISTS != 0 && status & SERVER_STATUS_LAST_ROW_SENT == 0 {
            if sink.has_failed() {
                // The callback stopped: close the cursor, which COM_STMT_RESET does, and leave the rows unread.
                self.send_command(COM_STMT_RESET, &prepared.id.to_le_bytes()).await?;
                let reply = self.channel.read_packet().await?;
                if reply.first() == Some(&0xff) {
                    return Err(self.refused(&reply));
                }
                return Ok(());
            }
            let mut payload = Vec::with_capacity(8);
            payload.extend_from_slice(&prepared.id.to_le_bytes());
            payload.extend_from_slice(&rows_per_fetch.max(1).to_le_bytes());
            self.send_command(COM_STMT_FETCH, &payload).await?;
            status = self.read_rows(true, &set, sink).await?;
        }
        Ok(())
    }

    /// Prepares `sql` and keeps it, closing the statement that it pushes out of the cache.
    async fn prepare_kept(&mut self, sql: &str) -> Result<Prepared, DbError> {
        let prepared = match self.prepare(sql).await {
            // The server is full: give back every statement this connection keeps, and try once more.
            Err(error) if error.code() == Some(TOO_MANY_STATEMENTS) => {
                self.close_all().await?;
                self.prepare(sql).await?
            }
            outcome => outcome?,
        };
        if let Some(evicted) = self.statements.keep(sql, prepared) {
            self.close_statement(evicted.id).await?;
        }
        Ok(prepared)
    }

    /// Closes every statement that the cache keeps; COM_STMT_CLOSE has no reply.
    async fn close_all(&mut self) -> Result<(), DbError> {
        for prepared in self.statements.drain() {
            self.close_statement(prepared.id).await?;
        }
        Ok(())
    }

    async fn execute_prepared<S: Rows>(&mut self, prepared: &Prepared, params: &[Value], cursor: u8, sink: &mut S) -> Result<Reply, DbError> {
        if prepared.parameters != params.len() {
            return Err(DbError::statement(&format!("the statement has {} parameters, but {} were given", prepared.parameters, params.len())));
        }
        let mut payload = Vec::with_capacity(64);
        payload.extend_from_slice(&prepared.id.to_le_bytes());
        payload.push(cursor);
        payload.extend_from_slice(&1u32.to_le_bytes()); // iteration count
        // A statement with no parameters, which only a cursor runs this way, ends here.
        if !params.is_empty() {
            self.put_params(&mut payload, params);
        }
        self.send_command(COM_STMT_EXECUTE, &payload).await?;
        self.read_replies(true, sink).await
    }

    /// The null bitmap, the types and the values of a COM_STMT_EXECUTE.
    fn put_params(&self, payload: &mut Vec<u8>, params: &[Value]) {
        let mut nulls = vec![0u8; (params.len() + 7) / 8];
        for (i, param) in params.iter().enumerate() {
            if param.is_null() {
                nulls[i / 8] |= 1 << (i % 8);
            }
        }
        payload.extend_from_slice(&nulls);
        payload.push(1); // the types follow
        for param in params {
            let kind = match param {
                Value::Null => TYPE_NULL,
                Value::Int(_) => TYPE_LONGLONG,
                Value::Float(_) => TYPE_DOUBLE,
                Value::Text(_) => TYPE_VAR_STRING,
                Value::Blob(_) => TYPE_BLOB,
            };
            payload.push(kind);
            payload.push(0); // signed
        }
        for param in params {
            match param {
                Value::Null => {}
                Value::Int(value) => payload.extend_from_slice(&value.to_le_bytes()),
                Value::Float(value) => payload.extend_from_slice(&value.to_le_bytes()),
                Value::Text(value) => put_lenenc_bytes(payload, value.as_bytes()),
                Value::Blob(value) => put_lenenc_bytes(payload, value),
            }
        }
    }

    /// Turns the server's multi-statement option on or off; its reply is an EOF or an OK, and either says the status,
    /// after a script that failed too.
    async fn set_multi_statements(&mut self, is_on: bool) -> Result<(), DbError> {
        let option: u16 = if is_on { 0 } else { 1 };
        self.send_command(COM_SET_OPTION, &option.to_le_bytes()).await?;
        let reply = self.channel.read_packet().await?;
        if reply.first() == Some(&0xff) {
            return Err(self.refused(&reply));
        }
        // An old-style EOF is a header, two bytes of warnings and two of status, and nothing more.
        let is_eof = reply.first() == Some(&0xfe) && reply.len() == 5;
        self.status = Some(if is_eof { replies::parse_eof_status(&reply)? } else { replies::parse_ok(&reply)?.status });
        Ok(())
    }
}

/// Whether a statement that failed with `error` surely left the server's transaction as `status` said before it, so that
/// nobody has to ask: a SELECT or a change of rows opens none in autocommit mode, and one that a constraint refused is
/// undone alone. A deadlock, a procedure, DDL and the rest may have ended or opened one.
fn keeps_transaction(sql: &str, status: u16, error: &DbError) -> bool {
    let sql = sql.trim_start();
    let is_plain = ["SELECT", "INSERT", "UPDATE", "DELETE", "REPLACE"]
        .iter()
        .any(|word: &&str| sql.get(..word.len()).map_or(false, |start| start.eq_ignore_ascii_case(word)));
    let is_idle = status & SERVER_STATUS_IN_TRANS == 0 && status & SERVER_STATUS_AUTOCOMMIT != 0;
    is_plain && (is_idle || matches!(error.kind(), ErrorKind::UniqueViolation | ErrorKind::ForeignKeyViolation))
}

/// The name that the lock `name` has on the server: MySQL's locks are the whole server's, so it is the database's too, and
/// at most 64 characters long, so it is a digest. A server may take a database's name in either case, so case is left out.
pub(crate) fn lock_name(database: &str, name: &str) -> String {
    let digest = kera_sha::sha256(format!("{}\0{}", database.to_lowercase(), name).as_bytes());
    format!("keratine_{}", kera_sha::to_hex(&digest[..20]))
}

fn is_in_transaction(status: u16) -> bool {
    status & SERVER_STATUS_IN_TRANS != 0
}

fn status_of(reply: &Reply) -> u16 {
    match reply {
        Reply::Done(done) => done.status,
        Reply::Rows(set) => set.status,
    }
}

/// Sends SSLRequest, the first 32 bytes of the handshake response with CLIENT_SSL, and runs TLS on the socket.
async fn start_tls(channel: &mut Channel, options: &MySqlOptions, capabilities: u32) -> Result<(), DbError> {
    let mut request = Vec::with_capacity(32);
    request.extend_from_slice(&capabilities.to_le_bytes());
    request.extend_from_slice(&0x0100_0000u32.to_le_bytes());
    request.push(UTF8MB4);
    request.extend_from_slice(&[0u8; 23]);
    channel.write_packet(&request).await?;

    let anchors = match &options.tls_ca {
        Some(path) => TrustAnchors::from_pem_file(path),
        None => TrustAnchors::system(),
    };
    let anchors = anchors.map_err(|e| DbError::connection(&format!("cannot read the certificates to trust: {}", e)))?;
    if anchors.is_empty() {
        return Err(DbError::connection("no certificate to trust was read"));
    }
    let config = TlsConfig::new(&options.host, Arc::new(anchors)).verify_host_name(options.tls_verify_host);
    channel.start_tls(&config).await
}

/// An authentication exchange, after the handshake response: switches of plugin, and the steps of caching_sha2.
///
/// The server's RSA key is taken only as the one answer to a request for it, which only `allow_public_key_retrieval`
/// sends. One that comes unasked is refused before anything made from the password is written, since whoever sent it
/// could read what is encrypted to it.
///
/// Returns the status flags of the OK that ends it, if they can be read.
async fn authenticate(channel: &mut Channel, options: &MySqlOptions, first_plugin: String, first_scramble: Vec<u8>) -> Result<Option<u16>, DbError> {
    let mut plugin = first_plugin;
    let mut scramble = first_scramble;
    let mut asked_for_key = false;
    loop {
        let packet = channel.read_packet().await?;
        match packet.first() {
            Some(&0x00) => return Ok(replies::parse_ok(&packet).ok().map(|done| done.status)),
            Some(&0xff) => return Err(parse_err(&packet)),
            Some(&0xfe) => {
                let (name, data) = replies::parse_auth_switch(&packet)?;
                asked_for_key = false;
                plugin = String::from_utf8_lossy(&name).to_string();
                scramble = data;
                let answer = auth::scramble_for(&plugin, &options.password, &scramble)?;
                channel.write_packet(&answer).await?;
            }
            Some(&0x01) if plugin == CACHING_SHA2 => {
                let data = &packet[1..];
                if data == [3] {
                    continue; // fast authentication worked; an OK follows
                }
                if data == [4] {
                    // Full authentication: the server needs the password itself.
                    if channel.is_tls() {
                        // Inside TLS it goes as it is, NUL-terminated, as MySQL's own client sends it.
                        let mut password = options.password.as_bytes().to_vec();
                        password.push(0);
                        channel.write_packet(&password).await?;
                    } else if let Some(pem) = &options.server_public_key {
                        channel.write_packet(&auth::encrypted_password(&options.password, &scramble, pem)?).await?;
                    } else if options.allow_public_key_retrieval {
                        channel.write_packet(&[2]).await?;
                        asked_for_key = true;
                    } else {
                        return Err(DbError::connection(
                            "the server wants caching_sha2_password's full authentication, which without TLS needs its RSA key: \
                             set server_public_key, or allow_public_key_retrieval on a trusted network",
                        ));
                    }
                    continue;
                }
                if !asked_for_key {
                    return Err(broken("the MySQL server sent an RSA key that the driver didn't ask for, so the password was not encrypted to it"));
                }
                asked_for_key = false;
                let pem = String::from_utf8_lossy(data).to_string();
                channel.write_packet(&auth::encrypted_password(&options.password, &scramble, &pem)?).await?;
            }
            _ => return Err(broken("the server sent an unexpected packet during authentication")),
        }
    }
}

fn is_unsigned(column: &Column) -> bool {
    column.flags & UNSIGNED_FLAG != 0
}

fn text_value(bytes: &[u8], column: &Column) -> Value {
    let text = String::from_utf8_lossy(bytes).to_string();
    match column.column_type {
        TYPE_TINY | TYPE_SHORT | TYPE_LONG | TYPE_INT24 | TYPE_LONGLONG | TYPE_YEAR => match text.parse::<i64>() {
            Ok(number) => Value::Int(number),
            Err(_) => Value::Text(text),
        },
        TYPE_FLOAT | TYPE_DOUBLE => match text.parse::<f64>() {
            Ok(number) => Value::Float(number),
            Err(_) => Value::Text(text),
        },
        TYPE_BIT => Value::Int(bits_value(bytes)),
        TYPE_DECIMAL | TYPE_NEWDECIMAL => Value::Text(text),
        // JSON is UTF-8 whatever its charset says, which is the binary one for a table's column.
        _ if column.charset == BINARY_CHARSET && !is_temporal(column.column_type) && column.column_type != TYPE_JSON => Value::Blob(bytes.to_vec()),
        _ => match String::from_utf8(bytes.to_vec()) {
            Ok(text) => Value::Text(text),
            Err(error) => Value::Blob(error.into_bytes()),
        },
    }
}

fn is_temporal(column_type: u8) -> bool {
    matches!(column_type, TYPE_TIMESTAMP | TYPE_DATE | TYPE_TIME | TYPE_DATETIME | TYPE_YEAR)
}

fn bits_value(bytes: &[u8]) -> i64 {
    let mut value: i64 = 0;
    for &byte in bytes.iter().take(8) {
        value = (value << 8) | byte as i64;
    }
    value
}

/// A text-protocol row as values; `rows::text_row` has split it into exactly one cell per column.
pub(crate) fn text_values(payload: &[u8], columns: &[Column]) -> Result<Vec<Value>, DbError> {
    let cells = rows::text_row(payload, columns.len())?;
    Ok(cells
        .iter()
        .zip(columns)
        .map(|(cell, column)| match cell {
            None => Value::Null,
            Some(bytes) => text_value(bytes, column),
        })
        .collect())
}

fn two(number: u64) -> String {
    if number < 10 { format!("0{}", number) } else { number.to_string() }
}

/// A little-endian number of at most eight bytes.
fn little_endian(bytes: &[u8]) -> u64 {
    let mut value: u64 = 0;
    for &byte in bytes.iter().rev() {
        value = (value << 8) | byte as u64;
    }
    value
}

/// A binary DATE, DATETIME or TIMESTAMP, of 0, 4, 7 or 11 bytes, as text: `YYYY-MM-DD`, with ` HH:MM:SS` and
/// `.ffffff` where they apply.
fn binary_datetime(cell: &[u8], is_date: bool) -> Result<String, DbError> {
    if !matches!(cell.len(), 0 | 4 | 7 | 11) {
        return Err(broken("a MySQL date has a bad length"));
    }
    let byte = |i: usize| if i < cell.len() { cell[i] as u64 } else { 0 };
    let year = if cell.len() >= 4 { little_endian(&cell[0..2]) } else { 0 };
    let micros = if cell.len() >= 11 { little_endian(&cell[7..11]) } else { 0 };
    let mut text = format!("{:04}-{}-{}", year, two(byte(2)), two(byte(3)));
    if !is_date {
        text.push_str(&format!(" {}:{}:{}", two(byte(4)), two(byte(5)), two(byte(6))));
        if micros > 0 {
            text.push_str(&format!(".{:06}", micros));
        }
    }
    Ok(text)
}

/// A binary TIME, of 0, 8 or 12 bytes, as text: `[-]HHH:MM:SS[.ffffff]`, where the hours count the days too.
fn binary_time(cell: &[u8]) -> Result<String, DbError> {
    if !matches!(cell.len(), 0 | 8 | 12) {
        return Err(broken("a MySQL time has a bad length"));
    }
    if cell.is_empty() {
        return Ok(String::from("00:00:00"));
    }
    let is_negative = cell[0] == 1;
    let hours = little_endian(&cell[1..5]) * 24 + cell[5] as u64;
    let micros = if cell.len() == 12 { little_endian(&cell[8..12]) } else { 0 };
    let mut text = format!("{}{}:{}:{}", if is_negative { "-" } else { "" }, two(hours), two(cell[6] as u64), two(cell[7] as u64));
    if micros > 0 {
        text.push_str(&format!(".{:06}", micros));
    }
    Ok(text)
}

/// One binary-protocol value that isn't NULL; `rows::binary_row` gave a fixed-size type exactly its bytes.
fn binary_value(cell: &[u8], column: &Column) -> Result<Value, DbError> {
    let unsigned = is_unsigned(column);
    let number = || little_endian(cell);
    Ok(match column.column_type {
        TYPE_TINY => Value::Int(if unsigned { number() as i64 } else { number() as u8 as i8 as i64 }),
        TYPE_SHORT | TYPE_YEAR => Value::Int(if unsigned { number() as i64 } else { number() as u16 as i16 as i64 }),
        TYPE_LONG | TYPE_INT24 => Value::Int(if unsigned { number() as i64 } else { number() as u32 as i32 as i64 }),
        TYPE_LONGLONG => {
            let number = number();
            if unsigned && number > i64::MAX as u64 { Value::Text(number.to_string()) } else { Value::Int(number as i64) }
        }
        TYPE_FLOAT => Value::Float(f32::from_bits(number() as u32) as f64),
        TYPE_DOUBLE => Value::Float(f64::from_bits(number())),
        TYPE_DATE => Value::Text(binary_datetime(cell, true)?),
        TYPE_DATETIME | TYPE_TIMESTAMP => Value::Text(binary_datetime(cell, false)?),
        TYPE_TIME => Value::Text(binary_time(cell)?),
        _ => text_value(cell, column),
    })
}

/// A binary-protocol row as values; `rows::binary_row` has split it into exactly one cell per column.
pub(crate) fn binary_values(payload: &[u8], kinds: &[u8], columns: &[Column]) -> Result<Vec<Value>, DbError> {
    let cells = rows::binary_row(payload, kinds)?;
    let mut values = Vec::with_capacity(cells.len());
    for (cell, column) in cells.iter().zip(columns) {
        values.push(match cell {
            None => Value::Null,
            Some(bytes) => binary_value(bytes, column)?,
        });
    }
    Ok(values)
}

impl Session {
    /// The server's max_allowed_packet, which bounds a rewritten batch's statements.
    async fn max_packet(&mut self) -> Result<usize, DbError> {
        if let Some(size) = self.max_packet {
            return Ok(size);
        }
        // 64 MiB is the default of MySQL 8; a server that doesn't say gets the 4 MiB of older ones.
        let size = self.variable("max_allowed_packet").await?.map_or(4 << 20, |size| size.max(1024) as usize);
        self.max_packet = Some(size);
        Ok(size)
    }

    /// What the server's function says of the lock `name`, or `None` for its NULL.
    async fn ask_about_lock(&mut self, sql: &str, name: &str) -> Result<Option<i64>, DbError> {
        let rows = self.query(sql, &[Value::Text(lock_name(&self.database, name))]).await?;
        match rows.first() {
            Some(row) => row.get_at(0),
            None => Ok(None),
        }
    }

    /// Runs one statement that has no parameters and returns no rows, such as COMMIT, as COM_QUERY, in one round trip:
    /// `execute_batch` would turn multi-statements on and off around it, which is two round trips more.
    pub(crate) async fn command(&mut self, sql: &str) -> Result<(), DbError> {
        self.run(sql, &[], &mut Discard).await.map(|_| ())
    }

    pub(crate) async fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        match self.run(sql, params, &mut Discard).await? {
            Reply::Done(done) => Ok(done.affected_rows),
            Reply::Rows(_) => Ok(0),
        }
    }

    /// The key is the last insert id in the INSERT's OK packet, whatever `key` names: MySQL generates it for the
    /// table's one AUTO_INCREMENT column, and reports 0 when it generated none.
    pub(crate) async fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        let id = match self.run(sql, params, &mut Discard).await? {
            Reply::Done(done) => done.last_insert_id,
            Reply::Rows(_) => 0,
        };
        if id == 0 {
            return Err(DbError::statement(&format!("the database reported no generated {} for the INSERT", key)));
        }
        i64::try_from(id).map_err(|_| DbError::conversion(&format!("the generated {} is above what an i64 holds", key)))
    }

    /// `SET TRANSACTION` without a scope sets the level of the next transaction alone, so it goes first, and
    /// `START TRANSACTION READ ONLY` has the server refuse changes (error 1792).
    pub(crate) async fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        if let Some(isolation) = options.isolation {
            self.command(&format!("SET TRANSACTION ISOLATION LEVEL {}", isolation.sql())).await?;
        }
        self.command(if options.read_only { "START TRANSACTION READ ONLY" } else { "START TRANSACTION" }).await
    }

    /// Whether a transaction is open, as the server's last reply said, or `None` after an error that may have changed it.
    pub(crate) fn in_transaction(&self) -> Option<bool> {
        self.status.map(is_in_transaction)
    }

    /// The same by a round trip.
    pub(crate) async fn ask_in_transaction(&mut self) -> Result<bool, DbError> {
        self.ask_status().await.map(is_in_transaction)
    }

    /// `GET_LOCK` with no wait, whose lock is the session's: neither COMMIT nor DDL ends it.
    pub(crate) async fn lock(&mut self, name: &str) -> Result<Lock, DbError> {
        match self.ask_about_lock("SELECT GET_LOCK(?, 0)", name).await? {
            Some(1) => Ok(Lock::Held),
            Some(0) => Ok(Lock::Busy),
            _ => Err(DbError::statement(&format!("the MySQL server couldn't say whether the lock {} is free", name))),
        }
    }

    pub(crate) async fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        match self.ask_about_lock("SELECT RELEASE_LOCK(?)", name).await? {
            Some(1) => Ok(()),
            _ => Err(DbError::statement(&format!("this MySQL session no longer held the lock {}", name))),
        }
    }

    pub(crate) async fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.command(&format!("SAVEPOINT {}", name)).await
    }

    pub(crate) async fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.command(&format!("ROLLBACK TO SAVEPOINT {}", name)).await?;
        self.command(&format!("RELEASE SAVEPOINT {}", name)).await
    }

    pub(crate) async fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        self.command(&format!("RELEASE SAVEPOINT {}", name)).await
    }

    pub(crate) async fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        let mut sink = Keep { rows: Vec::new() };
        self.run(sql, params, &mut sink).await?;
        Ok(sink.rows)
    }

    /// `Fetch::Stream` reads the reply a row at a time, as Connector/J's streaming result set does; `Fetch::Cursor`
    /// opens a read-only cursor and fetches its rows in groups with COM_STMT_FETCH, as `useCursorFetch` does, which
    /// needs a prepared statement even without parameters.
    pub(crate) async fn query_each<F>(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: F) -> Result<u64, DbError>
    where
        F: FnMut(&Row) -> Result<(), DbError>,
    {
        let fetch = if fetch == Fetch::Configured { self.fetch } else { fetch };
        let mut sink = Each { each, count: 0, failed: None };
        match fetch {
            Fetch::Cursor(rows) if rows > 0 => self.run_with_cursor(sql, params, rows, &mut sink).await?,
            _ => {
                self.run(sql, params, &mut sink).await?;
            }
        }
        match sink.failed {
            Some(error) => Err(error),
            None => Ok(sink.count),
        }
    }

    /// With `rewrite_batched_statements`, an INSERT or REPLACE of one row goes as statements of many rows, each as
    /// large as max_allowed_packet allows; any other statement, and every batch without the option, runs a row at a
    /// time on a prepared statement that is kept.
    pub(crate) async fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        let shape = if self.rewrites_batches && batch.len() > 1 { batch::row_insert(sql) } else { None };
        let shape = match shape {
            Some(shape) if shape.params > 0 && batch.iter().all(|params| params.len() == shape.params) => shape,
            _ => {
                let mut total = 0u64;
                for params in batch {
                    total = total.saturating_add(self.execute(sql, params).await?);
                }
                return Ok(total);
            }
        };
        let max_packet = self.max_packet().await?;
        let mut total = 0u64;
        let mut start = 0;
        while start < batch.len() {
            let end = shape.chunk_end(batch, start, max_packet);
            let mut params = Vec::with_capacity((end - start) * shape.params);
            for row in &batch[start..end] {
                params.extend(row.iter().cloned());
            }
            if let Reply::Done(done) = self.run(&shape.with_rows(end - start), &params, &mut Discard).await? {
                total = total.saturating_add(done.affected_rows);
            }
            start = end;
        }
        Ok(total)
    }

    pub(crate) async fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.set_multi_statements(true).await?;
        self.send_command(COM_QUERY, sql.as_bytes()).await?;
        let outcome = self.read_replies(false, &mut Discard).await;
        self.set_multi_statements(false).await?;
        outcome.map(|_| ())
    }

    pub(crate) async fn ping(&mut self) -> Result<(), DbError> {
        self.ask_status().await.map(|_| ())
    }

    /// `ping` with a limit of its own for each wait, to write and to read, after which the statements have theirs again.
    pub(crate) async fn ping_within(&mut self, limit: Limit) -> Result<(), DbError> {
        self.channel.set_limit(Some(limit));
        let answered = self.ping().await;
        self.channel.set_limit(self.limit);
        answered
    }
}

impl Drop for Session {
    /// COM_STMT_CLOSE for each statement that is kept and COM_QUIT, unless a part of an earlier packet may have gone out
    /// before them, as after a write that was dropped.
    fn drop(&mut self) {
        let closes = self.statements.drain().into_iter().map(|prepared| [&[COM_STMT_CLOSE][..], &prepared.id.to_le_bytes()].concat());
        let commands: Vec<Vec<u8>> = closes.chain([vec![COM_QUIT]]).collect();
        self.channel.goodbye(&commands);
    }
}
