//! Runs the libSQL driver against a live server: `live_check URL [TOKEN]`, whose URL may have the driver's options, such as
//! `?read_timeout=60`.
//!
//! It runs its checks over the calls that block, and again over the futures, each awaited at once; then it drops futures
//! at each of their waits. It creates tables of its own, such as `keratine_check`, and drops them, so give it a scratch database, such as `sqld` in a
//! container: `docker run -d --name keratine-libsql -p 127.0.0.1:8099:8080 ghcr.io/tursodatabase/libsql-server` at
//! `http://127.0.0.1:8099`.

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Limit, Reactor};
use keratine_db::{named_params, params, AsyncDatabase, Database, DbError, Drivers, ErrorKind, Fetch, PoolConfig, TransactionOptions, Value};
use keratine_libsql::{LibsqlDriver, LibsqlOptions};

mod awaiting;
mod dropping;

use awaiting::Awaiting;
use dropping::{all, up_to};

fn check(name: &str, passed: bool) -> Result<(), DbError> {
    if passed {
        println!("ok   {}", name);
        Ok(())
    } else {
        println!("FAIL {}", name);
        Err(DbError::statement(name))
    }
}

fn count(db: &Database) -> Result<i64, DbError> {
    match db.query_one("SELECT COUNT(*) AS n FROM keratine_check", params![])? {
        Some(row) => row.get("n"),
        None => Err(DbError::statement("COUNT returned no row")),
    }
}

fn kind_of<T>(result: &Result<T, DbError>) -> Option<ErrorKind> {
    result.as_ref().err().map(|error| error.kind())
}

fn values(db: &Database) -> Result<(), DbError> {
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_child; DROP TABLE IF EXISTS keratine_check;
         CREATE TABLE keratine_check (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, big INTEGER, ratio REAL,
             data BLOB, note TEXT);
         CREATE TABLE keratine_child (id INTEGER PRIMARY KEY, parent INTEGER NOT NULL REFERENCES keratine_check (id))",
    )?;

    let id = db.insert(
        "INSERT INTO keratine_check (name, big, ratio, data, note) VALUES (?, ?, ?, ?, ?)",
        params!["첫 줄 \"quoted\" ? \n second", i64::MIN, 0.1f64, vec![0u8, 1, 2, 255], None::<String>],
        "id",
    )?;
    check("insert returns the new row's id", id == 1)?;

    let row = db.query_one("SELECT * FROM keratine_check WHERE id = ?", params![id])?.ok_or_else(|| DbError::statement("no row"))?;
    check("text comes back as it went", row.get::<String>("name")? == "첫 줄 \"quoted\" ? \n second")?;
    check("all 64 bits of an integer arrive", row.get::<i64>("big")? == i64::MIN)?;
    check("a float arrives", row.get::<f64>("ratio")? == 0.1)?;
    check("a blob arrives", row.get::<Vec<u8>>("data")? == vec![0u8, 1, 2, 255])?;
    check("NULL arrives", row.get::<Option<String>>("note")?.is_none())?;
    for length in 0..5usize {
        let bytes: Vec<u8> = (0..length as u8).map(|byte| byte.wrapping_mul(97)).collect();
        let back = db.query_one("SELECT ? AS b", params![bytes.clone()])?.ok_or_else(|| DbError::statement("no row"))?;
        check(&format!("a blob of {} bytes comes back as it went", length), back.get::<Vec<u8>>("b")? == bytes)?;
    }
    let max = db.query_one("SELECT ? AS n, ? + 0 AS m", params![i64::MAX, i64::MAX])?.ok_or_else(|| DbError::statement("no row"))?;
    check("i64::MAX goes and comes back", max.get::<i64>("n")? == i64::MAX && max.get::<i64>("m")? == i64::MAX)?;
    let nan = db.query_one("SELECT ? AS x", params![f64::NAN])?.ok_or_else(|| DbError::statement("no row"))?;
    check("a NaN is NULL, as SQLite binds it", nan.get::<Option<f64>>("x")?.is_none())?;
    check("an infinity is refused before it is sent", kind_of(&db.query("SELECT ? AS x", params![f64::INFINITY])) == Some(ErrorKind::Usage))?;

    let named = db.query_one("SELECT name FROM keratine_check WHERE id = :id", named_params! { id: id })?;
    check("named parameters bind by position", named.is_some())?;

    let returned = db.query_one("INSERT INTO keratine_check (name) VALUES (?) RETURNING id, name", params!["second"])?;
    let returned_id = match returned {
        Some(row) => row.get::<i64>("id")?,
        None => 0,
    };
    check("RETURNING gives the stored row", returned_id == 2)?;

    let changed = db.execute("UPDATE keratine_check SET note = ? WHERE id > ?", params!["seen", 0])?;
    check("execute counts the rows it changed", changed == 2)?;

    let twice = db.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["second"]);
    check("a duplicate is a unique violation", kind_of(&twice) == Some(ErrorKind::UniqueViolation))?;
    let orphan = db.execute("INSERT INTO keratine_child (parent) VALUES (?)", params![99]);
    check("a missing parent is a foreign key violation", kind_of(&orphan) == Some(ErrorKind::ForeignKeyViolation))?;
    let wrong = db.query("SELECT nothing FROM nowhere", params![]);
    check("bad SQL is a statement error", kind_of(&wrong) == Some(ErrorKind::Statement))?;
    let short = db.query("SELECT ? AS a, ? AS b", params![1]);
    check("too few parameters are refused by the server", kind_of(&short) == Some(ErrorKind::Statement))?;
    let long = db.query("SELECT ? AS a", params![1, 2]);
    check("too many parameters are refused by the server", kind_of(&long) == Some(ErrorKind::Statement))?;
    let two = db.execute("DELETE FROM keratine_check WHERE id = 99; DELETE FROM keratine_check", params![]);
    check("execute refuses a second statement", two.is_err() && count(db)? == 2)?;
    let not_insert = db.insert("UPDATE keratine_check SET note = NULL", params![], "id");
    check("insert refuses what is not an INSERT", kind_of(&not_insert) == Some(ErrorKind::Usage))?;
    Ok(())
}

fn inserts(db: &Database) -> Result<(), DbError> {
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_word; DROP TABLE IF EXISTS keratine_other;
         CREATE TABLE keratine_word (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, seen INTEGER NOT NULL DEFAULT 1);
         CREATE TABLE keratine_other (id INTEGER PRIMARY KEY); INSERT INTO keratine_other VALUES (4)",
    )?;
    let line = db.insert("-- 사용자 추가\nINSERT INTO keratine_word (name) VALUES (?)", params!["하나"], "id")?;
    let block = db.insert("/* 사용자 추가 */ INSERT INTO keratine_word (name) VALUES (?)", params!["둘"], "id")?;
    check("insert takes comments before the INSERT", (line, block) == (1, 2))?;

    let upserts = [
        "INSERT INTO keratine_word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1",
        "INSERT INTO keratine_word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 -- 끝",
        "INSERT INTO keratine_word (name) VALUES (?) ON CONFLICT (name) DO UPDATE SET seen = seen + 1 RETURNING seen, name;",
    ];
    for sql in upserts {
        // An insert into another table, whose id the server would report again.
        let other = db.insert("INSERT INTO keratine_other DEFAULT VALUES", params![], "id")?;
        let updated = db.insert(sql, params!["하나"], "id")?;
        check(&format!("an upsert that updates returns the updated row's id, {} after {}", updated, other), other >= 5 && updated == 1)?;
    }
    check("an upsert that inserts returns the new row's id", db.insert(upserts[0], params!["셋"], "id")? == 3)?;
    let nothing = db.insert("INSERT INTO keratine_word (name) VALUES (?) ON CONFLICT (name) DO NOTHING", params!["하나"], "id");
    check("an insert that adds no row is an error", kind_of(&nothing) == Some(ErrorKind::Statement))?;
    let returning = db.insert("INSERT INTO keratine_word (name) VALUES (?) RETURNING name -- 끝", params!["넷"], "id")?;
    check("an INSERT with a RETURNING of its own returns the new row's id", returning == 4)?;
    let refused = [db.insert(upserts[0], params!["하나"], "name"), db.insert(upserts[0], params!["다섯"], "name"), db.insert(upserts[2], params!["다섯"], "nokey")];
    // Four words, of which the first was seen three times more.
    let held = db.query_one("SELECT count(*) AS n, sum(seen) AS seen FROM keratine_word", params![])?.map(|row| (row.get::<i64>("n"), row.get::<i64>("seen")));
    check("an upsert whose key is no integer, or no column, is an error", refused.iter().all(|added| kind_of(added) == Some(ErrorKind::Statement)))?;
    check("and adds and changes no row", matches!(held, Some((Ok(4), Ok(7)))))?;
    let several = db.insert("INSERT INTO keratine_word (name) VALUES (?), (?), (?)", params!["a", "b", "c"], "id")?;
    check("an insert of several rows returns the last one's id", several == 7)?;
    db.execute_batch("DROP TABLE keratine_word; DROP TABLE keratine_other")
}

/// What an insert gave, and how many rows the table holds after it.
type Added = (Result<i64, DbError>, i64);

/// Inserts into a table with no rowid, for which the server reports an earlier insert's id, or 0.
fn inserts_without_rowid(db: &Database) -> Result<(), DbError> {
    db.execute_batch(
        "DROP TABLE IF EXISTS keratine_code; DROP TABLE IF EXISTS keratine_other; DROP TABLE IF EXISTS keratine_text;
         CREATE TABLE keratine_code (id INTEGER PRIMARY KEY, name TEXT) WITHOUT ROWID;
         CREATE TABLE keratine_other (id INTEGER PRIMARY KEY); INSERT INTO keratine_other VALUES (3)",
    )?;
    let insert = "INSERT INTO keratine_code (id, name) VALUES (?, ?)";
    check("insert into a table with no rowid returns the new row's key", db.insert(insert, params![9, "a"], "id")? == 9)?;
    let (other, code, refused): (i64, i64, Vec<Added>) = db.transaction(|tx| {
        let other = tx.insert("INSERT INTO keratine_other DEFAULT VALUES", params![], "id")?;
        let code = tx.insert(insert, params![10, "b"], "id")?;
        let mut refused = Vec::new();
        for key in ["name", "nokey"] {
            let added = tx.insert(insert, params![11, "c"], key);
            let rows = tx.query("SELECT id FROM keratine_code", params![])?;
            refused.push((added, rows.len() as i64));
        }
        Ok::<_, DbError>((other, code, refused))
    })?;
    check(&format!("and so it does in a transaction, {} after {} into another table", code, other), (other, code) == (4, 10))?;
    check("a key that is no integer, or no column, is an error in a transaction", refused.iter().all(|(added, _)| kind_of(added) == Some(ErrorKind::Statement)))?;
    check("and no row is written", refused.iter().all(|(_, rows)| *rows == 2))?;
    let text = db.insert(insert, params![11, "c"], "name");
    let rows = db.query("SELECT id FROM keratine_code", params![])?;
    check("nor outside one", kind_of(&text) == Some(ErrorKind::Statement) && rows.len() == 2)?;
    let twice = db.insert(insert, params![9, "again"], "id");
    check("a duplicate key there is a unique violation", kind_of(&twice) == Some(ErrorKind::UniqueViolation))?;

    // A virtual table takes RETURNING in an INSERT, and has a rowid.
    db.execute("CREATE VIRTUAL TABLE keratine_text USING fts5(body)", params![])?;
    db.insert("INSERT INTO keratine_text (body) VALUES ('one')", params![], "rowid")?;
    check("insert into a virtual table returns its rowid", db.insert("INSERT INTO keratine_text (body) VALUES ('two')", params![], "rowid")? == 2)?;
    db.execute_batch("DROP TABLE keratine_code; DROP TABLE keratine_other; DROP TABLE keratine_text")
}

fn transactions(db: &Database) -> Result<(), DbError> {
    db.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["in a transaction"])?;
        let id = tx.insert("INSERT INTO keratine_check (name) VALUES (?)", params!["and another"], "id")?;
        check("insert in a transaction returns the id", id == 4)?;
        Ok::<(), DbError>(())
    })?;
    check("a transaction commits", count(db)? == 4)?;

    let undone: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("DELETE FROM keratine_check", params![])?;
        Err(DbError::statement("changed my mind"))
    });
    check("a transaction rolls back", undone.is_err() && count(db)? == 4)?;

    db.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["outer"])?;
        let inner: Result<u64, DbError> = tx.transaction(|inner| {
            inner.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["inner"])?;
            Err(DbError::statement("only the inner one"))
        });
        check("the savepoint's error comes back", inner.is_err())?;
        tx.execute_batch("CREATE TABLE keratine_scratch (a INTEGER); DROP TABLE keratine_scratch")?;
        Ok::<(), DbError>(())
    })?;
    check("a savepoint undoes only its own statements", count(db)? == 5)?;

    // A script's stream closes with its one exchange, and the server rolls back what the script left open.
    let script = "BEGIN; INSERT INTO keratine_check (name) VALUES ('left'); INSERT INTO keratine_check (name) VALUES ('left'); COMMIT";
    let left = db.execute_batch(script);
    check("a script that fails before its COMMIT leaves nothing", kind_of(&left) == Some(ErrorKind::UniqueViolation) && count(db)? == 5)?;

    let refused = db.transaction_with(TransactionOptions::new().read_only(), |tx| tx.execute("DELETE FROM keratine_check", params![]));
    check("a read-only transaction is refused before it starts", kind_of(&refused) == Some(ErrorKind::Usage) && count(db)? == 5)?;

    // The server drops a stream that rests for about ten seconds (STREAM_EXPIRED), and the transaction with it.
    let rested: Result<(), DbError> = db.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["rested"])?;
        thread::sleep(Duration::from_secs(12));
        let late = tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["late"]);
        check("a statement after the stream expired is a connection error", kind_of(&late) == Some(ErrorKind::Connection))?;
        let later = tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["later"]);
        check("and so is every later one, which no new stream runs", kind_of(&later) == Some(ErrorKind::Connection))?;
        Ok(())
    });
    check("a transaction whose stream expired cannot commit", kind_of(&rested) == Some(ErrorKind::Connection) && count(db)? == 5)?;

    let names: Vec<String> = db.query_map("SELECT name FROM keratine_check ORDER BY id DESC LIMIT 2", params![], |row| row.get("name"))?;
    check("rows come in order", names == vec!["outer".to_string(), "and another".to_string()])?;
    Ok(())
}

/// `INSERT OR ROLLBACK` that fails rolls the whole transaction back, so what a closure that swallows its error runs next
/// is refused, and nothing of the transaction is there.
fn transactions_rolled_back(db: &Database) -> Result<(), DbError> {
    let insert = "INSERT INTO keratine_check (name) VALUES (?)";
    let or_rollback = "INSERT OR ROLLBACK INTO keratine_check (name) VALUES (?)";
    let before = count(db)?;
    let mut failed = None;
    let mut next = None;
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        tx.execute(insert, params!["before the rollback"])?;
        failed = Some(tx.execute(or_rollback, params!["outer"]));
        next = Some(tx.execute(insert, params!["after the rollback"]));
        Ok(())
    });
    let unique = failed.map_or(false, |failed| kind_of(&failed) == Some(ErrorKind::UniqueViolation));
    check("INSERT OR ROLLBACK that fails gives its own error", unique)?;
    check("a statement after it is refused", next.map_or(false, |next| next.is_err()))?;
    check("the transaction returns an error, and neither row is there", outcome.is_err() && count(db)? == before)?;

    let many = [vec![Value::Text("batched".to_string())], vec![Value::Text("outer".to_string())]];
    let outcome: Result<(), DbError> = db.transaction(|tx| {
        let _ = tx.execute_many(or_rollback, &many);
        let _ = tx.execute(insert, params!["after the batch"]);
        Ok(())
    });
    check("and so for one in execute_many", outcome.is_err() && count(db)? == before)?;

    let outcome: Result<(), DbError> = db.transaction(|tx| {
        let _: Result<u64, DbError> = tx.transaction(|inner| inner.execute(or_rollback, params!["outer"]));
        let _ = tx.execute(insert, params!["after the savepoint"]);
        Ok(())
    });
    check("and for one inside a savepoint", outcome.is_err() && count(db)? == before)?;

    // A plain INSERT that fails undoes itself alone, and the transaction goes on.
    db.transaction(|tx| {
        let _ = tx.execute(insert, params!["outer"]);
        tx.execute(insert, params!["goes on"])
    })?;
    check("a plain INSERT that fails leaves the transaction open", count(db)? == before + 1)?;
    db.execute("DELETE FROM keratine_check WHERE name = 'goes on'", params![])?;
    Ok(())
}

/// A transaction that holds the write lock while another connection waits for it is ended by the server after about
/// five seconds: the waiter's statement then runs, and the holder's next statement fails with `Concurrency`, rolled back,
/// and passes when it runs again.
fn concurrency(db: &Database) -> Result<(), DbError> {
    let (waited, done) = mpsc::channel::<Result<u64, DbError>>();
    let holder = db.clone();
    let waiter = db.clone();
    let started = Instant::now();
    let first: Result<(), DbError> = holder.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["holder"])?;
        let waiting = waiter.clone();
        thread::spawn(move || {
            let _ = waited.send(waiting.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["waiter"]));
        });
        // The waiter's statement blocks on the lock until the server takes it from this transaction.
        let waited = done.recv_timeout(Duration::from_secs(30)).map_err(|_| DbError::statement("the waiter never finished"))?;
        check("the waiter's statement runs once the server ends the holder's transaction", waited? == 1)?;
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["holder again"])?;
        Ok(())
    });
    println!("the lock went to the waiter after {} ms", started.elapsed().as_millis());
    check("the holder whose transaction was ended gets Concurrency", kind_of(&first) == Some(ErrorKind::Concurrency))?;
    let holder_rows = db.query("SELECT id FROM keratine_check WHERE name IN ('holder', 'holder again')", params![])?;
    check("the ended transaction's changes are gone", holder_rows.is_empty())?;
    let again = db.transaction(|tx| tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["holder"]));
    check("the holder passes when it runs again", again? == 1 && count(db)? == 7)?;
    Ok(())
}

/// Statements that take the server longer than `hasty`'s `read_timeout` of a second, and less than that of `db`.
fn read_timeouts(db: &Database, hasty: &Database) -> Result<(), DbError> {
    let slow = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 30000000) INSERT INTO keratine_check (name, big) SELECT ?, MAX(i) FROM n";
    let named = |name: &str| db.query("SELECT id FROM keratine_check WHERE name = ?", params![name]).map(|rows| rows.len());
    let started = Instant::now();
    let late = hasty.execute(slow, params!["given up"]);
    let took = started.elapsed();
    println!("read_timeout=1: {:?} after {} ms", late, took.as_millis());
    let says = |late: &Result<u64, DbError>, what: &str| kind_of(late) == Some(ErrorKind::Connection) && late.as_ref().is_err_and(|error| error.message().ends_with(what));
    check(
        "a slow statement is given up after read_timeout, and may have run",
        says(&late, "gave no answer within 1 s (read_timeout), and may have run the statement or may still finish it") && took < Duration::from_secs(5),
    )?;
    let late = hasty.transaction(|tx| {
        tx.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["rolled back"])?;
        tx.execute(slow, params!["rolled back too"])
    });
    check("and in a transaction, which is rolled back", says(&late, "gave no answer within 1 s (read_timeout), and rolls back the transaction that this was in"))?;
    let started = Instant::now();
    let changed = db.execute(slow, params!["waited for"])?;
    check(&format!("the same statement passes with a longer wait, after {} ms", started.elapsed().as_millis()), changed == 1 && named("waited for")? == 1)?;
    check("nothing of the transaction is there", named("rolled back")? + named("rolled back too")? == 0)
}

/// A batch whose first hundred rows would take the server longer than `brief`'s `read_timeout` of two seconds, since each
/// computes for a while, and rows enough for more than one request in a transaction, which are quick.
fn batches_with_a_short_wait(db: &Database, brief: &Database) -> Result<(), DbError> {
    let before = count(db)?;
    let slow = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 180000) INSERT INTO keratine_check (name, big) SELECT ?, MAX(i) FROM n";
    let rows: Vec<Vec<Value>> = (0..120i64).map(|n| vec![Value::Text(format!("slow {}", n))]).collect();
    let started = Instant::now();
    let added = brief.execute_many(slow, &rows)?;
    println!("read_timeout=2: execute_many: {} slow rows in {} ms", added, started.elapsed().as_millis());
    check("a batch of slow rows passes with a short read_timeout", added == 120 && count(db)? == before + 120)?;
    let quick: Vec<Vec<Value>> = (0..1500i64).map(|n| vec![Value::Text(format!("quick {}", n))]).collect();
    let added = brief.transaction(|tx| tx.execute_many("INSERT INTO keratine_check (name) VALUES (?)", &quick))?;
    check("and one of quick rows in a transaction", added == 1500 && count(db)? == before + 1620)
}

fn large(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DELETE FROM keratine_check")?;
    let rows: Vec<Vec<Value>> = (0..2500i64).map(|n| vec![Value::Text(format!("row {}", n)), Value::Int(n)]).collect();
    let started = Instant::now();
    let added = db.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &rows)?;
    println!("execute_many: {} rows in {} ms, in as many requests as keep each to about two seconds", added, started.elapsed().as_millis());
    check("execute_many adds every row", added == 2500 && count(db)? == 2500)?;
    let more: Vec<Vec<Value>> = (0..2500i64).map(|n| vec![Value::Text(format!("more {}", n)), Value::Int(n)]).collect();
    let started = Instant::now();
    let added = db.transaction(|tx| tx.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &more))?;
    println!("execute_many: {} rows in {} ms in one transaction", added, started.elapsed().as_millis());
    check("execute_many in a transaction adds every row", added == 2500 && db.execute("DELETE FROM keratine_check WHERE name LIKE 'more %'", params![])? == 2500)?;

    let started = Instant::now();
    for n in 0..200i64 {
        db.execute("INSERT INTO keratine_check (name, big) VALUES (?, ?)", params![format!("one {}", n), n])?;
    }
    println!("execute: 200 rows one at a time in {} ms", started.elapsed().as_millis());

    let failing = vec![
        vec![Value::Text("before".to_string()), Value::Int(1)],
        vec![Value::Text("row 7".to_string()), Value::Int(2)],
        vec![Value::Text("after".to_string()), Value::Int(3)],
    ];
    let broken = db.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &failing);
    let kept = db.query("SELECT name FROM keratine_check WHERE name IN ('before', 'after')", params![])?;
    check(
        "a batch stops at its first error and keeps the rows before it",
        kind_of(&broken) == Some(ErrorKind::UniqueViolation) && kept.len() == 1 && kept[0].get::<String>("name")? == "before",
    )?;
    // The same in the second request, which follows one of a hundred rows.
    let mut later: Vec<Vec<Value>> = (0..300i64).map(|n| vec![Value::Text(format!("later {}", n)), Value::Int(n)]).collect();
    later[150] = vec![Value::Text("row 7".to_string()), Value::Int(150)];
    let broken = db.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &later);
    let told = broken.as_ref().err().map(|error| error.message().contains("150 of the 300 rows of this execute_many are done and kept"));
    let kept = db.execute("DELETE FROM keratine_check WHERE name LIKE 'later %'", params![])?;
    check(
        "a batch of several requests keeps the rows before its error, and says how many",
        kind_of(&broken) == Some(ErrorKind::UniqueViolation) && kept == 150 && told == Some(true),
    )?;
    let undone: Result<u64, DbError> = db.transaction(|tx| tx.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &failing));
    check("in a transaction the failed batch is undone whole", undone.is_err() && count(db)? == 2701)?;
    let in_tx = db.transaction(|tx| tx.execute_many("INSERT INTO keratine_check (name, big) VALUES (?, ?)", &failing[2..]))?;
    check("a batch in a transaction commits with it", in_tx == 1 && count(db)? == 2702)?;

    let mut seen = 0u64;
    let read = db.with_fetch(Fetch::Stream).query_each("SELECT big FROM keratine_check ORDER BY id", params![], |row| {
        row.get::<i64>("big")?;
        seen += 1;
        Ok(())
    })?;
    check("query_each hands over every row", read == 2702 && seen == 2702)?;
    let mut taken = 0;
    let stopped = db.query_each("SELECT id FROM keratine_check ORDER BY id", params![], |_| {
        taken += 1;
        if taken == 250 { Err(DbError::statement("enough")) } else { Ok(()) }
    });
    check("a callback that stops early stops the reading", stopped.is_err() && taken == 250 && count(db)? == 2702)?;
    Ok(())
}

/// What an `AsyncDatabase` adds to the driver's futures: transactions whose work is a future, and many at once on one thread.
fn futures(db: &AsyncDatabase) -> Result<(), DbError> {
    block_on(async {
        db.execute_batch("DELETE FROM keratine_child; DELETE FROM keratine_check").await?;
        let name = String::from("borrowed");
        let name = name.as_str();
        let id = db
            .transaction(|tx| {
                Box::pin(async move {
                    let id = tx.insert("INSERT INTO keratine_check (name) VALUES (?)", params![name], "id").await?;
                    let inner: Result<u64, DbError> = tx
                        .transaction(|inner| {
                            Box::pin(async move {
                                inner.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["inner"]).await?;
                                Err(DbError::statement("only the inner one"))
                            })
                        })
                        .await;
                    check("an async savepoint's error comes back", inner.is_err())?;
                    Ok::<i64, DbError>(id)
                })
            })
            .await?;
        let names = db.query_map("SELECT id, name FROM keratine_check", params![], |row| Ok((row.get::<i64>("id")?, row.get::<String>("name")?))).await?;
        check("an async transaction commits, without what its savepoint undid", names == vec![(id, String::from("borrowed"))])?;
        let undone: Result<(), DbError> = db
            .transaction(|tx| {
                Box::pin(async move {
                    tx.execute("DELETE FROM keratine_check", params![]).await?;
                    Err(DbError::statement("changed my mind"))
                })
            })
            .await;
        check("an async transaction rolls back", undone.is_err() && counted(db).await? == 1)?;
        let mut connection = db.connection().await?;
        connection
            .with_lock("nightly", Duration::from_secs(10), |locked| {
                Box::pin(async move { locked.execute("INSERT INTO keratine_check (name) VALUES (?)", params!["locked"]).await })
            })
            .await?;
        drop(connection);
        check("what ran under an async lock is kept", counted(db).await? == 2)?;
        let asked: Vec<i64> = (0..40).collect();
        let answered = all(asked.iter().map(|n| async move {
            let row = db.query_one("SELECT ? AS n", params![*n]).await?.ok_or_else(|| DbError::statement("no row"))?;
            row.get::<i64>("n")
        }).collect())
        .await;
        let answered: Result<Vec<i64>, DbError> = answered.into_iter().collect();
        check("forty queries at once on one thread each get their own answer", answered? == asked)
    })
}

async fn counted(db: &AsyncDatabase) -> Result<i64, DbError> {
    match db.query_one("SELECT COUNT(*) AS n FROM keratine_check", params![]).await? {
        Some(row) => row.get("n"),
        None => Err(DbError::statement("COUNT returned no row")),
    }
}

/// Runs a transaction that waits for something else between its two statements, and drops it at its wait number `waits`.
/// Gives how often it waited, if it got through before that.
fn drop_at(db: &AsyncDatabase, reactor: &Reactor, waits: usize) -> Result<Option<usize>, DbError> {
    let insert = "INSERT INTO keratine_check (name) VALUES (?)";
    block_on(db.execute("DELETE FROM keratine_check", params![]))?;
    up_to(
        waits,
        db.transaction(|tx| {
            Box::pin(async move {
                tx.execute(insert, params!["dropped 1"]).await?;
                reactor.sleep(Duration::from_millis(5)).await;
                tx.execute(insert, params!["dropped 2"]).await
            })
        }),
    )
}

/// How long two writers over `db` wait for the lock and take, who come right after a transaction was dropped.
fn next_writers(db: &AsyncDatabase) -> Result<Duration, DbError> {
    let insert = "INSERT INTO keratine_check (name) VALUES (?)";
    let started = Instant::now();
    block_on(async {
        db.execute(insert, params!["later"]).await?;
        db.transaction(|tx| Box::pin(async move { tx.execute(insert, params!["later still"]).await })).await
    })?;
    Ok(started.elapsed())
}

/// The transaction dropped at its first wait, then at its second, and so on, and then with a statement that runs for
/// seconds. The server itself would let each hold the lock for five seconds.
fn dropped(db: &AsyncDatabase, reactor: &Reactor) -> Result<(), DbError> {
    // An answer that is there before it is asked for takes no wait, so the number differs from run to run.
    let mut waited = Vec::new();
    for _ in 0..20 {
        waited.push(drop_at(db, reactor, usize::MAX)?.unwrap_or(0));
    }
    let most = waited.iter().copied().max().unwrap_or(0);
    println!("the transaction waits {} to {} times", waited.iter().copied().min().unwrap_or(0), most);
    for waits in 1..=most {
        let mut tries = 0;
        while drop_at(db, reactor, waits)?.is_some() {
            tries += 1;
            if tries == 200 {
                return Err(DbError::statement(&format!("the transaction never came to wait {}", waits)));
            }
        }
        let took = next_writers(db)?;
        let names = block_on(db.query_map("SELECT name FROM keratine_check ORDER BY name", params![], |row| row.get::<String>("name")))?;
        // Both rows of the dropped one are there if its COMMIT had gone out, and otherwise neither.
        let is_whole = names == ["later", "later still"] || names == ["dropped 1", "dropped 2", "later", "later still"];
        check(&format!("dropped at wait {}, a transaction leaves nothing half done, and the next writers took {} ms", waits, took.as_millis()), is_whole)?;
        check("which is less than a second", took < Duration::from_secs(1))?;
    }
    let slow = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000000) INSERT INTO keratine_check (big) SELECT MAX(i) FROM n";
    block_on(db.execute("DELETE FROM keratine_check", params![]))?;
    let started = Instant::now();
    let dropped = block_on(reactor.timeout(
        Limit::new("the check", Duration::from_millis(100)),
        db.transaction(|tx| {
            Box::pin(async move {
                tx.execute("INSERT INTO keratine_check (name) VALUES ('dropped')", params![]).await?;
                tx.execute(slow, params![]).await
            })
        }),
    ));
    let took = next_writers(db)?;
    check(&format!("after a transaction dropped in a slow statement, the next writers took {} ms", took.as_millis()), dropped.is_err() && started.elapsed() < Duration::from_millis(1100))
}

/// `hasty` and `brief` are pools over the same server with a `read_timeout` of one second and of two.
fn checks(db: &Database, hasty: &Database, brief: &Database) -> Result<(), DbError> {
    values(db)?;
    inserts(db)?;
    inserts_without_rowid(db)?;
    transactions(db)?;
    transactions_rolled_back(db)?;
    concurrency(db)?;
    read_timeouts(db, hasty)?;
    batches_with_a_short_wait(db, brief)?;
    large(db)
}

fn run(url: &str, token: &str) -> Result<(), DbError> {
    let config = PoolConfig { max_connections: 4, ..PoolConfig::default() };
    let reactor = Reactor::start().map_err(|error| DbError::statement(&error.to_string()))?;
    let options = LibsqlOptions::from_url(url)?;
    // The URL alone picks the driver, as it would among SQLite, MySQL and PostgreSQL too.
    let drivers = Drivers::new().with(LibsqlDriver);
    let (options, db, async_db) = if token.is_empty() {
        (options, drivers.open(url, config.clone())?, drivers.open_async(url, &reactor, config.clone())?)
    } else {
        let options = options.auth_token(token)?;
        (options.clone(), options.clone().pool(4), options.async_pool(&reactor, 4))
    };
    println!("target {:?}", db.target());
    println!("---- calls that block");
    let hasty = options.clone().read_timeout(Duration::from_secs(1));
    let brief = options.clone().read_timeout(Duration::from_secs(2));
    checks(&db, &hasty.clone().pool(1), &brief.clone().pool(1))?;
    println!("---- futures, each awaited at once");
    let awaiting = |options: LibsqlOptions| Database::new(Awaiting::new(options, &reactor), config.clone());
    checks(&awaiting(options), &awaiting(hasty), &awaiting(brief))?;
    println!("---- futures");
    futures(&async_db)?;
    dropped(&async_db, &reactor)?;
    db.execute_batch("DROP TABLE keratine_child; DROP TABLE keratine_check")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = match args.first() {
        Some(url) => url.clone(),
        None => {
            eprintln!("usage: live_check URL [TOKEN]");
            std::process::exit(2);
        }
    };
    let token = args.get(1).cloned().unwrap_or_default();
    match run(&url, &token) {
        Ok(()) => println!("all checks passed"),
        Err(error) => {
            eprintln!("failed: {}", error);
            std::process::exit(1);
        }
    }
}
