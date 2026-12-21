//! The messages of PostgreSQL's protocol 3.0: those the client sends, built into one buffer that goes out in one
//! write, and a reader for the fields of those the server sends.

use keratine_db::{DbError, Value};

pub(crate) fn broken(message: &str) -> DbError {
    DbError::connection(message)
}

/// The protocol's version 3.0, as StartupMessage names it.
const PROTOCOL_3_0: i32 = 196_608;
/// The code that SSLRequest sends in place of a protocol version.
const SSL_REQUEST: i32 = 80_877_103;

/// The longest message either side may send; PostgreSQL's own limit on a field is 1 GiB.
pub(crate) const MAX_MESSAGE: usize = 1 << 30;

/// SSLRequest, which the server answers with one byte: `S` to start TLS, `N` to refuse it.
pub(crate) fn ssl_request() -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(&8i32.to_be_bytes());
    out.extend_from_slice(&SSL_REQUEST.to_be_bytes());
    out
}

/// A NUL would end a C string early and let the rest be read as the message's next fields.
fn check_c_string(text: &[u8], what: &str) -> Result<(), DbError> {
    if text.contains(&0) {
        return Err(DbError::statement(&format!("{} holds a NUL byte, which PostgreSQL's protocol can't carry", what)));
    }
    Ok(())
}

/// Messages to send, one after another, with their lengths filled in as each ends.
pub(crate) struct Writer {
    bytes: Vec<u8>,
    /// Where the length of the message being written starts.
    open: usize,
}

impl Writer {
    pub(crate) fn new() -> Writer {
        Writer { bytes: Vec::with_capacity(256), open: 0 }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Starts a message of type `kind`; StartupMessage has none and passes `None`.
    fn begin(&mut self, kind: Option<u8>) {
        if let Some(kind) = kind {
            self.bytes.push(kind);
        }
        self.open = self.bytes.len();
        self.bytes.extend_from_slice(&[0, 0, 0, 0]);
    }

    /// Ends the message begun last by writing its length, which counts itself but not the type byte.
    fn end(&mut self) -> Result<(), DbError> {
        let length = self.bytes.len() - self.open;
        if length > MAX_MESSAGE {
            return Err(DbError::statement("a message to PostgreSQL would be longer than 1 GiB"));
        }
        let field = (length as i32).to_be_bytes();
        self.bytes[self.open..self.open + 4].copy_from_slice(&field);
        Ok(())
    }

    fn c_string(&mut self, text: &[u8], what: &str) -> Result<(), DbError> {
        check_c_string(text, what)?;
        self.bytes.extend_from_slice(text);
        self.bytes.push(0);
        Ok(())
    }

    fn i16(&mut self, value: i16) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    /// StartupMessage: the protocol's version and the session's parameters, such as `user` and `database`.
    pub(crate) fn startup(&mut self, parameters: &[(&str, &str)]) -> Result<(), DbError> {
        self.begin(None);
        self.i32(PROTOCOL_3_0);
        for (name, value) in parameters {
            self.c_string(name.as_bytes(), "a startup parameter's name")?;
            self.c_string(value.as_bytes(), "a startup parameter")?;
        }
        self.bytes.push(0);
        self.end()
    }

    /// PasswordMessage with a password in clear, which a server that asks for it gets only over TLS.
    pub(crate) fn password(&mut self, password: &str) -> Result<(), DbError> {
        self.begin(Some(b'p'));
        self.c_string(password.as_bytes(), "the password")?;
        self.end()
    }

    /// SASLInitialResponse: the mechanism chosen and its first message.
    pub(crate) fn sasl_initial(&mut self, mechanism: &str, data: &[u8]) -> Result<(), DbError> {
        self.begin(Some(b'p'));
        self.c_string(mechanism.as_bytes(), "the SASL mechanism")?;
        self.i32(data.len() as i32);
        self.bytes.extend_from_slice(data);
        self.end()
    }

    /// SASLResponse: the mechanism's next message.
    pub(crate) fn sasl_response(&mut self, data: &[u8]) -> Result<(), DbError> {
        self.begin(Some(b'p'));
        self.bytes.extend_from_slice(data);
        self.end()
    }

    /// Query: a script of statements for the simple protocol.
    pub(crate) fn query(&mut self, sql: &str) -> Result<(), DbError> {
        self.begin(Some(b'Q'));
        self.c_string(sql.as_bytes(), "the SQL")?;
        self.end()
    }

    /// Parse: one statement, named or unnamed (`""`), whose parameters' types the server infers.
    pub(crate) fn parse(&mut self, name: &str, sql: &str) -> Result<(), DbError> {
        self.begin(Some(b'P'));
        self.c_string(name.as_bytes(), "a statement's name")?;
        self.c_string(sql.as_bytes(), "the SQL")?;
        self.i16(0);
        self.end()
    }

    /// Bind: the unnamed portal over `statement`, with `params` and every result column in text.
    ///
    /// A parameter goes in text, which the server reads as the type it infers from where the parameter stands; so an
    /// integer 1 or 0 binds to a boolean column too. A blob goes in binary, as the raw bytes of a bytea.
    pub(crate) fn bind(&mut self, statement: &str, params: &[Value]) -> Result<(), DbError> {
        if params.len() > i16::MAX as usize {
            return Err(DbError::statement("PostgreSQL takes at most 32767 parameters in one statement"));
        }
        self.begin(Some(b'B'));
        self.bytes.push(0); // the unnamed portal
        self.c_string(statement.as_bytes(), "a statement's name")?;
        self.i16(params.len() as i16);
        for param in params {
            self.i16(if matches!(param, Value::Blob(_)) { 1 } else { 0 });
        }
        self.i16(params.len() as i16);
        for param in params {
            let text;
            let bytes: &[u8] = match param {
                Value::Null => {
                    self.i32(-1);
                    continue;
                }
                Value::Int(value) => {
                    text = value.to_string();
                    text.as_bytes()
                }
                Value::Float(value) => {
                    text = float_text(*value);
                    text.as_bytes()
                }
                Value::Text(value) => value.as_bytes(),
                Value::Blob(value) => value,
            };
            if bytes.len() > MAX_MESSAGE {
                return Err(DbError::statement("a parameter for PostgreSQL is longer than 1 GiB"));
            }
            self.i32(bytes.len() as i32);
            self.bytes.extend_from_slice(bytes);
        }
        self.i16(1);
        self.i16(0); // every result column in text
        self.end()
    }

    /// Describe of the unnamed portal, which the server answers with RowDescription or NoData.
    pub(crate) fn describe_portal(&mut self) -> Result<(), DbError> {
        self.begin(Some(b'D'));
        self.bytes.push(b'P');
        self.bytes.push(0);
        self.end()
    }

    /// Execute of the unnamed portal, for at most `max_rows` rows, or all of them with 0; a portal that has more says
    /// PortalSuspended, and the next Execute goes on from there.
    pub(crate) fn execute(&mut self, max_rows: u32) -> Result<(), DbError> {
        self.begin(Some(b'E'));
        self.bytes.push(0);
        self.i32(max_rows.min(i32::MAX as u32) as i32);
        self.end()
    }

    /// Flush: the server sends what it has, without ending the implicit transaction as Sync would, so that the
    /// unnamed portal stays open for the next Execute.
    pub(crate) fn flush(&mut self) -> Result<(), DbError> {
        self.begin(Some(b'H'));
        self.end()
    }

    /// Close of a named statement.
    pub(crate) fn close_statement(&mut self, name: &str) -> Result<(), DbError> {
        self.begin(Some(b'C'));
        self.bytes.push(b'S');
        self.c_string(name.as_bytes(), "a statement's name")?;
        self.end()
    }

    /// Sync: ends an extended query, after which the server sends ReadyForQuery.
    pub(crate) fn sync(&mut self) -> Result<(), DbError> {
        self.begin(Some(b'S'));
        self.end()
    }

    /// CopyFail, the answer to a COPY FROM STDIN, which this driver doesn't feed.
    pub(crate) fn copy_fail(&mut self, reason: &str) -> Result<(), DbError> {
        self.begin(Some(b'f'));
        self.c_string(reason.as_bytes(), "the reason")?;
        self.end()
    }

    pub(crate) fn terminate(&mut self) -> Result<(), DbError> {
        self.begin(Some(b'X'));
        self.end()
    }
}

/// A float as PostgreSQL's float8 input reads it, with its infinities and NaN spelled as PostgreSQL spells them.
pub(crate) fn float_text(value: f64) -> String {
    if value.is_nan() {
        String::from("NaN")
    } else if value == f64::INFINITY {
        String::from("Infinity")
    } else if value == f64::NEG_INFINITY {
        String::from("-Infinity")
    } else {
        format!("{:?}", value)
    }
}

/// A message from the server: its type byte and its body, without the length.
pub(crate) struct Message {
    pub(crate) kind: u8,
    pub(crate) body: Vec<u8>,
}

/// Reads the fields of a message's body, front to back; reading past its end is an error, never a panic.
pub(crate) struct Fields<'a> {
    rest: &'a [u8],
}

fn short() -> DbError {
    broken("a message from the PostgreSQL server ended early")
}

impl<'a> Fields<'a> {
    pub(crate) fn new(body: &'a [u8]) -> Fields<'a> {
        Fields { rest: body }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.rest.len()
    }

    pub(crate) fn rest(&self) -> &'a [u8] {
        self.rest
    }

    pub(crate) fn bytes(&mut self, count: usize) -> Result<&'a [u8], DbError> {
        if count > self.rest.len() {
            return Err(short());
        }
        let (taken, rest) = self.rest.split_at(count);
        self.rest = rest;
        Ok(taken)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, DbError> {
        Ok(self.bytes(1)?[0])
    }

    pub(crate) fn i16(&mut self) -> Result<i16, DbError> {
        let bytes = self.bytes(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    pub(crate) fn i32(&mut self) -> Result<i32, DbError> {
        let bytes = self.bytes(4)?;
        Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// A string that ends at a NUL, without the NUL.
    pub(crate) fn c_string(&mut self) -> Result<&'a [u8], DbError> {
        match self.rest.iter().position(|&b| b == 0) {
            Some(end) => {
                let text = &self.rest[..end];
                self.rest = &self.rest[end + 1..];
                Ok(text)
            }
            None => Err(short()),
        }
    }
}
