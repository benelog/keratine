//! Runs the MySQL driver against a live server, given as a URL: creates a table, writes, reads and drops it.
//! A second argument names a PEM file with the server's RSA key, for `server_public_key`.

use keratine_db::{params, Connection, DbError, ErrorKind};
use keratine_mysql::{MySqlConnection, MySqlOptions};

/// How many statements this session has prepared, as the server counts them.
fn prepared(connection: &mut MySqlConnection) -> Result<i64, DbError> {
    let rows = connection.query("SHOW SESSION STATUS LIKE 'Com_stmt_prepare'", &[])?;
    let value = rows.first().ok_or_else(|| DbError::statement("no Com_stmt_prepare"))?.get::<String>("Value")?;
    value.parse().map_err(|_| DbError::statement("Com_stmt_prepare isn't a number"))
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
    let db = options.pool(4);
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
    println!("all checks passed");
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
