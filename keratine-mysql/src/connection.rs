use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;

use kera_tls::TlsConfig;
use kera_x509::TrustAnchors;
use keratine_db::{Connection, DbError, Executed, Row, Value};

use crate::auth::{self, CACHING_SHA2};
use crate::fields::put_lenenc_bytes;
use crate::packet::{broken, Channel};
use crate::protocol::*;
use crate::replies::{self, Column, Done};
use crate::rows;
use crate::{MySqlOptions, TlsMode};

/// One connection to a MySQL server.
pub struct MySqlConnection {
    channel: Channel,
    capabilities: u32,
    server_version: String,
    statements: Statements,
}

/// ER_UNKNOWN_STMT_HANDLER: the server no longer has a statement that the cache holds.
const UNKNOWN_STATEMENT: i64 = 1243;
/// ER_NEED_REPREPARE: a statement has to be prepared again, as after its tables changed in some ways.
const NEED_REPREPARE: i64 = 1615;
/// ER_MAX_PREPARED_STMT_COUNT_REACHED: the server holds as many statements as `max_prepared_stmt_count` allows.
const TOO_MANY_STATEMENTS: i64 = 1461;

/// What one command returned: a count, or rows.
enum Reply {
    Done(Done),
    Rows(Arc<Vec<String>>, Vec<Vec<Value>>, u16),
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
        self.by_sql.insert(sql.to_string(), Kept { prepared, used: self.clock });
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
        None => auth::NATIVE.to_string(),
    };
    Ok(Handshake { capabilities, scramble, plugin, server_version: String::from_utf8_lossy(&server_version).to_string() })
}

fn connect_socket(options: &MySqlOptions) -> Result<TcpStream, DbError> {
    let addresses = (options.host.as_str(), options.port)
        .to_socket_addrs()
        .map_err(|e| DbError::connection(&format!("cannot resolve {}: {}", options.host, e)))?;
    let mut last = format!("no address for {}", options.host);
    for address in addresses {
        match TcpStream::connect_timeout(&address, options.connect_timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = format!("cannot connect to {}: {}", address, error),
        }
    }
    Err(DbError::connection(&last))
}

impl MySqlConnection {
    pub(crate) fn open(options: &MySqlOptions) -> Result<MySqlConnection, DbError> {
        let stream = connect_socket(options)?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(options.connect_timeout));
        let mut channel = Channel::new(stream)?;

        let handshake = parse_handshake(&channel.read_packet()?)?;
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
            start_tls(&mut channel, options, capabilities)?;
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
        channel.write_packet(&response)?;
        authenticate(&mut channel, options, handshake.plugin, handshake.scramble, use_tls)?;

        channel.set_read_timeout(options.read_timeout);
        let mut connection =
            MySqlConnection { channel, capabilities, server_version: handshake.server_version, statements: Statements::new(0) };
        if options.statement_cache > 0 {
            // The server holds at most max_prepared_stmt_count statements for all its connections.
            let most = connection.max_prepared_statements()?;
            connection.statements = Statements::new(options.statement_cache.min(most));
        }
        Ok(connection)
    }

    /// The server's max_prepared_stmt_count.
    fn max_prepared_statements(&mut self) -> Result<usize, DbError> {
        if let Reply::Rows(_, rows, _) = self.run("SELECT @@max_prepared_stmt_count", &[])? {
            if let Some(Value::Int(most)) = rows.first().and_then(|row| row.first()) {
                return Ok((*most).max(0) as usize);
            }
        }
        Err(broken("the server didn't say its max_prepared_stmt_count"))
    }

    /// How many statements this connection keeps prepared now; at most `statement_cache`.
    pub fn cached_statements(&self) -> usize {
        self.statements.by_sql.len()
    }

    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    /// The TLS cipher suite of the connection, or `None` if it is plain TCP.
    pub fn tls_cipher_suite(&self) -> Option<&'static str> {
        self.channel.tls_cipher_suite()
    }

    fn deprecates_eof(&self) -> bool {
        self.capabilities & CLIENT_DEPRECATE_EOF != 0
    }

    fn send_command(&mut self, command: u8, payload: &[u8]) -> Result<(), DbError> {
        self.channel.reset();
        let mut packet = Vec::with_capacity(payload.len() + 1);
        packet.push(command);
        packet.extend_from_slice(payload);
        self.channel.write_packet(&packet)
    }

    /// Reads the column definitions that follow a column count, and the EOF after them on an old server.
    fn read_columns(&mut self, count: usize) -> Result<Vec<Column>, DbError> {
        // The count comes from the server, so it doesn't size the vector before the columns arrive.
        let mut columns = Vec::with_capacity(count.min(64));
        for _ in 0..count {
            columns.push(replies::parse_column(&self.channel.read_packet()?)?);
        }
        if !self.deprecates_eof() {
            self.channel.read_packet()?;
        }
        Ok(columns)
    }

    /// Reads one reply to a query or an execution: an OK, an ERR, or a result set.
    fn read_reply(&mut self, is_binary: bool) -> Result<Reply, DbError> {
        let first = self.channel.read_packet()?;
        match first.first() {
            Some(&0x00) => return Ok(Reply::Done(replies::parse_ok(&first)?)),
            Some(&0xff) => return Err(parse_err(&first)),
            Some(&0xfb) => {
                // LOCAL INFILE asks for a client file; refuse by sending none, then read the server's verdict.
                self.channel.write_packet(&[])?;
                let verdict = self.channel.read_packet()?;
                if verdict.first() == Some(&0xff) {
                    return Err(parse_err(&verdict));
                }
                return Err(DbError::statement("LOAD DATA LOCAL INFILE is not supported"));
            }
            None => return Err(broken("the server sent an empty packet")),
            _ => {}
        }
        let count = replies::parse_column_count(&first)?;
        let columns = self.read_columns(count as usize)?;
        let names = Arc::new(columns.iter().map(|c| String::from_utf8_lossy(&c.name).to_string()).collect::<Vec<String>>());
        let kinds: Vec<u8> = columns.iter().map(|c| c.column_type).collect();
        let mut rows = Vec::new();
        loop {
            let packet = self.channel.read_packet()?;
            match packet.first() {
                Some(&0xfe) if packet.len() < 0xff_ffff => {
                    let status = if self.deprecates_eof() { replies::parse_ok(&packet)?.status } else { replies::parse_eof_status(&packet)? };
                    return Ok(Reply::Rows(names, rows, status));
                }
                Some(&0xff) => return Err(parse_err(&packet)),
                _ => {}
            }
            rows.push(if is_binary { binary_values(&packet, &kinds, &columns)? } else { text_values(&packet, &columns)? });
        }
    }

    /// Reads replies until the server says that none follow, keeping the first.
    fn read_replies(&mut self, is_binary: bool) -> Result<Reply, DbError> {
        let first = self.read_reply(is_binary)?;
        let mut status = status_of(&first);
        while status & SERVER_MORE_RESULTS_EXIST != 0 {
            status = status_of(&self.read_reply(is_binary)?);
        }
        Ok(first)
    }

    fn prepare(&mut self, sql: &str) -> Result<Prepared, DbError> {
        self.send_command(COM_STMT_PREPARE, sql.as_bytes())?;
        let packet = self.channel.read_packet()?;
        if packet.first() == Some(&0xff) {
            return Err(parse_err(&packet));
        }
        let ok = replies::parse_prepare_ok(&packet)?;
        let (id, columns, parameters) = (ok.id, ok.columns as usize, ok.parameters as usize);
        if parameters > 0 {
            self.read_columns(parameters)?;
        }
        if columns > 0 {
            self.read_columns(columns)?;
        }
        Ok(Prepared { id, parameters })
    }

    fn close_statement(&mut self, id: u32) -> Result<(), DbError> {
        self.send_command(COM_STMT_CLOSE, &id.to_le_bytes())
    }

    /// Runs `sql`: over the text protocol with no parameters, and as a prepared statement with some, which it keeps
    /// prepared for the next use if the cache has room.
    fn run(&mut self, sql: &str, params: &[Value]) -> Result<Reply, DbError> {
        if params.is_empty() {
            self.send_command(COM_QUERY, sql.as_bytes())?;
            return self.read_replies(false);
        }
        if self.statements.capacity == 0 {
            let prepared = self.prepare(sql)?;
            let outcome = self.execute_prepared(&prepared, params);
            let closed = self.close_statement(prepared.id);
            let reply = outcome?;
            closed?;
            return Ok(reply);
        }
        if let Some(prepared) = self.statements.get(sql) {
            match self.execute_prepared(&prepared, params) {
                // The server has dropped the statement: prepare it again, which an execution that failed allows.
                Err(error) if matches!(error.code(), Some(UNKNOWN_STATEMENT) | Some(NEED_REPREPARE)) => {
                    self.statements.forget(sql);
                    let _ = self.close_statement(prepared.id);
                }
                outcome => return outcome,
            }
        }
        let prepared = self.prepare_kept(sql)?;
        self.execute_prepared(&prepared, params)
    }

    /// Prepares `sql` and keeps it, closing the statement that it pushes out of the cache.
    fn prepare_kept(&mut self, sql: &str) -> Result<Prepared, DbError> {
        let prepared = match self.prepare(sql) {
            // The server is full: give back every statement this connection keeps, and try once more.
            Err(error) if error.code() == Some(TOO_MANY_STATEMENTS) => {
                self.close_all()?;
                self.prepare(sql)?
            }
            outcome => outcome?,
        };
        if let Some(evicted) = self.statements.keep(sql, prepared) {
            self.close_statement(evicted.id)?;
        }
        Ok(prepared)
    }

    /// Closes every statement that the cache keeps; COM_STMT_CLOSE has no reply.
    fn close_all(&mut self) -> Result<(), DbError> {
        for prepared in self.statements.drain() {
            self.close_statement(prepared.id)?;
        }
        Ok(())
    }

    fn execute_prepared(&mut self, prepared: &Prepared, params: &[Value]) -> Result<Reply, DbError> {
        if prepared.parameters != params.len() {
            return Err(DbError::statement(&format!("the statement has {} parameters, but {} were given", prepared.parameters, params.len())));
        }
        let mut payload = Vec::with_capacity(64);
        payload.extend_from_slice(&prepared.id.to_le_bytes());
        payload.push(0); // no cursor
        payload.extend_from_slice(&1u32.to_le_bytes()); // iteration count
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
                Value::Text(value) => put_lenenc_bytes(&mut payload, value.as_bytes()),
                Value::Blob(value) => put_lenenc_bytes(&mut payload, value),
            }
        }
        self.send_command(COM_STMT_EXECUTE, &payload)?;
        self.read_replies(true)
    }

    /// Turns the server's multi-statement option on or off; its reply is an EOF or an OK.
    fn set_multi_statements(&mut self, is_on: bool) -> Result<(), DbError> {
        let option: u16 = if is_on { 0 } else { 1 };
        self.send_command(COM_SET_OPTION, &option.to_le_bytes())?;
        let reply = self.channel.read_packet()?;
        if reply.first() == Some(&0xff) {
            return Err(parse_err(&reply));
        }
        Ok(())
    }
}

fn status_of(reply: &Reply) -> u16 {
    match reply {
        Reply::Done(done) => done.status,
        Reply::Rows(_, _, status) => *status,
    }
}

/// An authentication exchange, after the handshake response: switches of plugin, and the steps of caching_sha2.
/// Sends SSLRequest, the first 32 bytes of the handshake response with CLIENT_SSL, and runs TLS on the socket.
fn start_tls(channel: &mut Channel, options: &MySqlOptions, capabilities: u32) -> Result<(), DbError> {
    let mut request = Vec::with_capacity(32);
    request.extend_from_slice(&capabilities.to_le_bytes());
    request.extend_from_slice(&0x0100_0000u32.to_le_bytes());
    request.push(UTF8MB4);
    request.extend_from_slice(&[0u8; 23]);
    channel.write_packet(&request)?;

    let anchors = match &options.tls_ca {
        Some(path) => TrustAnchors::from_pem_file(path),
        None => TrustAnchors::system(),
    };
    let anchors = anchors.map_err(|e| DbError::connection(&format!("cannot read the certificates to trust: {}", e)))?;
    if anchors.is_empty() {
        return Err(DbError::connection("no certificate to trust was read"));
    }
    let config = TlsConfig::new(&options.host, Arc::new(anchors)).verify_host_name(options.tls_verify_host);
    channel.start_tls(&config)
}

fn authenticate(channel: &mut Channel, options: &MySqlOptions, first_plugin: String, first_scramble: Vec<u8>, is_tls: bool) -> Result<(), DbError> {
    let mut plugin = first_plugin;
    let mut scramble = first_scramble;
    loop {
        let packet = channel.read_packet()?;
        match packet.first() {
            Some(&0x00) => return Ok(()),
            Some(&0xff) => return Err(parse_err(&packet)),
            Some(&0xfe) => {
                let (name, data) = replies::parse_auth_switch(&packet)?;
                plugin = String::from_utf8_lossy(&name).to_string();
                scramble = data;
                let answer = auth::scramble_for(&plugin, &options.password, &scramble)?;
                channel.write_packet(&answer)?;
            }
            Some(&0x01) if plugin == CACHING_SHA2 => {
                let data = &packet[1..];
                if data == [3] {
                    continue; // fast authentication worked; an OK follows
                }
                if data == [4] {
                    // Full authentication: the server needs the password itself.
                    if is_tls {
                        // Inside TLS it goes as it is, NUL-terminated, as MySQL's own client sends it.
                        let mut password = options.password.as_bytes().to_vec();
                        password.push(0);
                        channel.write_packet(&password)?;
                    } else if let Some(pem) = &options.server_public_key {
                        channel.write_packet(&auth::encrypted_password(&options.password, &scramble, pem)?)?;
                    } else if options.allow_public_key_retrieval {
                        channel.write_packet(&[2])?;
                    } else {
                        return Err(DbError::connection(
                            "the server wants caching_sha2_password's full authentication, which without TLS needs its RSA key: \
                             set server_public_key, or allow_public_key_retrieval on a trusted network",
                        ));
                    }
                    continue;
                }
                let pem = String::from_utf8_lossy(data).to_string();
                channel.write_packet(&auth::encrypted_password(&options.password, &scramble, &pem)?)?;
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
        _ if column.charset == BINARY_CHARSET && !is_temporal(column.column_type) => Value::Blob(bytes.to_vec()),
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
        return Ok("00:00:00".to_string());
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

impl Connection for MySqlConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        match self.run(sql, params)? {
            Reply::Done(done) => Ok(Executed {
                rows_affected: done.affected_rows,
                last_insert_id: if done.last_insert_id > 0 { Some(done.last_insert_id as i64) } else { None },
            }),
            Reply::Rows(_, _, _) => Ok(Executed { rows_affected: 0, last_insert_id: None }),
        }
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        match self.run(sql, params)? {
            Reply::Done(_) => Ok(Vec::new()),
            Reply::Rows(names, rows, _) => {
                let mut out = Vec::with_capacity(rows.len());
                for values in rows {
                    out.push(Row::new(names.clone(), values));
                }
                Ok(out)
            }
        }
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.set_multi_statements(true)?;
        self.send_command(COM_QUERY, sql.as_bytes())?;
        let outcome = self.read_replies(false);
        self.set_multi_statements(false)?;
        outcome.map(|_| ())
    }

    fn is_alive(&mut self) -> bool {
        if self.send_command(COM_PING, &[]).is_err() {
            return false;
        }
        match self.channel.read_packet() {
            Ok(reply) => reply.first() == Some(&0x00),
            Err(_) => false,
        }
    }
}

impl Drop for MySqlConnection {
    fn drop(&mut self) {
        let _ = self.close_all();
        let _ = self.send_command(COM_QUIT, &[]);
    }
}
