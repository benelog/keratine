use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::*;

/// A connection that records each statement in a log that the test keeps.
struct Recording {
    log: Arc<Mutex<Vec<String>>>,
}

impl Connection for Recording {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Executed, DbError> {
        if sql.contains("duplicate") {
            return Err(DbError::from_database(ErrorKind::UniqueViolation, 2067, None, "UNIQUE constraint failed"));
        }
        let mut entry = sql.to_string();
        for param in params {
            entry.push_str(&format!(" [{}]", param));
        }
        self.log.lock().unwrap().push(entry);
        Ok(Executed { rows_affected: 1, last_insert_id: Some(7) })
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
        self.log.lock().unwrap().push(sql.to_string());
        Ok(())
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
    let config = PoolConfig { max_connections: max, acquire_timeout: Duration::from_millis(100) };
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
    let id = db
        .transaction(|tx| {
            let done = tx.execute("INSERT a", params![])?;
            Ok::<i64, DbError>(done.last_insert_id.unwrap())
        })
        .unwrap();
    assert_eq!(id, 7);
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
        "other_sql Batch BEGIN - -",
        "other_sql Execute INSERT a 1 -",
        "other_sql Execute INSERT duplicate - UniqueViolation",
        "other_sql Batch ROLLBACK - -",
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
    let db = Database::new(opener, PoolConfig { max_connections: 2, acquire_timeout: Duration::from_secs(10) });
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

#[test]
fn insert_takes_the_generated_key_from_execute() {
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
    assert_eq!(unknown.kind(), ErrorKind::Connection);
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
    assert!(!format!("{:?}", url).contains("p@ss"));

    let bare = DbUrl::parse("mysql://localhost").unwrap();
    assert_eq!((bare.user.as_str(), bare.port, bare.database), ("", None, None));
    let ipv6 = DbUrl::parse("postgres://u@[::1]:6543/").unwrap();
    assert_eq!((ipv6.host.as_str(), ipv6.port, ipv6.database), ("::1", Some(6543), None));
    assert_eq!(DbUrl::parse("postgres://[fe80::1]").unwrap().host, "fe80::1");
    // An @ in the password that wasn't escaped still splits at the last one.
    assert_eq!(DbUrl::parse("mysql://u:a@b@h/d").unwrap().password, "a@b");

    for bad in ["postgres:/h", "//h/db", "postgres://u@:5432/db", "postgres://h:99999/db", "postgres://[::1/db", "postgres://h/%zz"] {
        assert_eq!(DbUrl::parse(bad).err().map(|e| e.kind()), Some(ErrorKind::Connection), "{}", bad);
    }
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
    let stopped = db.query_each_with("SELECT", params![], Fetch::Cursor(1), |_| Err(DbError::conversion("stop"))).unwrap_err();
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
    assert_eq!(error.kind(), ErrorKind::Statement);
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
    let named = db.named();
    named.execute("INSERT :title :done", named_params! { done: true, title: "tea" }).unwrap();
    let rows = named.query("SELECT :id", named_params! { id: 1 }).unwrap();
    assert_eq!(rows.len(), 2);
    let first = named.query_one("SELECT :id", named_params! { id: 1 }).unwrap().unwrap();
    assert_eq!(first.get::<i64>("id").unwrap(), 1);
    let titles = named.query_map("SELECT :id", named_params! { id: 1 }, |row: &Row| row.get::<String>("title")).unwrap();
    assert_eq!(titles, vec!["first".to_string(), "second".to_string()]);
    // A transaction of `Database` takes both forms.
    db.transaction(|tx| {
        tx.execute("DELETE ?", params![9])?;
        tx.named().execute("INSERT :ids", named_params! { ids: list(vec![4, 5]) })?;
        tx.named().query_one("SELECT :id", named_params! { id: 1 })?;
        Ok::<(), DbError>(())
    })
    .unwrap();
    assert!(named.execute("INSERT :missing", named_params!()).is_err());
    assert_eq!(named.database().target(), &DbTarget::new("other_sql"));

    let log = log.lock().unwrap().clone();
    assert_eq!(log[0], "INSERT ? ? [tea] [1]");
    assert_eq!(log[1], "SELECT ?");
    assert_eq!(log[5..8].to_vec(), vec!["DELETE ? [9]", "INSERT ?, ? [4] [5]", "SELECT ?"]);
    // The observer sees the SQL as the application wrote it, and nothing for the statement that never ran.
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Execute INSERT :title :done 1 -");
    assert_eq!(seen[1], "other_sql Query SELECT :id 2 -");
    assert_eq!(seen[6], "other_sql Execute INSERT :ids 1 -");
    assert_eq!(seen.len(), 9);
}

#[test]
fn insert_query_each_and_execute_many_take_names_too() {
    let (db, log, _) = database(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    assert_eq!(db.named().insert("INSERT :title", named_params! { title: "tea" }, "id").unwrap(), 7);
    let mut ids = Vec::new();
    let count = db.named().query_each("SELECT :id", named_params! { id: 1 }, |row: &Row| {
        ids.push(row.get::<i64>("id")?);
        Ok(())
    });
    assert_eq!(count.unwrap(), 2);
    assert_eq!(ids, vec![1, 2]);
    let batch = vec![named_params! { t: "a", n: 1 }.clone(), named_params! { n: 2, t: "b" }.clone()];
    assert_eq!(db.named().execute_many("INSERT :t :n", &batch).unwrap(), 2);
    assert_eq!(db.named().execute_many("INSERT :t", &[]).unwrap(), 0);
    let uneven = vec![named_params! { ids: list(vec![1]) }.clone(), named_params! { ids: list(vec![1, 2]) }.clone()];
    assert!(db.named().execute_many("DELETE :ids", &uneven).is_err());
    let id = db.named().transaction(|tx| tx.insert("INSERT :title", named_params! { title: "x" }, "id")).unwrap();
    assert_eq!(id, 7);

    let log = log.lock().unwrap().clone();
    assert_eq!(log, vec!["INSERT ? [tea]", "SELECT ?", "INSERT ? ? [a] [1]", "INSERT ? ? [b] [2]", "BEGIN", "INSERT ? [x]", "COMMIT"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], "other_sql Execute INSERT :title 1 -");
    assert_eq!(seen[1], "other_sql Query SELECT :id 2 -");
    assert_eq!(seen[2], "other_sql Execute INSERT :t :n 2 -");
    assert_eq!(seen.len(), 6);
}
