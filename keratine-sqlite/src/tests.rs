use keratine_db::{params, Connection, DbError, ErrorKind, Value};

use crate::SqliteOptions;

fn schema() -> &'static str {
    "CREATE TABLE deck (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
     CREATE TABLE card (id INTEGER PRIMARY KEY, deck_id INTEGER NOT NULL REFERENCES deck(id),
                        front TEXT NOT NULL, weight REAL, picture BLOB);"
}

#[test]
fn round_trips_every_kind_of_value() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    let deck_id = db.insert("INSERT INTO deck (name) VALUES (?)", params!["Korean"], "id").unwrap();
    assert_eq!(deck_id, 1);
    assert_eq!(db.execute("UPDATE deck SET name = ? WHERE id = ?", params!["Korean", deck_id]).unwrap(), 1);
    assert_eq!(db.execute("DELETE FROM deck WHERE id = ?", params![99]).unwrap(), 0);
    assert_eq!(db.insert("DELETE FROM deck", params![], "id").unwrap_err().kind(), ErrorKind::Usage);
    assert!(db.insert("INSERT INTO deck (name) SELECT name FROM deck WHERE id = ?", params![99], "id").is_err());
    db.execute(
        "INSERT INTO card (deck_id, front, weight, picture) VALUES (?, ?, ?, ?)",
        params![deck_id, "안녕", 1.5, vec![0u8, 1, 2]],
    )
    .unwrap();
    db.execute("INSERT INTO card (deck_id, front, weight, picture) VALUES (?, ?, ?, ?)", params![deck_id, "", Value::Null, Vec::<u8>::new()])
        .unwrap();

    let rows = db.query("SELECT id, front, weight, picture FROM card ORDER BY id", params![]).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<String>("front").unwrap(), "안녕");
    assert_eq!(rows[0].get::<f64>("weight").unwrap(), 1.5);
    assert_eq!(rows[0].get::<Vec<u8>>("picture").unwrap(), vec![0, 1, 2]);
    assert_eq!(rows[1].get::<String>("front").unwrap(), "");
    assert_eq!(rows[1].get::<Option<f64>>("weight").unwrap(), None);
    assert_eq!(rows[1].get::<Vec<u8>>("picture").unwrap(), Vec::<u8>::new());
}

#[test]
fn reports_constraint_violations() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["a"]).unwrap();
    let duplicate = db.execute("INSERT INTO deck (name) VALUES (?)", params!["a"]).unwrap_err();
    assert_eq!(duplicate.kind(), ErrorKind::UniqueViolation);
    assert_eq!(duplicate.code(), Some(2067));
    let orphan = db.execute("INSERT INTO card (deck_id, front) VALUES (?, ?)", params![99, "x"]).unwrap_err();
    assert_eq!(orphan.kind(), ErrorKind::ForeignKeyViolation);
}

#[test]
fn refuses_mismatched_parameters_and_scripts() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    assert!(db.execute("INSERT INTO deck (name) VALUES (?)", params![]).is_err());
    assert!(db.execute("INSERT INTO deck (name) VALUES ('a'); DELETE FROM deck", params![]).is_err());
    assert!(db.query("SELEC 1", params![]).is_err());
    assert!(db.execute("INSERT INTO deck (name) VALUES ('a');  ", params![]).is_ok());
}

#[test]
fn a_pool_over_a_file_shares_its_data() {
    let path = std::env::temp_dir().join(format!("keratine-sqlite-{}.db", std::process::id()));
    let path_text = path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    let db = SqliteOptions::file(&path_text).pool(4);
    db.execute_batch(schema()).unwrap();
    let id = db.transaction(|tx| tx.insert("INSERT INTO deck (name) VALUES (?)", params!["shared"], "id")).unwrap();
    let mut first = db.connection().unwrap();
    let mut second = db.connection().unwrap();
    assert_eq!(first.query_one("SELECT name FROM deck WHERE id = ?", params![id]).unwrap().unwrap().get::<String>("name").unwrap(), "shared");
    assert_eq!(second.query("SELECT count(*) AS n FROM deck", params![]).unwrap()[0].get::<i64>("n").unwrap(), 1);
    drop(first);
    drop(second);
    drop(db);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path_text, suffix));
    }
}

#[test]
fn urls_name_a_file_or_memory() {
    use keratine_db::{Connect, DbTarget, Drivers, PoolConfig};

    let target = |url: &str| SqliteOptions::from_url(url).unwrap().target().namespace.unwrap();
    assert_eq!(target("sqlite:todo.db"), "todo.db");
    assert_eq!(target("sqlite://todo.db"), "todo.db");
    assert_eq!(target("sqlite:///var/db/to%20do.db"), "/var/db/to do.db");
    assert_eq!(target("SQLite::memory:"), ":memory:");
    assert_eq!(SqliteOptions::from_url("sqlite:").unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(SqliteOptions::from_url("todo.db").unwrap_err().kind(), ErrorKind::Usage);

    // Through the driver, an in-memory database gets one connection, whatever the pool asks for.
    let db = Drivers::new().with(crate::SqliteDriver).open("sqlite::memory:", PoolConfig::default()).unwrap();
    assert_eq!(db.target(), &DbTarget { namespace: Some(":memory:".to_string()), ..DbTarget::new("sqlite") });
    assert_eq!(db.state().max, 1);
    db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT)").unwrap();
    assert_eq!(db.insert("INSERT INTO t (name) VALUES (?)", params!["a"], "id").unwrap(), 1);
    assert_eq!(db.insert("INSERT INTO t (name) VALUES (?)", params!["b"], "id").unwrap(), 2);
}

#[test]
fn rows_are_handed_over_one_at_a_time() {
    use keratine_db::Fetch;

    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE n (v INTEGER)").unwrap();
    let batch: Vec<Vec<Value>> = (1..=100i64).map(|v| vec![Value::Int(v)]).collect();
    assert_eq!(db.execute_many("INSERT INTO n (v) VALUES (?)", &batch).unwrap(), 100);
    let mut sum = 0i64;
    let count = db
        .query_each("SELECT v FROM n WHERE v > ?", params![50], Fetch::Configured, &mut |row| {
            sum += row.get::<i64>("v")?;
            Ok(())
        })
        .unwrap();
    assert_eq!((count, sum), (50, (51..=100).sum::<i64>()));
    let stopped = db.query_each("SELECT v FROM n", params![], Fetch::Stream, &mut |_| Err(DbError::statement("stop"))).unwrap_err();
    assert_eq!(stopped.message(), "stop");
    assert_eq!(db.query("SELECT count(*) AS c FROM n", params![]).unwrap()[0].get::<i64>("c").unwrap(), 100);
}

fn names(db: &keratine_db::Database) -> Vec<String> {
    db.query_map("SELECT name FROM deck ORDER BY id", params![], |row| row.get::<String>("name")).unwrap()
}

#[test]
fn a_nested_transaction_rolls_back_to_its_savepoint() {
    let db = SqliteOptions::memory().pool(1);
    db.execute_batch(schema()).unwrap();
    db.transaction(|tx| {
        tx.execute("INSERT INTO deck (name) VALUES (?)", params!["kept"])?;
        // The duplicate fails the inner transaction, which takes "undone" with it and leaves "kept".
        let inner: Result<(), DbError> = tx.transaction(|inner| {
            inner.execute("INSERT INTO deck (name) VALUES (?)", params!["undone"])?;
            inner.execute("INSERT INTO deck (name) VALUES (?)", params!["kept"])?;
            Ok(())
        });
        assert!(inner.unwrap_err().is_unique_violation());
        tx.transaction(|inner| inner.execute("INSERT INTO deck (name) VALUES (?)", params!["also kept"]))?;
        // Two levels down, and marked to roll back without an error.
        tx.transaction(|first| {
            first.execute("INSERT INTO deck (name) VALUES (?)", params!["first"])?;
            first.transaction(|second| {
                second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"])?;
                second.set_rollback_only();
                Ok::<(), DbError>(())
            })
        })?;
        Ok::<(), DbError>(())
    })
    .unwrap();
    assert_eq!(names(&db), vec!["kept".to_string(), "also kept".to_string(), "first".to_string()]);

    // An outer failure undoes what an inner transaction had released.
    let failed: Result<(), DbError> = db.transaction(|tx| {
        tx.transaction(|inner| inner.execute("INSERT INTO deck (name) VALUES (?)", params!["gone"]))?;
        Err(DbError::statement("give up"))
    });
    assert!(failed.is_err());
    assert_eq!(names(&db).len(), 3);
}

#[test]
fn a_read_only_transaction_refuses_changes_and_ends() {
    use keratine_db::{Isolation, TransactionOptions};

    let db = SqliteOptions::memory().pool(1);
    db.execute_batch(schema()).unwrap();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["a"]).unwrap();
    let options = TransactionOptions::new().isolation(Isolation::Serializable).read_only();
    let refused: Result<u64, DbError> = db.transaction_with(options, |tx| {
        assert_eq!(tx.query("SELECT name FROM deck", params![])?.len(), 1);
        tx.execute("INSERT INTO deck (name) VALUES (?)", params!["b"])
    });
    // SQLITE_READONLY
    assert_eq!(refused.unwrap_err().code().map(|code| code & 0xff), Some(8));
    let read: usize = db.transaction_with(options, |tx| Ok::<usize, DbError>(tx.query("SELECT name FROM deck", params![])?.len())).unwrap();
    assert_eq!(read, 1);
    // The same connection writes again once the transaction is over, after a rollback and after a commit.
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["c"]).unwrap();
    db.transaction_with(TransactionOptions::new().isolation(Isolation::ReadCommitted), |tx| tx.execute("INSERT INTO deck (name) VALUES (?)", params!["d"])).unwrap();
    assert_eq!(names(&db), vec!["a".to_string(), "c".to_string(), "d".to_string()]);
}

#[test]
fn a_busy_database_is_a_concurrency_failure() {
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!("keratine-sqlite-busy-{}.db", std::process::id()));
    let path_text = path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    let options = SqliteOptions::file(&path_text).busy_timeout(Duration::ZERO);
    let mut first = options.open().unwrap();
    let mut second = options.open().unwrap();
    first.execute_batch(schema()).unwrap();
    // The first connection holds the write lock, and the second doesn't wait for it.
    first.execute_batch("BEGIN IMMEDIATE").unwrap();
    first.execute("INSERT INTO deck (name) VALUES (?)", params!["first"]).unwrap();
    let busy = second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"]).unwrap_err();
    assert!(busy.is_concurrency_failure(), "{}", busy);
    // SQLITE_BUSY
    assert_eq!(busy.code().map(|code| code & 0xff), Some(5));
    // Once the first is done, the same statement passes.
    first.execute_batch("COMMIT").unwrap();
    assert_eq!(second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"]).unwrap(), 1);

    // A transaction that read before another wrote can't write after it: SQLITE_BUSY_SNAPSHOT, which no waiting cures.
    second.execute_batch("BEGIN").unwrap();
    assert_eq!(second.query("SELECT name FROM deck", params![]).unwrap().len(), 2);
    first.execute("INSERT INTO deck (name) VALUES (?)", params!["third"]).unwrap();
    let stale = second.execute("INSERT INTO deck (name) VALUES (?)", params!["fourth"]).unwrap_err();
    assert!(stale.is_concurrency_failure(), "{}", stale);
    assert_eq!(stale.code(), Some(517));
    second.execute_batch("ROLLBACK").unwrap();
    drop(first);
    drop(second);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path_text, suffix));
    }
}

#[test]
fn a_statement_run_again_is_not_prepared_again() {
    use keratine_db::{Fetch, TransactionOptions};

    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    let start = db.statements_prepared();
    // Four statements, each run twice with other parameters: each is prepared once.
    for name in ["a", "b"] {
        db.insert("INSERT INTO deck (name) VALUES (?)", params![name], "id").unwrap();
        db.execute("UPDATE deck SET name = ? WHERE name = ?", params![name, name]).unwrap();
        assert_eq!(db.query("SELECT name FROM deck WHERE name = ?", params![name]).unwrap()[0].get::<String>("name").unwrap(), name);
        db.query_each("SELECT name FROM deck ORDER BY id", params![], Fetch::Configured, &mut |_| Ok(())).unwrap();
    }
    assert_eq!(db.statements_prepared() - start, 4);
    assert_eq!(db.cached_statements(), 4);
    // A transaction's BEGIN and COMMIT are kept too.
    for _ in 0..2 {
        db.begin(&TransactionOptions::new()).unwrap();
        db.execute("DELETE FROM deck WHERE name = ?", params!["none"]).unwrap();
        db.commit().unwrap();
    }
    assert_eq!(db.statements_prepared() - start, 7);
    // A script is prepared for each run.
    db.execute_batch("SELECT 1; SELECT 2").unwrap();
    db.execute_batch("SELECT 1; SELECT 2").unwrap();
    assert_eq!(db.statements_prepared() - start, 11);
    assert_eq!(db.cached_statements(), 7);
}

#[test]
fn without_a_cache_each_run_prepares() {
    let mut db = SqliteOptions::memory().statement_cache(0).open().unwrap();
    db.execute_batch(schema()).unwrap();
    let start = db.statements_prepared();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["a"]).unwrap();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["b"]).unwrap();
    assert_eq!(db.statements_prepared() - start, 2);
    assert_eq!(db.cached_statements(), 0);
}

#[test]
fn evicts_the_statement_used_longest_ago() {
    let mut db = SqliteOptions::memory().statement_cache(2).open().unwrap();
    let start = db.statements_prepared();
    for sql in ["SELECT 1", "SELECT 2", "SELECT 1", "SELECT 3", "SELECT 1", "SELECT 2"] {
        db.query(sql, params![]).unwrap();
    }
    // SELECT 3 pushed out SELECT 2, the one used longest ago, which was prepared again; SELECT 1 stayed.
    assert_eq!(db.statements_prepared() - start, 4);
    assert_eq!(db.cached_statements(), 2);
}

#[test]
fn a_statement_that_fails_is_not_kept() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    let insert = "INSERT INTO deck (name) VALUES (?)";
    db.execute(insert, params!["a"]).unwrap();
    assert_eq!(db.cached_statements(), 1);
    let start = db.statements_prepared();
    assert!(db.execute(insert, params!["a"]).unwrap_err().is_unique_violation());
    assert_eq!(db.cached_statements(), 0);
    assert_eq!(db.execute(insert, params!["b"]).unwrap(), 1);
    assert_eq!(db.statements_prepared() - start, 1);
    // Parameters that don't fit, and SQL that doesn't parse, keep nothing either.
    assert!(db.execute(insert, params![]).is_err());
    assert!(db.query("SELEC 1", params![]).is_err());
    assert_eq!(db.cached_statements(), 0);
}

#[test]
fn a_kept_statement_follows_the_schema() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE t (a INTEGER)").unwrap();
    db.execute("INSERT INTO t (a) VALUES (?)", params![1]).unwrap();
    let all = "SELECT * FROM t";
    assert_eq!(db.query(all, params![]).unwrap()[0].columns().len(), 1);
    let start = db.statements_prepared();
    // SQLite prepares a kept statement again by itself when the schema changed under it (SQLITE_SCHEMA).
    db.execute_batch("ALTER TABLE t ADD COLUMN b TEXT DEFAULT 'x'").unwrap();
    let rows = db.query(all, params![]).unwrap();
    assert_eq!(rows[0].get::<String>("b").unwrap(), "x");
    assert_eq!(db.statements_prepared() - start, 1);
    // A table that is gone fails the kept statement, which is then finalized, and the table made again is read anew.
    db.execute_batch("DROP TABLE t").unwrap();
    assert!(db.query(all, params![]).is_err());
    assert_eq!(db.cached_statements(), 1);
    db.execute_batch("CREATE TABLE t (c INTEGER)").unwrap();
    assert_eq!(db.query(all, params![]).unwrap().len(), 0);
}

#[test]
fn a_kept_statement_holds_no_lock() {
    use keratine_db::Fetch;
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!("keratine-sqlite-kept-{}.db", std::process::id()));
    let path_text = path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    // With a rollback journal, a reader's lock stops a writer from committing, so a statement left halfway would.
    let options = SqliteOptions::file(&path_text).setup("PRAGMA journal_mode = DELETE").busy_timeout(Duration::ZERO);
    let mut reader = options.open().unwrap();
    let mut writer = options.open().unwrap();
    reader.execute_batch(schema()).unwrap();
    for name in ["a", "b", "c"] {
        reader.execute("INSERT INTO deck (name) VALUES (?)", params![name]).unwrap();
    }
    // The callback stops after the first of three rows, and the statement is kept.
    let stopped = reader.query_each("SELECT name FROM deck", params![], Fetch::Configured, &mut |_| Err(DbError::statement("stop"))).unwrap_err();
    assert_eq!(stopped.message(), "stop");
    assert_eq!(reader.cached_statements(), 2);
    assert_eq!(writer.execute("INSERT INTO deck (name) VALUES (?)", params!["d"]).unwrap(), 1);
    // A kept statement binds each run's own parameters: a large blob, then NULL.
    reader.execute("INSERT INTO card (deck_id, front, picture) VALUES (?, ?, ?)", params![1, "x", vec![7u8; 100_000]]).unwrap();
    reader.execute("INSERT INTO card (deck_id, front, picture) VALUES (?, ?, ?)", params![1, "y", Value::Null]).unwrap();
    let pictures = reader.query("SELECT picture FROM card ORDER BY id", params![]).unwrap();
    assert_eq!(pictures[0].get::<Vec<u8>>("picture").unwrap().len(), 100_000);
    assert_eq!(pictures[1].get::<Option<Vec<u8>>>("picture").unwrap(), None);
    drop(reader);
    drop(writer);
    let _ = std::fs::remove_file(&path);
}

/// A file in the temporary directory, removed with its WAL files when dropped.
struct TempDb {
    path: String,
}

impl TempDb {
    fn new(name: &str) -> TempDb {
        let path = std::env::temp_dir().join(format!("keratine-sqlite-{}-{}.db", name, std::process::id())).to_string_lossy().to_string();
        let db = TempDb { path };
        db.remove();
        db
    }

    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", self.path, suffix));
        }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.remove();
    }
}

#[test]
fn many_writers_take_turns_and_every_write_succeeds() {
    use keratine_db::TransactionOptions;

    const THREADS: usize = 16;
    const ROUNDS: i64 = 40;
    let file = TempDb::new("turns");
    let options = SqliteOptions::file(&file.path);
    let mut connections = Vec::new();
    for _ in 0..THREADS {
        connections.push(options.open().unwrap());
    }
    connections[0].execute_batch("CREATE TABLE counter (n INTEGER NOT NULL); INSERT INTO counter VALUES (0); CREATE TABLE note (by INTEGER NOT NULL)").unwrap();
    let mut threads = Vec::new();
    for (i, mut connection) in connections.into_iter().enumerate() {
        // SQLite's own busy handler gives up at once, so a write that met another's lock would fail: only the turn
        // makes the writers wait for each other.
        crate::ffi::ksq_busy_timeout(connection.handle, 0);
        threads.push(std::thread::spawn(move || -> Result<(), DbError> {
            for _ in 0..ROUNDS {
                // A write on its own, and a transaction that reads and then writes what it read.
                connection.execute("INSERT INTO note (by) VALUES (?)", params![i as i64])?;
                connection.begin(&TransactionOptions::new())?;
                let n = connection.query("SELECT n FROM counter", params![])?[0].get::<i64>("n")?;
                connection.execute("UPDATE counter SET n = ?", params![n + 1])?;
                connection.commit()?;
                assert!(!connection.holds_turn);
            }
            Ok(())
        }));
    }
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let mut check = options.open().unwrap();
    let total = THREADS as i64 * ROUNDS;
    assert_eq!(check.query("SELECT n FROM counter", params![]).unwrap()[0].get::<i64>("n").unwrap(), total);
    assert_eq!(check.query("SELECT count(*) AS c FROM note", params![]).unwrap()[0].get::<i64>("c").unwrap(), total);
}

#[test]
fn a_pool_of_writers_loses_no_write() {
    use keratine_db::PoolConfig;

    const THREADS: usize = 24;
    const ROUNDS: i64 = 25;
    let file = TempDb::new("pool-turns");
    let db = keratine_db::Database::new(SqliteOptions::file(&file.path), PoolConfig { max_connections: 8, ..PoolConfig::default() });
    db.execute_batch("CREATE TABLE todo (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL)").unwrap();
    let mut threads = Vec::new();
    for _ in 0..THREADS {
        let db = db.clone();
        threads.push(std::thread::spawn(move || -> Result<(), DbError> {
            for round in 0..ROUNDS {
                // As `example-todo` adds a todo: an insert and a read of the new row, in one transaction.
                let title = db.transaction(|tx| {
                    let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![format!("t{}", round)], "id")?;
                    tx.query_one("SELECT title FROM todo WHERE id = ?", params![id])?.ok_or(DbError::statement("gone"))?.get::<String>("title")
                })?;
                assert_eq!(title, format!("t{}", round));
            }
            Ok(())
        }));
    }
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let count = db.query("SELECT count(*) AS c FROM todo", params![]).unwrap()[0].get::<i64>("c").unwrap();
    assert_eq!(count, THREADS as i64 * ROUNDS);
}

#[test]
fn a_writer_waits_for_the_turn_no_longer_than_its_busy_timeout() {
    use keratine_db::TransactionOptions;
    use std::time::{Duration, Instant};

    let file = TempDb::new("turn-timeout");
    let options = SqliteOptions::file(&file.path).busy_timeout(Duration::from_millis(200));
    let mut first = options.open().unwrap();
    let mut second = options.open().unwrap();
    first.execute_batch(schema()).unwrap();
    assert!(!first.holds_turn);

    // A transaction that may write holds the turn from BEGIN IMMEDIATE to its end.
    first.begin(&TransactionOptions::new()).unwrap();
    assert!(first.holds_turn);
    first.execute("INSERT INTO deck (name) VALUES (?)", params!["first"]).unwrap();
    let started = Instant::now();
    let busy = second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"]).unwrap_err();
    let waited = started.elapsed();
    assert!(busy.is_concurrency_failure(), "{}", busy);
    assert_eq!(busy.code(), Some(5));
    assert!(waited >= Duration::from_millis(150), "{:?}", waited);
    assert!(!second.holds_turn);

    // Readers don't wait for the writer in WAL mode, in a read-only transaction or outside one, and see what was
    // committed before it.
    assert_eq!(second.query("SELECT count(*) AS c FROM deck", params![]).unwrap()[0].get::<i64>("c").unwrap(), 0);
    second.begin(&TransactionOptions::new().read_only()).unwrap();
    assert!(!second.holds_turn);
    assert_eq!(second.query("SELECT count(*) AS c FROM deck", params![]).unwrap()[0].get::<i64>("c").unwrap(), 0);
    second.commit().unwrap();

    // Connections from options made apart don't share the turn, and meet SQLite's lock instead.
    let mut apart = SqliteOptions::file(&file.path).busy_timeout(Duration::ZERO).open().unwrap();
    let locked = apart.execute("INSERT INTO deck (name) VALUES (?)", params!["apart"]).unwrap_err();
    assert!(locked.is_concurrency_failure(), "{}", locked);
    assert_eq!(locked.code(), Some(5));

    first.commit().unwrap();
    assert!(!first.holds_turn);
    assert_eq!(second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"]).unwrap(), 1);

    // A write that fails gives the turn back.
    assert!(second.execute("INSERT INTO deck (name) VALUES (?)", params!["second"]).unwrap_err().is_unique_violation());
    assert!(!second.holds_turn);
    assert_eq!(first.execute("INSERT INTO deck (name) VALUES (?)", params!["third"]).unwrap(), 1);

    // A connection dropped in a transaction gives the turn back, and SQLite rolls the transaction back.
    first.begin(&TransactionOptions::new()).unwrap();
    first.execute("INSERT INTO deck (name) VALUES (?)", params!["dropped"]).unwrap();
    drop(first);
    assert_eq!(second.execute("INSERT INTO deck (name) VALUES (?)", params!["fourth"]).unwrap(), 1);
    assert_eq!(second.query("SELECT count(*) AS c FROM deck WHERE name = 'dropped'", params![]).unwrap()[0].get::<i64>("c").unwrap(), 0);

    // A script that opens a transaction and writes in it holds the turn until the script that ends it.
    second.execute_batch("BEGIN; INSERT INTO deck (name) VALUES ('script')").unwrap();
    assert!(second.holds_turn);
    second.execute_batch("COMMIT").unwrap();
    assert!(!second.holds_turn);
    drop(second);
    drop(apart);
}
