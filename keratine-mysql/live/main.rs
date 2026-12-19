//! Runs the MySQL driver against a live server, given as a URL: creates a table, writes, reads and drops it.
//! A second argument names a PEM file with the server's RSA key, for `server_public_key`.

use std::time::Instant;

use keratine_db::{params, Connection, DbError, ErrorKind, Fetch, Value};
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
             big BIGINT UNSIGNED
         )",
    )?;
    let first = db.execute(
        "INSERT INTO keratine_check (name, score, amount, data, made, small, big) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params!["한글 이름", 2.5, "12.34", vec![0u8, 255], "2026-03-09 14:05:06.123456", -3, "18446744073709551615"],
    )?;
    println!("inserted id {:?}", first.last_insert_id);
    db.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["second"])?;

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
    }

    let rolled_back: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("DELETE FROM keratine_check", params![])?;
        Err(DbError::statement("roll it back"))
    });
    assert!(rolled_back.is_err());
    let count = db.query_one("SELECT COUNT(*) AS n FROM keratine_check", params![])?.unwrap().get::<i64>("n")?;
    assert_eq!(count, 2);

    db.execute_batch("DROP TABLE keratine_check")?;
    large(&options)?;
    println!("all checks passed");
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
