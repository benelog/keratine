use keratine_db::{params, Connection, DbError, ErrorKind, Value};

// The options and the connection of the half that these tests run over: the plain one's, or those that `async_tests` makes of
// the async one's.
use super::{SqliteConnection, SqliteOptions};

pub(crate) fn schema() -> &'static str {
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

    // Options follow a `?`, and a `?` in the path is written %3F.
    let cache = |url: &str| SqliteOptions::from_url(url).unwrap().statement_cache;
    assert_eq!(cache("sqlite:todo.db"), 64);
    assert_eq!(cache("sqlite:todo.db?statement_cache=0"), 0);
    assert_eq!(cache("sqlite:///var/db/todo.db?statement_cache=8&"), 8);
    assert_eq!(cache("sqlite::memory:?statement_cache=2"), 2);
    assert_eq!(target("sqlite:todo.db?statement_cache=0"), "todo.db");
    assert_eq!(target("sqlite::memory:?statement_cache=0"), ":memory:");
    assert_eq!(target("sqlite:what%3F.db"), "what?.db");
    assert_eq!(SqliteOptions::from_url("sqlite:todo.db?statement_cache=many").unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(SqliteOptions::from_url("sqlite:todo.db?statement_cache=-1").unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(SqliteOptions::from_url("sqlite:?statement_cache=0").unwrap_err().kind(), ErrorKind::Usage);

    // With a plain name or :memory:, an option that isn't the driver's is refused, by its name, not ignored.
    for (url, key) in [("sqlite:todo.db?mode=ro", "mode"), ("sqlite:todo.db?statement_cache=0&unknown", "unknown"), ("sqlite::memory:?cache=shared", "cache")] {
        let refused = SqliteOptions::from_url(url).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Usage);
        assert_eq!(refused.message(), format!("{} in an SQLite URL needs a file: name, as sqlite:file:todo.db?mode=ro", key));
    }
    // A URI name goes to SQLite as written, with every other option in its order, less statement_cache.
    let uri = SqliteOptions::from_url("sqlite:file:todo.db?mode=ro&statement_cache=0&cache=shared&vfs=unix%2Dnone").unwrap();
    assert_eq!(uri.target().namespace.unwrap(), "file:todo.db?mode=ro&cache=shared&vfs=unix%2Dnone");
    assert_eq!(uri.statement_cache, 0);
    assert_eq!(target("sqlite:FILE:todo.db?immutable=1"), "FILE:todo.db?immutable=1");
    assert_eq!(target("sqlite:file:todo.db?statement_cache=4"), "file:todo.db");
    assert_eq!(target("sqlite:file:to%3Fdo.db?mode=ro"), "file:to%3Fdo.db?mode=ro");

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
    // Four statements, each run twice with other parameters: each is prepared once, and the insert once more to ask
    // whether its table has a rowid.
    for name in ["a", "b"] {
        db.insert("INSERT INTO deck (name) VALUES (?)", params![name], "id").unwrap();
        db.execute("UPDATE deck SET name = ? WHERE name = ?", params![name, name]).unwrap();
        assert_eq!(db.query("SELECT name FROM deck WHERE name = ?", params![name]).unwrap()[0].get::<String>("name").unwrap(), name);
        db.query_each("SELECT name FROM deck ORDER BY id", params![], Fetch::Configured, &mut |_| Ok(())).unwrap();
    }
    assert_eq!(db.statements_prepared() - start, 5);
    assert_eq!(db.cached_statements(), 4);
    // A transaction's BEGIN and COMMIT are kept too.
    for _ in 0..2 {
        db.begin(&TransactionOptions::new()).unwrap();
        db.execute("DELETE FROM deck WHERE name = ?", params!["none"]).unwrap();
        db.commit().unwrap();
    }
    assert_eq!(db.statements_prepared() - start, 8);
    // A script is prepared for each run.
    db.execute_batch("SELECT 1; SELECT 2").unwrap();
    db.execute_batch("SELECT 1; SELECT 2").unwrap();
    assert_eq!(db.statements_prepared() - start, 12);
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
fn statement_cache_0_in_the_url_turns_the_cache_off() {
    let file = TempDb::new("url-cache");
    let run_twice = |url: &str| -> (u64, usize) {
        let mut db = SqliteOptions::from_url(url).unwrap().open().unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS t (a INTEGER)").unwrap();
        let start = db.statements_prepared();
        db.execute("INSERT INTO t (a) VALUES (?)", params![1]).unwrap();
        db.execute("INSERT INTO t (a) VALUES (?)", params![2]).unwrap();
        (db.statements_prepared() - start, db.cached_statements())
    };
    assert_eq!(run_twice(&format!("sqlite:{}?statement_cache=0", file.path)), (2, 0));
    assert_eq!(run_twice(&format!("sqlite:{}", file.path)), (1, 1));
}

#[test]
fn a_file_uri_with_mode_ro_opens_read_only() {
    let file = TempDb::new("uri-ro");
    let mut writer = SqliteOptions::file(&file.path).open().unwrap();
    writer.execute_batch(schema()).unwrap();
    writer.execute("INSERT INTO deck (name) VALUES (?)", params!["a"]).unwrap();
    // SQLite reads `mode=ro` from the name, and the driver `statement_cache` from among the options.
    let mut reader = SqliteOptions::from_url(&format!("sqlite:file:{}?statement_cache=0&mode=ro", file.path)).unwrap().open().unwrap();
    assert_eq!(reader.query("SELECT name FROM deck", params![]).unwrap()[0].get::<String>("name").unwrap(), "a");
    assert_eq!(reader.cached_statements(), 0);
    let refused = reader.execute("INSERT INTO deck (name) VALUES (?)", params!["b"]).unwrap_err();
    // SQLITE_READONLY
    assert_eq!(refused.code().map(|code| code & 0xff), Some(8), "{}", refused);
    assert_eq!(writer.query("SELECT count(*) AS c FROM deck", params![]).unwrap()[0].get::<i64>("c").unwrap(), 1);
    // The same name without the option writes.
    let mut other = SqliteOptions::from_url(&format!("sqlite:file:{}", file.path)).unwrap().open().unwrap();
    assert_eq!(other.execute("INSERT INTO deck (name) VALUES (?)", params!["b"]).unwrap(), 1);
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
fn a_statement_that_breaks_a_constraint_is_kept() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    let insert = "INSERT INTO deck (name) VALUES (?)";
    let card = "INSERT INTO card (deck_id, front) VALUES (?, ?)";
    db.execute(insert, params!["a"]).unwrap();
    db.execute(card, params![1, "x"]).unwrap();
    assert_eq!(db.cached_statements(), 2);
    let start = db.statements_prepared();
    // A unique violation, a foreign key's and a NOT NULL's leave each statement kept, and its next run prepares
    // nothing.
    let duplicate = db.execute(insert, params!["a"]).unwrap_err();
    assert!(duplicate.is_unique_violation());
    assert_eq!(duplicate.code(), Some(2067));
    assert_eq!(db.execute(card, params![99, "x"]).unwrap_err().kind(), ErrorKind::ForeignKeyViolation);
    // SQLITE_CONSTRAINT_NOTNULL
    assert_eq!(db.execute(card, params![1, Value::Null]).unwrap_err().code(), Some(1299));
    assert_eq!(db.cached_statements(), 2);
    assert_eq!(db.execute(insert, params!["b"]).unwrap(), 1);
    assert_eq!(db.execute(card, params![1, "y"]).unwrap(), 1);
    assert_eq!(db.statements_prepared() - start, 0);
    // In a transaction, the violation undoes its own statement only, and the kept statement runs on.
    db.begin(&keratine_db::TransactionOptions::new()).unwrap();
    assert!(db.execute(insert, params!["a"]).unwrap_err().is_unique_violation());
    assert_eq!(db.execute(insert, params!["c"]).unwrap(), 1);
    db.commit().unwrap();
    assert_eq!(db.query("SELECT name FROM deck ORDER BY id", params![]).unwrap().len(), 3);
    // Parameters that don't fit, and SQL that doesn't parse, keep nothing.
    assert!(db.execute(insert, params![]).is_err());
    assert!(db.query("SELEC 1", params![]).is_err());
    assert_eq!(db.cached_statements(), 4);
    // BEGIN IMMEDIATE, COMMIT, the SELECT, the SQL that didn't parse, and the INSERT that the mismatch dropped.
    assert_eq!(db.execute(insert, params!["d"]).unwrap(), 1);
    assert_eq!(db.statements_prepared() - start, 5);
}

#[test]
fn a_kept_statement_keeps_its_column_names() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE t (a INTEGER, b TEXT)").unwrap();
    db.execute("INSERT INTO t (a, b) VALUES (?, ?)", params![1, "x"]).unwrap();
    let all = "SELECT * FROM t";
    // Two runs of a kept statement share one list of names, which the first read.
    let first = db.query(all, params![]).unwrap();
    let second = db.query(all, params![]).unwrap();
    assert_eq!(second[0].columns().to_vec(), vec!["a".to_string(), "b".to_string()]);
    assert!(first[0].columns().as_ptr() == second[0].columns().as_ptr());
    // A renamed column, with as many columns as before: SQLite prepares the statement again, and its names are read
    // again.
    db.execute_batch("ALTER TABLE t RENAME COLUMN a TO c").unwrap();
    let renamed = db.query(all, params![]).unwrap();
    assert_eq!(renamed[0].columns().to_vec(), vec!["c".to_string(), "b".to_string()]);
    assert_eq!(renamed[0].get::<i64>("c").unwrap(), 1);
    assert!(renamed[0].columns().as_ptr() != second[0].columns().as_ptr());
    let again = db.query(all, params![]).unwrap();
    assert!(again[0].columns().as_ptr() == renamed[0].columns().as_ptr());

    // Without a cache, each run reads its own.
    let mut db = SqliteOptions::memory().statement_cache(0).open().unwrap();
    db.execute_batch("CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1)").unwrap();
    let first = db.query(all, params![]).unwrap();
    let second = db.query(all, params![]).unwrap();
    assert!(first[0].columns().as_ptr() != second[0].columns().as_ptr());
}

#[test]
fn savepoints_are_kept_as_statements() {
    use keratine_db::TransactionOptions;

    fn round(db: &mut SqliteConnection, name: &str) -> Result<(), DbError> {
        db.begin(&TransactionOptions::new())?;
        db.savepoint("keratine_1")?;
        db.execute("INSERT INTO deck (name) VALUES (?)", params![format!("{} undone", name)])?;
        db.rollback_to_savepoint("keratine_1")?;
        db.savepoint("keratine_1")?;
        db.execute("INSERT INTO deck (name) VALUES (?)", params![name])?;
        db.release_savepoint("keratine_1")?;
        db.commit()
    }

    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    round(&mut db, "a").unwrap();
    // BEGIN IMMEDIATE, SAVEPOINT, the INSERT, ROLLBACK TO, RELEASE and COMMIT.
    assert_eq!(db.cached_statements(), 6);
    let start = db.statements_prepared();
    round(&mut db, "b").unwrap();
    assert_eq!(db.statements_prepared() - start, 0);
    let names: Vec<String> = db.query("SELECT name FROM deck ORDER BY id", params![]).unwrap().iter().map(|row| row.get::<String>("name").unwrap()).collect();
    assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
    // A savepoint that isn't there fails, and the transaction goes on.
    db.begin(&TransactionOptions::new()).unwrap();
    assert!(db.release_savepoint("keratine_9").is_err());
    db.rollback().unwrap();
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
pub(crate) struct TempDb {
    pub(crate) path: String,
}

impl TempDb {
    pub(crate) fn new(name: &str) -> TempDb {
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

#[test]
fn a_transaction_that_a_script_left_open_is_rolled_back_on_return() {
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!("keratine-sqlite-left-{}.db", std::process::id()));
    let path_text = path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    // Two pools of one, whose connections share the turn to write.
    let options = SqliteOptions::file(&path_text).busy_timeout(Duration::ZERO);
    let db = options.clone().pool(1);
    let other = options.pool(1);
    db.execute_batch(schema()).unwrap();
    let script = "BEGIN; INSERT INTO deck (name) VALUES ('a'); INSERT INTO deck (name) VALUES ('a'); COMMIT";
    assert!(db.execute_batch(script).unwrap_err().is_unique_violation());
    // The next borrower finds nothing of it, its own write commits, and the turn is free for another pool.
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["b"]).unwrap();
    assert_eq!(names(&other), vec!["b".to_string()]);
    other.execute("INSERT INTO deck (name) VALUES (?)", params!["c"]).unwrap();

    // A deferred BEGIN, which has read and written nothing when the connection comes back.
    db.execute("BEGIN", params![]).unwrap();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["d"]).unwrap();
    assert_eq!(names(&other), vec!["b".to_string(), "c".to_string(), "d".to_string()]);
    drop(db);
    drop(other);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path_text, suffix));
    }
}

#[test]
fn an_in_memory_database_outlives_a_script_that_failed() {
    let db = SqliteOptions::memory().pool(1);
    db.execute_batch(schema()).unwrap();
    db.execute("INSERT INTO deck (name) VALUES (?)", params!["kept"]).unwrap();
    assert!(db.execute_batch("BEGIN; DELETE FROM deck; INSERT INTO missing VALUES (1); COMMIT").is_err());
    // Rolled back and not closed, which would have taken the database with it.
    assert_eq!(names(&db), vec!["kept".to_string()]);
}

#[test]
fn a_commit_that_a_deferred_key_refuses_is_rolled_back() {
    let db = SqliteOptions::memory().pool(1);
    db.execute_batch(
        "CREATE TABLE deck (id INTEGER PRIMARY KEY);
         CREATE TABLE card (id INTEGER PRIMARY KEY, deck_id INTEGER REFERENCES deck(id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .unwrap();
    let mut connection = db.connection().unwrap();
    let refused = connection.transaction(|tx| tx.execute("INSERT INTO card (deck_id) VALUES (?)", params![99])).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::ForeignKeyViolation);
    // SQLite leaves such a transaction open; the connection, and with it the database, is kept and out of it.
    connection.execute("INSERT INTO deck (id) VALUES (?)", params![1]).unwrap();
    drop(connection);
    assert_eq!(db.query("SELECT id FROM deck", params![]).unwrap().len(), 1);
    assert_eq!(db.query("SELECT id FROM card", params![]).unwrap().len(), 0);
}

#[test]
fn a_transaction_that_or_rollback_ended_runs_nothing_more() {
    use keratine_db::TransactionOptions;

    let db = SqliteOptions::memory().pool(1);
    db.execute_batch(schema()).unwrap();
    let insert = "INSERT INTO deck (name) VALUES (?)";
    let or_rollback = "INSERT OR ROLLBACK INTO deck (name) VALUES (?)";
    db.execute(insert, params!["kept"]).unwrap();
    let mut next = None;
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        tx.execute(insert, params!["before"])?;
        assert!(tx.execute(or_rollback, params!["kept"]).unwrap_err().is_unique_violation());
        next = Some(tx.execute(insert, params!["after"]));
        Ok(())
    });
    assert!(next.unwrap().is_err());
    assert!(outcome.is_err());
    assert_eq!(names(&db), vec!["kept".to_string()]);

    // Inside a savepoint, whose error the outer closure swallows.
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        let inner: Result<u64, DbError> = tx.transaction(|inner| inner.execute(or_rollback, params!["kept"]));
        assert!(inner.unwrap_err().is_unique_violation());
        let _ = tx.execute(insert, params!["after"]);
        Ok(())
    });
    assert!(outcome.is_err());
    assert_eq!(names(&db), vec!["kept".to_string()]);

    // A read-only transaction that a COMMIT of the application's own ended lets the connection write again.
    let outcome: Result<u64, DbError> = db.transaction_with(TransactionOptions::new().read_only(), |tx| tx.execute("COMMIT", params![]));
    assert!(outcome.is_err());
    db.execute(insert, params!["written"]).unwrap();
    assert_eq!(names(&db), vec!["kept".to_string(), "written".to_string()]);
}

#[test]
fn insert_takes_comments_before_its_keyword() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    // The first bytes of each comment put the end of a keyword, byte 6 or 7, inside a character.
    let commented = [
        "-- 사용자 추가\nINSERT INTO deck (name) VALUES (?)",
        "/* 사용자 추가 */ INSERT INTO deck (name) VALUES (?)",
        "\n  -- one\n  /* two\n -- */ -- 셋\n\treplace INTO deck (name) VALUES (?)",
    ];
    for (i, sql) in commented.iter().enumerate() {
        assert_eq!(db.insert(sql, params![format!("deck {}", i)], "id").unwrap(), i as i64 + 1, "{}", sql);
    }
    for refused in ["사용자", "-- 사용자 INSERT", "/* 사용자 INSERT", "-- INSERT\nUPDATE deck SET name = 'x'", "추가 INSERT", "-", "/", ""] {
        assert_eq!(db.insert(refused, params![], "id").unwrap_err().kind(), ErrorKind::Usage, "{}", refused);
    }
}

#[test]
fn a_comment_after_the_semicolon_is_not_a_second_statement() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(schema()).unwrap();
    let ends = ["; -- 끝", ";-- one\n ; /* two; */ ;\n", "; /* a */ /* 닫지 않음; SELECT 2", ";/**/", " -- 끝", " /* 닫지 않음"];
    for (i, end) in ends.iter().enumerate() {
        let id = 2 * i as i64 + 1;
        let insert = format!("INSERT INTO deck (name) VALUES (?){}", end);
        assert_eq!(db.insert(&insert, params![format!("insert {}", i)], "id").unwrap(), id, "{}", insert);
        assert_eq!(db.execute(&insert, params![format!("execute {}", i)]).unwrap(), 1, "{}", insert);
        assert_eq!(db.query(&format!("SELECT id FROM deck{}", end), params![]).unwrap().len(), id as usize + 1, "{}", end);
        // A script may end so too, or hold nothing else.
        db.execute_batch(&format!("UPDATE deck SET name = name; UPDATE deck SET name = name{}", end)).unwrap();
        db.execute_batch(end).unwrap();
    }
    let count = 2 * ends.len();
    for two in [
        "DELETE FROM deck; /* a */ DELETE FROM deck",
        "DELETE FROM deck; -- a\nDELETE FROM deck",
        "DELETE FROM deck; /* a */ ; -- b\n ; x",
        "DELETE FROM deck; - -",
        "DELETE FROM deck; '-- a'",
    ] {
        for refused in [db.execute(two, params![]).unwrap_err(), db.query(two, params![]).unwrap_err()] {
            assert!(refused.message().contains("more than one statement"), "{}: {}", two, refused);
        }
    }
    let two = "INSERT INTO deck (name) VALUES ('x'); /* a */ DELETE FROM deck";
    assert!(db.insert(two, params![], "id").unwrap_err().message().contains("more than one statement"));
    assert_eq!(db.query("SELECT id FROM deck", params![]).unwrap().len(), count);
    // A script runs what stands behind a comment.
    db.execute_batch("/* a */ DELETE FROM deck WHERE id = 1; /* b */ DELETE FROM deck WHERE id = 2 -- c").unwrap();
    assert_eq!(db.query("SELECT id FROM deck", params![]).unwrap().len(), count - 2);
    assert!(db.execute("-- 문장 없음", params![]).unwrap_err().message().contains("no statement"));
}

#[test]
fn an_upsert_that_updates_gives_the_updated_rows_id() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE word (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, seen INTEGER NOT NULL DEFAULT 1)").unwrap();
    db.execute_batch("CREATE TABLE other (id INTEGER PRIMARY KEY); INSERT INTO other VALUES (4)").unwrap();
    let plain = "INSERT INTO word (name) VALUES (?)";
    assert_eq!(db.insert(plain, params!["하나"], "id").unwrap(), 1);
    assert_eq!(db.insert(plain, params!["둘"], "id").unwrap(), 2);
    let upserts = [
        "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1",
        "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) do /* or */ update SET seen = seen + 1 ;\n",
        "-- 단어\nINSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 -- the end",
        "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 /* never closed",
        "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 RETURNING seen, name -- 끝",
        "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 RETURNING *;",
    ];
    for sql in upserts {
        // An insert into another table, whose id SQLite would report again.
        assert!(db.insert("INSERT INTO other DEFAULT VALUES", params![], "id").unwrap() >= 5);
        assert_eq!(db.insert(sql, params!["하나"], "id").unwrap(), 1, "{}", sql);
        assert_eq!(db.insert(sql, params!["둘"], "ID").unwrap(), 2, "{}", sql);
    }
    assert_eq!(db.query("SELECT seen FROM word WHERE id = 1", params![]).unwrap()[0].get::<i64>("seen").unwrap(), 7);

    // One that inserts gives the new row's id, and of several rows the last one's, as a plain INSERT does.
    assert_eq!(db.insert(upserts[0], params!["셋"], "id").unwrap(), 3);
    let several = "INSERT INTO word (name) VALUES (?), (?) ON CONFLICT (name) DO UPDATE SET seen = 0";
    assert_eq!(db.insert(several, params!["넷", "둘"], "id").unwrap(), 2);
    // One that neither inserts nor updates has no row, as a plain INSERT that adds none.
    let never = "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = 0 WHERE FALSE";
    let nothing = "INSERT INTO word (name) VALUES (?) ON CONFLICT (name) DO NOTHING";
    for sql in [never, nothing] {
        assert_eq!(db.insert(sql, params!["하나"], "id").unwrap_err().message(), "the INSERT added no row", "{}", sql);
    }
    // A key that is no integer, or no column, is an error before a row is kept, one added or one updated (#128).
    let rows = |db: &mut SqliteConnection| {
        db.query("SELECT name, seen FROM word ORDER BY id", params![]).unwrap().iter().map(|row| (row.get::<String>("name").unwrap(), row.get::<i64>("seen").unwrap())).collect::<Vec<_>>()
    };
    let before = rows(&mut db);
    for key in ["name", "nokey"] {
        for sql in upserts {
            for name in ["하나", "새 이름"] {
                let refused = db.insert(sql, params![name], key).unwrap_err();
                assert_eq!(refused.kind(), ErrorKind::Statement, "{}: {}", sql, refused);
                assert!(refused.message().contains("no row was added or changed") && refused.message().contains(key), "{}: {}", sql, refused);
            }
        }
        // Of several rows, the first of which would do, none is.
        assert!(db.insert(several, params!["새 이름", "둘"], key).is_err());
    }
    assert_eq!(rows(&mut db), before);

    // A plain INSERT with a RETURNING or a comment of its own is as it was.
    assert_eq!(db.insert("INSERT INTO word (name) VALUES (?) RETURNING name", params!["다섯"], "id").unwrap(), 5);
    assert_eq!(db.insert("INSERT INTO word (name) VALUES (?) -- ON CONFLICT DO UPDATE", params!["여섯"], "id").unwrap(), 6);
    assert_eq!(db.insert("INSERT INTO word (name) VALUES ('do update ' || ?)", params!["일곱"], "id").unwrap(), 7);
}

#[test]
fn an_insert_of_several_rows_gives_the_last_ones_id() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE word (id INTEGER PRIMARY KEY, name TEXT UNIQUE); CREATE TABLE code (id INTEGER PRIMARY KEY, name TEXT) WITHOUT ROWID").unwrap();
    let names = params!["a", "b", "c"];
    assert_eq!(db.insert("INSERT INTO word (name) VALUES (?), (?), (?)", names, "id").unwrap(), 3);
    assert_eq!(db.insert("INSERT INTO word (name) VALUES (?), (?), (?) ON CONFLICT (name) DO UPDATE SET name = name", params!["d", "e", "f"], "id").unwrap(), 6);
    assert_eq!(db.insert("INSERT INTO code VALUES (7, ?), (8, ?), (9, ?)", names, "id").unwrap(), 9);
}

#[test]
fn an_insert_without_a_rowid_gives_its_key_or_writes_nothing() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch(
        "CREATE TABLE other (id INTEGER PRIMARY KEY); INSERT INTO other VALUES (3);
         CREATE TABLE code (id INTEGER PRIMARY KEY, name TEXT) WITHOUT ROWID;
         CREATE TABLE word (name TEXT PRIMARY KEY, rowid INTEGER) WITHOUT ROWID;
         CREATE TABLE odd (id INTEGER PRIMARY KEY, rowid INTEGER, oid INTEGER);
         CREATE TABLE logged (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TRIGGER log AFTER INSERT ON logged BEGIN INSERT INTO other (id) VALUES (NULL); END;",
    )
    .unwrap();
    let mut other = 3;
    let code = "INSERT INTO code (id, name) VALUES (?, ?)";
    for in_transaction in [false, true] {
        if in_transaction {
            db.begin(&keratine_db::TransactionOptions::new()).unwrap();
        }
        for (i, end) in ["", " -- 끝", "; /* 끝 */", " RETURNING name", " ON CONFLICT DO NOTHING"].iter().enumerate() {
            // An insert into another table, whose id SQLite would report again.
            other += 1;
            assert_eq!(db.insert("INSERT INTO other DEFAULT VALUES", params![], "id").unwrap(), other);
            let id = 100 * (in_transaction as i64 + 1) + 2 * i as i64;
            let sql = format!("{}{}", code, end);
            assert_eq!(db.insert(&sql, params![id, "a"], "id").unwrap(), id, "{}", sql);
            assert_eq!(db.insert(&sql, params![id + 1, "b"], "ID").unwrap(), id + 1, "{}", sql);
        }
        // A key that is no integer, or no column, is an error with no row written, and the transaction goes on.
        let count = |db: &mut SqliteConnection, table: &str| {
            db.query(&format!("SELECT count(*) AS n FROM {}", table), params![]).unwrap()[0].get::<i64>("n").unwrap()
        };
        let before = (count(&mut db, "code"), count(&mut db, "word"));
        for (sql, key) in [
            ("INSERT INTO code (id, name) VALUES (1, 'x')", "name"),
            ("INSERT INTO code (id, name) VALUES (1, 'x')", "nokey"),
            ("INSERT INTO code (id, name) VALUES (1, NULL)", "name"),
            ("INSERT INTO code (id, name) VALUES (1, 2), (2, 'x')", "name"),
            ("INSERT OR IGNORE INTO word VALUES ('x', 5)", "name"),
        ] {
            let refused = db.insert(sql, params![], key).unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::Statement, "{}: {}", sql, refused);
            assert!(refused.message().contains(key), "{}: {}", sql, refused);
        }
        assert_eq!((count(&mut db, "code"), count(&mut db, "word")), before);
        assert_eq!(db.in_transaction().unwrap(), Some(in_transaction));
        // The errors of the INSERT itself stay as they are.
        assert!(db.insert(code, params![100, "again"], "id").unwrap_err().is_unique_violation());
        assert_eq!(db.insert("INSERT OR IGNORE INTO code VALUES (100, 'x')", params![], "id").unwrap_err().message(), "the INSERT added no row");
        if in_transaction {
            db.commit().unwrap();
        }
    }
    // One with a column that is called rowid has none all the same, and one with a rowid gives it whatever its columns.
    assert_eq!(db.insert("INSERT INTO word VALUES ('y', 5)", params![], "rowid").unwrap(), 5);
    assert_eq!(db.insert("INSERT INTO odd (rowid, oid) VALUES (70, 80)", params![], "id").unwrap(), 1);
    // A trigger's insert into another table is not the row's either.
    assert_eq!(db.insert("INSERT INTO logged (name) VALUES ('a')", params![], "id").unwrap(), 1);
    // A view has no rowid either: its row's key is what the INSERT gave for it, and without one nothing is written.
    db.execute_batch(
        "CREATE VIEW seen AS SELECT id, name FROM logged;
         CREATE TRIGGER see INSTEAD OF INSERT ON seen BEGIN INSERT INTO logged VALUES (new.id, new.name); END;",
    )
    .unwrap();
    assert_eq!(db.insert("INSERT INTO seen (id, name) VALUES (9, 'b')", params![], "id").unwrap(), 9);
    assert!(db.insert("INSERT INTO seen (name) VALUES ('c')", params![], "id").is_err());
    assert_eq!(db.query("SELECT id FROM logged", params![]).unwrap().len(), 2);
}

#[test]
fn a_table_made_again_without_a_rowid_gives_no_other_rows_id() {
    let mut db = SqliteOptions::memory().open().unwrap();
    db.execute_batch("CREATE TABLE code (id INTEGER PRIMARY KEY); CREATE TABLE other (id INTEGER PRIMARY KEY)").unwrap();
    let insert = "INSERT INTO code (id) VALUES (?)";
    assert_eq!(db.insert(insert, params![7], "id").unwrap(), 7);
    let start = db.statements_prepared();
    assert_eq!(db.insert(insert, params![8], "id").unwrap(), 8);
    assert_eq!(db.statements_prepared() - start, 0);
    db.execute_batch("DROP TABLE code; CREATE TABLE code (id INTEGER PRIMARY KEY) WITHOUT ROWID").unwrap();
    // The kept statement learns of the new table only as it runs, once the row is written, and says so.
    let late = db.insert(insert, params![9], "id").unwrap_err();
    assert!(late.message().contains("was added"), "{}", late);
    assert_eq!(db.query("SELECT id FROM code", params![]).unwrap().len(), 1);
    assert_eq!(db.insert(insert, params![10], "id").unwrap(), 10);
    db.execute_batch("DROP TABLE code; CREATE TABLE code (id INTEGER PRIMARY KEY, name TEXT)").unwrap();
    assert_eq!(db.insert(insert, params![11], "id").unwrap(), 11);
    assert_eq!(db.insert(insert, params![12], "whatever").unwrap(), 12);
}

#[test]
fn a_new_connection_reads_while_another_writes() {
    use keratine_db::{PoolConfig, TransactionOptions};
    use std::time::{Duration, Instant};

    let file = TempDb::new("open-beside");
    let options = SqliteOptions::file(&file.path).busy_timeout(Duration::from_secs(2));
    let mut writer = options.open().unwrap();
    writer.execute_batch(schema()).unwrap();
    writer.execute("INSERT INTO deck (name) VALUES (?)", params!["committed"]).unwrap();
    writer.begin(&TransactionOptions::new()).unwrap();
    writer.execute("INSERT INTO deck (name) VALUES (?)", params!["not yet"]).unwrap();
    let started = Instant::now();
    let mut reader = options.open().unwrap();
    let rows = reader.query("SELECT name FROM deck", params![]).unwrap();
    let waited = started.elapsed();
    assert_eq!((rows.len(), rows[0].get::<String>("name").unwrap()), (1, "committed".to_string()));
    assert!(waited < Duration::from_secs(1), "{:?}", waited);
    writer.rollback().unwrap();

    // Through a pool, inside a write transaction of the same thread.
    let db = keratine_db::Database::new(options, PoolConfig { max_connections: 2, ..PoolConfig::default() });
    let started = Instant::now();
    db.transaction(|tx| {
        tx.execute("INSERT INTO deck (name) VALUES (?)", params!["in the pool"])?;
        assert_eq!(names(&db), vec!["committed".to_string()]);
        Ok::<(), DbError>(())
    })
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_new_file_opened_at_once_is_in_wal_mode() {
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 4;
    for round in 0..60 {
        let file = TempDb::new(&format!("open-new-{}", round));
        let barrier = Arc::new(Barrier::new(THREADS));
        let mut threads = Vec::new();
        for _ in 0..THREADS {
            // Options made apart share no turn, as two processes don't.
            let options = SqliteOptions::file(&file.path);
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || -> Result<String, DbError> {
                barrier.wait();
                let mut connection = options.open()?;
                connection.query("PRAGMA journal_mode", params![])?[0].get::<String>("journal_mode")
            }));
        }
        for thread in threads {
            assert_eq!(thread.join().unwrap().unwrap(), "wal");
        }
    }
}

#[test]
fn a_lock_is_the_write_transaction_and_waits_no_longer_than_asked() {
    use keratine_db::Lock;
    use std::time::{Duration, Instant};

    let file = TempDb::new("lock");
    let options = SqliteOptions::file(&file.path);
    let mut first = options.open().unwrap();
    // One takes turns with the first, and one, as from another process, meets SQLite's lock alone.
    let mut near = options.open().unwrap();
    let mut far = SqliteOptions::file(&file.path).open().unwrap();
    first.execute_batch(schema()).unwrap();
    assert_eq!(first.lock("a", Duration::from_secs(5)).unwrap(), Lock::HeldByTransaction);
    assert_eq!(first.in_transaction().unwrap(), Some(true));
    for other in [&mut near, &mut far] {
        // The busy timeout is 5 seconds, and the lock's name says nothing here.
        for limit in [Duration::ZERO, Duration::from_millis(200)] {
            let started = Instant::now();
            assert_eq!(other.lock("b", limit).unwrap(), Lock::Busy);
            let waited = started.elapsed();
            assert!(waited + Duration::from_millis(50) >= limit && waited < Duration::from_secs(3), "{:?}", waited);
            assert!(!other.holds_turn && other.in_transaction().unwrap() == Some(false));
        }
    }
    // A statement waits for as long as the busy timeout says again.
    let waiting = std::thread::spawn(move || {
        let added = far.execute("INSERT INTO deck (name) VALUES ('far')", params![]);
        (added, far)
    });
    std::thread::sleep(Duration::from_millis(400));
    first.execute("INSERT INTO deck (name) VALUES ('first')", params![]).unwrap();
    first.commit().unwrap();
    assert!(!first.holds_turn);
    let (added, mut far) = waiting.join().unwrap();
    assert_eq!(added.unwrap(), 1);

    // The lock goes with its connection, and so does what ran under it.
    assert_eq!(near.lock("a", Duration::from_secs(5)).unwrap(), Lock::HeldByTransaction);
    near.execute("INSERT INTO deck (name) VALUES ('near')", params![]).unwrap();
    drop(near);
    assert_eq!(far.lock("a", Duration::ZERO).unwrap(), Lock::HeldByTransaction);
    assert_eq!(far.query("SELECT name FROM deck ORDER BY id", params![]).unwrap().len(), 2);
    far.rollback().unwrap();
}
