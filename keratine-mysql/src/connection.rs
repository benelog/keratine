use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;

use kera_tls::TlsConfig;
use kera_x509::TrustAnchors;
use keratine_db::{Connection, DbError, Executed, Row, Value};

use crate::auth::{self, CACHING_SHA2};
use crate::packet::{broken, put_lenenc_bytes, Channel, Reader};
use crate::protocol::*;
use crate::{MySqlOptions, TlsMode};

/// One connection to a MySQL server.
pub struct MySqlConnection {
    channel: Channel,
    capabilities: u32,
    server_version: String,
}

/// What one command returned: a count, or rows.
enum Reply {
    Done(Done),
    Rows(Arc<Vec<String>>, Vec<Vec<Value>>, u16),
}

struct Prepared {
    id: u32,
    parameters: usize,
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
    let mut reader = Reader::new(payload);
    if reader.u8()? != 10 {
        return Err(broken("the server speaks a MySQL protocol other than version 10"));
    }
    let server_version = String::from_utf8_lossy(reader.nul_bytes()).to_string();
    reader.u32()?; // connection id
    let mut scramble = reader.take(8)?.to_vec();
    reader.u8()?; // filler
    let mut capabilities = reader.u16()? as u32;
    let mut plugin = auth::NATIVE.to_string();
    if reader.remaining() > 0 {
        reader.u8()?; // character set
        reader.u16()?; // status flags
        capabilities |= (reader.u16()? as u32) << 16;
        let data_length = reader.u8()? as usize;
        reader.take(10)?; // reserved
        if capabilities & CLIENT_SECURE_CONNECTION != 0 {
            let length = if data_length > 8 { data_length - 8 } else { 13 }.max(13);
            let part = reader.take(length.min(reader.remaining()))?;
            // The second part ends with a NUL that isn't part of the scramble.
            let end = part.iter().position(|&b| b == 0).unwrap_or(part.len());
            scramble.extend_from_slice(&part[..end]);
        }
        if capabilities & CLIENT_PLUGIN_AUTH != 0 {
            plugin = String::from_utf8_lossy(reader.nul_bytes()).to_string();
        }
    }
    if capabilities & CLIENT_PROTOCOL_41 == 0 {
        return Err(broken("the server is older than MySQL 4.1"));
    }
    Ok(Handshake { capabilities, scramble, plugin, server_version })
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
        Ok(MySqlConnection { channel, capabilities, server_version: handshake.server_version })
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
        let mut columns = Vec::with_capacity(count);
        for _ in 0..count {
            columns.push(parse_column(&self.channel.read_packet()?)?);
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
            Some(&0x00) => return Ok(Reply::Done(parse_ok(&first)?)),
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
        let count = Reader::new(&first).lenenc_int()? as usize;
        let columns = self.read_columns(count)?;
        let names = Arc::new(columns.iter().map(|c| c.name.clone()).collect::<Vec<String>>());
        let mut rows = Vec::new();
        loop {
            let packet = self.channel.read_packet()?;
            match packet.first() {
                Some(&0xfe) if packet.len() < 0xff_ffff => {
                    let status = if self.deprecates_eof() { parse_ok(&packet)?.status } else { parse_eof_status(&packet)? };
                    return Ok(Reply::Rows(names, rows, status));
                }
                Some(&0xff) => return Err(parse_err(&packet)),
                _ => {}
            }
            rows.push(if is_binary { binary_row(&packet, &columns)? } else { text_row(&packet, &columns)? });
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
        let mut reader = Reader::new(&packet);
        reader.u8()?;
        let id = reader.u32()?;
        let columns = reader.u16()? as usize;
        let parameters = reader.u16()? as usize;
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

    /// Runs `sql`: over the text protocol with no parameters, and as a prepared statement with some.
    fn run(&mut self, sql: &str, params: &[Value]) -> Result<Reply, DbError> {
        if params.is_empty() {
            self.send_command(COM_QUERY, sql.as_bytes())?;
            return self.read_replies(false);
        }
        let prepared = self.prepare(sql)?;
        let outcome = self.execute_prepared(&prepared, params);
        let closed = self.close_statement(prepared.id);
        let reply = outcome?;
        closed?;
        Ok(reply)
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
                let mut reader = Reader::new(&packet);
                reader.u8()?;
                plugin = String::from_utf8_lossy(reader.nul_bytes()).to_string();
                let data = reader.rest();
                let end = if data.last() == Some(&0) { data.len() - 1 } else { data.len() };
                scramble = data[..end].to_vec();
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

pub(crate) fn text_row(payload: &[u8], columns: &[Column]) -> Result<Vec<Value>, DbError> {
    let mut reader = Reader::new(payload);
    let mut values = Vec::with_capacity(columns.len());
    for column in columns {
        match reader.lenenc()? {
            None => values.push(Value::Null),
            Some(length) => {
                if length > reader.remaining() as u64 {
                    return Err(broken("a MySQL row ended early"));
                }
                values.push(text_value(reader.take(length as usize)?, column));
            }
        }
    }
    Ok(values)
}

fn two(number: u32) -> String {
    if number < 10 { format!("0{}", number) } else { number.to_string() }
}

/// A binary DATE, DATETIME or TIMESTAMP as text: `YYYY-MM-DD`, with ` HH:MM:SS` and `.ffffff` where they apply.
fn binary_datetime(reader: &mut Reader, is_date: bool) -> Result<String, DbError> {
    let length = reader.u8()?;
    let (mut year, mut month, mut day, mut hour, mut minute, mut second, mut micros) = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    if length >= 4 {
        year = reader.u16()? as u32;
        month = reader.u8()? as u32;
        day = reader.u8()? as u32;
    }
    if length >= 7 {
        hour = reader.u8()? as u32;
        minute = reader.u8()? as u32;
        second = reader.u8()? as u32;
    }
    if length >= 11 {
        micros = reader.u32()?;
    }
    let mut text = format!("{:04}-{}-{}", year, two(month), two(day));
    if !is_date {
        text.push_str(&format!(" {}:{}:{}", two(hour), two(minute), two(second)));
        if micros > 0 {
            text.push_str(&format!(".{:06}", micros));
        }
    }
    Ok(text)
}

/// A binary TIME as text: `[-]HHH:MM:SS[.ffffff]`, where the hours count the days too.
fn binary_time(reader: &mut Reader) -> Result<String, DbError> {
    let length = reader.u8()?;
    if length == 0 {
        return Ok("00:00:00".to_string());
    }
    let is_negative = reader.u8()? == 1;
    let days = reader.u32()? as u64;
    let hours = days * 24 + reader.u8()? as u64;
    let minute = reader.u8()? as u32;
    let second = reader.u8()? as u32;
    let micros = if length >= 12 { reader.u32()? } else { 0 };
    let mut text = format!("{}{}:{}:{}", if is_negative { "-" } else { "" }, if hours < 10 { format!("0{}", hours) } else { hours.to_string() }, two(minute), two(second));
    if micros > 0 {
        text.push_str(&format!(".{:06}", micros));
    }
    Ok(text)
}

pub(crate) fn binary_row(payload: &[u8], columns: &[Column]) -> Result<Vec<Value>, DbError> {
    let mut reader = Reader::new(payload);
    reader.u8()?; // header, 0x00
    // The NULL bitmap counts from bit 2.
    let nulls = reader.take((columns.len() + 9) / 8)?;
    let mut values = Vec::with_capacity(columns.len());
    for (i, column) in columns.iter().enumerate() {
        let bit = i + 2;
        if nulls[bit / 8] & (1 << (bit % 8)) != 0 {
            values.push(Value::Null);
            continue;
        }
        let unsigned = column.is_unsigned();
        let value = match column.column_type {
            TYPE_TINY => {
                let byte = reader.u8()?;
                Value::Int(if unsigned { byte as i64 } else { byte as i8 as i64 })
            }
            TYPE_SHORT | TYPE_YEAR => {
                let number = reader.u16()?;
                Value::Int(if unsigned { number as i64 } else { number as i16 as i64 })
            }
            TYPE_LONG | TYPE_INT24 => {
                let number = reader.u32()?;
                Value::Int(if unsigned { number as i64 } else { number as i32 as i64 })
            }
            TYPE_LONGLONG => {
                let number = reader.u64()?;
                if unsigned && number > i64::MAX as u64 { Value::Text(number.to_string()) } else { Value::Int(number as i64) }
            }
            TYPE_FLOAT => {
                let bits = reader.u32()?;
                Value::Float(f32::from_bits(bits) as f64)
            }
            TYPE_DOUBLE => Value::Float(f64::from_bits(reader.u64()?)),
            TYPE_DATE => Value::Text(binary_datetime(&mut reader, true)?),
            TYPE_DATETIME | TYPE_TIMESTAMP => Value::Text(binary_datetime(&mut reader, false)?),
            TYPE_TIME => Value::Text(binary_time(&mut reader)?),
            _ => text_value(reader.lenenc_bytes()?, column),
        };
        values.push(value);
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
        let _ = self.send_command(COM_QUIT, &[]);
    }
}
