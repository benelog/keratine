//! Runs the MySQL driver against a live server, given as a URL: creates a table, writes, reads and drops it.

use keratine_db::{params, DbError, ErrorKind};
use keratine_mysql::MySqlOptions;

fn check(url: &str) -> Result<(), DbError> {
    let db = MySqlOptions::from_url(url)?.pool(4);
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
    let url = match std::env::args().nth(1) {
        Some(url) => url,
        None => {
            eprintln!("usage: live_check mysql://user:password@host:port/database");
            std::process::exit(2);
        }
    };
    if let Err(error) = check(&url) {
        eprintln!("failed: {}", error);
        std::process::exit(1);
    }
}
