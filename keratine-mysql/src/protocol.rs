//! Constants and the packets that most replies share: OK, ERR, EOF and column definitions.

use keratine_db::{DbError, ErrorKind};

use crate::packet::Reader;

pub(crate) const CLIENT_LONG_PASSWORD: u32 = 0x1;
pub(crate) const CLIENT_LONG_FLAG: u32 = 0x4;
pub(crate) const CLIENT_CONNECT_WITH_DB: u32 = 0x8;
pub(crate) const CLIENT_PROTOCOL_41: u32 = 0x200;
pub(crate) const CLIENT_SSL: u32 = 0x800;
pub(crate) const CLIENT_TRANSACTIONS: u32 = 0x2000;
pub(crate) const CLIENT_SECURE_CONNECTION: u32 = 0x8000;
pub(crate) const CLIENT_MULTI_RESULTS: u32 = 0x2_0000;
pub(crate) const CLIENT_PS_MULTI_RESULTS: u32 = 0x4_0000;
pub(crate) const CLIENT_PLUGIN_AUTH: u32 = 0x8_0000;
pub(crate) const CLIENT_PLUGIN_AUTH_LENENC_DATA: u32 = 0x20_0000;
pub(crate) const CLIENT_DEPRECATE_EOF: u32 = 0x100_0000;

pub(crate) const SERVER_MORE_RESULTS_EXIST: u16 = 0x8;

pub(crate) const COM_QUIT: u8 = 0x01;
pub(crate) const COM_QUERY: u8 = 0x03;
pub(crate) const COM_PING: u8 = 0x0e;
pub(crate) const COM_STMT_PREPARE: u8 = 0x16;
pub(crate) const COM_STMT_EXECUTE: u8 = 0x17;
pub(crate) const COM_STMT_CLOSE: u8 = 0x19;
pub(crate) const COM_SET_OPTION: u8 = 0x1b;

/// utf8mb4_general_ci, which MySQL and MariaDB both know.
pub(crate) const UTF8MB4: u8 = 45;
/// The collation of binary strings, which become blobs.
pub(crate) const BINARY_CHARSET: u16 = 63;

pub(crate) const TYPE_DECIMAL: u8 = 0;
pub(crate) const TYPE_TINY: u8 = 1;
pub(crate) const TYPE_SHORT: u8 = 2;
pub(crate) const TYPE_LONG: u8 = 3;
pub(crate) const TYPE_FLOAT: u8 = 4;
pub(crate) const TYPE_DOUBLE: u8 = 5;
pub(crate) const TYPE_NULL: u8 = 6;
pub(crate) const TYPE_TIMESTAMP: u8 = 7;
pub(crate) const TYPE_LONGLONG: u8 = 8;
pub(crate) const TYPE_INT24: u8 = 9;
pub(crate) const TYPE_DATE: u8 = 10;
pub(crate) const TYPE_TIME: u8 = 11;
pub(crate) const TYPE_DATETIME: u8 = 12;
pub(crate) const TYPE_YEAR: u8 = 13;
pub(crate) const TYPE_BIT: u8 = 16;
pub(crate) const TYPE_NEWDECIMAL: u8 = 246;
pub(crate) const TYPE_BLOB: u8 = 252;
pub(crate) const TYPE_VAR_STRING: u8 = 253;

pub(crate) const UNSIGNED_FLAG: u16 = 32;

/// What an OK packet says.
pub(crate) struct Done {
    pub(crate) affected_rows: u64,
    pub(crate) last_insert_id: u64,
    pub(crate) status: u16,
}

/// An OK packet, or the OK that ends a result set when EOF is deprecated; both start with one header byte.
pub(crate) fn parse_ok(payload: &[u8]) -> Result<Done, DbError> {
    let mut reader = Reader::new(payload);
    reader.u8()?;
    let affected_rows = reader.lenenc_int()?;
    let last_insert_id = reader.lenenc_int()?;
    let status = if reader.remaining() >= 2 { reader.u16()? } else { 0 };
    Ok(Done { affected_rows, last_insert_id, status })
}

/// The status flags of an old-style EOF packet.
pub(crate) fn parse_eof_status(payload: &[u8]) -> Result<u16, DbError> {
    let mut reader = Reader::new(payload);
    reader.u8()?;
    if reader.remaining() < 4 {
        return Ok(0);
    }
    reader.u16()?;
    reader.u16()
}

pub(crate) fn parse_err(payload: &[u8]) -> DbError {
    let mut reader = Reader::new(payload);
    let _ = reader.u8();
    let code = match reader.u16() {
        Ok(code) => code,
        Err(_) => return DbError::connection("the server sent a malformed error"),
    };
    let mut state: Option<String> = None;
    if reader.remaining() >= 6 && payload[3] == b'#' {
        let _ = reader.u8();
        if let Ok(bytes) = reader.take(5) {
            state = Some(String::from_utf8_lossy(bytes).to_string());
        }
    }
    let message = String::from_utf8_lossy(reader.rest()).to_string();
    let kind = match code {
        1062 | 1586 => ErrorKind::UniqueViolation,
        1216 | 1217 | 1451 | 1452 => ErrorKind::ForeignKeyViolation,
        1040 | 1044 | 1045 | 1049 | 1129 | 1130 | 1251 | 2002 | 2003 | 2006 | 2013 => ErrorKind::Connection,
        _ => ErrorKind::Statement,
    };
    DbError::from_database(kind, code as i64, state.as_deref(), &message)
}

/// The parts of a column definition that reading its values needs.
#[derive(Clone, Debug)]
pub(crate) struct Column {
    pub(crate) name: String,
    pub(crate) charset: u16,
    pub(crate) column_type: u8,
    pub(crate) flags: u16,
}

impl Column {
    pub(crate) fn is_unsigned(&self) -> bool {
        self.flags & UNSIGNED_FLAG != 0
    }
}

pub(crate) fn parse_column(payload: &[u8]) -> Result<Column, DbError> {
    let mut reader = Reader::new(payload);
    for _ in 0..4 {
        reader.lenenc_bytes()?; // catalog, schema, table, original table
    }
    let name = String::from_utf8_lossy(reader.lenenc_bytes()?).to_string();
    reader.lenenc_bytes()?; // original name
    reader.lenenc_int()?; // the length of the fixed fields, 0x0c
    let charset = reader.u16()?;
    reader.u32()?; // column length
    let column_type = reader.u8()?;
    let flags = reader.u16()?;
    Ok(Column { name, charset, column_type, flags })
}
