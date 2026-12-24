//! Runs the MySQL driver against a live server, given as a URL: creates a table, writes, reads and drops it.
//! A second argument names a PEM file with the server's RSA key, for `server_public_key`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use keratine_db::{named_params, params, Connection, Database, DbError, ErrorKind, Fetch, Isolation, PoolConfig, PooledConnection, TransactionOptions, Value};
use keratine_mysql::{MySqlConnection, MySqlOptions};

/// How many statements this session has prepared, as the server counts them.
fn prepared(connection: &mut MySqlConnection) -> Result<i64, DbError> {
    status(connection, "Com_stmt_prepare")
}

/// One of this session's counters, such as `Com_stmt_fetch`.
fn status(connection: &mut MySqlConnection, name: &str) -> Result<i64, DbError> {
    let rows = connection.query(&format!("SHOW SESSION STATUS LIKE '{}'", name), &[])?;
    let value = rows.first().ok_or_else(|| DbError::statement(name))?.get::<String>("Value")?;
    value.parse().map_err(|_| DbError::statement(&format!("{} isn't a number", name)))
}

fn check(url: &str, key: Option<&str>) -> Result<(), DbError> {
    let mut options = MySqlOptions::from_url(url)?;
    if let Some(pem) = key {
        options = options.server_public_key(pem);
    }
    // On one connection, a statement used twice is prepared once, and with no cache, twice.
    for (cache, expected) in [(64, 1), (0, 2)] {
        let mut one = options.clone().statement_cache(cache).open()?;
        let before = prepared(&mut one)?;
        for n in 0..2i64 {
            one.query("SELECT ? + 1 AS n", params![n])?;
        }
        let count = prepared(&mut one)? - before;
        println!("statement_cache={}: prepared {} time(s) for two uses", cache, count);
        assert_eq!(count, expected);
    }
    let db = options.clone().pool(4);
    // What the server says of this session's TLS: empty values for a plain connection.
    for row in db.query("SHOW SESSION STATUS WHERE Variable_name IN ('Ssl_version', 'Ssl_cipher')", params![])? {
        println!("{} = {:?}", row.get::<String>("Variable_name")?, row.get::<String>("Value")?);
    }
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_check;
         CREATE TABLE keratine_check (
             id BIGINT AUTO_INCREMENT PRIMARY KEY,
             name VARCHAR(100) NOT NULL UNIQUE,
             score DOUBLE,
             amount DECIMAL(10, 2),
             data VARBINARY(16),
             made DATETIME(6),
             small TINYINT,
             big BIGINT UNSIGNED,
             doc JSON
         )",
    )?;
    let first = db.insert(
        "INSERT INTO keratine_check (name, score, amount, data, made, small, big, doc) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params!["한글 이름", 2.5, "12.34", vec![0u8, 255], "2026-03-09 14:05:06.123456", -3, "18446744073709551615", "{\"이름\": [1, 2.5]}"],
        "id",
    )?;
    println!("inserted id {}", first);
    assert_eq!(db.insert("INSERT INTO keratine_check (name) VALUES (?)", params!["second"], "id")?, first + 1);
    assert_eq!(db.execute("UPDATE keratine_check SET small = ? WHERE name = ?", params![-3, "second"])?, 1);
    new_ids(&db)?;
    // An INSERT that generates no key has none to return.
    assert!(db.insert("INSERT INTO keratine_check (name) SELECT name FROM keratine_check WHERE id < ?", params![0], "id").is_err());

    let duplicate = db.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["second"]).unwrap_err();
    assert_eq!(duplicate.kind(), ErrorKind::UniqueViolation);
    println!("duplicate refused: {}", duplicate);

    for (label, rows) in [
        ("binary", db.query("SELECT * FROM keratine_check WHERE id >= ? ORDER BY id", params![0])?),
        ("text", db.query("SELECT * FROM keratine_check ORDER BY id", params![])?),
    ] {
        println!("{} protocol:", label);
        for row in &rows {
            let mut line = String::new();
            for (name, value) in row.columns().iter().zip(row.values()) {
                line.push_str(&format!("{}={:?} ", name, value));
            }
            println!("  {}", line);
        }
        assert_eq!(rows[0].get::<String>("name")?, "한글 이름");
        assert_eq!(rows[0].get::<f64>("score")?, 2.5);
        assert_eq!(rows[0].get::<String>("amount")?, "12.34");
        assert_eq!(rows[0].get::<Vec<u8>>("data")?, vec![0u8, 255]);
        assert_eq!(rows[0].get::<String>("made")?, "2026-03-09 14:05:06.123456");
        assert_eq!(rows[0].get::<i64>("small")?, -3);
        assert_eq!(rows[0].get::<String>("big")?, "18446744073709551615");
        assert_eq!(rows[1].get::<Option<f64>>("score")?, None);
        // A type of its own on MySQL, whose charset is binary, and LONGTEXT on MariaDB.
        assert_eq!(rows[0].get::<String>("doc")?, "{\"이름\": [1, 2.5]}");
        assert_eq!(rows[1].get::<Option<String>>("doc")?, None);
    }

    let rolled_back: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("DELETE FROM keratine_check", params![])?;
        Err(DbError::statement("roll it back"))
    });
    assert!(rolled_back.is_err());
    let count = db.query_one("SELECT COUNT(*) AS n FROM keratine_check", params![])?.unwrap().get::<i64>("n")?;
    assert_eq!(count, 2);

    db.execute_batch("DROP TABLE keratine_check")?;
    transactions(&db)?;
    concurrency(&db)?;
    left_open(&options)?;
    round_trips(&options)?;
    pool_checks(&options)?;
    let separator = if url.contains('?') { '&' } else { '?' };
    let mut hasty = MySqlOptions::from_url(&format!("{}{}connect_timeout=5&read_timeout=1", url, separator))?;
    if let Some(pem) = key {
        hasty = hasty.server_public_key(pem);
    }
    read_timeouts(&db, &hasty.pool(1))?;
    large(&options)?;
    println!("all checks passed");
    Ok(())
}

/// What `insert` gives where MySQL's reply isn't one new row's id.
fn new_ids(db: &Database) -> Result<(), DbError> {
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_code, keratine_word;
         CREATE TABLE keratine_code (code CHAR(36) PRIMARY KEY, name VARCHAR(100));
         CREATE TABLE keratine_word (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(100))",
    )?;
    // The reply has no column's name or type in it, so a table that generates no id is known only once the row is there.
    let none = db.insert("INSERT INTO keratine_code VALUES (uuid(), ?)", params!["a"], "code").unwrap_err();
    println!("insert into a table with no AUTO_INCREMENT: {}", none);
    assert_eq!(none.kind(), ErrorKind::Statement);
    assert_eq!(db.query_one("SELECT count(*) AS n FROM keratine_code", params![])?.unwrap().get::<i64>("n")?, 1);
    // Of several rows the server reports the first one's id (#127).
    let several = "INSERT INTO keratine_word (name) VALUES (?), (?), (?)";
    assert_eq!(db.insert(several, params!["a", "b", "c"], "id")?, 1);
    let newest = db.query_one("SELECT max(id) AS id FROM keratine_word", params![])?.unwrap().get::<i64>("id")?;
    assert_eq!((newest, db.insert(several, params!["d", "e", "f"], "id")?), (3, 4));
    db.execute_batch("DROP TABLE keratine_code, keratine_word")
}

fn count(connection: &mut PooledConnection) -> Result<i64, DbError> {
    connection.query_one("SELECT count(*) AS n FROM keratine_tx", params![])?.ok_or_else(|| DbError::statement("no count"))?.get::<i64>("n")
}

/// Whether a transaction at `isolation` sees a row that another connection commits after its first read.
fn sees_a_later_commit(db: &Database, isolation: Isolation, id: i64) -> Result<bool, DbError> {
    db.transaction_with(TransactionOptions::new().isolation(isolation), |tx| {
        let before = count(tx)?;
        // On the pool, so on another connection, and committed at once.
        db.execute("INSERT INTO keratine_tx (id, name) VALUES (?, ?)", params![id, format!("later {}", id)])?;
        Ok(count(tx)? > before)
    })
}

/// Savepoints, isolation levels and a read-only transaction, as the server runs them.
fn transactions(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_tx; CREATE TABLE keratine_tx (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL UNIQUE)")?;
    let insert = "INSERT INTO keratine_tx (id, name) VALUES (?, ?)";
    db.transaction(|tx| {
        tx.execute(insert, params![1, "kept"])?;
        // The duplicate fails the inner transaction, which takes "undone" with it, and the outer one goes on.
        let inner: Result<(), DbError> = tx.transaction(|inner| {
            inner.execute(insert, params![2, "undone"])?;
            inner.execute(insert, params![3, "kept"])?;
            Ok(())
        });
        assert!(inner.unwrap_err().is_unique_violation());
        tx.transaction(|inner| inner.execute("INSERT INTO keratine_tx (id, name) VALUES (:id, :name)", named_params! { id: 4, name: "also kept" }))?;
        tx.transaction(|inner| {
            inner.execute(insert, params![5, "marked"])?;
            inner.set_rollback_only();
            Ok::<(), DbError>(())
        })
    })?;
    let names = db.query_map("SELECT name FROM keratine_tx ORDER BY id", params![], |row| row.get::<String>("name"))?;
    assert_eq!(names, vec!["kept".to_string(), "also kept".to_string()]);
    println!("savepoints: the failed and the marked inner transactions were undone, and the outer one committed");

    assert!(sees_a_later_commit(db, Isolation::ReadCommitted, 10)?);
    assert!(!sees_a_later_commit(db, Isolation::RepeatableRead, 11)?);
    println!("isolation: READ COMMITTED saw another connection's commit, and REPEATABLE READ did not");

    let read_only = TransactionOptions::new().isolation(Isolation::Serializable).read_only();
    let refused: Result<u64, DbError> = db.transaction_with(read_only, |tx| {
        assert_eq!(count(tx)?, 4);
        tx.execute(insert, params![20, "refused"])
    });
    let refused = refused.unwrap_err();
    println!("read-only: a change was refused: {}", refused);
    assert_eq!(refused.code(), Some(1792));
    assert_eq!(db.transaction_with(read_only, |tx| count(tx))?, 4);
    db.execute(insert, params![21, "written after"])?;
    db.execute_batch("DROP TABLE keratine_tx")
}

/// Two transactions of which each holds one row and wants the other's, so that the server ends one of them; that one's
/// error, from its second UPDATE, goes to `then`, and what its `transaction` returned comes back. With `nested`, the
/// second UPDATE runs in a savepoint.
fn deadlock(db: &Database, nested: bool, then: fn(&mut PooledConnection, DbError) -> Result<u64, DbError>) -> Result<DbError, DbError> {
    let update = "UPDATE keratine_lock SET n = n + 1 WHERE id = ?";
    let holds = Arc::new([AtomicBool::new(false), AtomicBool::new(false)]);
    let run = move |db: Database, holds: Arc<[AtomicBool; 2]>, me: usize| -> Result<u64, DbError> {
        db.transaction(|tx| {
            let held = tx.execute(update, params![me as i64 + 1]);
            holds[me].store(true, Ordering::SeqCst);
            held?;
            while !holds[1 - me].load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let wanted = params![2 - me as i64];
            let second = if nested { tx.transaction(|inner| inner.execute(update, wanted)) } else { tx.execute(update, wanted) };
            match second {
                Ok(changed) => Ok(changed),
                Err(error) => then(tx, error),
            }
        })
    };
    let (other, flags) = (db.clone(), holds.clone());
    let second = std::thread::spawn(move || run(other, flags, 1));
    let first = run(db.clone(), holds, 0);
    match (first, second.join().unwrap()) {
        (Err(victim), Ok(_)) | (Ok(_), Err(victim)) => Ok(victim),
        (Ok(_), Ok(_)) => Err(DbError::statement("both transactions of the deadlock passed")),
        (Err(first), Err(second)) => Err(DbError::statement(&format!("both transactions of the deadlock failed: {}; {}", first, second))),
    }
}

/// Transactions that lose to another one, each of which has to come back as `ErrorKind::Concurrency`.
fn concurrency(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_lock; CREATE TABLE keratine_lock (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)")?;
    db.execute_many("INSERT INTO keratine_lock (id, n) VALUES (?, ?)", &[vec![Value::Int(1), Value::Int(0)], vec![Value::Int(2), Value::Int(0)]])?;
    let update = "UPDATE keratine_lock SET n = n + 1 WHERE id = ?";

    let victim = deadlock(db, false, |_, error| Err(error))?;
    println!("deadlock: one transaction passed, and the other got {:?}: {}", victim.kind(), victim);
    assert!(victim.is_concurrency_failure());
    assert_eq!(victim.code(), Some(1213));
    // The transaction that lost passes when it is run again, as an application's loop would run it.
    db.transaction(|tx| {
        tx.execute(update, params![1])?;
        tx.execute(update, params![2])
    })?;
    let counts = db.query_map("SELECT n FROM keratine_lock ORDER BY id", params![], |row| row.get::<i64>("n"))?;
    assert_eq!(counts, vec![2, 2]);
    // A victim that swallows the error and goes on: its transaction is gone, so nothing after it is written.
    for nested in [false, true] {
        let victim = deadlock(db, nested, |tx, error| {
            assert_eq!(error.code(), Some(1213));
            let after = tx.execute("INSERT INTO keratine_lock (id, n) VALUES (?, ?)", params![3, 0]);
            println!("a statement after the deadlock, in the same transaction: {:?}", after);
            Ok(0)
        })?;
        println!("a victim that goes on (in a savepoint: {}): its transaction failed: {}", nested, victim);
        assert!(victim.is_concurrency_failure());
        let ids = db.query_map("SELECT id FROM keratine_lock ORDER BY id", params![], |row| row.get::<i64>("id"))?;
        assert_eq!(ids, vec![1, 2]);
    }
    let counts = db.query_map("SELECT n FROM keratine_lock ORDER BY id", params![], |row| row.get::<i64>("n"))?;
    assert_eq!(counts, vec![4, 4]);
    // A lock wait that runs out: the second connection waits a second for the row that the transaction holds.
    let waited: Result<(), DbError> = db.transaction(|tx| {
        tx.execute(update, params![2])?;
        let mut waiting = db.connection()?;
        waiting.execute_batch("SET SESSION innodb_lock_wait_timeout = 1")?;
        let timed_out = waiting.execute(update, params![2]).unwrap_err();
        waiting.execute_batch("SET SESSION innodb_lock_wait_timeout = DEFAULT")?;
        println!("lock wait timeout: {:?}: {}", timed_out.kind(), timed_out);
        assert!(timed_out.is_concurrency_failure());
        assert_eq!(timed_out.code(), Some(1205));
        Ok(())
    });
    waited?;

    // At REPEATABLE READ, a row that another transaction changed since the first read: MySQL lets the later update
    // through, and MariaDB with innodb_snapshot_isolation refuses it, with 1020.
    let stale: Result<u64, DbError> = db.transaction_with(TransactionOptions::new().isolation(Isolation::RepeatableRead), |tx| {
        tx.query("SELECT n FROM keratine_lock WHERE id = ?", params![1])?;
        db.execute(update, params![1])?;
        tx.execute(update, params![1])
    });
    match stale {
        Ok(_) => println!("a row changed since it was read: the server let the later update through"),
        Err(stale) => {
            println!("a row changed since it was read: {:?}: {}", stale.kind(), stale);
            assert!(stale.is_concurrency_failure());
            assert_eq!(stale.code(), Some(1020));
        }
    }
    db.execute_batch("DROP TABLE keratine_lock")
}

/// Statements that the server answers later than `hasty`'s `read_timeout` of a second, since they wait for a row that
/// another transaction holds: the caller gets an error in time, and the server runs the statement to its end all the
/// same, which stays if the statement was on its own, and is rolled back if it was in a transaction.
fn read_timeouts(db: &Database, hasty: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_silent; CREATE TABLE keratine_silent (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)")?;
    db.execute_many("INSERT INTO keratine_silent (id, n) VALUES (?, ?)", &[vec![Value::Int(1), Value::Int(0)], vec![Value::Int(2), Value::Int(0)]])?;
    let update = "UPDATE keratine_silent SET n = n + 1 WHERE id = ?";
    let counts = || db.query_map("SELECT n FROM keratine_silent ORDER BY id", params![], |row| row.get::<i64>("n"));
    let late = |waits: &dyn Fn() -> Result<u64, DbError>| -> Result<(), DbError> {
        db.transaction(|tx| {
            tx.query("SELECT n FROM keratine_silent WHERE id = ? FOR UPDATE", params![1])?;
            let started = Instant::now();
            let lost = waits().unwrap_err();
            let took = started.elapsed();
            println!("read_timeout=1: {:?} after {:?}: {}", lost.kind(), took, lost);
            assert_eq!(lost.kind(), ErrorKind::Connection);
            assert!(lost.message().contains("sent nothing for 1 s (read_timeout)"));
            assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5));
            Ok(())
        })?;
        // The pool closed that connection, and the next caller gets a new one.
        assert_eq!(hasty.query("SELECT 1 AS n", params![])?[0].get::<i64>("n")?, 1);
        Ok(())
    };
    late(&|| hasty.execute(update, params![1]))?;
    let released = Instant::now();
    while counts()? != vec![1, 0] {
        assert!(released.elapsed() < Duration::from_secs(5), "the statement that was given up never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
    late(&|| hasty.transaction(|tx| {
        tx.execute(update, params![2])?;
        tx.execute(update, params![1])
    }))?;
    // The transaction that was given up holds row 2 until the server ends it.
    db.query("SELECT n FROM keratine_silent WHERE id = ? FOR UPDATE", params![2])?;
    assert_eq!(counts()?, vec![1, 0]);
    // A parameter that goes in many parts, each of which has the second, reaches a server that takes it.
    let large = [Value::Blob(vec![7u8; 8 << 20])];
    assert_eq!(hasty.query("SELECT LENGTH(?) AS n", &large[..])?[0].get::<i64>("n")?, 8 << 20);
    println!("a parameter of 8 MiB went out under read_timeout=1");
    println!("given up by read_timeout: the statement on its own was still run, and the transaction rolled back");
    db.execute_batch("DROP TABLE keratine_silent")
}

/// Transactions that statements outside `transaction` left open: the pool rolls each back, so the next caller of a pool
/// of one commits by itself, which another connection sees.
fn left_open(options: &MySqlOptions) -> Result<(), DbError> {
    let db = options.clone().pool(1);
    let other = options.clone().pool(1);
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_left; DROP PROCEDURE IF EXISTS keratine_opens;
         CREATE TABLE keratine_left (id BIGINT PRIMARY KEY)",
    )?;
    db.execute(
        "CREATE PROCEDURE keratine_opens() BEGIN START TRANSACTION; INSERT INTO keratine_left VALUES (1); INSERT INTO keratine_left VALUES (1); END",
        params![],
    )?;
    let session = |db: &Database| db.query_one("SELECT CONNECTION_ID() AS id", params![])?.ok_or_else(|| DbError::statement("no id"))?.get::<i64>("id");
    let first = session(&db)?;
    let script = "BEGIN; INSERT INTO keratine_left VALUES (1); INSERT INTO keratine_left VALUES (1); COMMIT";
    let mut next = 100;
    let mut found_none = |label: &str| -> Result<(), DbError> {
        next += 1;
        db.execute("INSERT INTO keratine_left VALUES (?)", params![next])?;
        let ids = other.query_map("SELECT id FROM keratine_left ORDER BY id", params![], |row| row.get::<i64>("id"))?;
        println!("after {}: another connection sees {:?}", label, ids);
        assert_eq!(ids, (101..=next).collect::<Vec<i64>>());
        Ok(())
    };
    assert!(db.execute_batch(script).unwrap_err().is_unique_violation());
    found_none("a script that failed before its COMMIT")?;
    assert!(db.execute("CALL keratine_opens()", params![]).unwrap_err().is_unique_violation());
    found_none("a procedure that failed in its transaction")?;
    db.execute("BEGIN", params![])?;
    found_none("a BEGIN alone")?;
    db.execute_batch("BEGIN; INSERT INTO keratine_left VALUES (1)")?;
    found_none("a script without its COMMIT")?;
    // Rolled back each time, and not closed.
    assert_eq!(session(&db)?, first);
    db.execute_batch("DROP TABLE keratine_left; DROP PROCEDURE keratine_opens")
}

/// What a transaction and a statement cost in round trips, by the session's own counters, on a pool of one.
fn round_trips(options: &MySqlOptions) -> Result<(), DbError> {
    let db = options.clone().pool(1);
    let counter = |name: &str| -> Result<i64, DbError> {
        let row = db.query_one(&format!("SHOW SESSION STATUS LIKE '{}'", name), params![])?.ok_or_else(|| DbError::statement(name))?;
        row.get::<String>("Value")?.parse().map_err(|_| DbError::statement(&format!("{} isn't a number", name)))
    };
    // Com_admin_commands counts COM_PING, which the pool sends only to a connection that has rested.
    let before = (counter("Com_admin_commands")?, counter("Com_set_option")?, counter("Com_begin")?, counter("Com_commit")?);
    for _ in 0..50 {
        db.query_one("SELECT 1 AS n", params![])?;
    }
    db.transaction(|tx| tx.query_one("SELECT 1 AS n", params![]))?;
    let after = (counter("Com_admin_commands")?, counter("Com_set_option")?, counter("Com_begin")?, counter("Com_commit")?);
    println!("50 statements and a transaction: {} pings, {} COM_SET_OPTION, {} BEGIN, {} COMMIT", after.0 - before.0, after.1 - before.1, after.2 - before.2, after.3 - before.3);
    assert_eq!((after.0 - before.0, after.1 - before.1, after.2 - before.2, after.3 - before.3), (0, 0, 1, 1));
    Ok(())
}

/// What the pool's check of a resting connection costs: the same statements with a check at every use, and with the
/// default, which skips it for a connection that came back less than half a second ago.
fn pool_checks(options: &MySqlOptions) -> Result<(), DbError> {
    for (label, interval) in [("checked at every use", Duration::ZERO), ("checked after a rest", PoolConfig::default().validation_interval)] {
        let db = Database::new(options.clone(), PoolConfig { max_connections: 1, validation_interval: interval, ..PoolConfig::default() });
        db.query_one("SELECT 1 AS n", params![])?;
        let started = Instant::now();
        for _ in 0..2000 {
            db.query_one("SELECT 1 AS n", params![])?;
        }
        println!("2000 statements through the pool, {}: {:?}", label, started.elapsed());
    }
    Ok(())
}

/// Batches, rewritten and not, and results read a row at a time, by streaming and from a cursor.
fn large(options: &MySqlOptions) -> Result<(), DbError> {
    let mut one = options.clone().open()?;
    one.execute_batch("DROP TABLE IF EXISTS keratine_large; CREATE TABLE keratine_large (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL, done BOOLEAN NOT NULL)")?;
    let insert = "INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?)";
    let rows = |from: i64, to: i64| -> Vec<Vec<Value>> {
        (from..=to).map(|i| vec![Value::Int(i), Value::from(format!("row {}", i)), Value::from(i % 2 == 0)]).collect()
    };

    let before = status(&mut one, "Com_stmt_execute")?;
    let started = Instant::now();
    assert_eq!(one.execute_many(insert, &rows(1, 2000))?, 2000);
    println!("execute_many, a row at a time: 2000 rows in {:?}, {} executions", started.elapsed(), status(&mut one, "Com_stmt_execute")? - before);

    let mut rewriting = options.clone().rewrite_batched_statements(true).open()?;
    let before = status(&mut rewriting, "Com_stmt_execute")?;
    let started = Instant::now();
    assert_eq!(rewriting.execute_many(insert, &rows(2001, 100_000))?, 98_000);
    let executions = status(&mut rewriting, "Com_stmt_execute")? - before;
    println!("execute_many, rewritten: 98000 rows in {:?}, {} executions", started.elapsed(), executions);
    // 65,535 parameters at most: 21,845 rows of three for each statement.
    assert_eq!(executions, 5);
    let upsert = "INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE name = VALUES(name)";
    assert_eq!(rewriting.execute_many(upsert, &[vec![Value::Int(1), Value::from("again"), Value::from(false)], vec![Value::Int(100_001), Value::from("new"), Value::from(false)]])?, 3);
    // UPDATE isn't rewritten; it runs a row at a time.
    let updates: Vec<Vec<Value>> = (1..=10i64).map(|i| vec![Value::from(format!("changed {}", i)), Value::Int(i)]).collect();
    assert_eq!(rewriting.execute_many("UPDATE keratine_large SET name = ? WHERE id = ?", &updates)?, 10);
    let duplicate = rewriting.execute_many(insert, &[vec![Value::Int(200_000), Value::from("x"), Value::from(false)], vec![Value::Int(5), Value::from("x"), Value::from(false)]]).unwrap_err();
    assert!(duplicate.is_unique_violation());

    let sql = "SELECT id, name, done FROM keratine_large WHERE id > ? ORDER BY id";
    let total: i64 = 100_001;
    for fetch in [Fetch::Stream, Fetch::Cursor(1000), Fetch::Cursor(7)] {
        let fetches = status(&mut one, "Com_stmt_fetch")?;
        let started = Instant::now();
        let mut sum = 0i64;
        let count = one.query_each(sql, params![0], fetch, &mut |row| {
            sum += row.get::<i64>("id")?;
            Ok(())
        })?;
        let fetched = status(&mut one, "Com_stmt_fetch")? - fetches;
        println!("query_each {:?}: {} rows in {:?}, {} fetches", fetch, count, started.elapsed(), fetched);
        assert_eq!((count as i64, sum), (total, total * (total + 1) / 2));
        if let Fetch::Cursor(size) = fetch {
            assert!(fetched >= total / size as i64, "{} fetches", fetched);
        } else {
            assert_eq!(fetched, 0);
        }
    }
    // Without parameters, a cursor still needs a prepared statement; the text protocol streams.
    let mut cursor = options.clone().fetch_size(500).open()?;
    assert_eq!(cursor.query_each("SELECT id FROM keratine_large", &[], Fetch::Configured, &mut |_| Ok(()))?, total as u64);
    assert!(status(&mut cursor, "Com_stmt_fetch")? >= total / 500);
    // A callback that stops early leaves the connection in step.
    for fetch in [Fetch::Stream, Fetch::Cursor(100)] {
        let mut seen = 0;
        let stopped = one
            .query_each(sql, params![0], fetch, &mut |_| {
                seen += 1;
                if seen == 250 { Err(DbError::statement("enough")) } else { Ok(()) }
            })
            .unwrap_err();
        assert_eq!((stopped.message(), seen), ("enough", 250));
        assert_eq!(one.query("SELECT 1 AS n", params![])?[0].get::<i64>("n")?, 1);
    }
    // A statement that returns no rows opens no cursor.
    assert_eq!(one.query_each("DELETE FROM keratine_large WHERE id = ?", params![1], Fetch::Cursor(10), &mut |_| Ok(()))?, 0);
    one.execute_batch("DROP TABLE keratine_large")?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.len() > 2 {
        eprintln!("usage: live_check mysql://user:password@host:port/database [server-key.pem]");
        std::process::exit(2);
    }
    let key = match args.get(1) {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(pem) => Some(pem),
            Err(error) => {
                eprintln!("cannot read {}: {}", path, error);
                std::process::exit(2);
            }
        },
        None => None,
    };
    if let Err(error) = check(&args[0], key.as_deref()) {
        eprintln!("failed: {}", error);
        std::process::exit(1);
    }
}
