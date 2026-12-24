use std::net::TcpListener;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use keratine_db::{params, Connection, Database, DbError, DbTarget, Drivers, ErrorKind, Fetch, Lock, PoolConfig, Value};

use crate::connection::{data_row, row_description, server_error};
use crate::fake::{self, Answer};
use crate::message::{float_text, Fields, Writer};
use crate::scram::Scram;
use crate::sql::{integer_column, is_copy, number_placeholders, returning_column, rows_of_tag, value_of, with_returning, BOOL, BYTEA, FLOAT8, INT4, INT8};
use crate::{PostgresDriver, PostgresOptions, SslMode};
use keratine_db::Connect;

fn numbered(sql: &str) -> (String, usize) {
    number_placeholders(sql)
}

#[test]
fn placeholders_are_numbered_outside_quotes_and_comments() {
    assert_eq!(numbered("SELECT * FROM t WHERE a = ? AND b > ?"), ("SELECT * FROM t WHERE a = $1 AND b > $2".to_string(), 2));
    assert_eq!(numbered("SELECT '?', \"?\", ? -- ?\n, ?"), ("SELECT '?', \"?\", $1 -- ?\n, $2".to_string(), 2));
    assert_eq!(numbered("SELECT 'it''s ?', ?"), ("SELECT 'it''s ?', $1".to_string(), 1));
    assert_eq!(numbered("SELECT E'a\\'?', ?"), ("SELECT E'a\\'?', $1".to_string(), 1));
    // Without E, a backslash is an ordinary character, so the string ends at the next quote.
    assert_eq!(numbered("SELECT 'a\\', ?"), ("SELECT 'a\\', $1".to_string(), 1));
    assert_eq!(numbered("SELECT /* ? /* ? */ ? */ ?"), ("SELECT /* ? /* ? */ ? */ $1".to_string(), 1));
    assert_eq!(numbered("SELECT $$ ? $$, $tag$ ? $$ ? $tag$, ?"), ("SELECT $$ ? $$, $tag$ ? $$ ? $tag$, $1".to_string(), 1));
    assert_eq!(numbered("SELECT data ?? 'key', ?"), ("SELECT data ? 'key', $1".to_string(), 1));
    // A carriage return ends a line comment, as a line feed does.
    assert_eq!(numbered("SELECT 1 -- ?\r, ?"), ("SELECT 1 -- ?\r, $1".to_string(), 1));
    // PostgreSQL's own numbering passes through, with no `?` to count.
    assert_eq!(numbered("SELECT $1, a$b FROM t"), ("SELECT $1, a$b FROM t".to_string(), 0));
    assert_eq!(numbered("SELECT '한글 ?', ?"), ("SELECT '한글 ?', $1".to_string(), 1));
    // Strings and comments left open run to the end.
    assert_eq!(numbered("SELECT 'open ?"), ("SELECT 'open ?".to_string(), 0));
    assert_eq!(numbered("SELECT ? /* open ?"), ("SELECT $1 /* open ?".to_string(), 1));
}

#[test]
fn a_copy_is_known_by_its_first_word() {
    for sql in ["COPY t FROM STDIN", " \t\x0b\n;; copy(SELECT 1) TO STDOUT", "/* a /* b */ */ -- c\rCopy t FROM STDIN", "COPY"] {
        assert!(is_copy(sql), "{}", sql);
    }
    for sql in ["", "-- COPY t FROM STDIN", "SELECT 1; COPY t FROM STDIN", "COPYING", "copy$t", "\"COPY\"", "WITH copy AS (SELECT 1) SELECT * FROM copy", "한글"] {
        assert!(!is_copy(sql), "{}", sql);
    }
}

#[test]
fn command_tags_count_rows() {
    assert_eq!(rows_of_tag(b"INSERT 0 3"), 3);
    assert_eq!(rows_of_tag(b"UPDATE 2"), 2);
    assert_eq!(rows_of_tag(b"DELETE 0"), 0);
    assert_eq!(rows_of_tag(b"SELECT 5"), 5);
    assert_eq!(rows_of_tag(b"CREATE TABLE"), 0);
    assert_eq!(rows_of_tag(b""), 0);
}

#[test]
fn inserts_ask_for_their_key() {
    assert_eq!(returning_column("id"), "id");
    assert_eq!(returning_column("Todo Id"), "\"Todo Id\"");
    assert_eq!(returning_column("a\"b"), "\"a\"\"b\"");
    let insert = "INSERT INTO t (a) VALUES (?)";
    // What ends the statement stays after the clause: spaces, a `;`, and comments, with a `;` of their own or not.
    for rest in ["", " ; \n", " -- note", " -- note;", " /* note */", "; -- note", ";/* note */", " /* a /* b */ ; */ ; -- c\n;", " -- c\r;", " -- 'c", "\x0b;"] {
        assert_eq!(with_returning(&format!("{}{}", insert, rest), "id"), format!("{} RETURNING id{}", insert, rest));
    }
    // What looks like a comment or a `;` in a string or a name is the statement's.
    for sql in ["INSERT INTO t SELECT '-- a;'", "INSERT INTO t SELECT $$ /* ; $$", "INSERT INTO t SELECT a -- b\n FROM \"u;--\"", "INSERT INTO t SELECT 한글", "INSERT INTO t SELECT 1 - 2 / 3"] {
        assert_eq!(with_returning(&format!("{}; -- c", sql), "id"), format!("{} RETURNING id; -- c", sql));
    }
    assert_eq!(with_returning("", "id"), " RETURNING id");
}

#[test]
fn a_key_is_asked_for_as_an_integer() {
    assert_eq!(integer_column("id"), "id & -1::bigint");
    assert_eq!(integer_column("Todo Id"), "\"Todo Id\" & -1::bigint");
}

#[test]
fn a_returning_of_its_own_gets_the_key_as_its_last_column() {
    let insert = "INSERT INTO t (a) VALUES (?)";
    // It is the statement's last clause, so the key goes where a RETURNING would, whatever the clause has already.
    for own in [
        " RETURNING a", " returning id", "\nReturning\t*", " RETURNING t.*", " RETURNING a AS id", " RETURNING a AS returning", " RETURNING lower(a) || ')'",
        " RETURNING/* c */\"이름\"", " RETURNING (SELECT max(b) FROM u)", " ON CONFLICT (a) DO UPDATE SET a = 'returning' RETURNING a, 'x'",
    ] {
        for rest in ["", " ; \n", " -- note", "; -- RETURNING b", " /* , b */ ;", " -- c\r;"] {
            assert_eq!(with_returning(&format!("{}{}{}", insert, own, rest), "id"), format!("{}{}, id{}", insert, own, rest));
        }
    }
    assert_eq!(with_returning("INSERT INTO t DEFAULT VALUES RETURNING a", &integer_column("Todo Id")), "INSERT INTO t DEFAULT VALUES RETURNING a, \"Todo Id\" & -1::bigint");
    // One in parentheses belongs to another statement, or to a function of JSON's, and the statement may have its own.
    for sql in [
        "WITH x AS (INSERT INTO u (a) VALUES (?) RETURNING id) INSERT INTO t (u) SELECT id FROM x",
        "WITH x AS (DELETE FROM u WHERE (a = ')') RETURNING (id), a) INSERT INTO t (u) SELECT id FROM x",
        "INSERT INTO t (a) VALUES (JSON_VALUE(?, '$.a' RETURNING int))",
    ] {
        assert_eq!(with_returning(&format!("{} -- c", sql), "id"), format!("{} RETURNING id -- c", sql));
        assert_eq!(with_returning(&format!("{} RETURNING u -- c", sql), "id"), format!("{} RETURNING u, id -- c", sql));
    }
    // The word in a string, a quoted name or a comment, or as a part of another word, is no clause.
    for sql in [
        "INSERT INTO t SELECT 'x RETURNING a'", "INSERT INTO t SELECT E'\\' RETURNING a'", "INSERT INTO t SELECT $$ RETURNING a $$", "INSERT INTO t SELECT $q$ RETURNING $$ a $q$",
        "INSERT INTO \"returning\" SELECT 1", "INSERT INTO t /* RETURNING a */ SELECT 1", "INSERT INTO t -- RETURNING a\n SELECT 1",
        "INSERT INTO returning_t SELECT a$returning, 한returning FROM u",
    ] {
        assert_eq!(with_returning(&format!("{};", sql), "id"), format!("{} RETURNING id;", sql));
    }
    // Nor is it after a `.` or an AS, where PostgreSQL takes any word for a name.
    for sql in [
        "INSERT INTO t SELECT u.returning FROM u", "INSERT INTO t SELECT u . /* c */ returning FROM u", "INSERT INTO t SELECT 1 AS returning", "INSERT INTO t SELECT 1 AS -- c\n\x0bRETURNING",
        "INSERT INTO t SELECT $1.returning",
    ] {
        assert_eq!(with_returning(sql, "id"), format!("{} RETURNING id", sql));
        assert_eq!(with_returning(&format!("{} RETURNING a", sql), "id"), format!("{} RETURNING a, id", sql));
    }
    // A `.` may also end a number, and `as` be a name itself.
    for sql in ["INSERT INTO t SELECT 1. RETURNING a", "INSERT INTO t SELECT u.as RETURNING a", "INSERT INTO t SELECT 1 AS as RETURNING a", "INSERT INTO t SELECT u.* RETURNING a", "INSERT INTO t SELECT a AS \"b\" RETURNING a"] {
        assert_eq!(with_returning(sql, "id"), format!("{}, id", sql));
    }
    // What isn't SQL gets an answer too, for the server to refuse.
    for sql in ["RETURNING", ")", "((", "."] {
        assert!(with_returning(sql, "id").starts_with(sql), "{}", sql);
    }
}

#[test]
fn values_come_from_text_by_type() {
    assert_eq!(value_of(b"42", INT4), Value::Int(42));
    assert_eq!(value_of(b"-9223372036854775808", INT8), Value::Int(i64::MIN));
    assert_eq!(value_of(b"t", BOOL), Value::Int(1));
    assert_eq!(value_of(b"f", BOOL), Value::Int(0));
    assert_eq!(value_of(b"2.5", FLOAT8), Value::Float(2.5));
    assert_eq!(value_of(b"-Infinity", FLOAT8), Value::Float(f64::NEG_INFINITY));
    assert!(matches!(value_of(b"NaN", FLOAT8), Value::Float(x) if x.is_nan()));
    assert_eq!(value_of(b"\\x00ff10", BYTEA), Value::Blob(vec![0, 255, 16]));
    assert_eq!(value_of(b"12.34", 1700), Value::Text("12.34".to_string()));
    assert_eq!(value_of(b"2026-03-09 14:05:06", 1114), Value::Text("2026-03-09 14:05:06".to_string()));
    assert_eq!(value_of(&[0xff, 0xfe], 25), Value::Blob(vec![0xff, 0xfe]));
    assert_eq!(float_text(2.5), "2.5");
    assert_eq!(float_text(f64::INFINITY), "Infinity");
    assert_eq!(float_text(f64::NAN), "NaN");
}

fn messages(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let length = i32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
        out.push((rest[0], rest[5..1 + length].to_vec()));
        rest = &rest[1 + length..];
    }
    out
}

#[test]
fn a_round_is_parse_bind_describe_execute_sync() {
    let mut out = Writer::new();
    out.parse("keratine_1", "SELECT $1, $2, $3, $4").unwrap();
    out.bind("keratine_1", &[Value::Int(7), Value::Null, Value::Text("é".to_string()), Value::Blob(vec![1, 2])]).unwrap();
    out.describe_portal().unwrap();
    out.execute(0).unwrap();
    out.sync().unwrap();
    let sent = messages(out.bytes());
    let kinds: Vec<u8> = sent.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, b"PBDES".to_vec());
    assert_eq!(sent[0].1, b"keratine_1\0SELECT $1, $2, $3, $4\0\0\0".to_vec());
    let mut bind = Vec::new();
    bind.extend_from_slice(b"\0keratine_1\0");
    bind.extend_from_slice(&[0, 4, 0, 0, 0, 0, 0, 0, 0, 1]); // formats: text but the blob
    bind.extend_from_slice(&[0, 4]);
    bind.extend_from_slice(&[0, 0, 0, 1, b'7']);
    bind.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    bind.extend_from_slice(&[0, 0, 0, 2, 0xc3, 0xa9]);
    bind.extend_from_slice(&[0, 0, 0, 2, 1, 2]);
    bind.extend_from_slice(&[0, 1, 0, 0]);
    assert_eq!(sent[1].1, bind);
    assert_eq!(sent[2].1, b"P\0".to_vec());
    assert_eq!(sent[3].1, vec![0, 0, 0, 0, 0]);
    assert!(sent[4].1.is_empty());
}

#[test]
fn a_nul_never_reaches_a_c_string() {
    let mut out = Writer::new();
    let error = out.parse("", "SELECT 1\0; DROP TABLE t").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Statement);
    assert!(Writer::new().query("a\0b").is_err());
    assert!(Writer::new().startup(&[("user", "a\0database")]).is_err());
}

#[test]
fn startup_names_the_protocol_and_parameters() {
    let mut out = Writer::new();
    out.startup(&[("user", "kera"), ("database", "db")]).unwrap();
    let bytes = out.bytes();
    assert_eq!(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize, bytes.len());
    assert_eq!(&bytes[4..8], &196_608i32.to_be_bytes());
    assert_eq!(&bytes[8..], b"user\0kera\0database\0db\0\0");
}

#[test]
fn rows_are_read_against_their_description() {
    let mut description = Vec::new();
    description.extend_from_slice(&2i16.to_be_bytes());
    for (name, oid) in [("id", 20i32), ("title", 25)] {
        description.extend_from_slice(name.as_bytes());
        description.push(0);
        description.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
        description.extend_from_slice(&oid.to_be_bytes());
        description.extend_from_slice(&[0, 8, 0xff, 0xff, 0xff, 0xff, 0, 0]);
    }
    let (names, types) = row_description(&description).unwrap();
    assert_eq!(names, vec!["id".to_string(), "title".to_string()]);
    assert_eq!(types, vec![20, 25]);

    let mut row = Vec::new();
    row.extend_from_slice(&2i16.to_be_bytes());
    row.extend_from_slice(&[0, 0, 0, 2, b'1', b'2']);
    row.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    assert_eq!(data_row(&row, &types).unwrap(), vec![Value::Int(12), Value::Null]);
    // A length past the end, a count that differs and bytes left over are refused, not read.
    let mut long = row.clone();
    long[5] = 9;
    assert_eq!(data_row(&long, &types).unwrap_err().kind(), ErrorKind::Connection);
    assert!(data_row(&row, &[20]).is_err());
    let mut extra = row.clone();
    extra.push(0);
    assert!(data_row(&extra, &types).is_err());
    assert!(row_description(&description[..10]).is_err());
}

fn error_body(fields: &[(u8, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (code, value) in fields {
        body.push(*code);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    body
}

#[test]
fn errors_take_their_kind_from_sqlstate() {
    let unique = server_error(&error_body(&[
        (b'S', "ERROR"),
        (b'V', "ERROR"),
        (b'C', "23505"),
        (b'M', "duplicate key value violates unique constraint \"t_name_key\""),
        (b'D', "Key (name)=(a) already exists."),
    ]));
    assert!(unique.is_unique_violation());
    assert_eq!(unique.sql_state(), Some("23505"));
    assert_eq!(unique.code(), None);
    assert_eq!(unique.message(), "duplicate key value violates unique constraint \"t_name_key\"; Key (name)=(a) already exists.");
    assert_eq!(server_error(&error_body(&[(b'C', "23503"), (b'M', "fk")])).kind(), ErrorKind::ForeignKeyViolation);
    for state in ["40001", "40P01", "55P03"] {
        assert!(server_error(&error_body(&[(b'C', state), (b'M', "could not serialize access")])).is_concurrency_failure(), "{}", state);
    }
    // The rest of class 40 says how a transaction ended, not that it lost to another.
    assert_eq!(server_error(&error_body(&[(b'C', "40002"), (b'M', "constraint")])).kind(), ErrorKind::Statement);
    assert_eq!(server_error(&error_body(&[(b'C', "28P01"), (b'M', "password")])).kind(), ErrorKind::Connection);
    assert_eq!(server_error(&error_body(&[(b'C', "57P01"), (b'M', "shutdown")])).kind(), ErrorKind::Connection);
    assert_eq!(server_error(&error_body(&[(b'V', "FATAL"), (b'C', "XX000"), (b'M', "x")])).kind(), ErrorKind::Connection);
    assert_eq!(server_error(&error_body(&[(b'C', "42P01"), (b'M', "no table")])).kind(), ErrorKind::Statement);
    // A body cut short still gives an error, not a panic.
    assert_eq!(server_error(b"CX").kind(), ErrorKind::Statement);
}

#[test]
fn scram_matches_rfc_7677() {
    let mut scram = Scram::new("user", "pencil", "rOprNGfwEbeRWgbNEkqO");
    assert_eq!(scram.client_first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
    let server_first = b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    assert!(scram.verify(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").is_err());
    assert_eq!(
        scram.client_final(server_first).unwrap(),
        "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
    );
    assert!(scram.verify(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").is_ok());
    assert!(scram.verify(b"v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").is_err());
    assert!(scram.verify(b"e=invalid-proof").is_err());
    assert!(scram.verify(b"v=").is_err());
}

#[test]
fn scram_refuses_a_bad_server_first_message() {
    for bad in [
        &b"r=someoneelse,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096"[..],
        b"r=abc,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
        b"r=abcdef,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=0",
        b"r=abcdef,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=99999999",
        b"r=abcdef,s=W22ZaJ0SNY7soEsUEjb6gQ==",
        b"m=ext,r=abcdef,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
        b"r=abcdef,s=!!!,i=4096",
    ] {
        assert!(Scram::new("", "pw", "abc").client_final(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn urls_become_options() {
    let options = PostgresOptions::from_url(
        "postgres://kera:p%40ss@db.local:5433/todo?sslmode=verify-ca&sslrootcert=/etc/ca.pem&statement_cache=0&application_name=todo",
    )
    .unwrap();
    assert_eq!((options.host.as_str(), options.port, options.user.as_str(), options.password.as_str()), ("db.local", 5433, "kera", "p@ss"));
    assert_eq!(options.database, Some("todo".to_string()));
    assert_eq!(options.ssl_mode, SslMode::VerifyCa);
    assert_eq!(options.ssl_root_cert, Some("/etc/ca.pem".to_string()));
    assert_eq!(options.statement_cache, 0);
    assert_eq!(options.application_name, "todo");
    assert!(!format!("{:?}", options).contains("p@ss"));
    assert_eq!(
        options.target(),
        DbTarget { system: "postgresql".to_string(), namespace: Some("todo".to_string()), host: Some("db.local".to_string()), port: Some(5433) }
    );

    let bare = PostgresOptions::from_url("postgresql://kera@localhost").unwrap();
    assert_eq!((bare.port, bare.ssl_mode, bare.database.clone()), (5432, SslMode::Disable, None));
    assert_eq!(bare.target().namespace, Some("kera".to_string()));
    for bad in ["mysql://kera@h/db", "postgres://h/db", "postgres://kera@h/db?sslmode=allow", "postgres://kera@h?statement_cache=x"] {
        assert!(PostgresOptions::from_url(bad).is_err(), "{}", bad);
    }
}

#[test]
fn an_unknown_option_is_refused_by_its_name() {
    for (query, key) in [
        ("sslmod=s3cret", "sslmod"),
        ("sslmode=verify-full&sslrootcrt=s3cret", "sslrootcrt"),
        ("tls=s3cret", "tls"),
        ("sslmode=require&channel_binding=s3cret", "channel_binding"),
        ("password=s3cret", "password"),
        ("=s3cret", ""),
        ("sslmode", "sslmode"),
        ("application_name", "application_name"),
        ("sslrootcert=s3cret&unknown", "unknown"),
    ] {
        let url = format!("postgres://app:s3cret@db.local/todo?{}", query);
        let refused = Drivers::new().with(PostgresDriver).open(&url, PoolConfig::default()).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
        let named = [format!("a PostgreSQL URL has no option {};", key), format!("{} in a PostgreSQL URL has no value;", key)];
        assert!(named.iter().any(|start| refused.message().starts_with(start.as_str())), "{}", refused);
        assert!(!format!("{} {:?}", refused, refused).contains("s3cret"), "{}", refused);
    }
    // An empty piece is no option, and an empty value is one.
    for query in ["?", "?&", "?sslmode=require&", "?&&sslmode=require", "?application_name="] {
        assert!(PostgresOptions::from_url(&format!("postgres://app@db.local/todo{}", query)).is_ok(), "{}", query);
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
            format!("postgres://kera:{}@db.local:5433/todo?sslmode=require", secret),
            format!("postgres://kera:{}@db.local", secret),
            format!("postgres://kera@db.local/todo?password={}", secret),
        ] {
            let said = match PostgresOptions::from_url(&url) {
                Ok(options) => format!("{:?}", options),
                Err(error) => format!("{} {:?}", error, error),
            };
            assert!(!leaks(&said), "{}: {}", url, said);
            if let Err(error) = Drivers::new().with(PostgresDriver).open(&url, PoolConfig::default()) {
                assert_eq!(error.kind(), ErrorKind::Usage, "{}", url);
                assert!(!leaks(&format!("{} {:?}", error, error)), "{}: {}", url, error);
            }
        }
    }
}

#[test]
fn a_tls_option_with_no_tls_is_refused() {
    for (query, key) in [
        ("sslrootcert=/ca.pem", "sslrootcert"),
        ("sslrootcert=/ca.pem&sslmode=disable", "sslrootcert"),
        ("sslmode=disable&sslrootcert=/ca.pem", "sslrootcert"),
        ("sslmode=require&sslrootcert=/ca.pem&sslmode=disable", "sslrootcert"),
    ] {
        let refused = Drivers::new().with(PostgresDriver).open(&format!("postgres://app@db.local/todo?{}", query), PoolConfig::default()).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
        assert!(refused.message().starts_with(&format!("{} in a ", key)) && refused.message().contains("needs"), "{}", refused);
    }
    for mode in ["prefer", "require", "verify-ca", "verify-full"] {
        for query in [format!("sslmode={}&sslrootcert=/ca.pem", mode), format!("sslrootcert=/ca.pem&sslmode={}", mode)] {
            let options = PostgresOptions::from_url(&format!("postgres://app@db.local/todo?{}", query)).unwrap();
            assert_eq!(options.ssl_root_cert.as_deref(), Some("/ca.pem"), "{}", query);
        }
    }
    assert!(PostgresOptions::from_url("postgres://app@db.local/todo?sslmode=disable").is_ok());
    // From code it is refused as it opens, before it connects: nothing listens at port 1.
    let built = PostgresOptions::new("127.0.0.1", 1, "app", "").ssl_root_cert("/ca.pem");
    let refused = built.open().err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::Usage, "{}", refused);
    assert_eq!(built.ssl_mode(SslMode::Require).open().err().unwrap().kind(), ErrorKind::Connection);
}

#[test]
fn fields_never_read_past_the_body() {
    let mut fields = Fields::new(&[0, 1, b'a', 0, b'b']);
    assert_eq!(fields.i16().unwrap(), 1);
    assert_eq!(fields.c_string().unwrap(), b"a");
    assert!(fields.c_string().is_err());
    assert!(fields.i32().is_err());
    assert_eq!(fields.u8().unwrap(), b'b');
    assert!(fields.u8().is_err());
}

#[test]
fn batched_inserts_are_rewritten_in_powers_of_two() {
    use crate::sql::{row_insert, rewritten_sizes, RowInsert};

    let shape = row_insert("INSERT INTO t (a, b) VALUES (?, ?)").unwrap();
    assert_eq!(shape, RowInsert { head: "INSERT INTO t (a, b) VALUES ", row: "(?, ?)", tail: "", params: 2 });
    assert_eq!(number_placeholders(&shape.with_rows(2)).0, "INSERT INTO t (a, b) VALUES ($1, $2), ($3, $4)");
    let upsert = row_insert("insert into t (a, b) values (?, now()) on conflict (a) do update set b = excluded.b").unwrap();
    assert_eq!((upsert.row, upsert.params), ("(?, now())", 1));
    assert_eq!(upsert.tail, " on conflict (a) do update set b = excluded.b");
    let quoted = row_insert("INSERT INTO \"va?ues\" (a) /* VALUES ? */ VALUES ('it''s ?', $$?$$, ?) RETURNING id").unwrap();
    assert_eq!((quoted.params, quoted.tail), (1, " RETURNING id"));
    for refused in [
        "UPDATE t SET a = ?",
        "INSERT INTO t (a) SELECT a FROM u WHERE b = ?",
        "INSERT INTO t DEFAULT VALUES",
        "INSERT INTO t (a) VALUES (?), (?)",
        "INSERT INTO t (a) VALUES (?) ON CONFLICT (a) DO UPDATE SET a = ?",
        "INSERT INTO t (a) VALUES (?); DELETE FROM t",
        "WITH x AS (SELECT 1) INSERT INTO t (a) VALUES (?)",
        "",
    ] {
        assert_eq!(row_insert(refused), None, "{}", refused);
    }

    assert_eq!(rewritten_sizes(1000, 3, 128), vec![128, 128, 128, 128, 128, 128, 128, 64, 32, 8]);
    assert_eq!(rewritten_sizes(5, 3, 128), vec![4, 1]);
    // 32,767 parameters at most: 1000 a row leave 32 rows.
    assert_eq!(rewritten_sizes(40, 1000, 128), vec![32, 8]);
    assert_eq!(rewritten_sizes(3, 40_000, 128), vec![1, 1, 1]);
    assert!(rewritten_sizes(0, 3, 128).is_empty());
}

/// A pool of one over a server that gives `answers`, round by round.
fn pool_over(answers: Vec<Answer>) -> (Database, JoinHandle<Vec<String>>) {
    pool_with(answers, |options| options)
}

fn pool_with(answers: Vec<Answer>, options: impl FnOnce(PostgresOptions) -> PostgresOptions) -> (Database, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::converse(listener, answers);
    let base = PostgresOptions::new("127.0.0.1", port, "app", "");
    (Database::new(options(base), PoolConfig { max_connections: 1, ..PoolConfig::default() }), server)
}

#[test]
fn a_transaction_that_a_script_left_open_is_rolled_back_on_return() {
    let script = "BEGIN; INSERT INTO t VALUES (1); INSERT INTO t VALUES (1); COMMIT";
    let (db, server) = pool_over(vec![
        Answer::at_once(&[fake::complete("BEGIN"), fake::complete("INSERT 0 1"), fake::error("23505"), fake::ready(b'E')]),
        Answer::at_once(&[fake::complete("ROLLBACK"), fake::ready(b'I')]),
        Answer::at_once(&[fake::message(b'1', &[]), fake::message(b'2', &[]), fake::complete("DELETE 0"), fake::ready(b'I')]),
        // A BEGIN of the application's own, whose transaction is sound but nobody's.
        Answer::at_once(&[fake::message(b'1', &[]), fake::message(b'2', &[]), fake::complete("BEGIN"), fake::ready(b'T')]),
        Answer::at_once(&[fake::complete("ROLLBACK"), fake::ready(b'I')]),
    ]);
    assert!(db.execute_batch(script).unwrap_err().is_unique_violation());
    db.execute("DELETE FROM t", params![]).unwrap();
    db.execute("BEGIN", params![]).unwrap();
    drop(db);
    // One ROLLBACK for each transaction left open, and nothing after the statement that left none.
    assert_eq!(server.join().unwrap(), vec![script, "ROLLBACK", "DELETE FROM t", "BEGIN", "ROLLBACK"]);
}

#[test]
fn a_late_reply_is_not_read_as_the_next_statements() {
    let late = [fake::message(b'1', &[]), fake::message(b'2', &[]), fake::complete("UPDATE 5"), fake::ready(b'T')].concat();
    let answers = vec![Answer::at_once(&[fake::complete("BEGIN"), fake::ready(b'T')]), Answer { after: Duration::from_millis(300), bytes: late }];
    let (db, server) = pool_with(answers, |options| options.read_timeout(Duration::from_millis(100)));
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
    assert_eq!(server.join().unwrap(), vec!["BEGIN", "UPDATE a"]);
}

#[test]
fn a_silent_server_holds_a_caller_no_longer_than_acquire_timeout() {
    // The check alone takes all of the first, and of the second a second, which leaves the rest to a new connection,
    // to which the server is silent too.
    for (timeout, kind) in [(300, ErrorKind::PoolTimeout), (1500, ErrorKind::Connection)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        fake::converse(listener.try_clone().unwrap(), vec![Answer::at_once(&[fake::complete("DELETE 0"), fake::ready(b'I')])]);
        let options = PostgresOptions::new("127.0.0.1", port, "app", "");
        let config = PoolConfig { max_connections: 1, acquire_timeout: Duration::from_millis(timeout), validation_interval: Duration::ZERO };
        let db = Database::new(options, config);
        db.execute_batch("DELETE FROM t").unwrap();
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
    for (read_timeout, passes) in [(None, true), (Some(Duration::from_millis(150)), false)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let late = Answer { after: Duration::from_millis(500), bytes: [fake::complete("DELETE 0"), fake::ready(b'I')].concat() };
        let _server = fake::converse(listener, vec![Answer::at_once(&[fake::ready(b'I')]), late]);
        let mut options = PostgresOptions::new("127.0.0.1", port, "app", "");
        if let Some(timeout) = read_timeout {
            options = options.read_timeout(timeout);
        }
        let mut connection = options.open().unwrap();
        // The check's limit is shorter than the statement takes in one case, and longer than it may in the other.
        assert!(connection.is_alive(Duration::from_millis(if passes { 200 } else { 5000 })));
        assert_eq!(connection.execute_batch("DELETE FROM t").is_ok(), passes);
    }
}

#[test]
fn a_refused_copy_ends_at_one_ready_for_query() {
    type Path = fn(&mut dyn Connection, &str) -> Result<(), DbError>;
    let paths: [(&str, Path); 6] = [
        ("execute", |one, sql| one.execute(sql, &[]).map(|_| ())),
        ("query", |one, sql| one.query(sql, &[]).map(|_| ())),
        ("query_each", |one, sql| one.query_each(sql, &[], Fetch::Stream, &mut |_| Ok(())).map(|_| ())),
        ("query_each with a fetch size", |one, sql| one.query_each(sql, &[], Fetch::Cursor(10), &mut |_| Ok(())).map(|_| ())),
        ("execute_many", |one, sql| one.execute_many(sql, &[vec![], vec![], vec![]]).map(|_| ())),
        ("execute_batch", |one, sql| one.execute_batch(sql)),
    ];
    for (label, path) in paths {
        for (sql, state) in [("COPY t FROM STDIN", "57014"), ("COPY a_view FROM STDIN", "42809")] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let row = |n: &str| {
                let described = [&[0u8, 1][..], b"n\0", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 23, 0, 4, 0xff, 0xff, 0xff, 0xff, 0, 0]].concat();
                let data = [&[0u8, 1, 0, 0, 0, 1][..], n.as_bytes()].concat();
                let bound = [fake::message(b'1', &[]), fake::message(b'2', &[]), fake::message(b'T', &described)].concat();
                Answer::at_once(&[bound, fake::message(b'D', &data), fake::complete("SELECT 1"), fake::ready(b'I')])
            };
            let answers = vec![Answer::at_once(&[fake::ready(b'E')]), row("1"), row("2")];
            let server = fake::converse(listener, answers);
            // The driver and the server that wait for each other end here.
            let mut one = PostgresOptions::new("127.0.0.1", port, "app", "").read_timeout(Duration::from_secs(3)).open().unwrap();
            let refused = path(&mut one, sql).unwrap_err();
            assert_eq!(refused.sql_state(), Some(state), "{} of {}: {}", label, sql, refused);
            assert_eq!(one.in_transaction().unwrap(), Some(true));
            for n in [1i64, 2] {
                let rows = one.query(&format!("SELECT {}", n), &[]).unwrap();
                assert_eq!(rows[0].get::<i64>("n").unwrap(), n);
                assert_eq!(one.in_transaction().unwrap(), Some(false));
            }
            drop(one);
            // One round for each, and no Sync beside them.
            assert_eq!(server.join().unwrap(), vec![sql, "SELECT 1", "SELECT 2"]);
        }
    }
}

#[test]
fn insert_reads_the_key_from_the_last_column() {
    // `name` and `id`, of type int4 both, so that a key read from the first column would be 7.
    let column = |name: &str| [name.as_bytes(), b"\0", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 23, 0, 4, 0xff, 0xff, 0xff, 0xff, 0, 0]].concat();
    let described = [&[0u8, 2][..], &column("name"), &column("id")].concat();
    let data = [0u8, 2, 0, 0, 0, 1, b'7', 0, 0, 0, 1, b'3'];
    let (db, server) = pool_over(vec![Answer::at_once(&[
        fake::message(b'1', &[]),
        fake::message(b'2', &[]),
        fake::message(b'T', &described),
        fake::message(b'D', &data),
        fake::complete("INSERT 0 1"),
        fake::ready(b'I'),
    ])]);
    assert_eq!(db.insert("INSERT INTO t (name) VALUES (7) RETURNING name", params![], "id").unwrap(), 3);
    drop(db);
    assert_eq!(server.join().unwrap(), vec!["INSERT INTO t (name) VALUES (7) RETURNING name, id & -1::bigint"]);
}

#[test]
fn urls_set_the_timeouts() {
    let read = |query: &str| PostgresOptions::from_url(&format!("postgres://app@db.local/todo{}", query));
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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // The login passes, and the statement gets no answer.
    let server = fake::converse(listener, Vec::new());
    let url = format!("postgres://app@127.0.0.1:{}/todo?read_timeout=1", port);
    let db = Drivers::new().with(PostgresDriver).open(&url, PoolConfig::default()).unwrap();
    let started = Instant::now();
    let silent = db.execute("DELETE FROM t", params![]).unwrap_err();
    assert_eq!(silent.kind(), ErrorKind::Connection);
    assert_eq!(silent.message(), "the PostgreSQL server sent nothing for 1 s (read_timeout), and may still finish the statement");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{:?}", took);
    // The connection is closed and not kept, which ends the server's side.
    assert_eq!(server.join().unwrap(), vec!["DELETE FROM t"]);
    assert_eq!(db.state().idle, 0);
}

#[test]
fn a_connect_timeout_in_the_url_ends_the_wait_for_a_login() {
    // The system takes the connection, and nobody answers the StartupMessage.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("postgres://app@127.0.0.1:{}/todo?connect_timeout=1", listener.local_addr().unwrap().port());
    let started = Instant::now();
    let silent = PostgresOptions::from_url(&url).unwrap().open().err().unwrap();
    assert_eq!(silent.kind(), ErrorKind::Connection);
    assert_eq!(silent.message(), "the PostgreSQL server sent nothing for 1 s (connect_timeout)");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{:?}", took);
}

/// A pool of one over `fake::deaf`, over TLS or not, whose statements have `limit` for each wait.
fn pool_that_goes_deaf(over_tls: bool, limit: Duration) -> (Database, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::deaf(listener, over_tls);
    let mut options = PostgresOptions::new("127.0.0.1", port, "app", "").read_timeout(limit);
    if over_tls {
        options = with_the_fakes_ca(options);
    }
    (Database::new(options, PoolConfig { max_connections: 1, ..PoolConfig::default() }), server)
}

fn with_the_fakes_ca(options: PostgresOptions) -> PostgresOptions {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-ca-{}.pem", base, std::process::id());
    std::fs::write(&path, fake::CA_PEM).unwrap();
    options.ssl_mode(SslMode::VerifyFull).ssl_root_cert(&path)
}

#[test]
fn a_silent_server_is_named_with_the_limit_over_tls_too() {
    let (db, server) = pool_that_goes_deaf(true, Duration::from_millis(500));
    let silent = db.execute("DELETE FROM t", params![]).unwrap_err();
    assert_eq!(silent.kind(), ErrorKind::Connection);
    assert_eq!(silent.message(), "the PostgreSQL server sent nothing for 500 ms (read_timeout), and may still finish the statement");
    db.execute("DELETE FROM t", params![]).unwrap();
    drop(db);
    assert_eq!(server.join().unwrap(), 1);

    // Silent in the TLS handshake, which `connect_timeout` bounds.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let options = PostgresOptions::new("127.0.0.1", listener.local_addr().unwrap().port(), "app", "").connect_timeout(Duration::from_millis(200));
    let server = fake::silent_before_tls(listener);
    let silent = with_the_fakes_ca(options).open().err().unwrap();
    assert_eq!(silent.kind(), ErrorKind::Connection);
    assert!(silent.message().contains("the PostgreSQL server sent nothing for 200 ms (connect_timeout)"), "{}", silent);
    assert!(!silent.message().contains("os error"), "{}", silent);
    server.join().unwrap();
}

/// More than both sockets hold: Linux lets one hold 4 MiB to send and 32 MiB that nobody has read, by default at most.
const TOO_MUCH: usize = 40 << 20;

#[test]
fn a_server_that_takes_no_more_bytes_is_given_up_within_the_limit() {
    for over_tls in [false, true] {
        let (db, server) = pool_that_goes_deaf(over_tls, Duration::from_secs(2));
        let large = [Value::Blob(vec![7u8; TOO_MUCH])];
        let started = Instant::now();
        let stuck = db.execute("INSERT INTO t VALUES (?)", &large[..]).unwrap_err();
        let took = started.elapsed();
        assert_eq!(stuck.kind(), ErrorKind::Connection, "{}", stuck);
        assert_eq!(stuck.message(), "the PostgreSQL server took nothing more for 2 s (read_timeout)");
        // One wait, however little room the buffers had left.
        assert!(took >= Duration::from_millis(1900) && took < Duration::from_millis(3800), "{:?}", took);
        assert_eq!(db.state().idle, 0);
        db.execute("DELETE FROM t", params![]).unwrap();
        drop(db);
        assert_eq!(server.join().unwrap(), 1);
    }
}

#[test]
fn a_login_that_the_server_takes_no_more_of_ends_within_connect_timeout() {
    // The system takes the connection, and nobody reads the StartupMessage.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let options = PostgresOptions::new("127.0.0.1", port, "app", "").application_name(&"x".repeat(TOO_MUCH)).connect_timeout(Duration::from_secs(1));
    let started = Instant::now();
    let stuck = options.open().err().unwrap();
    assert_eq!(stuck.message(), "the PostgreSQL server took nothing more for 1 s (connect_timeout)");
    assert!(started.elapsed() < Duration::from_millis(1900), "{:?}", started.elapsed());
}

#[test]
fn after_a_write_that_ran_out_a_connection_sends_nothing_more() {
    // No pool stands before the driver here: a second statement would go into the middle of the first one's parameter.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let _server = fake::deaf(listener, false);
    let mut one = PostgresOptions::new("127.0.0.1", port, "app", "").read_timeout(Duration::from_secs(1)).open().unwrap();
    let stuck = one.execute("INSERT INTO t VALUES (?)", &[Value::Blob(vec![7u8; TOO_MUCH])]).unwrap_err();
    let started = Instant::now();
    let refused = one.execute("DELETE FROM t", &[]).unwrap_err();
    assert_eq!((refused.kind(), refused.message()), (ErrorKind::Connection, stuck.message()));
    assert!(!one.is_alive(Duration::from_secs(1)));
    drop(one);
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
}

#[test]
fn a_lock_is_what_the_advisory_lock_functions_say() {
    let says = |held: &str| {
        // One column of type boolean, 16.
        let described = [&[0u8, 1][..], b"held\0", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 1, 0xff, 0xff, 0xff, 0xff, 0, 0]].concat();
        let data = [&[0u8, 1, 0, 0, 0, 1][..], held.as_bytes()].concat();
        let bound = [fake::message(b'1', &[]), fake::message(b'2', &[]), fake::message(b'T', &described)].concat();
        Answer::at_once(&[bound, fake::message(b'D', &data), fake::complete("SELECT 1"), fake::ready(b'I')])
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = fake::converse(listener, vec![says("f"), says("t"), says("t"), says("f")]);
    let mut one = PostgresOptions::new("127.0.0.1", port, "app", "").statement_cache(0).open().unwrap();
    let limit = Duration::from_secs(60);
    assert_eq!(one.lock("nightly", limit).unwrap(), Lock::Busy);
    assert_eq!(one.lock("nightly", limit).unwrap(), Lock::Held);
    one.unlock("nightly").unwrap();
    assert_eq!(one.unlock("nightly").unwrap_err().message(), "this PostgreSQL session no longer held the lock nightly");
    drop(one);
    let (lock, unlock) = ("SELECT pg_try_advisory_lock($1)", "SELECT pg_advisory_unlock($1)");
    assert_eq!(server.join().unwrap(), vec![lock, lock, unlock, unlock]);
    // The first eight bytes of the name's SHA-256, by `printf keratine_migrate | sha256sum`.
    assert_eq!(crate::connection::lock_key("keratine_migrate"), 0xdeb6bd69f47f66b9u64 as i64);
}
