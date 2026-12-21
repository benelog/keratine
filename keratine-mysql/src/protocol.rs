//! Constants, and the error that an ERR packet stands for. `replies.rt` reads the packets themselves.

use keratine_db::{DbError, ErrorKind};

use crate::packet::broken;
use crate::replies::{self, ErrPacket};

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

/// A transaction is open.
pub(crate) const SERVER_STATUS_IN_TRANS: u16 = 0x1;
/// The session is in autocommit mode, in which a statement outside a transaction opens none that outlives it.
pub(crate) const SERVER_STATUS_AUTOCOMMIT: u16 = 0x2;
pub(crate) const SERVER_MORE_RESULTS_EXIST: u16 = 0x8;
/// A COM_STMT_EXECUTE opened a cursor, whose rows COM_STMT_FETCH reads.
pub(crate) const SERVER_STATUS_CURSOR_EXISTS: u16 = 0x40;
/// A COM_STMT_FETCH read the cursor's last row.
pub(crate) const SERVER_STATUS_LAST_ROW_SENT: u16 = 0x80;

/// COM_STMT_EXECUTE's flags: no cursor, or a read-only one.
pub(crate) const NO_CURSOR: u8 = 0x00;
pub(crate) const CURSOR_TYPE_READ_ONLY: u8 = 0x01;

pub(crate) const COM_QUIT: u8 = 0x01;
pub(crate) const COM_QUERY: u8 = 0x03;
pub(crate) const COM_PING: u8 = 0x0e;
pub(crate) const COM_STMT_PREPARE: u8 = 0x16;
pub(crate) const COM_STMT_EXECUTE: u8 = 0x17;
pub(crate) const COM_STMT_CLOSE: u8 = 0x19;
pub(crate) const COM_STMT_RESET: u8 = 0x1a;
pub(crate) const COM_STMT_FETCH: u8 = 0x1c;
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
/// MySQL's JSON; MariaDB's is a LONGTEXT.
pub(crate) const TYPE_JSON: u8 = 245;
pub(crate) const TYPE_NEWDECIMAL: u8 = 246;
pub(crate) const TYPE_BLOB: u8 = 252;
pub(crate) const TYPE_VAR_STRING: u8 = 253;

pub(crate) const UNSIGNED_FLAG: u16 = 32;

/// The error that an ERR packet says; one that can't be read is a broken connection.
pub(crate) fn parse_err(payload: &[u8]) -> DbError {
    match replies::parse_err(payload) {
        Ok(packet) => error_of(packet),
        Err(_) => broken("the server sent a malformed error"),
    }
}

fn error_of(packet: ErrPacket) -> DbError {
    let ErrPacket { code, state, message } = packet;
    let state = state.map(|bytes| String::from_utf8_lossy(&bytes).to_string());
    let message = String::from_utf8_lossy(&message).to_string();
    let kind = match code {
        1062 | 1586 => ErrorKind::UniqueViolation,
        1216 | 1217 | 1451 | 1452 => ErrorKind::ForeignKeyViolation,
        // A deadlock's victim, a lock wait that ran out, and NOWAIT on a locked row; 1020 is MariaDB's "record has
        // changed since last read", its serialization failure under innodb_snapshot_isolation.
        1213 | 1205 | 3572 | 1020 => ErrorKind::Concurrency,
        1040 | 1044 | 1045 | 1049 | 1129 | 1130 | 1251 | 2002 | 2003 | 2006 | 2013 => ErrorKind::Connection,
        _ => ErrorKind::Statement,
    };
    DbError::from_database(kind, code as i64, state.as_deref(), &message)
}
