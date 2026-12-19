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
