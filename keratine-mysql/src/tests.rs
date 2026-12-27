use std::future::poll_fn;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use keratine_db::{params, AsyncDatabase, Connection, Database, DbError, Drivers, ErrorKind, Fetch, Lock, PoolConfig, Value};
use keratine_db_testing::{certificate, drop_at, Db, Half};

use crate::auth::{caching_sha2_password, native_password};
use crate::session::{binary_values, text_values};
use crate::fields::{put_lenenc, put_lenenc_bytes, Malformed, Reader};
use crate::frame::{self, Inbox, OutOfOrder};
use crate::protocol::{parse_err, BINARY_CHARSET, TYPE_DATETIME, TYPE_JSON, TYPE_LONGLONG, TYPE_NEWDECIMAL, TYPE_TIME, TYPE_TINY, TYPE_VAR_STRING, UNSIGNED_FLAG};
use crate::replies::{parse_column, Column};
use crate::rows::{binary_row, text_row};
use crate::fake::{self, Answer, Script, Step};
use crate::{MySqlDriver, MySqlOptions, TlsMode};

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
    assert_eq!(Reader::new(&[0xff]).lenenc(), Err(Malformed::BadLength));
    // A length that is longer than the packet is refused, and nothing past the packet is read.
    let mut reader = Reader::new(&[3, b'a', b'b']);
    assert_eq!(reader.lenenc_bytes(), Err(Malformed::Short));
    let mut out = Vec::new();
    put_lenenc_bytes(&mut out, b"abc");
    let mut reader = Reader::new(&out);
    assert_eq!(reader.lenenc_bytes().unwrap().to_vec(), b"abc".to_vec());
    assert_eq!(reader.remaining(), 0);
}

fn take_all(inbox: &mut Inbox, sequence: &mut u8) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    while let Ok(Some(payload)) = inbox.take_packet(sequence) {
        packets.push(payload);
    }
    packets
}

#[test]
fn frames_packets() {
    let mut sequence = 7u8;
    let mut bytes = frame::frame(b"hello", &mut sequence);
    assert_eq!(bytes, vec![5, 0, 0, 7, b'h', b'e', b'l', b'l', b'o']);
    assert_eq!(sequence, 8);
    bytes.extend_from_slice(&frame::frame(b"", &mut sequence));
    let mut inbox = Inbox::new();
    let mut reading = 7u8;
    // A byte at a time: nothing is taken until a packet is whole.
    let mut packets = Vec::new();
    for byte in &bytes {
        inbox.extend(&[*byte]);
        packets.extend(take_all(&mut inbox, &mut reading));
    }
    assert_eq!(packets, vec![b"hello".to_vec(), Vec::new()]);
    assert_eq!(reading, 9);
    assert_eq!(inbox.len(), 0);
}

#[test]
fn numbers_wrap_and_order_is_checked() {
    let mut sequence = 255u8;
    let bytes = frame::frame(b"x", &mut sequence);
    assert_eq!(sequence, 0);
    let mut inbox = Inbox::new();
    inbox.extend(&bytes);
    let mut wrong = 3u8;
    assert_eq!(inbox.take_packet(&mut wrong), Err(OutOfOrder));
    assert_eq!(wrong, 3);
    assert_eq!(inbox.len(), bytes.len());
}

#[test]
fn splits_large_payloads() {
    // 0xffffff bytes fill one frame, so an empty frame follows; one more byte goes into a second frame.
    for size in [0xff_ffff, 0xff_ffff + 1] {
        let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let mut sequence = 0u8;
        let bytes = frame::frame(&payload, &mut sequence);
        assert_eq!(sequence, 2);
        assert_eq!(bytes.len(), size + 8);
        assert_eq!(bytes[..4].to_vec(), vec![0xff, 0xff, 0xff, 0]);
        let mut inbox = Inbox::new();
        inbox.extend(&bytes[..bytes.len() - 1]);
        let mut reading = 0u8;
        assert_eq!(inbox.take_packet(&mut reading), Ok(None));
        inbox.extend(&bytes[bytes.len() - 1..]);
        assert_eq!(inbox.take_packet(&mut reading), Ok(Some(payload)));
        assert_eq!(reading, 2);
    }
}

fn column(name: &str, column_type: u8, flags: u16, charset: u16) -> Column {
    Column { name: name.as_bytes().to_vec(), charset, column_type, flags }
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
    assert_eq!(parsed.name, b"title".to_vec());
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
    let values = text_values(&payload, &columns).unwrap();
    assert_eq!(values, vec![Value::Int(42), Value::Text("abc".to_string()), Value::Text("1.50".to_string()), Value::Blob(vec![0xff, 0]), Value::Null]);
    // One value too few, or one too many, and the row is refused.
    assert_eq!(text_row(&payload, 6), Err(Malformed::Short));
    assert_eq!(text_row(&payload, 4), Err(Malformed::Extra));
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
    let kinds: Vec<u8> = columns.iter().map(|c| c.column_type).collect();
    let values = binary_values(&payload, &kinds, &columns).unwrap();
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
    let mut longer = payload.clone();
    longer.push(0);
    assert_eq!(binary_row(&longer, &kinds), Err(Malformed::Extra));
    assert_eq!(binary_row(&payload[..payload.len() - 1], &kinds), Err(Malformed::Short));
}

#[test]
fn reads_json_as_text() {
    // MySQL 8.4 gives a JSON column the binary charset, and JSON_OBJECT's result the connection's.
    let columns = vec![column("doc", TYPE_JSON, 0, BINARY_CHARSET), column("made", TYPE_JSON, 0, 45), column("raw", TYPE_VAR_STRING, 0, BINARY_CHARSET)];
    let kinds: Vec<u8> = columns.iter().map(|c| c.column_type).collect();
    let cells = [&[8u8][..], "\"한글\"".as_bytes(), &[2, b'{', b'}', 2, b'{', b'}']].concat();
    let expected = vec![Value::Text("\"한글\"".to_string()), Value::Text("{}".to_string()), Value::Blob(b"{}".to_vec())];
    assert_eq!(text_values(&cells, &columns).unwrap(), expected);
    assert_eq!(binary_values(&[&[0u8, 0][..], &cells].concat(), &kinds, &columns).unwrap(), expected);
}

#[test]
fn reads_binary_times() {
    let columns = vec![column("t", TYPE_TIME, 0, BINARY_CHARSET), column("u", TYPE_TIME, 0, BINARY_CHARSET)];
    let kinds = vec![TYPE_TIME, TYPE_TIME];
    let mut payload = vec![0u8, 0];
    payload.extend_from_slice(&[8, 1, 1, 0, 0, 0, 2, 3, 4]); // -26:03:04
    payload.extend_from_slice(&[0]);
    let values = binary_values(&payload, &kinds, &columns).unwrap();
    assert_eq!(values, vec![Value::Text("-26:03:04".to_string()), Value::Text("00:00:00".to_string())]);
    // A time of 5 bytes is no TIME.
    let bad = [0u8, 0, 5, 0, 0, 0, 0, 0, 0];
    assert!(binary_values(&bad, &kinds[..1], &columns[..1]).is_err());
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

    // A transaction that lost to another one, in each of the server's ways to say so.
    for (code, state) in [(1213u16, "40001"), (1205, "HY000"), (3572, "HY000"), (1020, "HY000")] {
        let mut payload = vec![0xff];
        payload.extend_from_slice(&code.to_le_bytes());
        payload.extend_from_slice(format!("#{}try restarting transaction", state).as_bytes());
        let error = parse_err(&payload);
        assert!(error.is_concurrency_failure(), "{}", code);
        assert_eq!(error.code(), Some(code as i64));
    }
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
    assert_eq!(options.statement_cache, 64);
    assert_eq!(MySqlOptions::from_url("mysql://app@db.local?statement_cache=0").unwrap().statement_cache, 0);
    assert!(MySqlOptions::from_url("mysql://app@db.local?statement_cache=many").is_err());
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
    assert_eq!(plain.tls_ca.path(), None);
    assert!(plain.tls_verify_host);
    let options = MySqlOptions::from_url("mysql://app@db.local/todo?tls=required&tls_ca=%2Fetc%2Fmysql%2Fca.pem&tls_verify_host=false").unwrap();
    assert_eq!(options.tls, TlsMode::Required);
    assert_eq!(options.tls_ca.path(), Some("/etc/mysql/ca.pem"));
    assert!(!options.tls_verify_host);
    assert_eq!(MySqlOptions::from_url("mysql://app@db.local?tls=preferred").unwrap().tls, TlsMode::Preferred);
    assert!(MySqlOptions::from_url("mysql://app@db.local?tls=yes").is_err());
    assert!(MySqlOptions::from_url("mysql://app@db.local?tls_verify_host=no").is_err());
}

#[test]
fn an_unknown_option_is_refused_by_its_name() {
    for (query, key) in [
        ("tsl=s3cret", "tsl"),
        ("tls=required&tls_verify-host=s3cret", "tls_verify-host"),
        ("sslmode=s3cret", "sslmode"),
        ("ssl-mode=s3cret&tls=required", "ssl-mode"),
        ("TLS=s3cret", "TLS"),
        ("=s3cret", ""),
        ("tls", "tls"),
        ("tls_ca=s3cret&unknown", "unknown"),
    ] {
        let url = format!("mysql://app:s3cret@db.local/todo?{}", query);
        let refused = Drivers::new().with(MySqlDriver).open(&url, PoolConfig::default()).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
        let named = [format!("a MySQL URL has no option {};", key), format!("{} in a MySQL URL has no value;", key)];
        assert!(named.iter().any(|start| refused.message().starts_with(start.as_str())), "{}", refused);
        assert!(!format!("{} {:?}", refused, refused).contains("s3cret"), "{}", refused);
    }
    // An empty piece is no option.
    for query in ["?", "?&", "?tls=required&", "?&&tls=required"] {
        assert!(MySqlOptions::from_url(&format!("mysql://app@db.local/todo{}", query)).is_ok(), "{}", query);
    }
}

/// Secrets with what means something in a URL left unescaped, as in `keratine-db`'s tests; `leaks` knows every piece.
fn unescaped_secrets() -> Vec<String> {
    let marks = ["?", "@", "/", ":", "&", "=", "#", "%", "[", "]"];
    let mut all: Vec<String> = Vec::new();
    for first in marks {
        for second in marks {
            all.push(format!("s3c{}r3t{}m0re", first, second));
        }
    }
    for odd in ["12?m0re", "s3c@12?m0re", "s3c@r3t:12?m0re=1", "?s3c", "s3c?", "s3c?r3t&m0re", "s3c@r3t?m0re=1&s3c"] {
        all.push(String::from(odd));
    }
    all
}

fn leaks(text: &str) -> bool {
    ["s3c", "r3t", "m0re"].iter().any(|piece| text.contains(piece))
}

#[test]
fn no_part_of_a_secret_is_in_an_error_or_in_debug() {
    for secret in unescaped_secrets() {
        for url in [
            format!("mysql://kera:{}@db.local:3307/todo?tls=required", secret),
            format!("mysql://kera:{}@db.local", secret),
            format!("mysql://kera@db.local/todo?password={}", secret),
        ] {
            let said = match MySqlOptions::from_url(&url) {
                Ok(options) => format!("{:?}", options),
                Err(error) => format!("{} {:?}", error, error),
            };
            assert!(!leaks(&said), "{}: {}", url, said);
            if let Err(error) = Drivers::new().with(MySqlDriver).open(&url, PoolConfig::default()) {
                assert_eq!(error.kind(), ErrorKind::Usage, "{}", url);
                assert!(!leaks(&format!("{} {:?}", error, error)), "{}: {}", url, error);
            }
        }
    }
}

#[test]
fn a_tls_option_with_no_tls_is_refused() {
    for (query, key) in [
        ("tls_ca=/ca.pem", "tls_ca"),
        ("tls_ca=/ca.pem&tls=off", "tls_ca"),
        ("tls=off&tls_ca=/ca.pem", "tls_ca"),
        ("tls=required&tls_ca=/ca.pem&tls=off", "tls_ca"),
        ("tls_verify_host=true", "tls_verify_host"),
        ("tls_verify_host=false&tls=off", "tls_verify_host"),
        ("tls=off&tls_verify_host=true", "tls_verify_host"),
    ] {
        let refused = Drivers::new().with(MySqlDriver).open(&format!("mysql://app@db.local/todo?{}", query), PoolConfig::default()).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
        assert!(refused.message().starts_with(&format!("{} in a ", key)) && refused.message().contains("needs"), "{}", refused);
    }
    for mode in ["preferred", "required"] {
        for query in [format!("tls={}&tls_ca=/ca.pem&tls_verify_host=false", mode), format!("tls_verify_host=false&tls_ca=/ca.pem&tls={}", mode)] {
            let options = MySqlOptions::from_url(&format!("mysql://app@db.local/todo?{}", query)).unwrap();
            assert_eq!((options.tls_ca.path(), options.tls_verify_host), (Some("/ca.pem"), false), "{}", query);
        }
    }
    assert!(MySqlOptions::from_url("mysql://app@db.local/todo?tls=off").is_ok());
    // From code it is refused as it opens, before it connects: nothing listens at port 1.
    let built = MySqlOptions::new("127.0.0.1", 1, "app", "").tls_ca_file("/ca.pem");
    for half in halves() {
        let refused = half.connect(&built).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", refused);
        assert_eq!(half.connect(&built.clone().tls(TlsMode::Required)).err().unwrap().kind(), ErrorKind::Connection);
    }
}

/// Both halves of the driver, over each of which a test runs in turn.
fn halves() -> Vec<Half> {
    Half::both().unwrap()
}

const UPDATE: &str = "UPDATE t SET a = ? WHERE b = ?";
const DELETE: &str = "DELETE FROM t WHERE b = ?";

fn fake_server(script: Script) -> (MySqlOptions, std::thread::JoinHandle<fake::Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (MySqlOptions::new("127.0.0.1", port, "app", ""), fake::serve(listener, script))
}

#[test]
fn prepares_a_statement_used_twice_once() {
    for half in halves() {
        let (options, server) = fake_server(Script { max_statements: 16382, forgets: false });
        let mut connection = half.connect(&options).unwrap();
        connection.execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        connection.execute(UPDATE, &[Value::Int(3), Value::Int(4)]).unwrap();
        drop(connection);
        let seen = server.join().unwrap();
        assert_eq!(seen.prepares, vec![UPDATE.to_string()]);
        assert_eq!(seen.executes, 2);
        // Closing the connection closes the statement that it kept.
        assert_eq!(seen.closes, 1);
    }
}

#[test]
fn without_a_cache_each_use_prepares() {
    for half in halves() {
        let (options, server) = fake_server(Script { max_statements: 16382, forgets: false });
        let mut connection = half.connect(&options.statement_cache(0)).unwrap();
        connection.execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        connection.execute(UPDATE, &[Value::Int(3), Value::Int(4)]).unwrap();
        drop(connection);
        let seen = server.join().unwrap();
        assert_eq!(seen.prepares.len(), 2);
        assert_eq!(seen.closes, 2);
    }
}

#[test]
fn evicts_the_statement_used_longest_ago() {
    for half in halves() {
        // The server allows one statement, below the 8 asked for, so the cache holds one.
        let (options, server) = fake_server(Script { max_statements: 1, forgets: false });
        let mut connection = half.connect(&options.statement_cache(8)).unwrap();
        connection.execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        connection.execute(DELETE, &[Value::Int(1)]).unwrap();
        connection.execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        drop(connection);
        let seen = server.join().unwrap();
        assert_eq!(seen.prepares, vec![UPDATE.to_string(), DELETE.to_string(), UPDATE.to_string()]);
        // Two closed on eviction, one when the connection closed.
        assert_eq!(seen.closes, 3);
    }
}

#[test]
fn prepares_again_when_the_server_forgot() {
    for half in halves() {
        let (options, server) = fake_server(Script { max_statements: 16382, forgets: true });
        let mut connection = half.connect(&options).unwrap();
        connection.execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        // The server answers this execution with error 1243, and the driver prepares the statement again.
        connection.execute(UPDATE, &[Value::Int(3), Value::Int(4)]).unwrap();
        drop(connection);
        let seen = server.join().unwrap();
        assert_eq!(seen.prepares.len(), 2);
        assert_eq!(seen.executes, 3);
    }
}

#[test]
fn the_driver_reads_mysql_and_mariadb_urls() {
    use keratine_db::{Driver, Drivers, PoolConfig};

    let driver = crate::MySqlDriver;
    for url in ["mysql://kera:pw@db.local:3307/shop", "mariadb://kera:pw@db.local:3307/shop"] {
        let target = driver.connector(url).unwrap().target();
        assert_eq!((target.system.as_str(), target.host.as_deref(), target.port), ("mysql", Some("db.local"), Some(3307)));
        assert_eq!(target.namespace.as_deref(), Some("shop"));
        assert_eq!(driver.async_connector(url).unwrap().target(), target);
    }
    // Opening the pool connects to nothing until a statement runs.
    let db = Drivers::new().with(driver).open("mysql://kera@127.0.0.1:1/x", PoolConfig::default()).unwrap();
    assert_eq!(db.target().system, "mysql");
    assert!(driver.connector("postgres://kera@h/db").is_err());
}

#[test]
fn batched_inserts_are_rewritten_as_many_rows() {
    use crate::batch::{row_insert, RowInsert};

    let shape = row_insert("INSERT INTO t (a, b) VALUES (?, ?)").unwrap();
    assert_eq!(shape, RowInsert { head: "INSERT INTO t (a, b) VALUES ", row: "(?, ?)", tail: "", params: 2 });
    assert_eq!(shape.with_rows(3), "INSERT INTO t (a, b) VALUES (?, ?), (?, ?), (?, ?)");

    let upsert = row_insert("insert into t (a, b) value (?, now()) on duplicate key update b = values(b)").unwrap();
    assert_eq!((upsert.row, upsert.tail, upsert.params), ("(?, now())", " on duplicate key update b = values(b)", 1));
    let quoted = row_insert("REPLACE INTO `va?ues` (a) /* VALUES ? */ VALUES ('it''s ?', \"\\\"?\", ?) -- ?\n").unwrap();
    assert_eq!((quoted.head, quoted.params), ("REPLACE INTO `va?ues` (a) /* VALUES ? */ VALUES ", 1));

    for refused in [
        "UPDATE t SET a = ? WHERE id = ?",
        "INSERT INTO t (a) SELECT a FROM u WHERE b = ?",
        "INSERT INTO t SET a = ?",
        "INSERT INTO t (a) VALUES (?), (?)",
        "INSERT INTO t (a) VALUES (?) ON DUPLICATE KEY UPDATE a = ?",
        "INSERT INTO t (a) VALUES (?) ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(id)",
        "INSERT INTO t (a) VALUES (?); DELETE FROM t",
        "INSERT INTO t (a) VALUES (?",
        "",
    ] {
        assert_eq!(row_insert(refused), None, "{}", refused);
    }
}

#[test]
fn rewritten_batches_fit_the_packet_and_the_parameters() {
    use crate::batch::{encoded_size, row_insert, MAX_PARAMETERS};

    let shape = row_insert("INSERT INTO t (a, b) VALUES (?, ?)").unwrap();
    let batch: Vec<Vec<Value>> = (0..100).map(|i| vec![Value::Int(i), Value::Text("x".repeat(100))]).collect();
    let row = encoded_size(&batch[0]);
    assert_eq!(row, 3 + 8 + 3 + 109);
    // Everything fits a large packet; a packet for about ten rows takes ten at a time; one row goes even if too large.
    assert_eq!(shape.chunk_end(&batch, 0, 64 << 20), 100);
    assert_eq!(shape.chunk_end(&batch, 0, 1024 + 10 * row), 10);
    assert_eq!(shape.chunk_end(&batch, 95, 1024 + 10 * row), 100);
    assert_eq!(shape.chunk_end(&batch, 0, 10), 1);

    let wide = row_insert("INSERT INTO t VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)").unwrap();
    let many: Vec<Vec<Value>> = (0..10_000).map(|_| vec![Value::Null; 10]).collect();
    assert_eq!(wide.chunk_end(&many, 0, 1 << 30), MAX_PARAMETERS / 10);
}

/// An RSA key of 2048 bits, made for these tests with `openssl genrsa 2048 | openssl rsa -pubout`.
const SERVER_KEY: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA7b62idAi+xaX9kPCji70
ZKHWQAhD5UnQDWinHTzVyKZxQBynC7B0RG2PyP67AbH/d/5K7/vh2JrINRJ0kNLI
TwVYlm8fV7lfBlFbY++gpVzZ0l7a8faKU6gEXCdCiWMJVd8EkipZgtDtTbKqFupX
HuScaAMFLCHN+XME0GexEcaAh35sKzung+uWflSm1QAKgspSKiC4gM5ft18Er9g1
OvH+yCEq5qvqPVioLyKXwBFiHIEBLe2rdgHNtJd8rWbMI4bX7N2VgSNZmT1ZDzbk
XAgfPlJghTrEZKmFF+e9WKSn1l0UAaeIdw66bWmdt/Ky39yNedTF7wLmO/quVLlT
YQIDAQAB
-----END PUBLIC KEY-----
";

/// The packet that hands over the server's RSA key.
fn key_packet() -> Step {
    Step::Send([&[1u8][..], SERVER_KEY.as_bytes()].concat())
}

/// Logs in to a server that plays `steps`, over TLS or not: how it went, and what the client sent after its handshake
/// response.
fn login(half: &Half, over_tls: bool, options: impl FnOnce(MySqlOptions) -> MySqlOptions, steps: Vec<Step>) -> (Result<(), DbError>, Vec<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::log_in(listener, over_tls, steps);
    let base = MySqlOptions::new("127.0.0.1", port, "app", "secret").statement_cache(0).connect_timeout(Duration::from_secs(5));
    let opened = half.connect(&options(if over_tls { with_the_fakes_ca(base) } else { base })).map(|_| ());
    (opened, server.join().unwrap())
}

#[test]
fn a_key_that_was_asked_for_encrypts_the_password() {
    for half in halves() {
        let steps = vec![Step::Send(vec![1, 4]), Step::Read, key_packet(), Step::Read, Step::Send(fake::OK.to_vec())];
        let (opened, sent) = login(&half, false, |options| options.allow_public_key_retrieval(true), steps);
        opened.unwrap();
        // The request for the key, and the password encrypted to it.
        assert_eq!(sent[0], vec![2]);
        assert_eq!(sent[1].len(), 256);
        assert_eq!(sent.len(), 2);
    }
}

#[test]
fn a_key_that_was_not_asked_for_is_refused_before_the_password() {
    for half in halves() {
        // Whether or not the option would have let the driver ask.
        for allowed in [false, true] {
            let (opened, sent) = login(&half, false, |options| options.allow_public_key_retrieval(allowed), vec![key_packet()]);
            assert!(sent.is_empty(), "{} packets, the first of {} bytes", sent.len(), sent[0].len());
            let refused = opened.unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::Connection);
            assert!(refused.message().contains("didn't ask for"), "{}", refused.message());
        }
        // With a configured key, whether before the driver used it or after.
        let (opened, sent) = login(&half, false, |options| options.server_public_key(SERVER_KEY), vec![key_packet()]);
        assert!(opened.is_err() && sent.is_empty());
        let (opened, sent) = login(&half, false, |options| options.server_public_key(SERVER_KEY), vec![Step::Send(vec![1, 4]), Step::Read, key_packet()]);
        assert!(opened.is_err());
        assert_eq!(sent.len(), 1);
        // One request takes one key.
        let twice = vec![Step::Send(vec![1, 4]), Step::Read, key_packet(), Step::Read, key_packet()];
        let (opened, sent) = login(&half, false, |options| options.allow_public_key_retrieval(true), twice);
        assert!(opened.is_err());
        assert_eq!(sent.iter().map(|packet: &Vec<u8>| packet.len()).collect::<Vec<usize>>(), vec![1, 256]);
        // A switch of plugins, which starts the exchange again, ends the request.
        let switch = [&[0xfeu8][..], b"caching_sha2_password\0ABCDEFGHIJKLMNOPQRST\0"].concat();
        let switched = vec![Step::Send(vec![1, 4]), Step::Read, Step::Send(switch), Step::Read, key_packet()];
        let (opened, sent) = login(&half, false, |options| options.allow_public_key_retrieval(true), switched);
        assert!(opened.is_err());
        assert_eq!(sent.iter().map(|packet: &Vec<u8>| packet.len()).collect::<Vec<usize>>(), vec![1, 32]);
    }
}

#[test]
fn over_tls_the_password_goes_as_it_is_and_no_key_is_taken() {
    for half in halves() {
        let run = |steps: Vec<Step>| login(&half, true, |options| options.allow_public_key_retrieval(true), steps);
        let (outcome, sent) = run(vec![Step::Send(vec![1, 4]), Step::Read, Step::Send(fake::OK.to_vec())]);
        outcome.unwrap();
        assert_eq!(sent, vec![b"secret\0".to_vec()]);
        let (outcome, sent) = run(vec![key_packet()]);
        assert!(outcome.is_err() && sent.is_empty());
        let (outcome, sent) = run(vec![Step::Send(vec![1, 4]), Step::Read, key_packet()]);
        assert!(outcome.is_err());
        assert_eq!(sent.len(), 1);
    }
}

#[test]
fn tls_is_used_as_the_option_says() {
    for half in halves() {
        // This server offers none.
        let (options, server) = fake_server(Script { max_statements: 16382, forgets: false });
        half.connect(&options.tls(TlsMode::Preferred)).unwrap().execute(UPDATE, &[Value::Int(1), Value::Int(2)]).unwrap();
        assert_eq!(server.join().unwrap().executes, 1);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let options = MySqlOptions::new("127.0.0.1", listener.local_addr().unwrap().port(), "app", "").tls(TlsMode::Required);
        let _server = fake::greet(listener);
        let refused = half.connect(&options).err().unwrap();
        assert_eq!(refused.message(), "TLS is required, and the MySQL server doesn't offer it");

        // These do, and the certificate has to lead to a CA that is trusted and name the host, each unless it is told not to.
        let (options, _seen) = slow_server(true, Duration::ZERO);
        half.connect(&options.clone().tls(TlsMode::Preferred)).unwrap();
        let (elsewhere, _seen) = slow_server_at("127.0.0.2", true, Duration::ZERO);
        let refused = half.connect(&elsewhere).err().unwrap();
        assert!(refused.message().contains("the TLS handshake with the MySQL server failed"), "{}", refused);
        half.connect(&elsewhere.tls_verify_host(false)).unwrap();
    }
}

#[test]
fn what_comes_before_the_tls_handshake_is_refused() {
    for half in halves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let options = MySqlOptions::new("127.0.0.1", listener.local_addr().unwrap().port(), "app", "");
        let server = fake::hasty_before_tls(listener);
        let refused = half.connect(&with_the_fakes_ca(options)).err().unwrap();
        assert_eq!((refused.kind(), refused.message()), (ErrorKind::Connection, "the MySQL server sent data before the TLS handshake"));
        assert!(!server.join().unwrap());
    }
}

#[test]
fn either_connection_says_what_it_is_and_what_it_keeps() {
    for over_tls in [false, true] {
        let (options, _seen) = slow_server(over_tls, Duration::ZERO);
        let options = options.statement_cache(8);
        let mut plain = options.open().unwrap();
        plain.query("SELECT ?", &[Value::Int(1)]).unwrap();
        assert_eq!((plain.server_version(), plain.tls_cipher_suite().is_some(), plain.cached_statements()), ("8.4.0-fake", over_tls, 1));
        let reactor = Reactor::start().unwrap();
        let mut waiting = block_on(options.open_async(&reactor)).unwrap();
        block_on(keratine_db::AsyncConnection::query(&mut waiting, "SELECT ?", &[Value::Int(1)])).unwrap();
        assert_eq!((waiting.server_version(), waiting.tls_cipher_suite().is_some(), waiting.cached_statements()), ("8.4.0-fake", over_tls, 1));
    }
}

/// The status flags of a session in autocommit mode, outside a transaction and inside one.
const IDLE: u16 = 0x2;
const OPEN: u16 = 0x3;

/// A pool of one over a server that gives `answers`, command by command.
fn pool_over(half: &Half, answers: Vec<Answer>) -> (Db, JoinHandle<Vec<String>>) {
    pool_with(half, answers, |options| options)
}

fn pool_with(half: &Half, answers: Vec<Answer>, options: impl FnOnce(MySqlOptions) -> MySqlOptions) -> (Db, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::converse(listener, answers);
    let base = MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0);
    (half.pool(options(base), PoolConfig { max_connections: 1, ..PoolConfig::default() }), server)
}

#[test]
fn a_transaction_that_a_script_left_open_is_rolled_back_on_return() {
    for half in halves() {
        let script = "BEGIN; INSERT INTO t VALUES (1); INSERT INTO t VALUES (1); COMMIT";
        let more = 0x8;
        let (db, server) = pool_over(&half, vec![
            Answer::at_once(fake::ok(IDLE)),
            Answer { after: Duration::ZERO, packets: vec![fake::ok(OPEN | more), fake::ok(OPEN | more), fake::err(1062, "Duplicate entry")] },
            // An EOF as servers before CLIENT_DEPRECATE_EOF send it: the header, warnings and the status.
            Answer::at_once(vec![0xfe, 0, 0, OPEN as u8, 0]),
            Answer::at_once(fake::ok(IDLE)),
            Answer::at_once(fake::ok(IDLE)),
        ]);
        assert!(db.execute_batch(script).unwrap_err().is_unique_violation());
        db.execute("DELETE FROM t", params![]).unwrap();
        drop(db);
        assert_eq!(server.join().unwrap(), vec!["OPTION 0", script, "OPTION 1", "ROLLBACK", "DELETE FROM t"]);
    }
}

#[test]
fn only_an_error_that_may_have_changed_the_transaction_asks_the_server() {
    for half in halves() {
        let (db, server) = pool_over(&half, vec![
            // A refused change of rows opens no transaction, so nothing is asked.
            Answer::at_once(fake::err(1062, "Duplicate entry")),
            Answer::at_once(fake::err(1146, "no such table")),
            // A procedure may have started one before it failed, and the error doesn't say.
            Answer::at_once(fake::err(1644, "signalled")),
            Answer::at_once(fake::ok(OPEN)),
            Answer::at_once(fake::ok(IDLE)),
            Answer::at_once(fake::err(1644, "signalled")),
            Answer::at_once(fake::ok(IDLE)),
            Answer::at_once(fake::ok(IDLE)),
        ]);
        assert!(db.execute("INSERT INTO t VALUES (1)", params![]).is_err());
        assert!(db.query(" select * from missing", params![]).is_err());
        assert!(db.execute("CALL opens()", params![]).is_err());
        assert!(db.execute("CALL fails()", params![]).is_err());
        db.execute("DELETE FROM t", params![]).unwrap();
        drop(db);
        let expected = vec!["INSERT INTO t VALUES (1)", " select * from missing", "CALL opens()", "PING", "ROLLBACK", "CALL fails()", "PING", "DELETE FROM t"];
        assert_eq!(server.join().unwrap(), expected);
    }
}

#[test]
fn a_late_reply_is_not_read_as_the_next_statements() {
    for half in halves() {
        let mut late = fake::ok(OPEN);
        late[1] = 5; // rows changed
        let answers = vec![Answer::at_once(fake::ok(OPEN)), Answer { after: Duration::from_millis(300), packets: vec![late] }];
        let (db, server) = pool_with(&half, answers, |options| options.read_timeout(Duration::from_millis(100)));
        let mut second = None;
        let outcome: Result<(), DbError> = db.transaction(|tx| {
            let late = tx.execute("UPDATE a", params![]).unwrap_err();
            assert_eq!(late.kind(), ErrorKind::Connection);
            assert!(late.message().contains("for 100 ms (read_timeout)"), "{}", late);
            // By now the reply to the first UPDATE has come, and is all that there is to read.
            std::thread::sleep(Duration::from_millis(500));
            second = Some(tx.execute("UPDATE b", params![]));
            Ok(())
        });
        assert_eq!(second.unwrap().unwrap_err().kind(), ErrorKind::Connection);
        assert_eq!(outcome.unwrap_err().kind(), ErrorKind::Connection);
        drop(db);
        assert_eq!(server.join().unwrap(), vec!["START TRANSACTION", "UPDATE a"]);
    }
}

#[test]
fn after_a_deadlock_the_transaction_runs_nothing_more() {
    for half in halves() {
        let (db, server) = pool_over(&half, vec![
            Answer::at_once(fake::ok(OPEN)),
            // A duplicate key undoes its statement alone, which the driver knows without asking.
            Answer::at_once(fake::err(1062, "Duplicate entry")),
            Answer::at_once(fake::ok(OPEN)),
            // A lock wait that ran out may or may not have ended the transaction; here it hasn't.
            Answer::at_once(fake::err(1205, "Lock wait timeout exceeded")),
            Answer::at_once(fake::ok(OPEN)),
            Answer::at_once(fake::ok(OPEN)),
            Answer::at_once(fake::err(1213, "Deadlock found")),
            Answer::at_once(fake::ok(IDLE)),
            Answer::at_once(fake::ok(IDLE)),
        ]);
        let outcome: Result<(), DbError> = db.transaction(|tx| {
            assert!(tx.execute("INSERT a", params![]).unwrap_err().is_unique_violation());
            tx.execute("INSERT b", params![])?;
            assert_eq!(tx.execute("UPDATE c", params![]).unwrap_err().code(), Some(1205));
            tx.execute("INSERT d", params![])?;
            assert_eq!(tx.execute("UPDATE e", params![]).unwrap_err().code(), Some(1213));
            assert!(tx.execute("INSERT f", params![]).is_err());
            Ok(())
        });
        assert!(outcome.unwrap_err().is_concurrency_failure());
        drop(db);
        let expected = vec!["START TRANSACTION", "INSERT a", "INSERT b", "UPDATE c", "PING", "INSERT d", "UPDATE e", "PING", "ROLLBACK"];
        assert_eq!(server.join().unwrap(), expected);
    }
}

/// A pool of one that checks its connection at every use, over a server that answers one statement and then says
/// nothing, to a new connection either; the listener has to live as long as the test.
fn pool_that_goes_silent(acquire_timeout: Duration) -> (Database, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fake::converse(listener.try_clone().unwrap(), vec![Answer::at_once(fake::ok(IDLE))]);
    let options = MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0);
    let db = Database::new(options, PoolConfig { max_connections: 1, acquire_timeout, validation_interval: Duration::ZERO });
    db.execute("DELETE FROM t", params![]).unwrap();
    (db, listener)
}

#[test]
fn a_silent_server_holds_a_caller_no_longer_than_acquire_timeout() {
    // The check alone takes all of the first, and of the second a second, which leaves the rest to a new connection.
    for (timeout, kind) in [(300, ErrorKind::PoolTimeout), (1500, ErrorKind::Connection)] {
        let (db, _listener) = pool_that_goes_silent(Duration::from_millis(timeout));
        let started = Instant::now();
        let failed = db.connection().err().unwrap();
        assert_eq!(failed.kind(), kind);
        assert!(!failed.message().contains("os error"), "{}", failed);
        if kind == ErrorKind::Connection {
            // Not `connect_timeout`, which is longer than the caller had left.
            assert!(failed.message().ends_with(" ms (what was left of acquire_timeout)"), "{}", failed);
        }
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(timeout - 50) && took < Duration::from_millis(timeout + 1000), "{:?}", took);
    }
}

#[test]
fn a_check_leaves_the_statements_their_own_timeout() {
    let late = |millis: u64| Answer { after: Duration::from_millis(millis), packets: vec![fake::ok(IDLE)] };
    for (read_timeout, passes) in [(None, true), (Some(Duration::from_millis(150)), false)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = fake::converse(listener, vec![Answer::at_once(fake::ok(IDLE)), late(500)]);
        let mut options = MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0);
        if let Some(timeout) = read_timeout {
            options = options.read_timeout(timeout);
        }
        let mut connection = options.open().unwrap();
        // The check's limit is shorter than the statement takes in one case, and longer than it may in the other.
        assert!(connection.is_alive(Duration::from_millis(if passes { 200 } else { 5000 })));
        assert_eq!(connection.execute("DELETE FROM t", &[]).is_ok(), passes);
    }
}

#[test]
fn connecting_ends_within_its_timeout_to_the_last_answer() {
    for half in halves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // The login passes, and SELECT @@max_prepared_stmt_count, which the statement cache asks, gets no answer for 3 s.
        let _server = fake::converse(listener, vec![Answer { after: Duration::from_secs(3), packets: Vec::new() }]);
        let started = Instant::now();
        let options = MySqlOptions::new("127.0.0.1", port, "app", "").connect_timeout(Duration::from_millis(200));
        let failed = half.connect(&options).err().unwrap();
        assert_eq!(failed.kind(), ErrorKind::Connection);
        assert_eq!(failed.message(), "the MySQL server sent nothing for 200 ms (connect_timeout)");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }
}

#[test]
fn urls_set_the_timeouts() {
    let read = |query: &str| MySqlOptions::from_url(&format!("mysql://app@db.local/todo{}", query));
    let seconds = |count: u64| Duration::from_secs(count);
    let unset = read("").unwrap();
    assert_eq!((unset.connect_timeout, unset.read_timeout), (seconds(10), None));
    let set = read("?connect_timeout=3&read_timeout=30").unwrap();
    assert_eq!((set.connect_timeout, set.read_timeout), (seconds(3), Some(seconds(30))));
    // No time at all would fail every connection, and every read.
    let zero = read("?connect_timeout=0&read_timeout=0").unwrap();
    assert_eq!((zero.connect_timeout, zero.read_timeout), (seconds(1), None));
    assert_eq!(read("").unwrap().read_timeout(Duration::ZERO).read_timeout, None);
    for key in ["connect_timeout", "read_timeout"] {
        for value in ["", "soon", "-1", "1.5", "30s", "4294967296", "18446744073709551615"] {
            let refused = read(&format!("?{}={}", key, value)).err().unwrap();
            assert_eq!(refused.kind(), ErrorKind::Usage, "{}={}", key, value);
            assert!(refused.message().starts_with(key), "{}", refused);
        }
    }
}

#[test]
fn a_read_timeout_in_the_url_ends_the_wait_for_a_silent_server() {
    for half in halves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // The login passes, and the statement gets no answer.
        let server = fake::converse(listener, Vec::new());
        let url = format!("mysql://app@127.0.0.1:{}/todo?statement_cache=0&read_timeout=1", port);
        let db = half.open(&Drivers::new().with(MySqlDriver), &url, PoolConfig::default()).unwrap();
        let started = Instant::now();
        let silent = db.execute("DELETE FROM t", params![]).unwrap_err();
        assert_eq!(silent.kind(), ErrorKind::Connection);
        assert_eq!(silent.message(), "the MySQL server sent nothing for 1 s (read_timeout), and may still finish the statement");
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{:?}", took);
        // The connection is closed and not kept, which ends the server's side.
        assert_eq!(server.join().unwrap(), vec!["DELETE FROM t"]);
        assert_eq!(db.state().idle, 0);
    }
}

#[test]
fn a_connect_timeout_in_the_url_ends_the_wait_for_a_greeting() {
    for half in halves() {
        // The system takes the connection, and nobody greets it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("mysql://app@127.0.0.1:{}/todo?connect_timeout=1", listener.local_addr().unwrap().port());
        let started = Instant::now();
        let silent = half.connect(&MySqlOptions::from_url(&url).unwrap()).err().unwrap();
        assert_eq!(silent.kind(), ErrorKind::Connection);
        assert_eq!(silent.message(), "the MySQL server sent nothing for 1 s (connect_timeout)");
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{:?}", took);
    }
}

/// A pool of one over `fake::deaf`, over TLS or not, whose statements have `limit` for each wait.
fn pool_that_goes_deaf(half: &Half, over_tls: bool, limit: Duration) -> (Db, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::deaf(listener, over_tls);
    let mut options = MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0).read_timeout(limit);
    if over_tls {
        options = with_the_fakes_ca(options);
    }
    (half.pool(options, PoolConfig { max_connections: 1, ..PoolConfig::default() }), server)
}

fn with_the_fakes_ca(options: MySqlOptions) -> MySqlOptions {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-ca-{}.pem", base, std::process::id());
    std::fs::write(&path, certificate::CA_PEM).unwrap();
    options.tls(TlsMode::Required).tls_ca_file(&path)
}

#[test]
fn a_silent_server_is_named_with_the_limit_over_tls_too() {
    for half in halves() {
        let (db, server) = pool_that_goes_deaf(&half, true, Duration::from_millis(500));
        let silent = db.execute("DELETE FROM t", params![]).unwrap_err();
        assert_eq!(silent.kind(), ErrorKind::Connection);
        assert_eq!(silent.message(), "the MySQL server sent nothing for 500 ms (read_timeout), and may still finish the statement");
        db.execute("DELETE FROM t", params![]).unwrap();
        drop(db);
        assert_eq!(server.join().unwrap(), 1);

        // Silent in the TLS handshake, which `connect_timeout` bounds.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let options = MySqlOptions::new("127.0.0.1", listener.local_addr().unwrap().port(), "app", "").connect_timeout(Duration::from_millis(200));
        let server = fake::silent_before_tls(listener);
        let silent = half.connect(&with_the_fakes_ca(options)).err().unwrap();
        assert_eq!(silent.kind(), ErrorKind::Connection);
        assert!(silent.message().contains("the MySQL server sent nothing for 200 ms (connect_timeout)"), "{}", silent);
        assert!(!silent.message().contains("os error"), "{}", silent);
        server.join().unwrap();
    }
}

/// More than both sockets hold: Linux lets one hold 4 MiB to send and 32 MiB that nobody has read, by default at most.
const TOO_MUCH: usize = 40 << 20;

#[test]
fn a_server_that_takes_no_more_bytes_is_given_up_within_the_limit() {
    for half in halves() {
        for over_tls in [false, true] {
            let (db, server) = pool_that_goes_deaf(&half, over_tls, Duration::from_secs(2));
            let large = [Value::Blob(vec![7u8; TOO_MUCH])];
            let started = Instant::now();
            let stuck = db.execute("INSERT INTO t VALUES (?)", &large[..]).unwrap_err();
            let took = started.elapsed();
            assert_eq!(stuck.kind(), ErrorKind::Connection, "{}", stuck);
            assert_eq!(stuck.message(), "the MySQL server took nothing more for 2 s (read_timeout)");
            // One wait, however little room the buffers had left.
            assert!(took >= Duration::from_millis(1900) && took < Duration::from_millis(3800), "{:?}", took);
            assert_eq!(db.state().idle, 0);
            db.execute("DELETE FROM t", params![]).unwrap();
            drop(db);
            assert_eq!(server.join().unwrap(), 1);
        }
    }
}

#[test]
fn a_login_that_the_server_takes_no_more_of_ends_within_connect_timeout() {
    for half in halves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = fake::greet(listener);
        let options = MySqlOptions::new("127.0.0.1", port, &"x".repeat(TOO_MUCH), "").connect_timeout(Duration::from_secs(1));
        let started = Instant::now();
        let stuck = half.connect(&options).err().unwrap();
        assert_eq!(stuck.message(), "the MySQL server took nothing more for 1 s (connect_timeout)");
        assert!(started.elapsed() < Duration::from_millis(1900), "{:?}", started.elapsed());
    }
}

#[test]
fn after_a_write_that_ran_out_a_connection_sends_nothing_more() {
    for half in halves() {
        // No pool stands before the driver here: a second statement would go into the middle of the first one's parameter.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = fake::deaf(listener, false);
        let mut one = half.connect(&MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0).read_timeout(Duration::from_secs(1))).unwrap();
        let stuck = one.execute("INSERT INTO t VALUES (?)", &[Value::Blob(vec![7u8; TOO_MUCH])]).unwrap_err();
        let started = Instant::now();
        let refused = one.execute("DELETE FROM t", &[]).unwrap_err();
        assert_eq!((refused.kind(), refused.message()), (ErrorKind::Connection, stuck.message()));
        assert!(!one.is_alive(Duration::from_secs(1)));
        drop(one);
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    }
}

#[test]
fn a_locks_name_is_the_databases_too_and_fits_the_server() {
    use crate::session::lock_name;

    let name = lock_name("Todo", "keratine_migrate");
    // MySQL refuses a name of over 64 characters.
    assert!(name.starts_with("keratine_") && name.len() == 49, "{}", name);
    assert_eq!(name, lock_name("todo", "keratine_migrate"));
    assert_ne!(name, lock_name("other", "keratine_migrate"));
    assert_ne!(name, lock_name("todo", "nightly"));
    assert_ne!(lock_name("ab", "c"), lock_name("a", "bc"));
}

#[test]
fn a_lock_is_what_get_lock_says() {
    for half in halves() {
        // What the server says to the statement's preparation, with one column and one parameter, and to its execution.
        let says = |value: Option<i64>| {
            let mut row = vec![0x00, if value.is_none() { 0x04 } else { 0x00 }];
            if let Some(value) = value {
                row.extend_from_slice(&value.to_le_bytes());
            }
            let prepared = vec![vec![0x00, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0], fake::column("?", 253), fake::column("GET_LOCK(?, 0)", 8)];
            let ran = vec![vec![1], fake::column("GET_LOCK(?, 0)", 8), row, vec![0xfe, 0, 0, IDLE as u8, 0, 0, 0]];
            [Answer { after: Duration::ZERO, packets: prepared }, Answer { after: Duration::ZERO, packets: ran }]
        };
        let answers = [says(Some(0)), says(Some(1)), says(None), says(Some(1)), says(Some(0))].into_iter().flatten().collect::<Vec<Answer>>();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = fake::converse(listener, answers);
        let mut one = half.connect(&MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0)).unwrap();
        assert_eq!(one.lock("nightly").unwrap(), Lock::Busy);
        assert_eq!(one.lock("nightly").unwrap(), Lock::Held);
        assert_eq!(one.lock("nightly").unwrap_err().kind(), ErrorKind::Statement);
        one.unlock("nightly").unwrap();
        assert_eq!(one.unlock("nightly").unwrap_err().message(), "this MySQL session no longer held the lock nightly");
        drop(one);
        server.join().unwrap();
    }
}

/// Options for a server of `fake::serve_all`, which it has started.
fn slow_server(over_tls: bool, after: Duration) -> (MySqlOptions, Arc<Mutex<fake::Sessions>>) {
    slow_server_at("127.0.0.1", over_tls, after)
}

/// The same at `host`; the certificate names 127.0.0.1 alone.
fn slow_server_at(host: &str, over_tls: bool, after: Duration) -> (MySqlOptions, Arc<Mutex<fake::Sessions>>) {
    let listener = TcpListener::bind((host, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let options = MySqlOptions::new(host, port, "app", "").statement_cache(0).read_timeout(Duration::from_secs(20));
    let seen = fake::serve_all(listener, over_tls, after);
    (if over_tls { with_the_fakes_ca(options) } else { options }, seen)
}

/// Waits until the server has `count` sessions, which it learns of a little after the client.
fn await_sessions(seen: &Mutex<fake::Sessions>, count: usize) {
    let started = Instant::now();
    while seen.lock().unwrap().open != count {
        assert!(started.elapsed() < Duration::from_secs(20), "{} sessions, not {}", seen.lock().unwrap().open, count);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_statement_or_a_transaction_dropped_at_any_wait_leaves_no_connection_behind() {
    type Work = fn(&AsyncDatabase, usize) -> Option<Result<(), DbError>>;
    // What each does, and how many waits it has at least.
    let works: [(&str, usize, Work); 6] = [
        ("a query", 5, |db, wait| drop_at(async { db.query("SELECT 1", params![]).await.map(|_| ()) }, wait)),
        ("a prepared statement", 10, |db, wait| drop_at(async { db.query("SELECT ?", params![1]).await.map(|_| ()) }, wait)),
        ("a cursor", 20, |db, wait| {
            let db = db.with_fetch(Fetch::Cursor(1));
            drop_at(async { db.query_each("SELECT ?", params![1], |_| Ok(())).await.map(|count| assert_eq!(count, 2)) }, wait)
        }),
        ("a script", 15, |db, wait| drop_at(db.execute_batch("UPDATE a; UPDATE b"), wait)),
        // Its error doesn't say whether a transaction is open, so the pool asks.
        ("a call that fails", 10, |db, wait| {
            drop_at(async { db.execute("CALL fails()", params![]).await }, wait).map(|failed| {
                assert_eq!(failed.unwrap_err().code(), Some(1644));
                Ok(())
            })
        }),
        ("a transaction", 30, |db, wait| {
            let work = db.transaction(|tx| {
                Box::pin(async move {
                    tx.execute("UPDATE a", params![]).await?;
                    tx.query("SELECT ?", params![1]).await?;
                    Ok::<(), DbError>(())
                })
            });
            drop_at(work, wait)
        }),
    ];
    let mut next = 1000;
    for over_tls in [false, true] {
        let (options, seen) = slow_server(over_tls, Duration::ZERO);
        let reactor = Reactor::start().unwrap();
        let db = AsyncDatabase::new(options, &reactor, PoolConfig { max_connections: 1, ..PoolConfig::default() });
        for (label, least, work) in &works {
            block_on(db.query("SELECT 0", params![])).unwrap();
            let mut dropped = 0;
            for wait in 1.. {
                let done = work(&db, wait);
                let state = db.state();
                assert_eq!((state.used, state.idle), (0, done.is_some() as usize), "{} dropped at wait {}", label, wait);
                assert_eq!((reactor.waits().sockets, reactor.waits().timers), (0, 0), "{} dropped at wait {}", label, wait);
                // The next caller gets the answer to its own question, and is in nobody's transaction.
                next += 1;
                let rows = block_on(db.query(&format!("SELECT {}", next), params![])).unwrap();
                assert_eq!(rows[0].get::<i64>("n").unwrap(), next);
                // Not the last that the server saw, which may be the other connection's goodbye.
                let expected = format!("I SELECT {}", next);
                assert!(seen.lock().unwrap().commands.contains(&expected), "{} dropped at wait {}", label, wait);
                await_sessions(&seen, 1);
                match done {
                    None => dropped += 1,
                    // A reply that comes in five pieces is waited for that often, unless this thread was late for some.
                    Some(done) => {
                        done.unwrap();
                        if wait > *least {
                            break;
                        }
                    }
                }
            }
            assert!(dropped > 0, "{} never waited", label);
        }
        drop(db);
        await_sessions(&seen, 0);
    }
}

#[test]
fn a_login_dropped_at_any_wait_closes_what_it_opened() {
    for over_tls in [false, true] {
        let (options, seen) = slow_server(over_tls, Duration::ZERO);
        // With a cache, the login asks for max_prepared_stmt_count too.
        let options = options.statement_cache(8);
        let reactor = Reactor::start().unwrap();
        for wait in 1.. {
            let opened = drop_at(options.open_async(&reactor), wait);
            if let Some(opened) = opened {
                let connection = opened.unwrap();
                assert_eq!(connection.tls_cipher_suite().is_some(), over_tls);
                assert!(wait > 1, "it never waited");
                drop(connection);
                await_sessions(&seen, 0);
                break;
            }
            let waits = reactor.waits();
            assert_eq!((waits.sockets, waits.timers), (0, 0), "dropped at wait {}", wait);
            await_sessions(&seen, 0);
        }
        // Those that were let in may have asked that and said goodbye, and none said anything else.
        let commands = &seen.lock().unwrap().commands;
        assert!(commands.iter().any(|command| command == "I X"), "{:?}", commands);
        assert!(commands.iter().all(|command| command == "I X" || command == "I SELECT @@max_prepared_stmt_count"), "{:?}", commands);
    }
}

#[test]
fn a_statement_dropped_while_it_is_sent_leaves_no_connection_behind() {
    for over_tls in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = fake::deaf(listener, over_tls);
        let options = MySqlOptions::new("127.0.0.1", port, "app", "").statement_cache(0);
        let reactor = Reactor::start().unwrap();
        let db = AsyncDatabase::new(if over_tls { with_the_fakes_ca(options) } else { options }, &reactor, PoolConfig { max_connections: 1, ..PoolConfig::default() });
        drop(block_on(db.connection()).unwrap());
        // The server reads no more than the start of the statement, which is all text, so the wait is for room.
        let large = format!("INSERT INTO t VALUES ('{}')", "x".repeat(TOO_MUCH));
        assert!(drop_at(db.execute(&large, params![]), 1).is_none());
        assert_eq!((db.state().used, db.state().idle), (0, 0));
        block_on(db.execute("DELETE FROM t", params![])).unwrap();
        drop(db);
        assert_eq!(server.join().unwrap(), 1);
    }
}

#[test]
fn statements_that_wait_hold_no_thread() {
    // Twenty connections log in and wait 300 ms each for their answers, all on this thread.
    let (options, seen) = slow_server(false, Duration::from_millis(300));
    let reactor = Reactor::start().unwrap();
    let db = AsyncDatabase::new(options, &reactor, PoolConfig { max_connections: 20, ..PoolConfig::default() });
    let started = Instant::now();
    let texts: Vec<String> = (0..20).map(|n| format!("SELECT {}", n)).collect();
    let mut asked: Vec<_> = texts.iter().map(|sql| Box::pin(db.query(sql, params![]))).collect();
    let mut answers: Vec<Option<i64>> = vec![None; asked.len()];
    block_on(poll_fn(|context| {
        for (future, answer) in asked.iter_mut().zip(answers.iter_mut()) {
            if answer.is_none() {
                if let Poll::Ready(rows) = future.as_mut().poll(context) {
                    *answer = Some(rows.unwrap()[0].get::<i64>("n").unwrap());
                }
            }
        }
        if answers.iter().all(|answer| answer.is_some()) { Poll::Ready(()) } else { Poll::Pending }
    }));
    assert_eq!(answers, (0..20).map(Some).collect::<Vec<Option<i64>>>());
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    assert_eq!(seen.lock().unwrap().open, 20);
}

/// A file of this test's own, with `text`, and in place of the one that was there, if any.
fn replace_file(name: &str, text: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-mysql-{}-{}.pem", base, name, std::process::id());
    std::fs::write(format!("{}.new", path), text).unwrap();
    std::fs::rename(format!("{}.new", path), &path).unwrap();
    path
}

#[test]
fn many_logins_over_tls_read_the_ca_file_once() {
    let (options, _seen) = slow_server(true, Duration::ZERO);
    let options = options.tls_ca_file(&replace_file("once", certificate::CA_PEM));
    assert_eq!(options.tls_ca.reads(), 0);
    for half in halves() {
        // Three at a time, by a pool's own clone of the options.
        let db = half.pool(options.clone(), PoolConfig { max_connections: 3, ..PoolConfig::default() });
        let opened: Result<(), DbError> = db.held(|_| db.held(|_| db.held(|_| Ok(assert_eq!(db.state().used, 3)))));
        opened.unwrap();
        assert_eq!(options.tls_ca.reads(), 1, "{}", half);
        for _ in 0..3 {
            half.connect(&options).unwrap();
        }
        assert_eq!(options.tls_ca.reads(), 1, "{}", half);
    }
}

#[test]
fn the_next_login_sees_a_ca_file_that_was_replaced() {
    for half in halves() {
        let (options, _seen) = slow_server(true, Duration::ZERO);
        let path = replace_file("rotated", certificate::OTHER_CA_PEM);
        let options = options.tls_ca_file(&path);
        let refused = |why: &str| {
            let refused = half.connect(&options).err().unwrap();
            assert_eq!(refused.kind(), ErrorKind::Connection);
            assert!(refused.message().contains(why), "{}: {}", half, refused);
        };
        refused("UnknownIssuer");
        // The server's CA is added, and later taken out.
        replace_file("rotated", &format!("{}{}", certificate::OTHER_CA_PEM, certificate::CA_PEM));
        half.connect(&options).unwrap();
        half.connect(&options).unwrap();
        assert_eq!(options.tls_ca.reads(), 2);
        replace_file("rotated", certificate::OTHER_CA_PEM);
        refused("UnknownIssuer");
        // A file that has gone is said, whatever was read before, until there is one again.
        std::fs::remove_file(&path).unwrap();
        refused("cannot read the certificates to trust");
        replace_file("rotated", certificate::CA_PEM);
        half.connect(&options).unwrap();
        assert_eq!(options.tls_ca.reads(), 5);
    }
}
