use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::*;

/// A connection that records each statement in a log that the test keeps.
struct Recording {
    log: Arc<Mutex<Vec<String>>>,
}

impl Connection for Recording {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        if sql.contains("duplicate") {
            return Err(DbError::from_database(ErrorKind::UniqueViolation, 2067, None, "UNIQUE constraint failed"));
        }
        let mut entry = sql.to_string();
        for param in params {
            entry.push_str(&format!(" [{}]", param));
        }
        self.log.lock().unwrap().push(entry);
        Ok(1)
    }

    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        self.execute(sql, params)?;
        Ok(7)
    }

    fn query(&mut self, sql: &str, _params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.log.lock().unwrap().push(sql.to_string());
        let columns = Arc::new(vec!["id".to_string(), "Title".to_string(), "note".to_string()]);
        Ok(vec![
            Row::new(columns.clone(), vec![Value::Int(1), Value::Text("first".to_string()), Value::Null]),
            Row::new(columns, vec![Value::Int(2), Value::Text("second".to_string()), Value::Text("n".to_string())]),
        ])
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        if sql.contains("keratine_2") && !sql.starts_with("SAVEPOINT") {
            return Err(DbError::statement("no such savepoint"));
        }
        self.log.lock().unwrap().push(sql.to_string());
        Ok(())
    }

    /// As a driver does that has its own way to start a transaction: here, the options in standard SQL.
    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        self.execute_batch(&options.begin_sql())
    }

    fn is_alive(&mut self, _limit: Duration) -> bool {
        self.log.lock().unwrap().push("PING".to_string());
        true
    }
}

struct Opener {
    log: Arc<Mutex<Vec<String>>>,
    opened: Arc<AtomicUsize>,
}

impl Connect for Opener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Recording { log: self.log.clone() }))
    }
}

fn database(max: usize) -> (Database, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let opened = Arc::new(AtomicUsize::new(0));
    // No test here waits an hour, so `Recording`'s PING shows only where a test asks for the check.
    let config = PoolConfig { max_connections: max, acquire_timeout: Duration::from_millis(100), validation_interval: Duration::from_secs(3600) };
    let db = Database::new(Opener { log: log.clone(), opened: opened.clone() }, config);
    (db, log, opened)
}

#[test]
fn rows_convert_by_column_name() {
    let (db, _, _) = database(2);
    let rows = db.query("SELECT", params![]).unwrap();
    assert_eq!(rows[0].get::<i64>("id").unwrap(), 1);
    assert_eq!(rows[0].get::<String>("title").unwrap(), "first");
    assert_eq!(rows[0].get::<Option<String>>("note").unwrap(), None);
    assert_eq!(rows[1].get::<Option<String>>("note").unwrap(), Some("n".to_string()));
    assert!(rows[0].get::<String>("note").is_err());
    assert!(rows[0].get::<i64>("title").is_err());
    assert_eq!(rows[0].get::<i64>("missing").unwrap_err().kind(), ErrorKind::Conversion);
}

#[test]
fn params_convert_from_rust_values() {
    let (db, log, _) = database(1);
    let none: Option<i64> = None;
    db.execute("INSERT", params![1, "two", true, 2.5, none]).unwrap();
    assert_eq!(log.lock().unwrap()[0], "INSERT [1] [two] [1] [2.5] [NULL]");
}

#[test]
fn the_pool_reuses_connections() {
    let (db, _, opened) = database(2);
    for _ in 0..5 {
        db.query("SELECT", params![]).unwrap();
    }
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let first = db.connection().unwrap();
    let second = db.connection().unwrap();
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert_eq!(db.connection().err().map(|e| e.kind()), Some(ErrorKind::PoolTimeout));
    drop(first);
    assert!(db.connection().is_ok());
    drop(second);
}

#[test]
fn a_transaction_commits_or_rolls_back() {
    let (db, log, _) = database(1);
    let changed = db.transaction(|tx| tx.execute("INSERT a", params![])).unwrap();
    assert_eq!(changed, 1);
    let failed: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("INSERT b", params![])?;
        tx.execute("INSERT duplicate", params![])?;
        Ok(())
    });
    assert!(failed.unwrap_err().is_unique_violation());
    let log = log.lock().unwrap();
    assert_eq!(*log, vec!["BEGIN", "INSERT a", "COMMIT", "BEGIN", "INSERT b", "ROLLBACK"]);
}

/// Records each statement it sees as `KIND SQL rows error` on the target's system.
struct Watcher {
    seen: Arc<Mutex<Vec<String>>>,
}

impl StatementObserver for Watcher {
    fn statement(&self, event: &StatementEvent<'_>) {
        let rows = match event.rows {
            Some(rows) => rows.to_string(),
            None => "-".to_string(),
        };
        let error = match event.error {
            Some(error) => format!("{:?}", error.kind()),
            None => "-".to_string(),
        };
        self.seen.lock().unwrap().push(format!("{} {:?} {} {} {}", event.target.system, event.kind, event.sql, rows, error));
    }
}

#[test]
fn observers_see_every_statement() {
    let (db, _, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    assert_eq!(db.target(), &DbTarget::new("other_sql"));
    db.query("SELECT", params![]).unwrap();
    let copy = db.clone();
    let _: Result<(), DbError> = copy.transaction(|tx| {
        tx.execute("INSERT a", params![])?;
        tx.execute("INSERT duplicate", params![])?;
        Ok(())
    });
    let seen = seen.lock().unwrap().clone();
    let expected: Vec<String> = [
        "other_sql Query SELECT 2 -",
        "other_sql Transaction BEGIN - -",
        "other_sql Execute INSERT a 1 -",
        "other_sql Execute INSERT duplicate - UniqueViolation",
        "other_sql Transaction ROLLBACK - -",
    ]
    .iter()
    .map(|line: &&str| line.to_string())
    .collect();
    assert_eq!(seen, expected);
}

#[test]
fn the_pool_reports_its_state() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let opener = Opener { log, opened: Arc::new(AtomicUsize::new(0)) };
    let db = Database::new(opener, PoolConfig { max_connections: 2, acquire_timeout: Duration::from_secs(10), ..PoolConfig::default() });
    let empty = PoolState { used: 0, idle: 0, max: 2, waiting: 0 };
    assert_eq!(db.state(), empty);
    db.query("SELECT", params![]).unwrap();
    assert_eq!(db.state(), PoolState { idle: 1, ..empty });
    let first = db.connection().unwrap();
    let second = db.connection().unwrap();
    assert_eq!(db.state(), PoolState { used: 2, ..empty });

    // A caller that finds every connection used waits, and a view of the pool sees it.
    let view = db.view();
    let blocked = db.clone();
    let handle = std::thread::spawn(move || blocked.query("SELECT", params![]).map(|rows: Vec<Row>| rows.len()));
    let started = std::time::Instant::now();
    while view.state().waiting == 0 && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(view.state(), PoolState { used: 2, waiting: 1, ..empty });
    drop(first);
    assert_eq!(handle.join().unwrap().unwrap(), 2);
    drop(second);
    assert_eq!(view.state(), PoolState { idle: 2, ..empty });
    assert_eq!(view.target(), &DbTarget::new("other_sql"));
}

/// A connection whose statements take a while, as a round trip to a server does, and that counts how many callers
/// hold a connection at once: `held` is (now, most).
struct Slow {
    held: Arc<Mutex<(usize, usize)>>,
}

impl Connection for Slow {
    fn execute(&mut self, _sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        {
            let mut held = self.held.lock().unwrap();
            held.0 += 1;
            held.1 = held.1.max(held.0);
        }
        std::thread::sleep(Duration::from_millis(1));
        self.held.lock().unwrap().0 -= 1;
        Ok(1)
    }

    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        self.execute(sql, params).map(|_| 1)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.execute(sql, params).map(|_| Vec::new())
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.execute(sql, &[]).map(|_| ())
    }
}

struct SlowOpener {
    held: Arc<Mutex<(usize, usize)>>,
    opened: Arc<AtomicUsize>,
}

impl Connect for SlowOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Slow { held: self.held.clone() }))
    }
}

#[test]
fn a_pool_of_n_serves_4n_callers_within_the_timeout() {
    let held = Arc::new(Mutex::new((0, 0)));
    let opened = Arc::new(AtomicUsize::new(0));
    let config = PoolConfig { max_connections: 4, acquire_timeout: Duration::from_secs(10), ..PoolConfig::default() };
    let db = Database::new(SlowOpener { held: held.clone(), opened: opened.clone() }, config);
    let mut callers = Vec::new();
    for _ in 0..16 {
        let db = db.clone();
        callers.push(std::thread::spawn(move || {
            let mut done = 0;
            for _ in 0..25 {
                if db.execute("UPDATE", params![]).is_ok() {
                    done += 1;
                }
            }
            done
        }));
    }
    let mut done = 0;
    for caller in callers {
        done += caller.join().unwrap();
    }
    // Every statement got a connection before `acquire_timeout`, every connection was out at once at some point, and
    // the pool opened no more than its four.
    assert_eq!(done, 16 * 25);
    assert_eq!(held.lock().unwrap().1, 4);
    assert_eq!(opened.load(Ordering::SeqCst), 4);
    assert_eq!(db.state(), PoolState { used: 0, idle: 4, max: 4, waiting: 0 });
}

#[test]
fn the_default_pool_follows_the_processors() {
    let cores = kera_cgroup::available_parallelism().map(|cores| cores.get()).unwrap_or(8);
    assert_eq!(PoolConfig::default().max_connections, (4 * cores).clamp(10, 64));
}

#[test]
fn insert_returns_the_generated_key() {
    let (db, log, _) = database(1);
    assert_eq!(db.insert("INSERT a", params![1], "id").unwrap(), 7);
    let id = db.transaction(|tx| tx.insert("INSERT b", params![], "id")).unwrap();
    assert_eq!(id, 7);
    assert_eq!(*log.lock().unwrap(), vec!["INSERT a [1]", "BEGIN", "INSERT b", "COMMIT"]);
}

/// A driver whose connector records the URL it was given, under two schemes.
struct Fake {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

static FAKE_SCHEMES: [&str; 2] = ["fake", "fakedb"];
static OTHER_SCHEMES: [&str; 1] = ["other"];

impl Driver for Fake {
    fn schemes(&self) -> &'static [&'static str] {
        if self.name == "fake" { &FAKE_SCHEMES } else { &OTHER_SCHEMES }
    }

    fn connector(&self, url: &str) -> Result<Box<dyn Connect>, DbError> {
        self.log.lock().unwrap().push(format!("{} {}", self.name, url));
        Ok(Box::new(Limited))
    }
}

/// A connector that allows one connection, as SQLite's in-memory database does.
struct Limited;

impl Connect for Limited {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Recording { log: Arc::new(Mutex::new(Vec::new())) }))
    }

    fn target(&self) -> DbTarget {
        DbTarget::new("limited")
    }

    fn connection_limit(&self) -> Option<usize> {
        Some(1)
    }
}

#[test]
fn drivers_are_chosen_by_the_urls_scheme() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let drivers = Drivers::new().with(Fake { name: "fake", log: log.clone() }).with(Fake { name: "other", log: log.clone() });
    assert_eq!(drivers.schemes(), vec!["fake", "fakedb", "other"]);
    let db = drivers.open("FakeDB://somewhere/db", PoolConfig::default()).unwrap();
    assert_eq!(db.target(), &DbTarget::new("limited"));
    // The connector's limit wins over the pool's own.
    assert_eq!(db.state().max, 1);
    drivers.connector("other:x").unwrap();
    assert_eq!(*log.lock().unwrap(), vec!["fake FakeDB://somewhere/db", "other other:x"]);

    let unknown = drivers.connector("oracle://db").err().unwrap();
    assert_eq!(unknown.kind(), ErrorKind::Usage);
    assert!(unknown.message().contains("no driver reads oracle: URLs"), "{}", unknown.message());
    assert!(unknown.message().contains("fake:, fakedb:, other:"), "{}", unknown.message());
    assert!(drivers.connector("todo.db").is_err());
    assert!(Drivers::new().connector("fake://x").is_err());
}

#[test]
fn schemes_follow_rfc_3986() {
    assert_eq!(scheme_of("postgres://h/db"), Some("postgres"));
    assert_eq!(scheme_of("sqlite::memory:"), Some("sqlite"));
    assert_eq!(scheme_of("a+b-c.d:x"), Some("a+b-c.d"));
    assert_eq!(scheme_of("/tmp/todo.db"), None);
    assert_eq!(scheme_of("1db:x"), None);
    assert_eq!(scheme_of(":x"), None);
    assert_eq!(scheme_of("C:\\todo.db"), Some("C"));
}

#[test]
fn urls_come_apart() {
    let url = DbUrl::parse("postgres://kera:p%40ss%3Aword@db.local:5433/todo%20app?sslmode=require&application_name=a%26b&flag").unwrap();
    assert_eq!(url.scheme, "postgres");
    assert_eq!(url.user, "kera");
    assert_eq!(url.password, "p@ss:word");
    assert_eq!(url.host, "db.local");
    assert_eq!(url.port, Some(5433));
    assert_eq!(url.database, Some("todo app".to_string()));
    assert_eq!(url.option("sslmode"), Some("require"));
    assert_eq!(url.option("application_name"), Some("a&b"));
    assert_eq!(url.option("flag"), Some(""));
    assert_eq!(url.option("missing"), None);
    assert_eq!(url.valueless_option(), Some("flag"));
    assert_eq!(DbUrl::parse("postgres://h/db?&a=&b=1&").unwrap().valueless_option(), None);
    assert!(!format!("{:?}", url).contains("p@ss"));

    let bare = DbUrl::parse("mysql://localhost").unwrap();
    assert_eq!((bare.user.as_str(), bare.port, bare.database), ("", None, None));
    let ipv6 = DbUrl::parse("postgres://u@[::1]:6543/").unwrap();
    assert_eq!((ipv6.host.as_str(), ipv6.port, ipv6.database), ("::1", Some(6543), None));
    assert_eq!(DbUrl::parse("postgres://[fe80::1]").unwrap().host, "fe80::1");
    // An @ in the password that wasn't escaped still splits at the last one.
    assert_eq!(DbUrl::parse("mysql://u:a@b@h/d").unwrap().password, "a@b");

    for bad in ["postgres:/h", "//h/db", "postgres://u@:5432/db", "postgres://h:99999/db", "postgres://[::1/db", "postgres://h/%zz"] {
        assert_eq!(DbUrl::parse(bad).err().map(|e| e.kind()), Some(ErrorKind::Usage), "{}", bad);
    }
}

/// Secrets as someone who doesn't escape them writes them into a URL, whose every piece `leaks` knows: three pieces with
/// each two of the characters that mean something in a URL between them, and some that look like a port or an option.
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
    let mut refused = 0;
    for secret in unescaped_secrets() {
        for url in [
            format!("postgres://kera:{}@db.local:5433/todo?sslmode=require", secret),
            format!("postgres://kera:{}@db.local", secret),
            format!("libsql://db.local?authToken={}", secret),
        ] {
            let said = match DbUrl::parse(&url) {
                Ok(parsed) => format!("{:?}", parsed),
                Err(error) => {
                    refused += 1;
                    format!("{} {:?}", error, error)
                }
            };
            assert!(!leaks(&said), "{}: {}", url, said);
        }
    }
    assert!(refused > 0);
}

#[test]
fn an_unescaped_question_mark_in_a_password_is_refused_with_how_to_escape_it() {
    for url in ["postgres://kera:pa?ss@h/db", "postgres://kera:p@ss?word@h/db", "postgres://kera:12?34@h/db", "postgres://kera@h/db?application_name=a@b"] {
        let refused = DbUrl::parse(url).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Usage, "{}", url);
        assert!(refused.message().contains("%3F") && refused.message().contains("%40"), "{}", refused);
    }
    let escaped = DbUrl::parse("postgres://kera:p%40ss%3Fword@h/db?application_name=a%40b").unwrap();
    assert_eq!((escaped.password.as_str(), escaped.option("application_name")), ("p@ss?word", Some("a@b")));
    assert_eq!(format!("{:?}", escaped), "DbUrl { scheme: \"postgres\", user: \"kera\", host: \"h\", port: None, database: Some(\"db\"), options: 1 }");
}

#[test]
fn rows_come_one_at_a_time_and_batches_add_up() {
    let (db, log, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    let mut titles = Vec::new();
    let count = db
        .query_each("SELECT", params![], |row| {
            titles.push(row.get::<String>("title")?);
            Ok(())
        })
        .unwrap();
    assert_eq!((count, titles), (2, vec!["first".to_string(), "second".to_string()]));
    // An error from the callback stops the reading and comes back as it is.
    let stopped = db.with_fetch(Fetch::Cursor(1)).query_each("SELECT", params![], |_| Err(DbError::conversion("stop"))).unwrap_err();
    assert_eq!(stopped.message(), "stop");

    let batch = vec![vec![Value::Int(1)], vec![Value::Int(2)], vec![Value::Int(3)]];
    assert_eq!(db.execute_many("INSERT x", &batch).unwrap(), 3);
    let failed = db.transaction(|tx| tx.execute_many("INSERT duplicate", &batch)).unwrap_err();
    assert!(failed.is_unique_violation());
    assert_eq!(log.lock().unwrap()[..6].to_vec(), vec!["SELECT", "SELECT", "INSERT x [1]", "INSERT x [2]", "INSERT x [3]", "BEGIN"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Query SELECT 2 -");
    assert_eq!(seen[1], "other_sql Query SELECT - Conversion");
    assert_eq!(seen[2], "other_sql Execute INSERT x 3 -");
}

fn expanded(sql: &str, params: &NamedParams) -> (String, Vec<Value>) {
    params.expand(sql).unwrap()
}

#[test]
fn names_become_question_marks_in_order() {
    let params = named_params! { id: 7, title: "tea", done: false };
    let (sql, values) = expanded("UPDATE todo SET title = :title, done = :done WHERE id = :id", params);
    assert_eq!(sql, "UPDATE todo SET title = ?, done = ? WHERE id = ?");
    assert_eq!(values, vec![Value::from("tea"), Value::Int(0), Value::Int(7)]);
}

#[test]
fn a_name_used_twice_binds_twice() {
    let (sql, values) = expanded("SELECT * FROM t WHERE a = :x OR b = :x", named_params! { x: 1 });
    assert_eq!(sql, "SELECT * FROM t WHERE a = ? OR b = ?");
    assert_eq!(values, vec![Value::Int(1), Value::Int(1)]);
}

#[test]
fn a_list_becomes_one_question_mark_per_element() {
    let ids: Vec<i64> = vec![3, 5, 8];
    let (sql, values) = expanded("SELECT * FROM t WHERE id IN (:ids) AND n = :n", named_params! { ids: list(ids), n: 2 });
    assert_eq!(sql, "SELECT * FROM t WHERE id IN (?, ?, ?) AND n = ?");
    assert_eq!(values, vec![Value::Int(3), Value::Int(5), Value::Int(8), Value::Int(2)]);
    let empty: Vec<i64> = Vec::new();
    let error = named_params! { ids: list(empty) }.expand("SELECT * FROM t WHERE id IN (:ids)").unwrap_err();
    assert_eq!(error.message(), "the list for the SQL parameter :ids is empty");
}

#[test]
fn quotes_comments_and_casts_hold_no_names() {
    let sql = "SELECT ':a', \"b:c\", `d:e`, 'it''s :f', x::text -- :g\n, /* :h */ :i, a:=1 FROM t";
    let (out, values) = expanded(sql, named_params! { i: "here" });
    assert_eq!(out, "SELECT ':a', \"b:c\", `d:e`, 'it''s :f', x::text -- :g\n, /* :h */ ?, a:=1 FROM t");
    assert_eq!(values, vec![Value::from("here")]);
}

#[test]
fn names_end_at_the_first_other_character() {
    let (sql, values) = expanded("SELECT :a_1+:_b,:c)é:d", named_params! { a_1: 1, _b: 2, c: 3, d: 4 });
    assert_eq!(sql, "SELECT ?+?,?)é?");
    assert_eq!(values.len(), 4);
    let (sql, _) = expanded("SELECT 'é:x' || :y", named_params! { y: 1 });
    assert_eq!(sql, "SELECT 'é:x' || ?");
}

#[test]
fn a_missing_name_or_a_question_mark_fails() {
    let error = named_params! { a: 1 }.expand("SELECT :a, :b").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Usage);
    assert_eq!(error.message(), "no value for the SQL parameter :b");
    assert!(named_params! { a: 1 }.expand("SELECT :a, ?").is_err());
    assert!(named_params! { a: 1 }.expand("SELECT :a, '?'").is_ok());
    assert!(named_params!().expand("SELECT 1").is_ok());
}

#[test]
fn params_can_be_built_and_replaced() {
    let mut params = NamedParams::new().add("type", "a").add("n", 1);
    params.set("n", 2);
    params.set("tags", list(vec!["x", "y"]));
    assert_eq!(params.len(), 3);
    assert_eq!(params.get("n"), Some(&Param::One(Value::Int(2))));
    assert_eq!(params.get("tags"), Some(&Param::List(vec![Value::from("x"), Value::from("y")])));
    assert_eq!(params.get("missing"), None);
}

#[test]
fn named_statements_run_through_the_pool_and_transactions() {
    let (db, log, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    db.execute("INSERT :title :done", named_params! { done: true, title: "tea" }).unwrap();
    let rows = db.query("SELECT :id", named_params! { id: 1 }).unwrap();
    assert_eq!(rows.len(), 2);
    let first = db.query_one("SELECT :id", named_params! { id: 1 }).unwrap().unwrap();
    assert_eq!(first.get::<i64>("id").unwrap(), 1);
    let titles = db.query_map("SELECT :id", named_params! { id: 1 }, |row: &Row| row.get::<String>("title")).unwrap();
    assert_eq!(titles, vec!["first".to_string(), "second".to_string()]);
    // A transaction takes both forms.
    db.transaction(|tx| {
        tx.execute("DELETE ?", params![9])?;
        tx.execute("INSERT :ids", named_params! { ids: list(vec![4, 5]) })?;
        tx.query_one("SELECT :id", named_params! { id: 1 })?;
        Ok::<(), DbError>(())
    })
    .unwrap();
    assert!(db.execute("INSERT :missing", named_params!()).is_err());

    let log = log.lock().unwrap().clone();
    assert_eq!(log[0], "INSERT ? ? [tea] [1]");
    assert_eq!(log[1], "SELECT ?");
    assert_eq!(log[5..8].to_vec(), vec!["DELETE ? [9]", "INSERT ?, ? [4] [5]", "SELECT ?"]);
    // The observer sees the SQL as the application wrote it, and nothing for the statement that never ran.
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Execute INSERT :title :done 1 -");
    assert_eq!(seen[1], "other_sql Query SELECT :id 2 -");
    assert_eq!(seen[6], "other_sql Execute INSERT :ids 1 -");
    assert_eq!(seen[8], "other_sql Transaction COMMIT - -");
    assert_eq!(seen.len(), 9);
}

#[test]
fn insert_query_each_and_execute_many_take_names_too() {
    let (db, log, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    assert_eq!(db.insert("INSERT :title", named_params! { title: "tea" }, "id").unwrap(), 7);
    let mut ids = Vec::new();
    let count = db.query_each("SELECT :id", named_params! { id: 1 }, |row: &Row| {
        ids.push(row.get::<i64>("id")?);
        Ok(())
    });
    assert_eq!(count.unwrap(), 2);
    assert_eq!(ids, vec![1, 2]);
    let batch = vec![named_params! { t: "a", n: 1 }.clone(), named_params! { n: 2, t: "b" }.clone()];
    assert_eq!(db.execute_many("INSERT :t :n", &batch).unwrap(), 2);
    // An empty batch runs nothing, and its type says which kind it is.
    assert_eq!(db.execute_many("INSERT :t", &[] as &[NamedParams]).unwrap(), 0);
    let uneven = vec![named_params! { ids: list(vec![1]) }.clone(), named_params! { ids: list(vec![1, 2]) }.clone()];
    assert_eq!(db.execute_many("DELETE :ids", &uneven).unwrap_err().kind(), ErrorKind::Usage);
    let id = db.transaction(|tx| tx.insert("INSERT :title", named_params! { title: "x" }, "id")).unwrap();
    assert_eq!(id, 7);

    let log = log.lock().unwrap().clone();
    assert_eq!(log, vec!["INSERT ? [tea]", "SELECT ?", "INSERT ? ? [a] [1]", "INSERT ? ? [b] [2]", "BEGIN", "INSERT ? [x]", "COMMIT"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Execute INSERT :title 1 -");
    assert_eq!(seen[1], "other_sql Query SELECT :id 2 -");
    assert_eq!(seen[2], "other_sql Execute INSERT :t :n 2 -");
    assert_eq!(seen[3], "other_sql Execute INSERT :t 0 -");
    assert_eq!(seen.len(), 7);
}

/// A connection that takes note of how each query was to be fetched.
struct Fetching {
    seen: Arc<Mutex<Vec<Fetch>>>,
}

impl Connection for Fetching {
    fn execute(&mut self, _sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        Ok(0)
    }

    fn insert(&mut self, _sql: &str, _params: &[Value], _key: &str) -> Result<i64, DbError> {
        Err(DbError::statement("the database reported no generated key"))
    }

    fn query(&mut self, _sql: &str, _params: &[Value]) -> Result<Vec<Row>, DbError> {
        Ok(Vec::new())
    }

    fn execute_batch(&mut self, _sql: &str) -> Result<(), DbError> {
        Ok(())
    }

    fn query_each(&mut self, _sql: &str, _params: &[Value], fetch: Fetch, _each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        self.seen.lock().unwrap().push(fetch);
        Ok(0)
    }
}

struct FetchingOpener {
    seen: Arc<Mutex<Vec<Fetch>>>,
}

impl Connect for FetchingOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Fetching { seen: self.seen.clone() }))
    }
}

#[test]
fn the_fetch_is_a_setting_of_the_database_and_of_a_connection() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = Database::new(FetchingOpener { seen: seen.clone() }, PoolConfig::default());
    db.query_each("SELECT", params![], |_| Ok(())).unwrap();
    let cursor = db.with_fetch(Fetch::Cursor(500));
    cursor.query_each("SELECT", params![], |_| Ok(())).unwrap();
    // The setting goes with the `Database` into its connections and its transactions, whatever the placeholders.
    cursor.query_each("SELECT :a", named_params! { a: 1 }, |_: &Row| Ok(())).unwrap();
    cursor.transaction(|tx| tx.query_each("SELECT", params![], |_| Ok(()))).unwrap();
    let mut connection = db.connection().unwrap();
    assert_eq!(connection.fetch(), Fetch::Configured);
    connection.set_fetch(Fetch::Stream);
    connection.query_each("SELECT :a", named_params! { a: 1 }, |_: &Row| Ok(())).unwrap();
    drop(connection);
    // The next caller of that connection has the pool's setting again, and the first `Database` kept its own.
    db.query_each("SELECT", params![], |_| Ok(())).unwrap();
    let cursor = Fetch::Cursor(500);
    assert_eq!(*seen.lock().unwrap(), vec![Fetch::Configured, cursor, cursor, cursor, Fetch::Stream, Fetch::Configured]);
    // The default of a driver without a way to start a transaction with options refuses them.
    let refused: Result<(), DbError> = db.transaction_with(TransactionOptions::new().read_only(), |_| Ok(()));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(db.insert("INSERT", params![], "id").unwrap_err().kind(), ErrorKind::Statement);
}

#[test]
fn a_transaction_starts_with_its_options() {
    let (db, log, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    let options = TransactionOptions::new().isolation(Isolation::Serializable).read_only();
    assert!(!options.is_default());
    assert!(TransactionOptions::new().is_default());
    let rows = db.transaction_with(options, |tx| tx.query("SELECT", params![])).unwrap();
    assert_eq!(rows.len(), 2);
    db.transaction_with(TransactionOptions::new().isolation(Isolation::ReadCommitted), |tx| tx.query("SELECT :a", named_params! { a: 1 })).unwrap();
    let log = log.lock().unwrap().clone();
    assert_eq!(log, vec!["BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY", "SELECT", "COMMIT", "BEGIN ISOLATION LEVEL READ COMMITTED", "SELECT ?", "COMMIT"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Transaction BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY - -");
    assert_eq!(seen[2], "other_sql Transaction COMMIT - -");
}

#[test]
fn a_transaction_inside_another_is_a_savepoint() {
    let (db, log, _) = database(1);
    let kept: Result<u64, DbError> = db.transaction(|tx| {
        tx.execute("INSERT a", params![])?;
        assert!(tx.in_transaction());
        // The inner failure undoes the inner statements only, and the outer closure goes on.
        let inner: Result<(), DbError> = tx.transaction(|inner| {
            inner.execute("INSERT b", params![])?;
            inner.execute("INSERT duplicate", params![])?;
            Ok(())
        });
        assert!(inner.unwrap_err().is_unique_violation());
        tx.transaction(|inner| inner.execute("INSERT :c", named_params! { c: 1 }))?;
        // A savepoint has the isolation of its transaction.
        let refused: Result<(), DbError> = tx.transaction_with(TransactionOptions::new().read_only(), |_| Ok(()));
        assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
        tx.execute("INSERT d", params![])
    });
    assert_eq!(kept.unwrap(), 1);
    let log = log.lock().unwrap().clone();
    let expected = vec![
        "BEGIN",
        "INSERT a",
        "SAVEPOINT keratine_1",
        "INSERT b",
        "ROLLBACK TO SAVEPOINT keratine_1; RELEASE SAVEPOINT keratine_1",
        "SAVEPOINT keratine_1",
        "INSERT ? [1]",
        "RELEASE SAVEPOINT keratine_1",
        "INSERT d",
        "COMMIT",
    ];
    assert_eq!(log, expected);
}

#[test]
fn a_transaction_can_be_marked_to_roll_back() {
    let (db, log, _) = database(1);
    let dry_run: Result<u64, DbError> = db.transaction(|tx| {
        let changed = tx.execute("INSERT a", params![])?;
        assert!(!tx.is_rollback_only());
        tx.set_rollback_only();
        // Inside, the mark is the savepoint's own.
        tx.transaction(|inner| {
            inner.execute("INSERT b", params![])?;
            inner.set_rollback_only();
            Ok::<(), DbError>(())
        })?;
        Ok(changed)
    });
    assert_eq!(dry_run.unwrap(), 1);
    let log = log.lock().unwrap().clone();
    let expected = vec!["BEGIN", "INSERT a", "SAVEPOINT keratine_1", "INSERT b", "ROLLBACK TO SAVEPOINT keratine_1; RELEASE SAVEPOINT keratine_1", "ROLLBACK"];
    assert_eq!(log, expected);
}

#[test]
fn a_savepoint_that_cannot_be_ended_rolls_back_the_whole() {
    let (db, log, opened) = database(1);
    // `Recording` refuses to end the second savepoint, and the outer closure swallows the inner error.
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("INSERT a", params![])?;
        tx.transaction(|first| {
            let _: Result<(), DbError> = first.transaction(|second| {
                second.execute("INSERT b", params![])?;
                Err(DbError::statement("give up"))
            });
            Ok::<(), DbError>(())
        })
    });
    assert!(outcome.unwrap_err().message().contains("was rolled back"));
    let entries = log.lock().unwrap().clone();
    let expected = vec!["BEGIN", "INSERT a", "SAVEPOINT keratine_1", "SAVEPOINT keratine_2", "INSERT b", "RELEASE SAVEPOINT keratine_1", "ROLLBACK"];
    assert_eq!(entries, expected);
    // The rollback worked, so the connection is still good for the next caller.
    db.transaction(|tx| tx.execute("INSERT c", params![])).unwrap();
    assert_eq!(opened.load(Ordering::SeqCst), 1);

    // The same when the savepoint can't be released: its caller is told that it failed, so nothing of it is kept.
    log.lock().unwrap().clear();
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        tx.transaction(|first| {
            let released: Result<u64, DbError> = first.transaction(|second| second.execute("INSERT d", params![]));
            assert_eq!(released.unwrap_err().message(), "no such savepoint");
            Ok::<(), DbError>(())
        })
    });
    assert!(outcome.unwrap_err().message().contains("was rolled back"));
    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, vec!["BEGIN", "SAVEPOINT keratine_1", "SAVEPOINT keratine_2", "INSERT d", "RELEASE SAVEPOINT keratine_1", "ROLLBACK"]);
}

#[test]
fn a_connection_runs_statements_and_transactions_of_its_own() {
    let (db, log, opened) = database(1);
    let mut connection = db.connection().unwrap();
    connection.execute("DELETE ?", params![1]).unwrap();
    connection.execute("DELETE :id", named_params! { id: 2 }).unwrap();
    assert!(!connection.in_transaction());
    let id = connection.transaction(|tx| tx.insert("INSERT :t", named_params! { t: "x" }, "id")).unwrap();
    assert_eq!(id, 7);
    // A function that takes a connection runs inside a transaction or outside one.
    fn count(connection: &mut PooledConnection) -> Result<usize, DbError> {
        Ok(connection.query("SELECT", params![])?.len())
    }
    assert_eq!(count(&mut connection).unwrap(), 2);
    assert_eq!(connection.transaction(|tx| count(tx)).unwrap(), 2);
    drop(connection);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let log = log.lock().unwrap().clone();
    assert_eq!(log, vec!["DELETE ? [1]", "DELETE ? [2]", "BEGIN", "INSERT ? [x]", "COMMIT", "SELECT", "BEGIN", "SELECT", "COMMIT"]);
}

#[test]
fn a_resting_connection_is_checked_only_after_the_interval() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let opener = Opener { log: log.clone(), opened: Arc::new(AtomicUsize::new(0)) };
    let always = Database::new(opener, PoolConfig { validation_interval: Duration::ZERO, ..PoolConfig::default() });
    always.query("SELECT", params![]).unwrap();
    always.query("SELECT", params![]).unwrap();
    assert_eq!(*log.lock().unwrap(), vec!["SELECT", "PING", "SELECT"]);

    // A connection that came back within the interval is handed out as it is.
    let (db, log, _) = database(1);
    for _ in 0..3 {
        db.query("SELECT", params![]).unwrap();
    }
    assert_eq!(*log.lock().unwrap(), vec!["SELECT", "SELECT", "SELECT"]);
}

#[test]
fn an_error_says_whether_the_transaction_may_be_run_again() {
    let lost = DbError::with_sql_state(ErrorKind::Concurrency, "40001", "could not serialize access");
    assert!(lost.is_concurrency_failure());
    assert!(!lost.is_unique_violation());
    assert!(!DbError::statement("syntax").is_concurrency_failure());
    assert!(!DbError::connection("reset").is_concurrency_failure());
}

#[test]
fn integers_convert_when_they_fit() {
    let columns = Arc::new(vec!["n".to_string(), "big".to_string(), "negative".to_string(), "text".to_string()]);
    let row = Row::new(columns, vec![Value::Int(200), Value::Int(i64::MAX), Value::Int(-1), Value::from("7")]);
    assert_eq!(row.get::<u8>("n").unwrap(), 200);
    assert_eq!(row.get::<i16>("n").unwrap(), 200);
    assert_eq!(row.get::<u32>("n").unwrap(), 200);
    assert_eq!(row.get::<usize>("n").unwrap(), 200);
    assert_eq!(row.get::<u64>("big").unwrap(), i64::MAX as u64);
    assert_eq!(row.get::<i8>("negative").unwrap(), -1);
    assert_eq!(row.get::<Option<u16>>("n").unwrap(), Some(200));
    let error = row.get::<i8>("n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Conversion);
    assert_eq!(error.message(), "column 'n': the integer 200 does not fit i8");
    assert!(row.get::<u64>("negative").is_err());
    assert!(row.get::<usize>("negative").is_err());
    assert!(row.get::<u32>("big").is_err());
    assert!(row.get::<u8>("text").is_err());
    assert_eq!(row.get_at::<i32>(3).unwrap_err().message(), "column 3: cannot read a text value as i32");
    // Every integer that an i64 holds goes in as it is.
    assert_eq!(params![7u8, -7i8, 7u16, -7i16, 7u32, -7i32, 7i64], &[Value::Int(7), Value::Int(-7), Value::Int(7), Value::Int(-7), Value::Int(7), Value::Int(-7), Value::Int(7)]);
}

#[test]
fn parameters_come_as_a_slice_a_vec_an_array_or_by_name() {
    let (db, log, _) = database(1);
    let values = vec![Value::Int(1), Value::from("a")];
    db.execute("INSERT ? ?", &values).unwrap();
    db.execute("INSERT ? ?", values.as_slice()).unwrap();
    db.execute("INSERT ? ?", &[Value::Int(1), Value::from("a")]).unwrap();
    db.execute("INSERT ? ?", params![1, "a"]).unwrap();
    db.execute("INSERT :n :t", named_params! { t: "a", n: 1 }).unwrap();
    let mut connection = db.connection().unwrap();
    connection.execute("INSERT :n :t", &NamedParams::new().add("n", 1).add("t", "a")).unwrap();
    assert_eq!(connection.execute_many("INSERT ? ?", &[values.clone(), values.clone()]).unwrap(), 2);
    drop(connection);
    let log = log.lock().unwrap().clone();
    assert_eq!(log.len(), 8);
    assert!(log.iter().all(|entry| entry == "INSERT ? ? [1] [a]"), "{:?}", log);
}

/// How a `Scripted` connection behaves, and what it did; every connection of its pool shares it.
#[derive(Default)]
struct Session {
    log: Vec<String>,
    /// Whether a transaction is open, which a statement that starts with BEGIN, COMMIT or ROLLBACK changes, as a script
    /// that ends in "fails" does before its error.
    open: bool,
    /// Whether it can say so.
    is_silent: bool,
    refuses_rollback: bool,
    /// COMMIT fails and leaves the transaction open, as SQLite's does over a deferred foreign key.
    refuses_commit: bool,
    /// ROLLBACK succeeds and the transaction stays, as with MySQL's `completion_type=CHAIN`.
    keeps_open: bool,
}

struct Scripted {
    session: Arc<Mutex<Session>>,
}

impl Connection for Scripted {
    fn execute(&mut self, sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        self.execute_batch(sql).map(|_| 1)
    }

    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        self.execute(sql, params).map(|_| 1)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.execute(sql, params).map(|_| Vec::new())
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut session = self.session.lock().unwrap();
        session.log.push(sql.to_string());
        if sql.starts_with("BEGIN") {
            session.open = true;
        } else if sql == "ROLLBACK" && session.refuses_rollback {
            return Err(DbError::statement("no rollback"));
        } else if sql == "COMMIT" && session.refuses_commit {
            return Err(DbError::from_database(ErrorKind::ForeignKeyViolation, 787, None, "a deferred key is missing"));
        } else if sql == "COMMIT" || sql == "ROLLBACK" {
            session.open = session.keeps_open;
        }
        if sql.ends_with("deadlocks") {
            session.open = false;
            return Err(DbError::new(ErrorKind::Concurrency, "deadlock found"));
        }
        if sql.ends_with("times out") {
            return Err(DbError::connection("the answer didn't come in time"));
        }
        if sql.ends_with("fails") {
            return Err(DbError::statement("the script failed"));
        }
        Ok(())
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        let session = self.session.lock().unwrap();
        Ok(if session.is_silent { None } else { Some(session.open) })
    }
}

struct ScriptedOpener {
    session: Arc<Mutex<Session>>,
}

impl Connect for ScriptedOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        let mut session = self.session.lock().unwrap();
        session.log.push("OPEN".to_string());
        session.open = false;
        Ok(Box::new(Scripted { session: self.session.clone() }))
    }
}

/// A pool of one over a `Scripted` connection.
fn scripted(session: Session) -> (Database, Arc<Mutex<Session>>) {
    let session = Arc::new(Mutex::new(session));
    let config = PoolConfig { max_connections: 1, acquire_timeout: Duration::from_millis(100), validation_interval: Duration::from_secs(3600) };
    (Database::new(ScriptedOpener { session: session.clone() }, config), session)
}

fn log_of(session: &Arc<Mutex<Session>>) -> Vec<String> {
    session.lock().unwrap().log.clone()
}

#[test]
fn a_transaction_left_open_is_rolled_back_when_the_connection_returns() {
    let (db, session) = scripted(Session::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    assert!(db.execute_batch("BEGIN; INSERT a; fails").is_err());
    assert!(!session.lock().unwrap().open);
    // A connection with none open runs nothing more, and one that the caller ended is clean too.
    db.execute("INSERT b", params![]).unwrap();
    let mut connection = db.connection().unwrap();
    connection.execute("BEGIN", params![]).unwrap();
    connection.execute("COMMIT", params![]).unwrap();
    drop(connection);
    db.transaction(|tx| tx.execute("INSERT c", params![])).unwrap();
    let expected = vec!["OPEN", "BEGIN; INSERT a; fails", "ROLLBACK", "INSERT b", "BEGIN", "COMMIT", "BEGIN", "INSERT c", "COMMIT"];
    assert_eq!(log_of(&session), expected);
    // The observer is shown the rollback that the application didn't write.
    assert_eq!(seen.lock().unwrap()[1], "other_sql Transaction ROLLBACK - -");
}

#[test]
fn a_transaction_that_cannot_be_rolled_back_closes_the_connection() {
    for session in [Session { refuses_rollback: true, ..Session::default() }, Session { keeps_open: true, ..Session::default() }] {
        let (db, session) = scripted(session);
        db.execute("BEGIN", params![]).unwrap();
        assert_eq!(db.state(), PoolState { used: 0, idle: 0, max: 1, waiting: 0 });
        db.execute("INSERT a", params![]).unwrap();
        assert_eq!(log_of(&session), vec!["OPEN", "BEGIN", "ROLLBACK", "OPEN", "INSERT a"]);
    }
    // A driver that can't tell gets its connection back as it was.
    let (db, session) = scripted(Session { is_silent: true, ..Session::default() });
    db.execute("BEGIN", params![]).unwrap();
    assert_eq!(log_of(&session), vec!["OPEN", "BEGIN"]);
    assert_eq!(db.state().idle, 1);
}

#[test]
fn a_connection_that_broke_runs_nothing_more() {
    let (db, session) = scripted(Session::default());
    let mut next = None;
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        assert_eq!(tx.execute("UPDATE a times out", params![]).unwrap_err().kind(), ErrorKind::Connection);
        next = tx.execute("UPDATE b", params![]).err().map(|error| error.kind());
        // Neither does a savepoint, nor any other way to run a statement.
        assert!(tx.transaction(|inner| inner.query("SELECT", params![])).is_err());
        assert!(tx.execute_batch("UPDATE c").is_err());
        assert!(tx.insert("INSERT", params![], "id").is_err());
        Ok(())
    });
    assert_eq!(next, Some(ErrorKind::Connection));
    assert_eq!(outcome.unwrap_err().kind(), ErrorKind::Connection);
    // Neither UPDATE b nor COMMIT nor ROLLBACK reached the driver, and the next caller has a connection of its own.
    db.execute("INSERT d", params![]).unwrap();
    assert_eq!(log_of(&session), vec!["OPEN", "BEGIN", "UPDATE a times out", "OPEN", "INSERT d"]);

    // The same outside a transaction, for a caller that holds the connection.
    let mut connection = db.connection().unwrap();
    assert!(connection.execute("UPDATE e times out", params![]).is_err());
    assert_eq!(connection.execute("UPDATE f", params![]).unwrap_err().kind(), ErrorKind::Connection);
    assert!(connection.transaction(|tx| tx.execute("UPDATE g", params![])).is_err());
    drop(connection);
    assert_eq!(log_of(&session)[5..].to_vec(), vec!["UPDATE e times out"]);
    assert_eq!(db.state(), PoolState { used: 0, idle: 0, max: 1, waiting: 0 });
}

#[test]
fn a_commit_that_the_database_refused_leaves_the_connection_sound() {
    let (db, session) = scripted(Session { refuses_commit: true, ..Session::default() });
    let mut connection = db.connection().unwrap();
    let refused = connection.transaction(|tx| tx.execute("INSERT a", params![])).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::ForeignKeyViolation);
    // The transaction was rolled back, so whoever holds the connection goes on outside it.
    assert!(!session.lock().unwrap().open);
    connection.execute("INSERT b", params![]).unwrap();
    drop(connection);
    assert_eq!(log_of(&session), vec!["OPEN", "BEGIN", "INSERT a", "COMMIT", "ROLLBACK", "INSERT b"]);
    assert_eq!(db.state().idle, 1);
}

#[test]
fn a_transaction_that_the_database_ended_runs_nothing_more() {
    let (db, session) = scripted(Session::default());
    // The closure swallows the error that ended its transaction, and goes on.
    let mut next = None;
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("INSERT a", params![])?;
        assert!(tx.execute("UPDATE b deadlocks", params![]).is_err());
        next = tx.execute("INSERT c", params![]).err().map(|error| error.kind());
        assert!(tx.query("SELECT", params![]).is_err());
        Ok(())
    });
    // Both errors say that the transaction may be run again, as the one that ended it did.
    assert_eq!(next, Some(ErrorKind::Concurrency));
    let outcome = outcome.unwrap_err();
    assert_eq!(outcome.kind(), ErrorKind::Concurrency);
    assert!(outcome.message().contains("ended before"), "{}", outcome.message());
    // INSERT c never ran, and the connection is good for the next transaction.
    db.transaction(|tx| tx.execute("INSERT d", params![])).unwrap();
    assert_eq!(log_of(&session), vec!["OPEN", "BEGIN", "INSERT a", "UPDATE b deadlocks", "ROLLBACK", "BEGIN", "INSERT d", "COMMIT"]);
}

#[test]
fn a_transaction_that_ended_at_its_last_statement_is_not_committed() {
    let (db, session) = scripted(Session::default());
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        let _ = tx.execute("UPDATE deadlocks", params![]);
        Ok(())
    });
    assert_eq!(outcome.unwrap_err().kind(), ErrorKind::Concurrency);
    // A closure that returns the error itself gets that one.
    let outcome = db.transaction(|tx| tx.execute("UPDATE deadlocks", params![]));
    assert_eq!(outcome.unwrap_err().message(), "deadlock found");
    // A COMMIT of the application's own ends it too, and no other transaction was in its way.
    let outcome: Result<u64, DbError> = db.transaction(|tx| {
        tx.execute("COMMIT", params![])?;
        tx.execute("INSERT a", params![])
    });
    assert_eq!(outcome.unwrap_err().kind(), ErrorKind::Statement);
    let expected = vec!["OPEN", "BEGIN", "UPDATE deadlocks", "ROLLBACK", "BEGIN", "UPDATE deadlocks", "ROLLBACK", "BEGIN", "COMMIT", "ROLLBACK"];
    assert_eq!(log_of(&session), expected);
}

#[test]
fn a_savepoint_in_a_transaction_that_ended_runs_nothing_either() {
    let (db, session) = scripted(Session::default());
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        let inner: Result<u64, DbError> = tx.transaction(|inner| inner.execute("UPDATE deadlocks", params![]));
        assert_eq!(inner.unwrap_err().message(), "deadlock found");
        assert!(tx.execute("INSERT a", params![]).is_err());
        assert!(tx.transaction(|inner| inner.execute("INSERT b", params![])).is_err());
        Ok(())
    });
    assert_eq!(outcome.unwrap_err().kind(), ErrorKind::Concurrency);
    assert_eq!(log_of(&session), vec!["OPEN", "BEGIN", "SAVEPOINT keratine_1", "UPDATE deadlocks", "ROLLBACK"]);
}

/// A connection that is dead once it has rested, and notes how long each check of it and each reconnection may take.
struct Dying {
    limits: Arc<Mutex<Vec<Duration>>>,
    /// How long a check waits for the answer that never comes, when its limit is longer.
    patience: Duration,
}

impl Connection for Dying {
    fn execute(&mut self, _sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        Ok(1)
    }

    fn insert(&mut self, _sql: &str, _params: &[Value], _key: &str) -> Result<i64, DbError> {
        Ok(1)
    }

    fn query(&mut self, _sql: &str, _params: &[Value]) -> Result<Vec<Row>, DbError> {
        Ok(Vec::new())
    }

    fn execute_batch(&mut self, _sql: &str) -> Result<(), DbError> {
        Ok(())
    }

    fn is_alive(&mut self, limit: Duration) -> bool {
        self.limits.lock().unwrap().push(limit);
        std::thread::sleep(limit.min(self.patience));
        false
    }
}

struct DyingOpener {
    limits: Arc<Mutex<Vec<Duration>>>,
    patience: Duration,
}

impl Connect for DyingOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Dying { limits: self.limits.clone(), patience: self.patience }))
    }

    fn connect_within(&self, limit: Duration) -> Result<Box<dyn Connection>, DbError> {
        self.limits.lock().unwrap().push(limit);
        self.connect()
    }
}

fn dying(acquire_timeout: Duration, patience: Duration) -> (Database, Arc<Mutex<Vec<Duration>>>) {
    let limits = Arc::new(Mutex::new(Vec::new()));
    // In a box, as `Drivers::open` hands a connector over.
    let opener: Box<dyn Connect> = Box::new(DyingOpener { limits: limits.clone(), patience });
    (Database::new(opener, PoolConfig { max_connections: 1, acquire_timeout, validation_interval: Duration::ZERO }), limits)
}

#[test]
fn a_check_takes_a_second_at_most_and_a_new_connection_what_is_left() {
    let (db, limits) = dying(Duration::from_secs(30), Duration::ZERO);
    // The first connection is opened with the connector's own timeout, and the second after the first was found dead.
    db.execute("INSERT", params![]).unwrap();
    assert!(limits.lock().unwrap().is_empty());
    db.execute("INSERT", params![]).unwrap();
    let limits = limits.lock().unwrap().clone();
    assert_eq!(limits.len(), 2);
    assert_eq!(limits[0], Duration::from_secs(1));
    assert!(limits[1] > Duration::from_secs(20) && limits[1] <= Duration::from_secs(30), "{:?}", limits);
}

#[test]
fn a_check_never_takes_longer_than_the_caller_waits() {
    let (db, limits) = dying(Duration::from_millis(100), Duration::from_secs(60));
    db.execute("INSERT", params![]).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(db.execute("INSERT", params![]).unwrap_err().kind(), ErrorKind::PoolTimeout);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert!(limits.lock().unwrap().iter().all(|limit: &Duration| *limit <= Duration::from_millis(100)));
    // The dead connection's place is free, so the next caller opens one.
    assert_eq!(db.state(), PoolState { used: 0, idle: 0, max: 1, waiting: 0 });
    db.execute("INSERT", params![]).unwrap();
}

/// A lock that every connection of a `Locking` pool asks for, and what they did.
#[derive(Default)]
struct Locks {
    log: Vec<String>,
    /// How many times the lock is still busy.
    busy: usize,
    /// Whether the lock is a transaction, as SQLite's is.
    by_transaction: bool,
    /// Whether a transaction is open.
    open: bool,
    refuses_unlock: bool,
}

struct Locking {
    locks: Arc<Mutex<Locks>>,
}

impl Connection for Locking {
    fn execute(&mut self, sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        self.execute_batch(sql).map(|_| 1)
    }

    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        self.execute(sql, params).map(|_| 1)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.execute(sql, params).map(|_| Vec::new())
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        let mut locks = self.locks.lock().unwrap();
        locks.log.push(sql.to_string());
        match sql {
            "BEGIN" => locks.open = true,
            "COMMIT" | "ROLLBACK" => locks.open = false,
            "INSERT OR ROLLBACK" => {
                locks.open = false;
                return Err(DbError::statement("rolled back"));
            }
            "fails" => return Err(DbError::statement("it failed")),
            _ => {}
        }
        Ok(())
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(Some(self.locks.lock().unwrap().open))
    }

    fn lock(&mut self, name: &str, _limit: Duration) -> Result<Lock, DbError> {
        let mut locks = self.locks.lock().unwrap();
        if locks.busy > 0 {
            locks.busy -= 1;
            return Ok(Lock::Busy);
        }
        locks.log.push(format!("lock {}", name));
        if locks.by_transaction {
            locks.open = true;
            return Ok(Lock::HeldByTransaction);
        }
        Ok(Lock::Held)
    }

    fn unlock(&mut self, name: &str) -> Result<(), DbError> {
        let mut locks = self.locks.lock().unwrap();
        locks.log.push(format!("unlock {}", name));
        if locks.refuses_unlock { Err(DbError::statement("not held")) } else { Ok(()) }
    }
}

impl Connect for Arc<Mutex<Locks>> {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        self.lock().unwrap().log.push("OPEN".to_string());
        Ok(Box::new(Locking { locks: self.clone() }))
    }
}

/// A pool of one, whose connection has been opened, over `locks`.
fn locking(locks: Locks) -> (Database, Arc<Mutex<Locks>>) {
    let locks = Arc::new(Mutex::new(locks));
    let db = Database::new(locks.clone(), PoolConfig { max_connections: 1, acquire_timeout: Duration::from_millis(100), validation_interval: Duration::from_secs(3600) });
    (db, locks)
}

fn taken(locks: &Arc<Mutex<Locks>>) -> Vec<String> {
    std::mem::take(&mut locks.lock().unwrap().log)
}

/// Longer than any wait here; a `Duration` constant would need `const_eval`.
fn long() -> Duration {
    Duration::from_secs(10)
}

#[test]
fn a_lock_is_waited_for_and_let_go_whatever_the_work_returns() {
    let (db, locks) = locking(Locks { busy: 2, ..Locks::default() });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    let value: Result<i64, DbError> = db.connection().unwrap().with_lock("nightly", long(), |connection| {
        connection.transaction(|tx| tx.execute("INSERT a", params![]))?;
        Ok(5)
    });
    assert_eq!(value.unwrap(), 5);
    assert_eq!(taken(&locks), vec!["OPEN", "lock nightly", "BEGIN", "INSERT a", "COMMIT", "unlock nightly"]);
    // The wait is one event.
    let seen = seen.lock().unwrap().clone();
    assert_eq!((seen[0].as_str(), seen[4].as_str(), seen.len()), ("other_sql Transaction LOCK nightly - -", "other_sql Transaction UNLOCK nightly - -", 5));

    let failed: Result<u64, DbError> = db.connection().unwrap().with_lock("nightly", long(), |connection| connection.execute("fails", params![]));
    assert_eq!(failed.unwrap_err().message(), "it failed");
    assert_eq!(taken(&locks), vec!["lock nightly", "fails", "unlock nightly"]);
    assert_eq!(db.state().idle, 1);
}

#[test]
fn a_lock_that_stays_busy_is_an_error_that_names_it() {
    let (db, locks) = locking(Locks { busy: usize::MAX, ..Locks::default() });
    let started = std::time::Instant::now();
    let mut has_run = false;
    let refused: Result<(), DbError> = db.connection().unwrap().with_lock("nightly", Duration::from_millis(250), |_| {
        has_run = true;
        Ok(())
    });
    let refused = refused.unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Concurrency);
    assert_eq!(refused.message(), "the lock nightly didn't come free within 250 ms: another connection holds it");
    assert!(!has_run && started.elapsed() >= Duration::from_millis(250));
    // With no time to wait, it asks once.
    locks.lock().unwrap().busy = 1;
    assert!(db.connection().unwrap().with_lock("nightly", Duration::ZERO, |_| Ok::<(), DbError>(())).is_err());
    assert_eq!(locks.lock().unwrap().busy, 0);
    // The connection was sound all the time.
    db.connection().unwrap().with_lock("nightly", Duration::MAX, |_| Ok::<(), DbError>(())).unwrap();
    assert_eq!(taken(&locks), vec!["OPEN", "lock nightly", "unlock nightly"]);
}

#[test]
fn a_lock_that_is_a_transaction_is_committed_and_transactions_in_it_are_savepoints() {
    let (db, locks) = locking(Locks { by_transaction: true, ..Locks::default() });
    let failed: Result<(), DbError> = db.connection().unwrap().with_lock("nightly", long(), |connection| {
        connection.transaction(|tx| tx.execute("INSERT a", params![]))?;
        connection.transaction(|tx| tx.execute("fails", params![]).map(|_| ()))
    });
    assert_eq!(failed.unwrap_err().message(), "it failed");
    let undone = "ROLLBACK TO SAVEPOINT keratine_1; RELEASE SAVEPOINT keratine_1";
    let expected = vec!["OPEN", "lock nightly", "SAVEPOINT keratine_1", "INSERT a", "RELEASE SAVEPOINT keratine_1", "SAVEPOINT keratine_1", "fails", undone, "COMMIT"];
    assert_eq!(taken(&locks), expected);

    // Once the database has ended it, the lock is gone and what ran is undone, so nothing more runs, and that is an error.
    let lost: Result<(), DbError> = db.connection().unwrap().with_lock("nightly", long(), |connection| {
        assert!(connection.execute("INSERT OR ROLLBACK", params![]).is_err());
        assert!(connection.execute("INSERT b", params![]).is_err());
        Ok(())
    });
    assert!(lost.unwrap_err().message().contains("ended before"));
    assert_eq!(taken(&locks), vec!["lock nightly", "INSERT OR ROLLBACK", "ROLLBACK"]);
    db.execute("INSERT c", params![]).unwrap();
    assert_eq!(taken(&locks), vec!["INSERT c"]);
}

#[test]
fn a_connection_that_may_hold_a_lock_still_is_closed() {
    let (db, locks) = locking(Locks { refuses_unlock: true, ..Locks::default() });
    assert_eq!(db.connection().unwrap().with_lock("nightly", long(), |_| Ok::<(), DbError>(())).unwrap_err().message(), "not held");
    assert_eq!(db.state(), PoolState { used: 0, idle: 0, max: 1, waiting: 0 });
    assert_eq!(taken(&locks), vec!["OPEN", "lock nightly", "unlock nightly"]);
}

#[test]
fn a_lock_is_refused_inside_a_transaction_or_another_lock_and_by_a_driver_without_them() {
    let (db, locks) = locking(Locks::default());
    let refused = db.transaction(|tx| tx.with_lock("nightly", long(), |_| Ok::<(), DbError>(())));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
    let refused = db.connection().unwrap().with_lock("nightly", long(), |connection| connection.with_lock("other", long(), |_| Ok::<(), DbError>(())));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(taken(&locks), vec!["OPEN", "BEGIN", "ROLLBACK", "lock nightly", "unlock nightly"]);

    // `Recording` was written before there were locks.
    let (db, log, _) = database(1);
    let mut has_run = false;
    let refused: Result<(), DbError> = db.connection().unwrap().with_lock("nightly", long(), |_| {
        has_run = true;
        Ok(())
    });
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
    assert!(!has_run && log.lock().unwrap().is_empty());
}
