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
    let deck = db.execute("INSERT INTO deck (name) VALUES (?)", params!["Korean"]).unwrap();
    assert_eq!(deck.rows_affected, 1);
    let deck_id = deck.last_insert_id.unwrap();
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
    let id = db
        .transaction(|tx| {
            let deck = tx.execute("INSERT INTO deck (name) VALUES (?)", params!["shared"])?;
            Ok::<i64, DbError>(deck.last_insert_id.unwrap())
        })
        .unwrap();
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
