use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use kera_json::Json;
use keratine_client::{ClientError, Phase};
use keratine_db::{params, AsyncConnect, AsyncConnection, Connect, Connection, Database, DbError, Drivers, ErrorKind, Lock, PoolConfig, Row, TransactionOptions, Value};

use crate::session::{is_unsent, next_rows, rows_time};
use crate::{trust_tests, wire, LibsqlConnection, LibsqlDriver, LibsqlOptions};

#[test]
fn a_pipeline_carries_each_kind_of_argument() {
    let params = [Value::Null, Value::Int(-9007199254740993), Value::Float(1.5), Value::Text("a \"b\"".to_string()), Value::Blob(vec![0, 255])];
    let body = wire::pipeline(None, vec![wire::execute("SELECT ?", &params, true).unwrap(), wire::close()]).to_compact();
    assert_eq!(
        body,
        "{\"baton\":null,\"requests\":[{\"type\":\"execute\",\"stmt\":{\"sql\":\"SELECT ?\",\"args\":[{\"type\":\"null\"},\
         {\"type\":\"integer\",\"value\":\"-9007199254740993\"},{\"type\":\"float\",\"value\":1.5},\
         {\"type\":\"text\",\"value\":\"a \\\"b\\\"\"},{\"type\":\"blob\",\"base64\":\"AP8=\"}],\"want_rows\":true}},{\"type\":\"close\"}]}"
    );
    let next = wire::pipeline(Some("abc"), vec![wire::sequence("BEGIN")]).to_compact();
    assert_eq!(next, "{\"baton\":\"abc\",\"requests\":[{\"type\":\"sequence\",\"sql\":\"BEGIN\"}]}");
}

#[test]
fn a_nan_goes_as_null_and_an_infinity_is_refused() {
    let nan = wire::execute("SELECT ?", &[Value::Float(f64::NAN)], true).unwrap().to_compact();
    assert!(nan.contains("\"args\":[{\"type\":\"null\"}]"), "{}", nan);
    let refused = wire::execute("SELECT ?", &[Value::Float(f64::INFINITY)], true).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Usage);
    // In a batch it ends what is sent, so that the rows before it are run.
    let (body, count) = wire::batch("SELECT ?", &[vec![Value::Int(1)], vec![Value::Float(f64::NEG_INFINITY)], vec![Value::Int(2)]]).unwrap();
    assert!(count == 1 && body.to_compact().matches("\"stmt\"").count() == 1, "{}", body.to_compact());
    assert!(wire::batch("SELECT ?", &[vec![Value::Float(f64::NEG_INFINITY)]]).is_err());
}

#[test]
fn a_batch_runs_each_step_only_after_the_one_before() {
    let body = wire::batch("INSERT INTO t (a) VALUES (?)", &[vec![Value::Int(1)], vec![Value::Int(2)], vec![Value::Int(3)]]).unwrap().0.to_compact();
    assert_eq!(
        body,
        "{\"type\":\"batch\",\"batch\":{\"steps\":[\
         {\"stmt\":{\"sql\":\"INSERT INTO t (a) VALUES (?)\",\"args\":[{\"type\":\"integer\",\"value\":\"1\"}],\"want_rows\":false}},\
         {\"condition\":{\"type\":\"ok\",\"step\":0},\"stmt\":{\"sql\":\"INSERT INTO t (a) VALUES (?)\",\"args\":[{\"type\":\"integer\",\"value\":\"2\"}],\"want_rows\":false}},\
         {\"condition\":{\"type\":\"ok\",\"step\":1},\"stmt\":{\"sql\":\"INSERT INTO t (a) VALUES (?)\",\"args\":[{\"type\":\"integer\",\"value\":\"3\"}],\"want_rows\":false}}]}}"
    );
}

// What sqld 0.24.33 answered to a batch of three INSERTs whose second broke a key, on 20 December 2026, shortened.
const BATCH_REPLY: &str = "{\"type\":\"batch\",\"result\":{\"step_results\":[{\"cols\":[],\"rows\":[],\"affected_row_count\":1,\
    \"last_insert_rowid\":\"10\",\"replication_index\":null,\"rows_read\":1,\"rows_written\":1,\"query_duration_ms\":5.555},null,null],\
    \"step_errors\":[null,{\"message\":\"SQLite error: UNIQUE constraint failed: p.id\",\"code\":\"SQLITE_CONSTRAINT\"},null],\
    \"replication_index\":\"5\"}}";

#[test]
fn a_batch_stops_at_its_first_error() {
    let response = Json::parse(BATCH_REPLY).unwrap();
    let outcome = wire::batch_outcome(&response, 3).unwrap();
    assert_eq!((outcome.affected, outcome.ran), (1, 1));
    assert_eq!(outcome.failed.unwrap().kind(), ErrorKind::UniqueViolation);
    assert!(!outcome.ends_transaction);
    // A batch result for another number of steps than were sent is not believed.
    assert_eq!(wire::batch_outcome(&response, 2).err().map(|error| error.kind()), Some(ErrorKind::Connection));
    let whole = Json::parse(
        "{\"type\":\"batch\",\"result\":{\"step_results\":[{\"affected_row_count\":1},{\"affected_row_count\":2}],\"step_errors\":[null,null]}}",
    )
    .unwrap();
    let outcome = wire::batch_outcome(&whole, 2).unwrap();
    assert_eq!((outcome.affected, outcome.ran), (3, 2));
    assert!(outcome.failed.is_none());
    let skipped = Json::parse("{\"result\":{\"step_results\":[null],\"step_errors\":[null]}}").unwrap();
    assert!(wire::batch_outcome(&skipped, 1).is_err());
}

#[test]
fn a_request_has_the_rows_that_the_one_before_says_fit() {
    let aim = Duration::from_secs(2);
    for (sent, millis, next) in [
        // The speed at which a thousand rows took all of the 20 s, and one of a server at rest.
        (100, 2000, 100),
        (100, 140, 1000),
        (1000, 1400, 1000),
        // A server that slows down, and one that is faster again.
        (1000, 10_000, 200),
        (200, 100, 1000),
        // A few rows say little about many.
        (1, 1, 10),
        (10, 0, 100),
        // One row goes at least, however long it takes.
        (100, 1_000_000, 1),
        (1, 19_000, 1),
        (2, 3000, 1),
    ] {
        assert_eq!(next_rows(sent, Duration::from_millis(millis), aim), next, "{} rows in {} ms", sent, millis);
    }
    assert_eq!(next_rows(1000, Duration::MAX, aim), 1);
    // The wait for them is in seconds, and what they should take in milliseconds.
    for (wait, millis) in [(20, 2000), (5, 500), (600, 2000), (u32::MAX as u64, 2000)] {
        assert_eq!(rows_time(Duration::from_secs(wait)), Duration::from_millis(millis));
    }
    assert_eq!(next_rows(1000, Duration::ZERO, Duration::MAX), 1000);
}

// What Turso answered to a SELECT, shortened.
const REPLY: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":{\
    \"cols\":[{\"name\":\"id\",\"decltype\":\"INTEGER\"},{\"name\":\"title\",\"decltype\":\"TEXT\"},{\"name\":\"score\",\"decltype\":null},\
    {\"name\":\"data\",\"decltype\":\"BLOB\"},{\"name\":\"gone\",\"decltype\":null}],\
    \"rows\":[[{\"type\":\"integer\",\"value\":\"22\"},{\"type\":\"text\",\"value\":\"한글\"},{\"type\":\"float\",\"value\":0.25},\
    {\"type\":\"blob\",\"base64\":\"AP8\"},{\"type\":\"null\"}]],\
    \"affected_row_count\":0,\"last_insert_rowid\":null,\"replication_index\":null,\"rows_read\":1,\"rows_written\":0,\"query_duration_ms\":0.1}}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"close\"}}]}";

#[test]
fn a_reply_becomes_rows() {
    let reply = wire::reply(REPLY).unwrap();
    assert!(reply.baton.is_none());
    assert_eq!(reply.results.len(), 2);
    let rows = wire::outcome(wire::response_of(&reply.results[0]).unwrap()).unwrap().into_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<i64>("id").unwrap(), 22);
    assert_eq!(rows[0].get::<String>("title").unwrap(), "한글");
    assert_eq!(rows[0].get::<f64>("score").unwrap(), 0.25);
    // The server writes base64 without padding.
    assert_eq!(rows[0].get::<Vec<u8>>("data").unwrap(), vec![0, 255]);
    assert_eq!(rows[0].get::<Option<String>>("gone").unwrap(), None);
}

#[test]
fn a_write_reports_its_rows_and_its_key() {
    let text = "{\"baton\":\"next\",\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":{\
        \"cols\":[],\"rows\":[],\"affected_row_count\":1,\"last_insert_rowid\":\"9223372036854775807\"}}}]}";
    let reply = wire::reply(text).unwrap();
    assert_eq!(reply.baton.as_deref(), Some("next"));
    let outcome = wire::outcome(wire::response_of(&reply.results[0]).unwrap()).unwrap();
    assert_eq!(outcome.affected, 1);
    assert_eq!(outcome.last_insert_rowid, Some(i64::MAX));
}

#[test]
fn a_server_error_has_a_kind() {
    let text = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":{\"message\":\"UNIQUE constraint failed: t.name\",\
        \"code\":\"SQLITE_CONSTRAINT_UNIQUE\"}}]}";
    let reply = wire::reply(text).unwrap();
    let error = wire::response_of(&reply.results[0]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UniqueViolation);
    assert!(error.message().contains("UNIQUE constraint failed"));
    assert_eq!(wire::kind_of("SQLITE_CONSTRAINT_PRIMARYKEY", ""), ErrorKind::UniqueViolation);
    assert_eq!(wire::kind_of("SQLITE_CONSTRAINT_FOREIGNKEY", ""), ErrorKind::ForeignKeyViolation);
    // sqld gives the primary code alone, and SQLite's message tells the constraints apart (sqld 0.24.33).
    assert_eq!(wire::kind_of("SQLITE_CONSTRAINT", "SQLite error: UNIQUE constraint failed: u.name"), ErrorKind::UniqueViolation);
    assert_eq!(wire::kind_of("SQLITE_CONSTRAINT", "SQLite error: FOREIGN KEY constraint failed"), ErrorKind::ForeignKeyViolation);
    assert_eq!(wire::kind_of("SQLITE_CONSTRAINT", "SQLite error: NOT NULL constraint failed: u.name"), ErrorKind::Statement);
    assert_eq!(wire::kind_of("SQLITE_BUSY_SNAPSHOT", ""), ErrorKind::Concurrency);
    assert_eq!(wire::kind_of("TRANSACTION_TIMEOUT", "Transaction timed out"), ErrorKind::Concurrency);
    assert_eq!(wire::kind_of("STREAM_EXPIRED", ""), ErrorKind::Connection);
    assert_eq!(wire::kind_of("ARGS_INVALID", "Arguments do not match SQL parameters"), ErrorKind::Statement);
    assert_eq!(wire::kind_of("SQL_PARSE_ERROR", "UNIQUE constraint failed"), ErrorKind::Statement);
    assert!(wire::ends_transaction("TRANSACTION_TIMEOUT"));
    assert!(!wire::ends_transaction("SQLITE_CONSTRAINT"));
}

#[test]
fn a_malformed_reply_is_an_error_and_not_a_panic() {
    for text in ["", "[]", "{}", "{\"results\":3}", "{\"results\":[{}]}", "{\"results\":[{\"type\":\"ok\"}]}", "{\"results\":[{\"type\":\"error\"}]}"] {
        let failed = match wire::reply(text) {
            Ok(reply) => match reply.results.first() {
                Some(result) => wire::response_of(result).and_then(wire::outcome).is_err(),
                None => true,
            },
            Err(error) => error.kind() == ErrorKind::Connection,
        };
        assert!(failed, "{}", text);
    }
    for result in [
        "{\"cols\":[{\"name\":\"a\"},{\"name\":\"b\"}],\"rows\":[[{\"type\":\"null\"}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[3]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"integer\",\"value\":\"x\"}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"integer\",\"value\":\"99999999999999999999\"}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"float\",\"value\":\"1.5\"}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"text\",\"value\":3}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"blob\",\"base64\":\"a*bc\"}]]}",
        "{\"cols\":[{\"name\":\"a\"}],\"rows\":[[{\"type\":\"date\"}]]}",
    ] {
        let response = Json::object().with("result", Json::parse(result).unwrap());
        assert_eq!(wire::outcome(&response).err().map(|error| error.kind()), Some(ErrorKind::Connection), "{}", result);
    }
}

#[test]
fn urls_name_the_server() {
    let options = LibsqlOptions::from_url("http://127.0.0.1:8099").unwrap();
    assert_eq!(options.base, "http://127.0.0.1:8099");
    let target = options.target();
    assert_eq!(target.system, "sqlite");
    assert_eq!(target.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(target.port, Some(8099));
    assert_eq!(LibsqlOptions::from_url("http://127.0.0.1:8099/").unwrap().base, "http://127.0.0.1:8099");
    let with_token = LibsqlOptions::from_url("ws://localhost/?authToken=abc.def").unwrap();
    assert_eq!(with_token.base, "http://localhost");
    assert_eq!(with_token.token.as_deref(), Some("abc.def"));
    assert_eq!(format!("{:?}", with_token), "LibsqlOptions { base: \"http://localhost\", token: given }");
    assert_eq!(LibsqlOptions::from_url("http://[::1]:8080").unwrap().base, "http://[::1]:8080");
    assert!(LibsqlOptions::from_url("postgres://db.local/x").is_err());
    assert!(LibsqlOptions::from_url("til.db").is_err());
    for refused in ["http://db.local/x", "http://user:pw@db.local", "http://db.local?authToken=abc", "http://127.0.0.1?authToken=a%20b"] {
        assert_eq!(LibsqlOptions::from_url(refused).unwrap_err().kind(), ErrorKind::Usage, "{}", refused);
    }
    // A token goes in clear only to this machine.
    assert!(LibsqlOptions::from_url("http://db.local").unwrap().auth_token("abc").is_err());
    assert!(LibsqlOptions::from_url("http://db.local").unwrap().auth_token("").is_ok());
    assert!(LibsqlOptions::from_url("http://[::1]:8080").unwrap().auth_token("abc").is_ok());
    let missing = LibsqlOptions::from_url("https://db.local?tls_ca=%2Fnowhere%2Fca.pem").unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::Usage);
    assert!(missing.message().contains("certificates to trust"), "{}", missing);
}

#[test]
fn an_unknown_option_is_refused_by_its_name() {
    for (query, key) in [
        ("tls_cs=s3cret", "tls_cs"),
        ("tls=s3cret", "tls"),
        ("auth_token=s3cret", "auth_token"),
        ("=s3cret", ""),
        ("tls_ca", "tls_ca"),
        ("tls_ca=s3cret&unknown", "unknown"),
        ("authToken=s3cret&tls_ca", "tls_ca"),
        ("read_timeout", "read_timeout"),
        ("authToken=s3cret&read_timeout", "read_timeout"),
        ("read_timeout=30&readTimeout=s3cret", "readTimeout"),
    ] {
        // Over https the certificates are read after the options, so the refusal says nothing of them.
        for base in ["http://127.0.0.1:8099", "https://db.local"] {
            let url = format!("{}?{}", base, query);
            let refused = Drivers::new().with(LibsqlDriver).open(&url, PoolConfig::default()).err().unwrap();
            assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
            let named = [format!("a libSQL URL has no option {};", key), format!("{} in a libSQL URL has no value;", key)];
            assert!(named.iter().any(|start| refused.message().starts_with(start.as_str())), "{}", refused);
            assert!(!format!("{} {:?}", refused, refused).contains("s3cret"), "{}", refused);
        }
    }
    // Behind the token it may be the token's own rest, so it isn't named.
    for query in ["authToken=abc&s3cret", "authToken=abc&s3cret=1", "authToken=abc&tls_ca=x&s3cret"] {
        let refused = LibsqlOptions::from_url(&format!("http://127.0.0.1:8099?{}", query)).unwrap_err();
        assert!(refused.message().contains("%26") && !format!("{:?}", refused).contains("s3cret"), "{}", refused);
    }
    // An empty piece is no option, and an empty token is none.
    for query in ["?", "?&", "?authToken=abc&", "?&&authToken="] {
        assert!(LibsqlOptions::from_url(&format!("http://127.0.0.1:8099{}", query)).is_ok(), "{}", query);
    }
}

fn wait_of(options: &LibsqlOptions) -> Duration {
    let config = options.client.config();
    assert!(config.write_timeout == config.head_timeout && config.body_timeout == config.head_timeout, "{:?}", config);
    config.head_timeout
}

#[test]
fn the_url_sets_the_wait_for_the_server() {
    let read = |query: &str| LibsqlOptions::from_url(&format!("http://127.0.0.1:8099{}", query));
    let for_ever = Duration::from_secs(u32::MAX as u64);
    for (query, wait) in [
        ("", Duration::from_secs(20)),
        ("?read_timeout=600", Duration::from_secs(600)),
        ("?read_timeout=0", for_ever),
        ("?read_timeout=4294967295", for_ever),
        // On either side of the token, which stays as it is.
        ("?read_timeout=1&authToken=abc", Duration::from_secs(1)),
        ("?authToken=abc&read_timeout=1", Duration::from_secs(1)),
    ] {
        let options = read(query).unwrap();
        assert_eq!((wait_of(&options), options.token.as_deref()), (wait, if query.contains("abc") { Some("abc") } else { None }), "{}", query);
    }
    for wrong in ["", "-1", "1.5", "30s", "s3cret", "4294967296"] {
        for query in [format!("?read_timeout={}", wrong), format!("?authToken=abc&read_timeout={}", wrong), format!("?read_timeout={}&authToken=abc", wrong)] {
            let refused = Drivers::new().with(LibsqlDriver).open(&format!("http://127.0.0.1:8099{}", query), PoolConfig::default()).err().unwrap();
            assert_eq!((refused.kind(), refused.message()), (ErrorKind::Usage, "read_timeout in a libSQL URL is a number of seconds"), "{}", query);
        }
    }
    let unlimited = read("?read_timeout=1").unwrap().read_timeout(Duration::ZERO);
    assert_eq!((wait_of(&unlimited), wait_of(&unlimited.read_timeout(Duration::MAX))), (for_ever, for_ever));
}

#[test]
fn a_clone_shares_the_client_until_its_wait_is_set() {
    let options = options(8099);
    let longer = options.clone().read_timeout(Duration::from_secs(600));
    assert!(Arc::ptr_eq(&options.client, &options.clone().client) && Arc::ptr_eq(&longer.client, &longer.clone().client));
    assert!(!Arc::ptr_eq(&options.client, &longer.client));
    assert_eq!((wait_of(&options), wait_of(&longer)), (Duration::from_secs(20), Duration::from_secs(600)));
}

/// A client with no trust anchors would refuse an `https` request before it connects.
#[test]
fn a_client_with_another_wait_trusts_the_same_certificates() {
    let (port, server) = serve(vec![]);
    server.join().unwrap();
    let mut over_tls = options(port);
    over_tls.base = format!("https://127.0.0.1:{}", port);
    let ca = kera_tls::CaFile::named(&trust_tests::replace_file("another-wait", keratine_db_testing::certificate::CA_PEM));
    over_tls.ca = Some(ca.clone());
    let refused = over_tls.read_timeout(Duration::from_secs(1)).open().execute(INSERT, &[]).unwrap_err();
    assert!(refused.message().contains(": cannot connect: "), "{}", refused);
    assert_eq!(ca.reads(), 1);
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
            format!("https://db.local?authToken={}", secret),
            format!("http://127.0.0.1:8099?authToken={}", secret),
            format!("http://127.0.0.1:8099?auth_token={}", secret),
            format!("http://kera:{}@127.0.0.1:8099", secret),
        ] {
            let said = match LibsqlOptions::from_url(&url) {
                Ok(options) => format!("{:?}", options),
                Err(error) => format!("{} {:?}", error, error),
            };
            assert!(!leaks(&said), "{}: {}", url, said);
            if let Err(error) = Drivers::new().with(LibsqlDriver).open(&url, PoolConfig::default()) {
                assert_eq!(error.kind(), ErrorKind::Usage, "{}", url);
                assert!(!leaks(&format!("{} {:?}", error, error)), "{}: {}", url, error);
            }
        }
    }
}

#[test]
fn a_tls_option_with_no_tls_is_refused() {
    for (query, key) in [
        ("http://127.0.0.1:8099?tls_ca=/ca.pem", "tls_ca"),
        ("ws://127.0.0.1:8099?tls_ca=/ca.pem&authToken=abc", "tls_ca"),
        ("http://db.local?tls_ca=", "tls_ca"),
    ] {
        let refused = Drivers::new().with(LibsqlDriver).open(&format!("{}", query), PoolConfig::default()).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", query);
        assert!(refused.message().starts_with(&format!("{} in a ", key)) && refused.message().contains("needs"), "{}", refused);
    }
    // Over TLS the file is read.
    for url in ["https://db.local?tls_ca=/nowhere/ca.pem", "libsql://db.local?tls_ca=/nowhere/ca.pem", "wss://db.local?tls_ca=/nowhere/ca.pem"] {
        let missing = LibsqlOptions::from_url(url).unwrap_err();
        assert!(missing.message().contains("certificates to trust"), "{}", missing);
    }
}

// ---- A Hrana server for the tests, which answers each request with the next of its replies

/// Takes one connection for each of `replies`, reads its request, answers with that reply as JSON and closes; the
/// handle gives back the requests' bodies.
fn serve(replies: Vec<&'static str>) -> (u16, JoinHandle<Vec<String>>) {
    serve_http(replies.into_iter().map(|reply| ("200 OK", reply)).collect())
}

/// `serve` with the status of each reply.
fn serve_http(replies: Vec<(&'static str, &'static str)>) -> (u16, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut bodies = Vec::new();
        for (status, reply) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            bodies.push(read_body(&mut stream));
            let response = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                reply.len(),
                reply
            );
            let _ = stream.write_all(response.as_bytes());
        }
        bodies
    });
    (port, handle)
}

pub(crate) fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    if bytes.len() < needle.len() {
        return None;
    }
    (0..=bytes.len() - needle.len()).find(|&i| &bytes[i..i + needle.len()] == needle)
}

/// A request's body, as long as its `Content-Length` says.
pub(crate) fn read_body(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(end) = find(&request, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return String::from_utf8_lossy(&request[end + 4..end + 4 + length]).to_string();
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return String::new(),
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
}

pub(crate) fn options(port: u16) -> LibsqlOptions {
    LibsqlOptions::from_url(&format!("http://127.0.0.1:{}", port)).unwrap()
}

fn connect(port: u16) -> LibsqlConnection {
    options(port).auth_token("secret").unwrap().open()
}

// The tests that take one of these run twice, over the calls that block and over the futures, each awaited at once
// (`in_both_halves!` at the end).
type Connecting = fn(u16) -> Box<dyn Connection>;
type Pooling = fn(u16) -> Database;

fn blocking(port: u16) -> Box<dyn Connection> {
    Box::new(connect(port))
}

fn awaited(port: u16) -> Box<dyn Connection> {
    Awaiting::new(options(port).auth_token("secret").unwrap()).connect().unwrap()
}

fn blocking_pool(port: u16) -> Database {
    options(port).pool(1)
}

fn awaited_pool(port: u16) -> Database {
    Database::new(Awaiting::new(options(port)), PoolConfig { max_connections: 1, ..PoolConfig::default() })
}

/// The driver's futures behind the calls that block, each awaited where it is made.
struct Awaiting {
    options: LibsqlOptions,
    reactor: Reactor,
}

impl Awaiting {
    fn new(options: LibsqlOptions) -> Awaiting {
        Awaiting { options, reactor: Reactor::start().unwrap() }
    }
}

impl Connect for Awaiting {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Awaited { inner: block_on(self.options.connect_async(&self.reactor))? }))
    }
}

struct Awaited {
    inner: Box<dyn AsyncConnection>,
}

impl Connection for Awaited {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        block_on(self.inner.execute(sql, params))
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        block_on(self.inner.query(sql, params))
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        block_on(self.inner.execute_batch(sql))
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        block_on(self.inner.insert(sql, params, key))
    }

    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        block_on(self.inner.execute_many(sql, batch))
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        block_on(self.inner.begin(options))
    }

    fn commit(&mut self) -> Result<(), DbError> {
        block_on(self.inner.commit())
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        block_on(self.inner.rollback())
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(self.inner.in_transaction())
    }

    fn lock(&mut self, name: &str, _limit: Duration) -> Result<Lock, DbError> {
        block_on(self.inner.lock(name))
    }
}

const BEGUN: &str = "{\"baton\":\"b1\",\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[],\"rows\":[],\"affected_row_count\":0,\"last_insert_rowid\":null}}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":false}}]}";
pub(crate) const INSERTED: &str = "{\"baton\":\"b2\",\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[],\"rows\":[],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"}}}]}";
/// The same inside a transaction, where the driver asks whether it is still open.
const INSERTED_IN_IT: &str = "{\"baton\":\"b2\",\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[],\"rows\":[],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"}}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":false}}]}";
const COMMITTED: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[],\"rows\":[],\"affected_row_count\":0,\"last_insert_rowid\":null}}},{\"type\":\"ok\",\"response\":{\"type\":\"close\"}}]}";
const TIMED_OUT: &str = "{\"baton\":\"b2\",\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"Transaction timed out\",\"code\":\"TRANSACTION_TIMEOUT\"}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":true}}]}";
/// `INSERT OR ROLLBACK` that broke a constraint.
const ROLLED_BACK: &str = "{\"baton\":\"b3\",\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"SQLite error: UNIQUE constraint failed: t.a\",\"code\":\"SQLITE_CONSTRAINT\"}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":true}}]}";
/// A batch whose second step was such an INSERT.
const BATCH_ROLLED_BACK: &str = "{\"baton\":\"b3\",\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"batch\",\"result\":\
    {\"step_results\":[{\"cols\":[],\"rows\":[],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"},null],\
    \"step_errors\":[null,{\"message\":\"SQLite error: UNIQUE constraint failed: t.a\",\"code\":\"SQLITE_CONSTRAINT\"}]}}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":true}}]}";
const CLOSED: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"close\"}}]}";

fn a_transaction_keeps_its_stream_by_the_baton(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN, INSERTED_IN_IT, COMMITTED, INSERTED]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert_eq!(connection.insert("INSERT INTO t (a) VALUES (?)", &[Value::Int(1)], "id").unwrap(), 7);
    connection.commit().unwrap();
    // After the commit, a statement opens a stream of its own and closes it.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", &[]).unwrap(), 1);
    let bodies = server.join().unwrap();
    assert_eq!(bodies[0], "{\"baton\":null,\"requests\":[{\"type\":\"execute\",\"stmt\":{\"sql\":\"BEGIN\",\"args\":[],\"want_rows\":false}},{\"type\":\"get_autocommit\"}]}");
    assert!(bodies[1].ends_with(",{\"type\":\"get_autocommit\"}]}"), "{}", bodies[1]);
    assert!(!bodies[2].contains("get_autocommit") && !bodies[3].contains("get_autocommit"), "{} {}", bodies[2], bodies[3]);
    assert!(bodies[1].starts_with("{\"baton\":\"b1\",") && !bodies[1].contains("close"), "{}", bodies[1]);
    assert!(bodies[2].starts_with("{\"baton\":\"b2\",") && bodies[2].contains("COMMIT") && bodies[2].ends_with("{\"type\":\"close\"}]}"), "{}", bodies[2]);
    assert!(bodies[3].starts_with("{\"baton\":null,") && bodies[3].ends_with("{\"type\":\"close\"}]}"), "{}", bodies[3]);
}

fn a_transaction_that_the_server_ended_refuses_what_follows(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN, TIMED_OUT, CLOSED, INSERTED]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    let timed_out = connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err();
    assert_eq!(timed_out.kind(), ErrorKind::Concurrency);
    // The stream is in autocommit now, so nothing more is sent on it but its close.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", &[]).unwrap_err().kind(), ErrorKind::Concurrency);
    assert_eq!(connection.execute_batch("SAVEPOINT keratine_1").unwrap_err().kind(), ErrorKind::Concurrency);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Concurrency);
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (3)", &[]).unwrap(), 1);
    let bodies = server.join().unwrap();
    assert_eq!(bodies[2], "{\"baton\":\"b2\",\"requests\":[{\"type\":\"close\"}]}");
    assert!(bodies[3].contains("VALUES (3)"), "{}", bodies[3]);
}

fn a_transaction_that_or_rollback_ended_refuses_what_follows(connect: Connecting) {
    let or_rollback = "INSERT OR ROLLBACK INTO t (a) VALUES (?)";
    for in_a_batch in [false, true] {
        let failed = if in_a_batch { BATCH_ROLLED_BACK } else { ROLLED_BACK };
        let (port, server) = serve(vec![BEGUN, INSERTED_IN_IT, failed, CLOSED, INSERTED]);
        let mut connection = connect(port);
        connection.begin(&TransactionOptions::new()).unwrap();
        connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap();
        assert_eq!(connection.in_transaction().unwrap(), Some(true));
        // The INSERT's own error comes back, and the driver knows from the same reply that the transaction is over.
        let error = if in_a_batch {
            connection.execute_many(or_rollback, &[vec![Value::Int(2)], vec![Value::Int(1)]]).unwrap_err()
        } else {
            connection.execute(or_rollback, &[Value::Int(1)]).unwrap_err()
        };
        assert!(error.is_unique_violation(), "{}", error);
        assert_eq!(connection.in_transaction().unwrap(), Some(false));
        // On the stream, which is in autocommit now, this would commit by itself, so it is not sent.
        assert_eq!(connection.execute("INSERT INTO t (a) VALUES (3)", &[]).unwrap_err().kind(), ErrorKind::Statement);
        assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Statement);
        assert_eq!(connection.execute("INSERT INTO t (a) VALUES (4)", &[]).unwrap(), 1);
        let bodies = server.join().unwrap();
        assert_eq!(bodies[3], "{\"baton\":\"b3\",\"requests\":[{\"type\":\"close\"}]}");
        assert!(bodies[4].contains("VALUES (4)"), "{}", bodies[4]);
    }
}

fn a_reply_in_a_transaction_that_says_nothing_of_it_loses_the_transaction(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN, INSERTED]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(server.join().unwrap().len(), 2);
}

fn a_server_without_hrana_3_is_told_apart(connect: Connecting) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_body(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    });
    let error = connect(port).query("SELECT 1", &[]).unwrap_err();
    server.join().unwrap();
    assert_eq!(error.kind(), ErrorKind::Connection);
    assert!(error.message().contains("404") && error.message().contains("Hrana 3"), "{}", error);
}

// What sqld 0.24.33 answered on 25 December 2026 to a write with a token of `"a": "ro"`, in a transaction and outside
// one, and to a token that had expired.
const FORBIDDEN: &str = "{\"error\":\"Authorization forbidden: Current session doesn't not have Write permission to namespace default\"}";
const EXPIRED: &str = "{\"error\":\"Unauthorized: `The JWT has expired`\"}";

fn a_right_that_the_token_lacks_is_a_statement_error(pool: Pooling) {
    let (port, server) = serve_http(vec![("403 Forbidden", FORBIDDEN), ("200 OK", INSERTED)]);
    let db = pool(port);
    let mut connection = db.connection().unwrap();
    let refused = connection.execute("INSERT INTO t (a) VALUES (1)", params![]).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Statement);
    assert_eq!(refused.message(), "the libSQL server refused this with 403: Authorization forbidden: Current session doesn't not have Write permission to namespace default");
    // There was no stream to lose, so the same connection goes on.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", params![]).unwrap(), 1);
    assert_eq!(server.join().unwrap().len(), 2);
}

fn a_batch_that_the_server_ran_none_of_says_so(connect: Connecting) {
    let rows = [vec![Value::Int(1)], vec![Value::Int(2)]];
    for (status, body, kind) in [("403 Forbidden", FORBIDDEN, ErrorKind::Statement), ("401 Unauthorized", EXPIRED, ErrorKind::Connection)] {
        let (port, server) = serve_http(vec![(status, body)]);
        let refused = connect(port).execute_many("INSERT INTO t (a) VALUES (?)", &rows).unwrap_err();
        server.join().unwrap();
        assert_eq!(refused.kind(), kind);
        assert!(refused.message().contains(&status[..3]) && refused.message().ends_with("(0 of the 2 rows of this execute_many are done and kept, and none after them was run)"), "{}", refused);
    }
    // The port of a server that is gone.
    let (port, server) = serve(vec![]);
    server.join().unwrap();
    let unreached = connect(port).execute_many("INSERT INTO t (a) VALUES (?)", &rows).unwrap_err();
    assert_eq!(unreached.kind(), ErrorKind::Connection);
    assert!(unreached.message().ends_with("none after them was run)"), "{}", unreached);
    // An answer that says neither.
    let (port, server) = serve_http(vec![("502 Bad Gateway", "")]);
    let unknown = connect(port).execute_many("INSERT INTO t (a) VALUES (?)", &rows).unwrap_err();
    server.join().unwrap();
    assert!(unknown.message().ends_with("of the 2 after them the server may have run any number, and may go on)"), "{}", unknown);
}

fn a_refused_right_ends_the_transaction_and_its_stream(connect: Connecting) {
    let (port, server) = serve_http(vec![("200 OK", BEGUN), ("403 Forbidden", FORBIDDEN), ("200 OK", INSERTED)]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err().kind(), ErrorKind::Statement);
    assert_eq!(connection.in_transaction().unwrap(), Some(false));
    // The server has dropped the stream, so nothing more is sent for the transaction, its end included.
    let after = connection.query("SELECT 1", &[]).unwrap_err();
    assert_eq!(after.kind(), ErrorKind::Statement);
    assert!(after.message().contains("want of a right"), "{}", after);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Statement);
    // The next statement opens a stream of its own.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", &[]).unwrap(), 1);
    let bodies = server.join().unwrap();
    assert!(bodies[1].starts_with("{\"baton\":\"b1\",") && bodies[2].starts_with("{\"baton\":null,") && bodies[2].contains("VALUES (2)"), "{:?}", bodies);
}

fn a_pooled_transaction_whose_statement_was_refused_does_not_commit(pool: Pooling) {
    let (port, server) = serve_http(vec![("200 OK", BEGUN), ("403 Forbidden", FORBIDDEN), ("200 OK", INSERTED)]);
    let db = pool(port);
    let mut connection = db.connection().unwrap();
    // The closure swallows the refusal.
    let lost = connection.transaction(|tx| {
        assert_eq!(tx.execute("INSERT INTO t (a) VALUES (1)", params![]).unwrap_err().kind(), ErrorKind::Statement);
        Ok::<(), DbError>(())
    });
    assert_eq!(lost.unwrap_err().kind(), ErrorKind::Statement);
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", params![]).unwrap(), 1);
    assert_eq!(server.join().unwrap().len(), 3);
}

fn any_other_status_is_a_connection_error(pool: Pooling) {
    for (status, body) in [
        ("401 Unauthorized", EXPIRED),
        ("400 Bad Request", "Received an invalid baton"),
        ("500 Internal Server Error", "{\"error\":\"Internal Error\"}"),
        ("502 Bad Gateway", ""),
        // From a proxy in front of the server, in no form of the server's.
        ("403 Forbidden", "<html><body>403 Forbidden</body></html>"),
        ("403 Forbidden", ""),
        ("403 Forbidden", "{\"error\":3}"),
        ("403 Forbidden", "[]"),
    ] {
        let (port, server) = serve_http(vec![("200 OK", BEGUN), (status, body)]);
        let db = pool(port);
        let mut connection = db.connection().unwrap();
        let failed = connection.transaction(|tx| tx.execute("INSERT INTO t (a) VALUES (1)", params![])).unwrap_err();
        assert_eq!(failed.kind(), ErrorKind::Connection, "{} {}", status, body);
        assert!(failed.message().contains(&status[..3]), "{}", failed);
        // Nothing more is sent on it.
        assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", params![]).unwrap_err().kind(), ErrorKind::Connection);
        assert_eq!(server.join().unwrap().len(), 2);
    }
}

fn a_rollback_after_the_server_ended_the_transaction_passes(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN, TIMED_OUT, CLOSED]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert!(connection.execute("DELETE FROM t", &[]).is_err());
    connection.rollback().unwrap();
    assert_eq!(server.join().unwrap().len(), 3);
}

// A reply in a transaction with no baton: the server closed the stream, and the transaction with it.
const UNBATONED: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[],\"rows\":[],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"}}}]}";

fn a_transaction_whose_stream_closed_runs_nothing_more_and_cannot_commit(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN, UNBATONED, INSERTED]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err().kind(), ErrorKind::Connection);
    // Sent on a new stream, this would commit by itself, so it is not sent.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", &[]).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (3)", &[]).unwrap(), 1);
    let bodies = server.join().unwrap();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[2].starts_with("{\"baton\":null,") && bodies[2].contains("VALUES (3)"), "{}", bodies[2]);
}

// A script whose second statement failed, on a stream that the same request closed.
const SCRIPT_FAILED: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"UNIQUE constraint failed: t.a\",\"code\":\"SQLITE_CONSTRAINT\"}},{\"type\":\"ok\",\"response\":{\"type\":\"close\"}}]}";

fn a_script_takes_what_it_left_open_with_its_stream(connect: Connecting) {
    let (port, server) = serve(vec![SCRIPT_FAILED, INSERTED]);
    let mut connection = connect(port);
    let script = "BEGIN; INSERT INTO t VALUES (1); INSERT INTO t VALUES (1); COMMIT";
    assert!(connection.execute_batch(script).unwrap_err().is_unique_violation());
    connection.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    let bodies = server.join().unwrap();
    // The stream closes after the script whatever became of it, and the next statement has one of its own.
    assert!(bodies[0].contains(script) && bodies[0].ends_with("{\"type\":\"close\"}]}"), "{}", bodies[0]);
    assert!(bodies[1].starts_with("{\"baton\":null,"), "{}", bodies[1]);
}

fn a_transaction_whose_server_went_away_cannot_commit(connect: Connecting) {
    let (port, server) = serve(vec![BEGUN]);
    let mut connection = connect(port);
    connection.begin(&TransactionOptions::new()).unwrap();
    assert_eq!(server.join().unwrap().len(), 1);
    // The server's listener is closed now, so the exchange fails.
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (2)", &[]).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Connection);
    // The transaction is over, and a rollback after it has nothing to do.
    connection.rollback().unwrap();
}

#[test]
fn a_request_carries_the_token_and_a_read_only_transaction_is_refused() {
    let mut connection = connect(1);
    let refused = connection.begin(&TransactionOptions::new().read_only()).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Usage);
    let request = connection.session.request("{}").unwrap();
    assert!(request.headers().iter().any(|(name, value)| name == "Authorization" && value == "Bearer secret"));
    assert_eq!(request.url().target, "/v3/pipeline");
}

#[test]
fn a_base_url_that_leaves_tls_is_refused() {
    let mut options = LibsqlOptions::from_url("http://db.local").unwrap();
    options.base = "https://db.local".to_string();
    let connection = options.open();
    assert_eq!(connection.session.checked_base("https://other.local/").unwrap(), "https://other.local");
    assert!(connection.session.checked_base("http://other.local").is_err());
    assert!(connection.session.checked_base("ftp://other.local").is_err());
    let plain = connect(1);
    assert_eq!(plain.session.checked_base("http://other.local:8080").unwrap(), "http://other.local:8080");
}

fn insert_takes_comments_before_its_keyword(connect: Connecting) {
    let (port, server) = serve(vec![INSERTED, INSERTED]);
    let mut connection = connect(port);
    let commented = ["-- 사용자 추가\nINSERT INTO t (a) VALUES (1)", "/* 사용자 추가 */ replace INTO t (a) VALUES (1)"];
    for sql in commented {
        assert_eq!(connection.insert(sql, &[], "id").unwrap(), 7);
    }
    // These are refused before anything is sent.
    for refused in ["사용자", "-- 사용자 INSERT", "/* INSERT", "/* INSERT */ UPDATE t SET a = 1", ""] {
        assert_eq!(connection.insert(refused, &[], "id").unwrap_err().kind(), ErrorKind::Usage, "{}", refused);
    }
    assert_eq!(server.join().unwrap().len(), 2);
}

const UPDATED: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[{\"name\":\"id\"}],\"rows\":[[{\"type\":\"integer\",\"value\":\"3\"}]],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"}}}]}";
const NO_ROWS: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"ok\",\"response\":{\"type\":\"execute\",\"result\":\
    {\"cols\":[{\"name\":\"id\"}],\"rows\":[],\"affected_row_count\":0,\"last_insert_rowid\":\"7\"}}}]}";

fn an_upsert_asks_for_the_key_of_its_row(connect: Connecting) {
    let (port, server) = serve(vec![UPDATED, NO_ROWS]);
    let mut connection = connect(port);
    let upsert = "INSERT INTO t (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET b = 1 -- 끝";
    assert_eq!(connection.insert(upsert, &[], "id").unwrap(), 3);
    assert_eq!(connection.insert(upsert, &[], "id").unwrap_err().kind(), ErrorKind::Statement);
    let bodies = server.join().unwrap();
    assert!(bodies[0].contains("SET b = 1 RETURNING CASE typeof(\\\"id\\\")") && bodies[0].contains("END -- 끝") && bodies[0].contains("\"want_rows\":true"), "{}", bodies[0]);
}

const NO_ROWID: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"SQL input error: no such column: rowid (at offset 31)\",\"code\":\"SQL_INPUT_ERROR\"}}]}";
const OVERFLOW: &str = "{\"baton\":null,\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"SQLite error: integer overflow\",\"code\":\"SQLITE_UNKNOWN\"}}]}";

fn an_insert_into_a_table_without_a_rowid_asks_for_the_key(connect: Connecting) {
    let (port, server) = serve(vec![INSERTED, NO_ROWID, UPDATED, NO_ROWID, OVERFLOW]);
    let mut connection = connect(port);
    let insert = "INSERT INTO t (id) VALUES (3); -- 끝";
    // A table with a rowid takes one exchange, whose rows the server is not asked for.
    assert_eq!(connection.insert(insert, &[], "id").unwrap(), 7);
    assert_eq!(connection.insert(insert, &[], "id").unwrap(), 3);
    let refused = connection.insert(insert, &[], "name").unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Statement);
    assert!(refused.message().contains("no row was added") && refused.message().contains("name"), "{}", refused);
    let bodies = server.join().unwrap();
    for asked in [&bodies[0], &bodies[1], &bodies[3]] {
        assert!(asked.contains("VALUES (3) RETURNING rowid, oid, _rowid_; -- 끝") && asked.contains("\"want_rows\":false"), "{}", asked);
    }
    assert!(bodies[2].contains("RETURNING CASE typeof(\\\"id\\\")") && bodies[2].contains("\"want_rows\":true"), "{}", bodies[2]);
}

/// What a server says to a `BEGIN IMMEDIATE` that found the write lock taken.
const BUSY: &str = "{\"baton\":\"b1\",\"base_url\":null,\"results\":[{\"type\":\"error\",\"error\":\
    {\"message\":\"SQLite error: database is locked\",\"code\":\"SQLITE_BUSY\"}},\
    {\"type\":\"ok\",\"response\":{\"type\":\"get_autocommit\",\"is_autocommit\":true}}]}";

fn a_lock_is_the_servers_write_transaction(connect: Connecting) {
    let (port, server) = serve(vec![BUSY, BEGUN, INSERTED_IN_IT, COMMITTED, BEGUN, TIMED_OUT, CLOSED]);
    let mut connection = connect(port);
    let limit = Duration::from_secs(60);
    assert_eq!(connection.lock("nightly", limit).unwrap(), Lock::Busy);
    assert_eq!(connection.in_transaction().unwrap(), Some(false));
    assert_eq!(connection.lock("nightly", limit).unwrap(), Lock::HeldByTransaction);
    connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap();
    connection.commit().unwrap();
    // The server gave the lock to another that waited for it.
    assert_eq!(connection.lock("nightly", limit).unwrap(), Lock::HeldByTransaction);
    assert_eq!(connection.execute("INSERT INTO t (a) VALUES (1)", &[]).unwrap_err().kind(), ErrorKind::Concurrency);
    assert_eq!(connection.commit().unwrap_err().kind(), ErrorKind::Concurrency);
    let bodies = server.join().unwrap();
    assert!(bodies[0].contains("\"BEGIN IMMEDIATE\"") && bodies[1].starts_with("{\"baton\":null,"), "{} {}", bodies[0], bodies[1]);
}

/// The kept HTTP connection ends as the second request arrives on it, before anything of an answer.
fn only_a_select_goes_again_over_a_new_connection(connect: Connecting) {
    for (sql, goes_again) in [("SELECT id FROM t", true), ("DELETE FROM t", false)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut bodies = Vec::new();
            let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", UPDATED.len(), UPDATED);
            let (mut kept, _) = listener.accept().unwrap();
            bodies.push(read_body(&mut kept));
            kept.write_all(answer.as_bytes()).unwrap();
            bodies.push(read_body(&mut kept));
            drop(kept);
            if goes_again {
                let (mut second, _) = listener.accept().unwrap();
                bodies.push(read_body(&mut second));
                second.write_all(answer.as_bytes()).unwrap();
            }
            (listener, bodies)
        });
        let mut connection = connect(port);
        connection.query("SELECT 1", &[]).unwrap();
        let answered = connection.query(sql, &[]);
        // Before the server is waited for, which waits for a second connection if there is to be one.
        assert_eq!(answered.map(|rows| rows.len()).map_err(|error| error.kind()), if goes_again { Ok(1) } else { Err(ErrorKind::Connection) });
        let (listener, bodies) = server.join().unwrap();
        assert!(bodies[1..].iter().all(|body| body.contains(sql)), "{:?}", bodies);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "{} was sent over one connection more", sql);
    }
}

// ---- Answers that don't come

/// What the server does with a connection's request, once it has the whole of it.
enum Does {
    Answers(&'static str),
    /// Keeps the connection open and says nothing, until the client closes it.
    IsSilent,
    /// Sends the head and half of the body, and is silent then.
    StopsHalfway,
    /// Closes the connection in place of an answer.
    Closes,
}

/// A server that does each of `todo` with one connection, and is gone after them.
fn serve_and(todo: Vec<Does>) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for does in todo {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(!read_body(&mut stream).is_empty());
            let is_silent = match does {
                Does::Answers(reply) => {
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply);
                    false
                }
                Does::StopsHalfway => {
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{{\"baton\"");
                    true
                }
                Does::IsSilent => true,
                Does::Closes => false,
            };
            if is_silent {
                let _ = stream.set_read_timeout(None);
                let _ = stream.read(&mut [0u8; 1]);
            }
        }
    });
    (port, server)
}

type Opening = fn(LibsqlOptions) -> Box<dyn Connection>;

pub(crate) fn opened_blocking(options: LibsqlOptions) -> Box<dyn Connection> {
    Box::new(options.open())
}

pub(crate) fn opened_awaited(options: LibsqlOptions) -> Box<dyn Connection> {
    Awaiting::new(options).connect().unwrap()
}

/// How long an answer is waited for where none comes, which a loaded machine needs for the answers that do come.
fn a_short_wait() -> Duration {
    Duration::from_secs(2)
}

fn hasty(port: u16) -> LibsqlOptions {
    options(port).read_timeout(a_short_wait())
}

const SCRIPT: &str = "INSERT INTO t (a) VALUES (1); COMMIT";
pub(crate) const INSERT: &str = "INSERT INTO t (a) VALUES (1)";

type Call = fn(&mut dyn Connection) -> Result<(), DbError>;

/// Each kind of work, whether it is in a transaction that began before it, and what is said of it once no answer came.
fn works() -> Vec<(&'static str, bool, Call, &'static str)> {
    vec![
        ("a statement", false, |on| on.execute(INSERT, &[]).map(|_| ()), ", and may have run the statement or may still finish it"),
        ("a script", false, |on| on.execute_batch(SCRIPT), ", and may have run the script or a part of it, or may still finish it"),
        ("BEGIN", false, |on| on.begin(&TransactionOptions::new()), ", and has run nothing in the transaction that was to begin"),
        ("the lock", false, |on| on.lock("nightly", Duration::ZERO).map(|_| ()), ", and has run nothing in the transaction that was to begin"),
        ("a statement in it", true, |on| on.execute(INSERT, &[]).map(|_| ()), ", and rolls back the transaction that this was in"),
        ("a batch in it", true, |on| on.execute_many(INSERT, &[vec![]]).map(|_| ()), ", and rolls back the transaction that this was in"),
        ("a script in it", true, |on| on.execute_batch(SCRIPT), ", and rolls back the transaction that this was in, unless this has ended it itself"),
        ("a COMMIT in it", true, |on| on.execute("commit", &[]).map(|_| ()), ", and rolls back the transaction that this was in, unless this has ended it itself"),
        ("COMMIT", true, |on| on.commit(), ", and may have committed the transaction or may still do so, or else rolls it back"),
        ("ROLLBACK", true, |on| on.rollback(), ", and rolls the transaction back in any case"),
    ]
}

/// The error of `call` on a connection of its own, whose server does `last` with it, or is gone if that is `None`.
fn lost(open: Opening, is_in_transaction: bool, call: Call, last: Option<Does>) -> (DbError, String) {
    let is_gone = last.is_none();
    let mut todo = if is_in_transaction { vec![Does::Answers(BEGUN)] } else { vec![] };
    todo.extend(last);
    let (port, server) = serve_and(todo);
    let mut connection = open(hasty(port));
    if is_in_transaction {
        connection.begin(&TransactionOptions::new()).unwrap();
    }
    let mut server = Some(server);
    if is_gone {
        server.take().unwrap().join().unwrap();
    }
    let error = call(connection.as_mut()).unwrap_err();
    drop(connection);
    if let Some(server) = server {
        server.join().unwrap();
    }
    (error, format!("the libSQL server at http://127.0.0.1:{} ", port))
}

fn a_server_that_is_not_there_is_said_to_be_out_of_reach(open: Opening) {
    for (name, is_in_transaction, call, _) in works() {
        let (error, server) = lost(open, is_in_transaction, call, None);
        assert_eq!(error.kind(), ErrorKind::Connection, "{}", name);
        let start = format!("cannot reach {}: cannot connect: ", server.trim_end());
        // Nothing of it was run, so nothing is said of what may have been.
        assert!(error.message().starts_with(&start) && !error.message().contains(" may "), "{}: {}", name, error);
    }
}

fn a_connection_closed_in_place_of_an_answer_leaves_the_work_in_doubt(open: Opening) {
    for (name, is_in_transaction, call, left) in works() {
        let (error, server) = lost(open, is_in_transaction, call, Some(Does::Closes));
        assert_eq!(error.kind(), ErrorKind::Connection, "{}", name);
        let said = format!("{}gave no answer that could be read (the server closed the connection before it answered){}", server, left);
        assert_eq!(error.message(), said, "{}", name);
    }
}

fn an_answer_that_does_not_come_in_time_leaves_the_work_in_doubt(open: Opening) {
    // All at once, since each takes the whole wait.
    let mut waiting = Vec::new();
    for (name, is_in_transaction, call, left) in works() {
        for (does, happened) in [(Does::IsSilent, "gave no answer within 2 s (read_timeout)"), (Does::StopsHalfway, "didn't finish its answer within 2 s (read_timeout)")] {
            waiting.push(thread::spawn(move || {
                let started = Instant::now();
                let (error, server) = lost(open, is_in_transaction, call, Some(does));
                assert!(started.elapsed() >= a_short_wait(), "{}", name);
                assert_eq!((error.kind(), error.message()), (ErrorKind::Connection, format!("{}{}{}", server, happened, left).as_str()), "{}", name);
            }));
        }
    }
    for one in waiting {
        one.join().unwrap();
    }
}

/// The server takes longer than one wait and less than the others.
fn a_slow_statement_passes_with_a_longer_wait_alone(open: Opening) {
    let runs = [("?read_timeout=2", false), ("?read_timeout=60", true), ("?read_timeout=0", true)].map(|(query, passes)| {
        thread::spawn(move || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                read_body(&mut stream);
                // Until the client gives up, or for longer than the short wait.
                let _ = stream.set_read_timeout(Some(if passes { Duration::from_secs(3) } else { Duration::from_secs(20) }));
                let has_given_up = matches!(stream.read(&mut [0u8; 1]), Ok(0));
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", INSERTED.len(), INSERTED);
                has_given_up
            });
            let ran = open(LibsqlOptions::from_url(&format!("http://127.0.0.1:{}{}", port, query)).unwrap()).execute(INSERT, &[]);
            assert_eq!(server.join().unwrap(), !passes, "{}", query);
            assert_eq!(ran.map_err(|error| error.kind()), if passes { Ok(1) } else { Err(ErrorKind::Connection) }, "{}", query);
        })
    });
    for run in runs {
        run.join().unwrap();
    }
}

/// A request larger than the sockets hold, to a server that reads none of it. The wait is longer than elsewhere, since what
/// a busy machine adds to it must not look like a second one.
fn a_server_that_takes_no_more_of_a_request_is_given_up_too(open: Opening) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let large = Value::Text("x".repeat(16 << 20));
    let wait = Duration::from_secs(5);
    let mut connection = open(options(port).read_timeout(wait));
    let started = Instant::now();
    let error = connection.execute("INSERT INTO t (a) VALUES (?)", &[large]).unwrap_err();
    let took = started.elapsed();
    drop(listener);
    assert!(took >= wait && took < wait * 9 / 5, "{:?}", took);
    let said = format!("the libSQL server at http://127.0.0.1:{} took nothing more for 5 s (read_timeout), and may have run the statement or may still finish it", port);
    assert_eq!((error.kind(), error.message()), (ErrorKind::Connection, said.as_str()));
}

/// What is known of the rows stands behind it, and is all that is said of them.
fn a_batch_whose_answer_does_not_come_says_it_of_its_rows_alone(open: Opening) {
    let rows = [vec![Value::Int(1)], vec![Value::Int(2)]];
    for (does, happened, known) in [
        (Does::IsSilent, "gave no answer within 2 s (read_timeout)", "of the 2 after them the server may have run any number, and may go on"),
        (
            Does::Closes,
            "gave no answer that could be read (the server closed the connection before it answered)",
            "of the 2 after them the server may have run any number, and may go on",
        ),
    ] {
        let (port, server) = serve_and(vec![does]);
        let error = open(hasty(port)).execute_many("INSERT INTO t (a) VALUES (?)", &rows).unwrap_err();
        server.join().unwrap();
        let said = format!("the libSQL server at http://127.0.0.1:{} {} (0 of the 2 rows of this execute_many are done and kept; {})", port, happened, known);
        assert_eq!((error.kind(), error.message()), (ErrorKind::Connection, said.as_str()));
    }
}

/// A COMMIT that a closure sent itself may have been carried out, so what is refused after it doesn't say otherwise.
fn what_follows_a_lost_commit_does_not_say_that_it_was_undone(open: Opening) {
    let (port, server) = serve_and(vec![Does::Answers(BEGUN), Does::Closes]);
    let mut connection = open(hasty(port));
    connection.begin(&TransactionOptions::new()).unwrap();
    connection.execute("COMMIT", &[]).unwrap_err();
    let refused = connection.commit().unwrap_err();
    server.join().unwrap();
    assert_eq!(refused.message(), "the transaction's stream on the libSQL server is lost, and the server rolls back what wasn't committed");
}

/// The failures that a server of plain HTTP/1.1 doesn't bring about.
#[test]
fn the_failures_after_which_nothing_was_run_are_told_from_the_others() {
    let code = kera_h2::ErrorCode::INTERNAL_ERROR;
    for (error, is_so) in [
        (ClientError::Connect(String::from("no address")), true),
        (ClientError::TimedOut(Phase::Connect), true),
        (ClientError::Tls(kera_tls::TlsError::Io(String::from("cut"))), true),
        (ClientError::NoTrustAnchors, true),
        (ClientError::CaFile(kera_tls::AnchorsError::Empty(String::from("/ca.pem"))), true),
        (ClientError::Http2(kera_h2::H2Error::Refused), true),
        (ClientError::Http2(kera_h2::H2Error::Reset(code)), false),
        (ClientError::Http2(kera_h2::H2Error::GoAway { code, last_stream: 1 }), false),
        (ClientError::TimedOut(Phase::Write), false),
        (ClientError::TimedOut(Phase::Head), false),
        (ClientError::TimedOut(Phase::Body), false),
        (ClientError::Io(String::from("reset")), false),
        (ClientError::BodyCut { received: 1, expected: None }, false),
        (ClientError::BadResponse("malformed"), false),
        (ClientError::TooLarge("body"), false),
    ] {
        assert_eq!(is_unsent(&error), is_so, "{}", error);
    }
}

macro_rules! in_both_halves {
    ($module:ident, $blocking:ident, $awaited:ident, $($name:ident),+ $(,)?) => {
        mod $module {
            mod blocking {
                $(#[test]
                fn $name() {
                    super::super::$name(super::super::$blocking)
                })+
            }
            mod awaited {
                $(#[test]
                fn $name() {
                    super::super::$name(super::super::$awaited)
                })+
            }
        }
    };
}

in_both_halves!(
    connections,
    blocking,
    awaited,
    a_transaction_keeps_its_stream_by_the_baton,
    a_transaction_that_the_server_ended_refuses_what_follows,
    a_transaction_that_or_rollback_ended_refuses_what_follows,
    a_reply_in_a_transaction_that_says_nothing_of_it_loses_the_transaction,
    a_server_without_hrana_3_is_told_apart,
    a_batch_that_the_server_ran_none_of_says_so,
    a_refused_right_ends_the_transaction_and_its_stream,
    a_rollback_after_the_server_ended_the_transaction_passes,
    a_transaction_whose_stream_closed_runs_nothing_more_and_cannot_commit,
    a_script_takes_what_it_left_open_with_its_stream,
    a_transaction_whose_server_went_away_cannot_commit,
    insert_takes_comments_before_its_keyword,
    an_upsert_asks_for_the_key_of_its_row,
    an_insert_into_a_table_without_a_rowid_asks_for_the_key,
    a_lock_is_the_servers_write_transaction,
    only_a_select_goes_again_over_a_new_connection,
);

in_both_halves!(
    pools,
    blocking_pool,
    awaited_pool,
    a_right_that_the_token_lacks_is_a_statement_error,
    a_pooled_transaction_whose_statement_was_refused_does_not_commit,
    any_other_status_is_a_connection_error,
);

in_both_halves!(
    unanswered,
    opened_blocking,
    opened_awaited,
    a_server_that_is_not_there_is_said_to_be_out_of_reach,
    a_connection_closed_in_place_of_an_answer_leaves_the_work_in_doubt,
    an_answer_that_does_not_come_in_time_leaves_the_work_in_doubt,
    a_slow_statement_passes_with_a_longer_wait_alone,
    a_server_that_takes_no_more_of_a_request_is_given_up_too,
    a_batch_whose_answer_does_not_come_says_it_of_its_rows_alone,
    what_follows_a_lost_commit_does_not_say_that_it_was_undone,
);
