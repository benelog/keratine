use keratine_db::Value;

use crate::auth::{caching_sha2_password, native_password};
use crate::connection::{binary_row, text_row};
use crate::packet::{put_lenenc, Reader};
use crate::protocol::{parse_column, parse_err, Column, BINARY_CHARSET, TYPE_DATETIME, TYPE_LONGLONG, TYPE_NEWDECIMAL, TYPE_TINY, TYPE_VAR_STRING, UNSIGNED_FLAG};
use crate::{MySqlOptions, TlsMode};

fn hex(bytes: &[u8]) -> String {
    kera_sha::to_hex(bytes)
}

#[test]
fn scrambles_match_the_servers_formulas() {
    let scramble = b"0123456789abcdefghij";
    assert_eq!(hex(&native_password("secret", scramble)), "f5cac3f3b3df2133feb57db682c71e6ed433a988");
    assert_eq!(hex(&caching_sha2_password("secret", scramble)), "7e4adda2f2d5ef09b4147518becb0cee2939376203650a8c2bb2815959364bd0");
    assert!(native_password("", scramble).is_empty());
}

#[test]
fn length_encoded_integers_round_trip() {
    for value in [0u64, 250, 251, 0xffff, 0x10000, 0xff_ffff, 0x100_0000, u64::MAX] {
        let mut out = Vec::new();
        put_lenenc(&mut out, value);
        assert_eq!(Reader::new(&out).lenenc_int().unwrap(), value);
    }
    assert_eq!(Reader::new(&[0xfb]).lenenc().unwrap(), None);
    assert!(Reader::new(&[0xfc, 1]).lenenc().is_err());
}

fn column(name: &str, column_type: u8, flags: u16, charset: u16) -> Column {
    Column { name: name.to_string(), charset, column_type, flags }
}

#[test]
fn reads_a_column_definition() {
    let mut payload = Vec::new();
    for part in ["def", "app", "todo", "todo", "title", "title"] {
        payload.push(part.len() as u8);
        payload.extend_from_slice(part.as_bytes());
    }
    payload.push(0x0c);
    payload.extend_from_slice(&45u16.to_le_bytes());
    payload.extend_from_slice(&400u32.to_le_bytes());
    payload.push(TYPE_VAR_STRING);
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&[0, 0, 0]);
    let parsed = parse_column(&payload).unwrap();
    assert_eq!(parsed.name, "title");
    assert_eq!(parsed.column_type, TYPE_VAR_STRING);
    assert_eq!(parsed.charset, 45);
}

#[test]
fn reads_text_rows() {
    let columns = vec![
        column("id", TYPE_LONGLONG, 0, BINARY_CHARSET),
        column("title", TYPE_VAR_STRING, 0, 45),
        column("price", TYPE_NEWDECIMAL, 0, BINARY_CHARSET),
        column("data", TYPE_VAR_STRING, 0, BINARY_CHARSET),
        column("note", TYPE_VAR_STRING, 0, 45),
    ];
    let payload = [&[2u8, b'4', b'2'][..], &[3, b'a', b'b', b'c'], &[4, b'1', b'.', b'5', b'0'], &[2, 0xff, 0x00], &[0xfb]].concat();
    let values = text_row(&payload, &columns).unwrap();
    assert_eq!(values, vec![Value::Int(42), Value::Text("abc".to_string()), Value::Text("1.50".to_string()), Value::Blob(vec![0xff, 0]), Value::Null]);
}

#[test]
fn reads_binary_rows() {
    let columns = vec![
        column("small", TYPE_TINY, 0, BINARY_CHARSET),
        column("big", TYPE_LONGLONG, UNSIGNED_FLAG, BINARY_CHARSET),
        column("missing", TYPE_VAR_STRING, 0, 45),
        column("at", TYPE_DATETIME, 0, BINARY_CHARSET),
        column("name", TYPE_VAR_STRING, 0, 45),
    ];
    let mut payload = vec![0u8];
    // Column 2 is NULL: bit 2 + 2 = 4 of the bitmap.
    payload.push(1 << 4);
    payload.push(0xfe); // -2 as a signed TINY
    payload.extend_from_slice(&u64::MAX.to_le_bytes());
    payload.extend_from_slice(&[7, 0xea, 0x07, 3, 9, 14, 5, 0]); // 2026-03-09 14:05:00
    payload.extend_from_slice(&[2, b'h', b'i']);
    let values = binary_row(&payload, &columns).unwrap();
    assert_eq!(
        values,
        vec![
            Value::Int(-2),
            Value::Text("18446744073709551615".to_string()),
            Value::Null,
            Value::Text("2026-03-09 14:05:00".to_string()),
            Value::Text("hi".to_string()),
        ]
    );
}

#[test]
fn reads_an_error_packet() {
    let mut payload = vec![0xff];
    payload.extend_from_slice(&1062u16.to_le_bytes());
    payload.extend_from_slice(b"#23000Duplicate entry 'a' for key 'name'");
    let error = parse_err(&payload);
    assert!(error.is_unique_violation());
    assert_eq!(error.code(), Some(1062));
    assert_eq!(error.sql_state(), Some("23000"));
    assert_eq!(error.message(), "Duplicate entry 'a' for key 'name'");
}

#[test]
fn reads_urls() {
    let options = MySqlOptions::from_url("mysql://app:p%40ss@db.local:3307/todo?allow_public_key_retrieval=true").unwrap();
    assert_eq!(options.host, "db.local");
    assert_eq!(options.port, 3307);
    assert_eq!(options.user, "app");
    assert_eq!(options.password, "p@ss");
    assert_eq!(options.database, Some("todo".to_string()));
    assert!(options.allow_public_key_retrieval);
    let short = MySqlOptions::from_url("mysql://root@localhost").unwrap();
    assert_eq!(short.port, 3306);
    assert_eq!(short.password, "");
    assert!(MySqlOptions::from_url("postgres://x@y").is_err());
    assert!(!format!("{:?}", options).contains("p@ss"));
}

#[test]
fn reads_tls_options_from_urls() {
    let plain = MySqlOptions::from_url("mysql://app@db.local/todo").unwrap();
    assert_eq!(plain.tls, TlsMode::Off);
    assert_eq!(plain.tls_ca, None);
    assert!(plain.tls_verify_host);
    let options = MySqlOptions::from_url("mysql://app@db.local/todo?tls=required&tls_ca=%2Fetc%2Fmysql%2Fca.pem&tls_verify_host=false").unwrap();
    assert_eq!(options.tls, TlsMode::Required);
    assert_eq!(options.tls_ca, Some("/etc/mysql/ca.pem".to_string()));
    assert!(!options.tls_verify_host);
    assert_eq!(MySqlOptions::from_url("mysql://app@db.local?tls=preferred").unwrap().tls, TlsMode::Preferred);
    assert!(MySqlOptions::from_url("mysql://app@db.local?tls=yes").is_err());
    assert!(MySqlOptions::from_url("mysql://app@db.local?tls_verify_host=no").is_err());
}
