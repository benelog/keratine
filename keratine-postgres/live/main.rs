//! Runs the PostgreSQL driver against a live server, given as a URL: creates a table, writes, reads and drops it,
//! with the same SQL, `?` placeholders included, that the other drivers take.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use keratine_db::{named_params, params, Connection, Database, DbError, Drivers, ErrorKind, Fetch, Isolation, PoolConfig, PooledConnection, TransactionOptions, Value};
use keratine_postgres::{PostgresConnection, PostgresDriver, PostgresOptions};

/// How many times this session's connection parsed a statement that it named, as the server shows them.
fn named_statements(connection: &mut PostgresConnection) -> Result<i64, DbError> {
    let rows = connection.query("SELECT count(*) AS n FROM pg_prepared_statements WHERE name LIKE 'keratine_%'", &[])?;
    rows.first().ok_or_else(|| DbError::statement("no count"))?.get::<i64>("n")
}

fn check(url: &str) -> Result<(), DbError> {
    let options = PostgresOptions::from_url(url)?;
    // On one connection, a statement used twice is parsed once and kept, and with no cache, kept never.
    for (cache, expected) in [(64usize, 2i64), (0, 0)] {
        let mut one = options.clone().statement_cache(cache).open()?;
        for n in 0..2i64 {
            let rows = one.query("SELECT ? + 1 AS n", params![n])?;
            assert_eq!(rows[0].get::<i64>("n")?, n + 1);
        }
        // The count's own statement is kept too, when the cache is on.
        let kept = named_statements(&mut one)?;
        println!("statement_cache={}: {} statement(s) kept, server {}, TLS {:?}", cache, kept, one.server_version(), one.tls_cipher_suite());
        assert_eq!(kept, expected);
    }

    // The URL alone picks the driver, as it would among SQLite and MySQL too.
    let db = Drivers::new().with(PostgresDriver).open(url, PoolConfig { max_connections: 4, ..PoolConfig::default() })?;
    println!("target {:?}", db.target());
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_check;
         CREATE TABLE keratine_check (
             id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
             name VARCHAR(100) NOT NULL UNIQUE,
             done BOOLEAN NOT NULL DEFAULT FALSE,
             score DOUBLE PRECISION,
             amount NUMERIC(10, 2),
             data BYTEA,
             made TIMESTAMP(6),
             small SMALLINT
         )",
    )?;
    let first = db.insert(
        "INSERT INTO keratine_check (name, done, score, amount, data, made, small) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params!["한글 이름 'quoted' ?", true, 2.5, "12.34", vec![0u8, 255], "2026-03-09 14:05:06.123456", -3],
        "id",
    )?;
    let second = db.insert("INSERT INTO keratine_check (name) VALUES (?);", params!["second"], "id")?;
    println!("inserted ids {} and {}", first, second);
    assert_eq!(second, first + 1);

    let duplicate = db.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["second"]).unwrap_err();
    assert_eq!(duplicate.kind(), ErrorKind::UniqueViolation);
    println!("duplicate refused: {}", duplicate);

    let rows = db.query("SELECT * FROM keratine_check WHERE id >= ? AND name <> '?' ORDER BY id", params![0])?;
    for row in &rows {
        let values: Vec<String> = row.values().iter().map(|value| format!("{:?}", value)).collect();
        println!("{}", values.join(" | "));
    }
    let row = &rows[0];
    assert_eq!(row.get::<String>("name")?, "한글 이름 'quoted' ?");
    assert!(row.get::<bool>("done")?);
    assert_eq!(row.get::<f64>("score")?, 2.5);
    assert_eq!(row.get::<String>("amount")?, "12.34");
    assert_eq!(row.get::<Vec<u8>>("data")?, vec![0u8, 255]);
    assert_eq!(row.get::<String>("made")?, "2026-03-09 14:05:06.123456");
    assert_eq!(row.get::<i64>("small")?, -3);
    assert_eq!(rows[1].get::<Option<f64>>("score")?, None);
    assert!(!rows[1].get::<bool>("done")?);

    let changed = db.execute("UPDATE keratine_check SET done = ? WHERE done = ?", params![true, false])?;
    assert_eq!(changed, 1);

    // A failed transaction rolls back, and the connection serves the next statement.
    let failed: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["third"])?;
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["second"])?;
        Ok(())
    });
    assert!(failed.unwrap_err().is_unique_violation());
    let count = db.query_one("SELECT count(*) AS n FROM keratine_check", params![])?.unwrap().get::<i64>("n")?;
    assert_eq!(count, 2);

    // Two statements in one call are refused outside execute_batch.
    let stacked = db.execute("DELETE FROM keratine_check; DROP TABLE keratine_check", params![]).unwrap_err();
    println!("stacked statements refused: {}", stacked);
    assert_eq!(stacked.kind(), ErrorKind::Statement);
    let missing = db.query("SELECT nothing FROM keratine_check", params![]).unwrap_err();
    assert_eq!(missing.sql_state(), Some("42703"));
    assert_eq!(db.query("SELECT ?::text AS t", params![Value::Null])?[0].get::<Option<String>>("t")?, None);

    db.execute_batch("DROP TABLE keratine_check")?;
    println!("pool {:?}", db.state());
    transactions(&db)?;
    aborted(&db)?;
    commented_inserts(&db)?;
    returning_inserts(&db)?;
    integer_keys(&db)?;
    copies(&options)?;
    left_open(url)?;
    concurrency(&db)?;
    pool_checks(url)?;
    let separator = if url.contains('?') { '&' } else { '?' };
    let hasty = format!("{}{}connect_timeout=5&read_timeout=1", url, separator);
    read_timeouts(&db, &Drivers::new().with(PostgresDriver).open(&hasty, PoolConfig { max_connections: 1, ..PoolConfig::default() })?)?;
    large(&db, url)
}

/// What the pool's check of a resting connection costs: the same statements with a check at every use, and with the
/// default, which skips it for a connection that came back less than half a second ago.
fn pool_checks(url: &str) -> Result<(), DbError> {
    for (label, interval) in [("checked at every use", Duration::ZERO), ("checked after a rest", PoolConfig::default().validation_interval)] {
        let db = Drivers::new().with(PostgresDriver).open(url, PoolConfig { max_connections: 1, validation_interval: interval, ..PoolConfig::default() })?;
        db.query_one("SELECT 1 AS n", params![])?;
        let started = Instant::now();
        for _ in 0..2000 {
            db.query_one("SELECT 1 AS n", params![])?;
        }
        println!("2000 statements through the pool, {}: {:?}", label, started.elapsed());
    }
    Ok(())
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
    assert_eq!(refused.sql_state(), Some("25006"));
    assert_eq!(db.transaction_with(read_only, |tx| count(tx))?, 4);
    db.execute(insert, params![21, "written after"])?;
    db.execute_batch("DROP TABLE keratine_tx")
}

/// Transactions that lose to another one, each of which has to come back as `ErrorKind::Concurrency`.
fn concurrency(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_lock; CREATE TABLE keratine_lock (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)")?;
    db.execute_many("INSERT INTO keratine_lock (id, n) VALUES (?, ?)", &[vec![Value::Int(1), Value::Int(0)], vec![Value::Int(2), Value::Int(0)]])?;
    let update = "UPDATE keratine_lock SET n = n + 1 WHERE id = ?";

    // A deadlock: each of two transactions holds one row and wants the other's, and the server ends one of them.
    let holds_second = Arc::new(AtomicBool::new(false));
    let other = db.clone();
    let flag = holds_second.clone();
    let second = std::thread::spawn(move || -> Result<u64, DbError> {
        other.transaction(|tx| {
            tx.execute(update, params![2])?;
            flag.store(true, Ordering::SeqCst);
            tx.execute(update, params![1])
        })
    });
    let first: Result<u64, DbError> = db.transaction(|tx| {
        tx.execute(update, params![1])?;
        while !holds_second.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        tx.execute(update, params![2])
    });
    let second = second.join().unwrap();
    let victim = match (first, second) {
        (Err(victim), Ok(_)) | (Ok(_), Err(victim)) => victim,
        (Ok(_), Ok(_)) => return Err(DbError::statement("both transactions of the deadlock passed")),
        (Err(first), Err(second)) => return Err(DbError::statement(&format!("both transactions of the deadlock failed: {}; {}", first, second))),
    };
    println!("deadlock: one transaction passed, and the other got {:?}: {}", victim.kind(), victim);
    assert!(victim.is_concurrency_failure());
    assert_eq!(victim.sql_state(), Some("40P01"));
    // The transaction that lost passes when it is run again, as an application's loop would run it.
    db.transaction(|tx| {
        tx.execute(update, params![1])?;
        tx.execute(update, params![2])
    })?;
    let counts = db.query_map("SELECT n FROM keratine_lock ORDER BY id", params![], |row| row.get::<i64>("n"))?;
    assert_eq!(counts, vec![2, 2]);
    // A serialization failure: at REPEATABLE READ, a row that another transaction changed since the first read.
    let stale: Result<u64, DbError> = db.transaction_with(TransactionOptions::new().isolation(Isolation::RepeatableRead), |tx| {
        tx.query("SELECT n FROM keratine_lock WHERE id = ?", params![1])?;
        db.execute(update, params![1])?;
        tx.execute(update, params![1])
    });
    let stale = stale.unwrap_err();
    println!("serialization failure: {:?}: {}", stale.kind(), stale);
    assert!(stale.is_concurrency_failure());
    assert_eq!(stale.sql_state(), Some("40001"));

    // A lock that isn't free, asked for with NOWAIT.
    let locked: Result<usize, DbError> = db.transaction(|tx| {
        tx.execute(update, params![2])?;
        let refused = db.query("SELECT n FROM keratine_lock WHERE id = ? FOR UPDATE NOWAIT", params![2]).unwrap_err();
        println!("lock not available: {:?}: {}", refused.kind(), refused);
        assert!(refused.is_concurrency_failure());
        assert_eq!(refused.sql_state(), Some("55P03"));
        Ok(0)
    });
    locked?;
    db.execute_batch("DROP TABLE keratine_lock")
}

/// A transaction that an error aborted can't be committed, and says so.
fn aborted(db: &Database) -> Result<(), DbError> {
    let swallowed: Result<(), DbError> = db.transaction(|tx| {
        let _ = tx.query("SELECT nothing", params![]);
        Ok(())
    });
    let swallowed = swallowed.unwrap_err();
    println!("an aborted transaction's COMMIT: {}", swallowed);
    assert_eq!(swallowed.sql_state(), Some("25P02"));
    assert_eq!(db.query_one("SELECT 1 AS n", params![])?.unwrap().get::<i64>("n")?, 1);
    Ok(())
}

/// `insert` of SQL that ends in a comment, or in a `;` and one: each adds its row and returns that row's id.
fn commented_inserts(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_noted; CREATE TABLE keratine_noted (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT NOT NULL)")?;
    let mut expected = 0;
    for end in [" -- note", " /* note; */", "; -- note", " /* one */ ; /* two; */ -- three;\n", " -- note\r;"] {
        let id = db.insert(&format!("INSERT INTO keratine_noted (name) VALUES (?){}", end), params![end], "id");
        let rows = db.query_one("SELECT count(*) AS n FROM keratine_noted", params![])?.unwrap().get::<i64>("n")?;
        println!("insert ending in {:?}: {:?}, with {} row(s) in the table", end, id, rows);
        expected += 1;
        assert_eq!((id?, rows), (expected, expected));
    }
    db.execute_batch("DROP TABLE keratine_noted")
}

/// `insert` of SQL with a `RETURNING` of its own, and of SQL that has the word where it is no clause: each adds its row
/// and returns that row's id, and not the first thing that its own clause returns.
fn returning_inserts(db: &Database) -> Result<(), DbError> {
    // The ids start at 1000 and the notes' at 1, so that no other column or table gives the right number.
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_returned, keratine_log;
         CREATE TABLE keratine_returned (n INT NOT NULL DEFAULT 7, name TEXT NOT NULL UNIQUE, id BIGINT GENERATED ALWAYS AS IDENTITY (START 1000) PRIMARY KEY, more INT);
         CREATE TABLE keratine_log (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT NOT NULL)",
    )?;
    let logged = "WITH logged AS (INSERT INTO keratine_log (name) VALUES (?) RETURNING id, name) INSERT INTO keratine_returned (name) SELECT name FROM logged";
    let plain = "INSERT INTO keratine_returned (name) VALUES (?)";
    let statements = [
        format!("{} RETURNING n", plain),
        format!("{} returning n, lower(name);", plain),
        format!("{} RETURNING n -- note", plain),
        format!("{} RETURNING n /* RETURNING */ ; -- note", plain),
        format!("{} RETURNING id", plain),
        format!("{} RETURNING *", plain),
        format!("{} RETURNING n AS id", plain),
        format!("{} RETURNING n AS returning", plain),
        String::from(logged),
        format!("{} RETURNING n", logged),
        format!("{} RETURNING * -- note", logged),
        String::from("INSERT INTO keratine_returned (name) SELECT ?::text || ' RETURNING n'"),
        String::from("INSERT INTO keratine_returned (name) SELECT r.returning FROM (SELECT ?::text AS returning) AS r"),
        String::from("INSERT INTO keratine_returned (name) SELECT \"returning\" /* RETURNING n */ FROM (SELECT ?::text) AS r(\"returning\") RETURNING n"),
        String::from("INSERT INTO keratine_returned (name, n) SELECT ?::text, 1. RETURNING n"),
    ];
    let mut expected = 999;
    for (at, sql) in statements.iter().enumerate() {
        let id = db.insert(sql, params![format!("Row {}", at)], "id");
        println!("insert by {:?}: {:?}", sql, id);
        expected += 1;
        let newest = db.query_one("SELECT max(id) AS id, count(*) AS n FROM keratine_returned", params![])?.unwrap();
        assert_eq!((id?, newest.get::<i64>("id")?, newest.get::<i64>("n")?), (expected, expected, at as i64 + 1));
    }
    // An upsert returns the row that it updated.
    let upsert = "INSERT INTO keratine_returned (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET n = 8 RETURNING n";
    assert_eq!(db.insert(upsert, params!["Row 0"], "id")?, 1000);
    // Of several rows it returns the first one's id (#127).
    let first = db.insert("INSERT INTO keratine_log (name) VALUES (?), (?), (?)", params!["a", "b", "c"], "id")?;
    assert_eq!(first + 2, db.query_one("SELECT max(id) AS id FROM keratine_log", params![])?.unwrap().get::<i64>("id")?);
    db.execute_batch("DROP TABLE keratine_returned, keratine_log")
}

/// `insert` with a key that is no integer: the server refuses it before a row is added or changed (#128). A key of each
/// integer type, and of a domain over one, comes back as it is.
fn integer_keys(db: &Database) -> Result<(), DbError> {
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_keyed; DROP DOMAIN IF EXISTS keratine_id;
         CREATE DOMAIN keratine_id AS BIGINT;
         CREATE TABLE keratine_keyed (
             big BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, small SMALLINT DEFAULT -5, plain INT DEFAULT 2147483647, own keratine_id DEFAULT -9223372036854775808,
             code UUID DEFAULT gen_random_uuid(), name TEXT UNIQUE, digits TEXT DEFAULT '12', amount NUMERIC DEFAULT 5, seen INT DEFAULT 1)",
    )?;
    let insert = "INSERT INTO keratine_keyed (name) VALUES (?)";
    let upsert = "INSERT INTO keratine_keyed (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = 2";
    for (at, (key, expected)) in [("big", 1), ("small", -5), ("plain", i32::MAX as i64), ("own", i64::MIN)].into_iter().enumerate() {
        assert_eq!(db.insert(insert, params![format!("row {}", at)], key)?, expected);
    }
    for key in ["code", "name", "digits", "amount", "nokey"] {
        for (sql, name) in [(insert, "new"), (upsert, "new"), (upsert, "row 0")] {
            let refused = db.insert(sql, params![name], key).unwrap_err();
            println!("insert with the key {}: {}", key, refused);
            assert_eq!((refused.kind(), refused.sql_state()), (ErrorKind::Statement, Some(if key == "nokey" { "42703" } else { "42883" })));
            assert!(key == "nokey" || refused.message().contains("no row was added or changed"));
        }
    }
    let held = db.query_one("SELECT count(*) AS n, sum(seen) AS seen FROM keratine_keyed", params![])?.unwrap();
    assert_eq!((held.get::<i64>("n")?, held.get::<i64>("seen")?), (4, 4));
    // A NULL has the column's type, so its row is there with the error.
    let null = db.insert("INSERT INTO keratine_keyed (small) VALUES (NULL)", params![], "small").unwrap_err();
    println!("insert with a key that is NULL: {}", null);
    db.execute_batch("DROP TABLE keratine_keyed; DROP DOMAIN keratine_id")
}

/// COPY to and from the client, which the driver refuses or drops, on each path that runs a statement: the error comes
/// back, the transaction status is right, and the statements after it on the connection get their own rows. A view
/// can't be copied into, which the server says after it has asked for the data and before it reads any.
fn copies(options: &PostgresOptions) -> Result<(), DbError> {
    // A server that waits for the driver, as the driver waits for it, ends the check here.
    let options = options.clone().read_timeout(Duration::from_secs(5));
    let mut setup = options.open()?;
    setup.execute_batch(
        "DROP TABLE IF EXISTS keratine_copy CASCADE; CREATE TABLE keratine_copy (id BIGINT); CREATE VIEW keratine_copied AS SELECT id FROM keratine_copy",
    )?;
    type Path = fn(&mut PostgresConnection, &str) -> Result<(), DbError>;
    let paths: [(&str, Path); 7] = [
        ("execute", |one, sql| one.execute(sql, &[]).map(|_| ())),
        ("query", |one, sql| one.query(sql, &[]).map(|_| ())),
        ("query_each, streamed", |one, sql| one.query_each(sql, &[], Fetch::Stream, &mut |_| Ok(())).map(|_| ())),
        ("query_each, 10 at a time", |one, sql| one.query_each(sql, &[], Fetch::Cursor(10), &mut |_| Ok(())).map(|_| ())),
        ("execute_many, once", |one, sql| one.execute_many(sql, &[vec![]]).map(|_| ())),
        ("execute_many, three times", |one, sql| one.execute_many(sql, &[vec![], vec![], vec![]]).map(|_| ())),
        ("execute_batch", |one, sql| one.execute_batch(sql)),
    ];
    for (label, path) in paths {
        for sql in ["COPY keratine_copy FROM STDIN", "/* a comment */ copy keratine_copied FROM STDIN", "COPY keratine_copy TO STDOUT"] {
            let mut one = options.open()?;
            let mut next = 0i64;
            // Two statements, since one ReadyForQuery too many shows at the second.
            let mut in_step = |one: &mut PostgresConnection, open: bool| -> Result<(), DbError> {
                assert_eq!(one.in_transaction()?, Some(open));
                if open {
                    one.execute_batch("ROLLBACK")?;
                }
                for _ in 0..2 {
                    next += 1;
                    let rows = one.query("SELECT ?::bigint AS n", params![next])?;
                    assert_eq!(rows.iter().map(|row| row.get::<i64>("n")).collect::<Result<Vec<i64>, DbError>>()?, vec![next]);
                    assert_eq!(one.in_transaction()?, Some(false));
                }
                Ok(())
            };
            for in_transaction in [false, true] {
                if in_transaction {
                    one.execute_batch("BEGIN")?;
                }
                let started = Instant::now();
                let outcome = path(&mut one, sql);
                println!("{} of {:?}, in a transaction: {}: {:?} in {:?}", label, sql, in_transaction, outcome, started.elapsed());
                match outcome {
                    Ok(()) => assert!(sql.ends_with("STDOUT")),
                    Err(error) => {
                        assert!(sql.ends_with("STDIN"));
                        assert_eq!(error.kind(), ErrorKind::Statement);
                        let expected = if sql.contains("keratine_copied") { "42809" } else { "57014" };
                        assert_eq!(error.sql_state(), Some(expected));
                    }
                }
                in_step(&mut one, in_transaction)?;
            }
        }
    }
    setup.execute_batch("DROP TABLE keratine_copy CASCADE")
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
    assert_eq!(hasty.query("SELECT octet_length(?::bytea) AS n", &large[..])?[0].get::<i64>("n")?, 8 << 20);
    println!("a parameter of 8 MiB went out under read_timeout=1");
    println!("given up by read_timeout: the statement on its own was still run, and the transaction rolled back");
    db.execute_batch("DROP TABLE keratine_silent")
}

/// Transactions that statements outside `transaction` left open: the pool rolls each back, so the next caller of a pool
/// of one runs its statement, and commits it, which another connection sees.
fn left_open(url: &str) -> Result<(), DbError> {
    let one = PoolConfig { max_connections: 1, ..PoolConfig::default() };
    let db = Drivers::new().with(PostgresDriver).open(url, one.clone())?;
    let other = Drivers::new().with(PostgresDriver).open(url, one)?;
    db.execute_batch("DROP TABLE IF EXISTS keratine_left; CREATE TABLE keratine_left (id BIGINT PRIMARY KEY)")?;
    let session = |db: &Database| db.query_one("SELECT pg_backend_pid() AS id", params![])?.ok_or_else(|| DbError::statement("no id"))?.get::<i64>("id");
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
    db.execute("BEGIN", params![])?;
    found_none("a BEGIN alone")?;
    db.execute_batch("BEGIN; INSERT INTO keratine_left VALUES (1)")?;
    found_none("a script without its COMMIT")?;
    // Rolled back each time, and not closed.
    assert_eq!(session(&db)?, first);
    db.execute_batch("DROP TABLE keratine_left")
}

/// Batches, and results read a row at a time, by streaming and with a fetch size.
fn large(db: &Database, url: &str) -> Result<(), DbError> {
    db.execute_batch("DROP TABLE IF EXISTS keratine_large; CREATE TABLE keratine_large (id BIGINT PRIMARY KEY, name TEXT NOT NULL, done BOOLEAN NOT NULL)")?;
    let batch: Vec<Vec<Value>> = (1..=20_000i64).map(|i| vec![Value::Int(i), Value::from(format!("row {}", i)), Value::from(i % 2 == 0)]).collect();
    let started = Instant::now();
    let added = db.execute_many("INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?)", &batch)?;
    println!("execute_many: {} rows in {:?}", added, started.elapsed());
    assert_eq!(added, 20_000);
    let started = Instant::now();
    for params in &batch[..1000] {
        db.execute("UPDATE keratine_large SET name = ? WHERE id = ?", &[params[1].clone(), params[0].clone()])?;
    }
    println!("one at a time: 1000 rows in {:?}", started.elapsed());
    let updates: Vec<Vec<Value>> = (1..=1000i64).map(|i| vec![Value::from(format!("changed {}", i)), Value::Int(i)]).collect();
    let started = Instant::now();
    assert_eq!(db.execute_many("UPDATE keratine_large SET name = ? WHERE id = ?", &updates)?, 1000);
    println!("execute_many: 1000 updates in {:?}", started.elapsed());

    // A batch that fails part way changes nothing, outside a transaction too.
    let mut failing: Vec<Vec<Value>> = (30_001..=30_100i64).map(|i| vec![Value::Int(i), Value::from("x"), Value::from(false)]).collect();
    failing.push(vec![Value::Int(1), Value::from("duplicate"), Value::from(false)]);
    let refused = db.execute_many("INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?)", &failing).unwrap_err();
    assert!(refused.is_unique_violation());
    let count = db.query_one("SELECT count(*) AS n FROM keratine_large", params![])?.unwrap().get::<i64>("n")?;
    assert_eq!(count, 20_000);

    // Rewritten into statements of many rows, in one transaction, with an upsert.
    let separator = if url.contains('?') { '&' } else { '?' };
    let rewriting = Drivers::new().with(PostgresDriver).open(&format!("{}{}rewrite_batched_inserts=true", url, separator), PoolConfig::default())?;
    let more: Vec<Vec<Value>> = (40_001..=60_000i64).map(|i| vec![Value::Int(i), Value::from(format!("row {}", i)), Value::from(true)]).collect();
    let started = Instant::now();
    assert_eq!(rewriting.execute_many("INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?)", &more)?, 20_000);
    println!("execute_many, rewritten: 20000 rows in {:?}", started.elapsed());
    let upsert = "INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?) ON CONFLICT (id) DO UPDATE SET name = excluded.name";
    assert_eq!(rewriting.execute_many(upsert, &[vec![Value::Int(1), Value::from("again"), Value::from(false)], vec![Value::Int(70_000), Value::from("new"), Value::from(false)]])?, 2);
    let mut failing = more[..5].to_vec();
    failing.insert(0, vec![Value::Int(80_000), Value::from("x"), Value::from(false)]);
    assert!(rewriting.execute_many("INSERT INTO keratine_large (id, name, done) VALUES (?, ?, ?)", &failing).unwrap_err().is_unique_violation());
    assert_eq!(rewriting.query_one("SELECT count(*) AS n FROM keratine_large", params![])?.unwrap().get::<i64>("n")?, 40_001);
    rewriting.execute_batch("DELETE FROM keratine_large WHERE id > 20000")?;

    let sql = "SELECT id, name, done FROM keratine_large WHERE id > ? ORDER BY id";
    for fetch in [Fetch::Stream, Fetch::Cursor(1000), Fetch::Cursor(7)] {
        let started = Instant::now();
        let mut sum = 0i64;
        let mut done = 0;
        let rows = db.with_fetch(fetch).query_each(sql, params![0], |row| {
            sum += row.get::<i64>("id")?;
            if row.get::<bool>("done")? {
                done += 1;
            }
            Ok(())
        })?;
        println!("query_each {:?}: {} rows in {:?}", fetch, rows, started.elapsed());
        assert_eq!((rows, sum, done), (20_000, 20_000 * 20_001 / 2, 10_000));
    }
    // A callback that stops early leaves the connection in step, on one connection, with both ways of fetching.
    let one = Drivers::new().with(PostgresDriver).open(url, PoolConfig { max_connections: 1, ..PoolConfig::default() })?;
    for fetch in [Fetch::Stream, Fetch::Cursor(100)] {
        let mut seen = 0;
        let stopped = one
            .with_fetch(fetch)
            .query_each(sql, params![0], |_| {
                seen += 1;
                if seen == 250 { Err(DbError::statement("enough")) } else { Ok(()) }
            })
            .unwrap_err();
        assert_eq!((stopped.message(), seen), ("enough", 250));
        assert_eq!(one.query_one("SELECT 1 AS n", params![])?.unwrap().get::<i64>("n")?, 1);
    }
    // In a transaction, a fetch size works the same, and so does a batch.
    let in_transaction = one.transaction(|tx| {
        tx.execute_many("DELETE FROM keratine_large WHERE id = ?", &[vec![Value::Int(1)], vec![Value::Int(2)]])?;
        tx.set_fetch(Fetch::Cursor(500));
        tx.query_each("SELECT id FROM keratine_large", params![], |_| Ok(()))
    })?;
    assert_eq!(in_transaction, 19_998);
    db.execute_batch("DROP TABLE keratine_large")?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = match args.first() {
        Some(url) => url.clone(),
        None => {
            eprintln!("usage: live_check postgres://user:password@host:5432/database");
            std::process::exit(2);
        }
    };
    match check(&url) {
        Ok(()) => println!("ok"),
        Err(error) => {
            eprintln!("failed: {}", error);
            std::process::exit(1);
        }
    }
}
