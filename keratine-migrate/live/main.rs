//! Runs migrations against a live server, given as a URL, and asks what is pending: from nothing, again, with a step added, changed and failing,
//! halfway on a server that commits at each schema change, by several programs at once, with a holder that dies, and outside a
//! transaction.

use std::error::Error;
use std::time::{Duration, Instant};

use keratine_db::{params, Database, DbError, Drivers, ErrorKind, PoolConfig};
use keratine_libsql::LibsqlDriver;
use keratine_migrate::{Kept, MigrateError, Migration, Migrations};
use keratine_mysql::MySqlDriver;
use keratine_postgres::PostgresDriver;

const TABLES: [&str; 4] = ["keratine_migration", "migrate_note", "migrate_tag", "migrate_late"];

fn first() -> Migration {
    Migration::new(1, "create note", "CREATE TABLE migrate_note (id BIGINT PRIMARY KEY, text VARCHAR(100) NOT NULL); INSERT INTO migrate_note VALUES (1, 'first')")
}

fn second() -> Migration {
    Migration::new(2, "add due", "ALTER TABLE migrate_note ADD COLUMN due BIGINT")
}

/// A pool of its own, as another program has.
fn open(url: &str) -> Result<Database, DbError> {
    let drivers = Drivers::new().with(MySqlDriver).with(PostgresDriver).with(LibsqlDriver);
    drivers.open(url, PoolConfig { max_connections: 2, ..PoolConfig::default() })
}

fn drop_tables(db: &Database) -> Result<(), DbError> {
    for table in TABLES {
        db.execute_batch(&format!("DROP TABLE IF EXISTS {}", table))?;
    }
    Ok(())
}

fn count(db: &Database, sql: &str) -> Result<i64, DbError> {
    db.query_one(sql, params![])?.ok_or(DbError::statement("no count"))?.get_at(0)
}

fn expect(holds: bool, what: &str) -> Result<(), String> {
    if holds { Ok(()) } else { Err(format!("not so: {}", what)) }
}

/// `url` for another role, with its password.
fn as_role(url: &str, role: &str) -> Result<String, String> {
    let (scheme, rest) = url.split_once("://").ok_or("the URL has no ://")?;
    let (_, server) = rest.split_once('@').ok_or("the URL has no role")?;
    Ok(format!("{}://{}:{}@{}", scheme, role, role, server))
}

/// The error of a run that a role hasn't the right to, which PostgreSQL gives the SQLSTATE 42501, `insufficient_privilege`.
fn refusal(outcome: Result<Vec<i64>, MigrateError>) -> Result<String, Box<dyn Error>> {
    match outcome {
        Err(error) => match &error {
            MigrateError::Failed { kept: Kept::Nothing, error: cause, .. } | MigrateError::Database(cause) if cause.sql_state() == Some("42501") => Ok(error.to_string()),
            _ => Err(format!("a role without the right got another error: {}", error).into()),
        },
        Ok(ran) => Err(format!("a role without the right ran {:?}", ran).into()),
    }
}

/// What is pending, on a database that has nothing, then on one that lacks the last script, and on one that lacks none;
/// and on PostgreSQL what `run` does there as a role that may read the table of versions and nothing else.
fn check_pending(db: &Database, url: &str) -> Result<(), Box<dyn Error>> {
    let both = Migrations::new(vec![first(), second()]);
    let is_postgres = db.target().system == "postgresql";
    if is_postgres {
        drop_roles(db)?;
        db.execute_batch("CREATE ROLE migrate_reader LOGIN PASSWORD 'migrate_reader'; CREATE ROLE migrate_nobody LOGIN PASSWORD 'migrate_nobody'")?;
    }
    expect(both.pending(db)? == vec![1, 2], "everything is pending on a new database")?;
    expect(db.query("SELECT version FROM keratine_migration", params![]).is_err(), "asking made no table")?;
    if is_postgres {
        expect(both.pending(&open(&as_role(url, "migrate_reader")?)?)? == vec![1, 2], "so it is for a role that may only read")?;
        println!("its run is refused where the table is to be made: {}", refusal(both.run(&open(&as_role(url, "migrate_reader")?)?))?);
    }
    Migrations::new(vec![first()]).run(db)?;
    expect(both.pending(db)? == vec![2], "the last is pending")?;
    if is_postgres {
        db.execute_batch("GRANT SELECT ON keratine_migration TO migrate_reader")?;
        let reader = open(&as_role(url, "migrate_reader")?)?;
        expect(both.pending(&reader)? == vec![2], "a role that may only read is told the same")?;
        let refused = refusal(both.run(&reader))?;
        expect(refused.contains("INSERT INTO keratine_migration"), "the error names the right that is missing")?;
        println!("a role that may only read is told what is pending, and its run is refused: {}", refused);
        match both.pending(&open(&as_role(url, "migrate_nobody")?)?) {
            Err(MigrateError::Database(error)) if error.sql_state() == Some("42501") => println!("a role that may not read is told so: {}", error),
            other => return Err(format!("a role that may not read got {:?}", other).into()),
        }
    }
    expect(count(db, "SELECT count(*) FROM keratine_migration")? == 1, "asking ran nothing")?;
    both.run(db)?;
    expect(both.pending(db)?.is_empty(), "nothing is pending")?;
    expect(Migrations::new(vec![first()]).pending(db)?.is_empty(), "nor for the version before")?;
    if is_postgres {
        let reader = open(&as_role(url, "migrate_reader")?)?;
        expect(both.run(&reader)?.is_empty(), "a role that may only read runs a list that is up to date")?;
        println!("a role that may only read ran nothing on a schema that is up to date");
    }
    println!("pending on a new database, with a step added, and up to date: 1 and 2, 2, nothing");
    drop_tables(db)?;
    if is_postgres {
        drop_roles(db)?;
    }
    Ok(())
}

/// The roles own nothing, and what they were granted went with its table.
fn drop_roles(db: &Database) -> Result<(), DbError> {
    db.execute_batch("DROP ROLE IF EXISTS migrate_reader; DROP ROLE IF EXISTS migrate_nobody")
}

/// What `run` and `pending` do for `reader`, the URL of the same database with a role or a token that may only read: a
/// libSQL server refuses a write with HTTP 403 and drops the transaction's stream with it.
fn check_reader(db: &Database, reader: &str) -> Result<(), Box<dyn Error>> {
    let reader = open(reader)?;
    let both = Migrations::new(vec![first(), second()]);
    match both.run(&reader) {
        Err(MigrateError::Database(error)) if error.kind() == ErrorKind::Statement => println!("a reader's run is refused where the table is to be made: {}", error),
        other => return Err(format!("a reader's run on a new database gave {:?}", other).into()),
    }
    Migrations::new(vec![first()]).run(db)?;
    match both.run(&reader) {
        Err(failed @ MigrateError::Failed { version: 2, .. }) => {
            println!("a reader's run is refused with a script pending: {}", failed);
            let is_right = matches!(&failed, MigrateError::Failed { kept: Kept::Nothing, error, .. } if error.kind() == ErrorKind::Statement);
            expect(is_right, "nothing was kept, and the error is the statement's")?;
            expect(failed.to_string().contains("INSERT INTO keratine_migration"), "the error names the right that is missing")?;
        }
        other => return Err(format!("a reader's run with a script pending gave {:?}", other).into()),
    }
    expect(both.pending(&reader)? == vec![2], "the reader's pool goes on, and is told what is pending")?;
    expect(both.run(db)? == vec![2], "nothing was in the way of who may write")?;
    expect(both.run(&reader)?.is_empty(), "a reader runs a list that is up to date")?;
    println!("a reader is told what is pending, and runs nothing on a schema that is up to date");
    drop_tables(db)?;
    Ok(())
}

fn check_list(db: &Database) -> Result<(), Box<dyn Error>> {
    expect(Migrations::new(vec![first()]).run(db)? == vec![1], "the first run runs 1")?;
    expect(Migrations::new(vec![first()]).run(db)?.is_empty(), "the second run runs nothing")?;
    let both = Migrations::new(vec![first(), second()]);
    expect(both.run(db)? == vec![2], "a step added runs alone")?;
    db.execute("INSERT INTO migrate_note (id, text, due) VALUES (2, 'second', 5)", params![])?;
    expect(both.run(db)?.is_empty(), "both have run")?;
    println!("from nothing, again, and with a step added: 1, nothing, 2");
    match Migrations::new(vec![first(), Migration::new(2, "add due", "ALTER TABLE migrate_note ADD COLUMN due INT")]).run(db) {
        Err(error @ MigrateError::Changed { version: 2, .. }) => println!("refused: {}", error),
        other => return Err(format!("a changed script gave {:?}", other).into()),
    }
    Ok(())
}

fn check_failure(db: &Database) -> Result<(), Box<dyn Error>> {
    let failing = Migration::new(3, "create tag", "CREATE TABLE migrate_tag (id BIGINT); INSERT INTO migrate_missing VALUES (1)");
    let failed = match Migrations::new(vec![first(), second(), failing]).run(db) {
        Err(error) => error,
        Ok(ran) => return Err(format!("a failing script ran: {:?}", ran).into()),
    };
    println!("failed: {}", failed);
    let kept = match &failed {
        MigrateError::Failed { version: 3, kept, .. } => *kept,
        _ => return Err("another error than the script's".into()),
    };
    let corrected = Migrations::new(vec![first(), second(), Migration::new(3, "create tag", "CREATE TABLE migrate_tag (id BIGINT)")]);
    if db.target().system == "mysql" {
        expect(kept == Kept::Part, "MySQL keeps the table made before the failure")?;
        expect(count(db, "SELECT count(*) FROM migrate_tag")? == 0, "the table is there")?;
        match corrected.run(db) {
            Err(error @ MigrateError::Unfinished { version: 3, .. }) => println!("refused: {}", error),
            other => return Err(format!("the run after a failure halfway gave {:?}", other).into()),
        }
        db.execute_batch("DROP TABLE migrate_tag; DELETE FROM keratine_migration WHERE version = 3")?;
    } else {
        expect(kept == Kept::Nothing, "a failure takes everything back")?;
        expect(db.query("SELECT id FROM migrate_tag", params![]).is_err(), "the table is gone")?;
    }
    expect(corrected.run(db)? == vec![3], "the corrected script runs")?;
    // A script that commits on the way and changes rows after it ends finished too.
    let late = Migration::new(4, "fill late", "CREATE TABLE migrate_late (id BIGINT); INSERT INTO migrate_late VALUES (1); INSERT INTO migrate_late VALUES (2)");
    expect(Migrations::new(vec![first(), second(), Migration::new(3, "create tag", "CREATE TABLE migrate_tag (id BIGINT)"), late]).run(db)? == vec![4], "4 runs")?;
    expect(count(db, "SELECT count(*) FROM keratine_migration WHERE finished_at IS NOT NULL")? == 4, "four have finished")?;
    println!("corrected, and with a script that fills the table it made: 3, 4");
    Ok(())
}

fn check_at_once(db: &Database, url: &str) -> Result<(), Box<dyn Error>> {
    drop_tables(db)?;
    let mut steps = vec![first()];
    for version in 2..=6 {
        steps.push(Migration::new(version, "add a note", &format!("INSERT INTO migrate_note VALUES ({}, 'more')", version)));
    }
    let migrations = Migrations::new(steps);
    let mut threads = Vec::new();
    for _ in 0..4 {
        let (db, migrations) = (open(url)?, migrations.clone());
        threads.push(std::thread::spawn(move || migrations.run(&db)));
    }
    let mut all = Vec::new();
    for thread in threads {
        let ran = thread.join().map_err(|_| "a thread died")??;
        println!("one of four at once ran {:?}", ran);
        all.extend(ran);
    }
    all.sort();
    expect(all == vec![1, 2, 3, 4, 5, 6], "each script ran once")?;
    expect(count(db, "SELECT count(*) FROM migrate_note")? == 6, "six notes")?;
    Ok(())
}

/// A script outside a transaction: PostgreSQL's CREATE INDEX CONCURRENTLY, by four programs at once and failing halfway;
/// a statement that MySQL would commit anyway; and the refusal of libSQL.
fn check_outside(db: &Database, url: &str) -> Result<(), Box<dyn Error>> {
    drop_tables(db)?;
    let sql = if db.target().system == "postgresql" { "CREATE INDEX CONCURRENTLY migrate_note_text ON migrate_note (text)" } else { "CREATE INDEX migrate_note_text ON migrate_note (text)" };
    let index = Migration::new(2, "index text", sql);
    if db.target().system == "sqlite" {
        match Migrations::new(vec![first(), index.outside_transaction()]).run(db) {
            Err(error @ MigrateError::List(_)) => println!("refused: {}", error),
            other => return Err(format!("a script outside a transaction gave {:?}", other).into()),
        }
        expect(db.query("SELECT id FROM migrate_note", params![]).is_err(), "nothing before it ran either")?;
        return Ok(());
    }
    if db.target().system == "postgresql" {
        match Migrations::new(vec![first(), index.clone()]).run(db) {
            Err(MigrateError::Failed { version: 2, kept: Kept::Nothing, error, .. }) if error.sql_state() == Some("25001") => println!("in a transaction: {}", error),
            other => return Err(format!("CREATE INDEX CONCURRENTLY in a transaction gave {:?}", other).into()),
        }
    } else {
        Migrations::new(vec![first()]).run(db)?;
    }

    // An older transaction that has written to the table holds the statement up for a second, on MySQL by its metadata
    // lock, while the other programs ask for the lock.
    let migrations = Migrations::new(vec![first(), index.outside_transaction()]);
    let started = Instant::now();
    let mut threads = Vec::new();
    db.transaction(|tx| -> Result<(), Box<dyn Error>> {
        tx.execute("INSERT INTO migrate_note (id, text) VALUES (2, 'second')", params![])?;
        for _ in 0..4 {
            let (db, migrations) = (open(url)?, migrations.clone());
            threads.push(std::thread::spawn(move || migrations.run(&db)));
        }
        std::thread::sleep(Duration::from_secs(1));
        Ok(())
    })?;
    let mut all = Vec::new();
    for thread in threads {
        let ran = thread.join().map_err(|_| "a thread died")??;
        println!("one of four at once ran {:?}, and was done after {} ms", ran, started.elapsed().as_millis());
        all.extend(ran);
    }
    expect(all == vec![2], "the index was made once")?;
    expect(started.elapsed() >= Duration::from_secs(1), "it waited for the older transaction")?;
    if db.target().system == "postgresql" {
        expect(count(db, IS_VALID)? == 1, "the index is valid")?;
    }
    check_outside_failure(db)
}

/// 1 for an index that PostgreSQL uses, and 0 for one that a failure left.
const IS_VALID: &str = "SELECT CASE WHEN indisvalid THEN 1 ELSE 0 END FROM pg_index WHERE indexrelid = (SELECT max(indexrelid) FROM pg_index WHERE indrelid = 'migrate_note'::regclass)";

/// A unique index over two notes with the same text.
fn check_outside_failure(db: &Database) -> Result<(), Box<dyn Error>> {
    let is_postgres = db.target().system == "postgresql";
    db.execute("INSERT INTO migrate_note (id, text) VALUES (3, 'second')", params![])?;
    let (index, unique) = if is_postgres {
        ("CREATE INDEX CONCURRENTLY migrate_note_text ON migrate_note (text)", "CREATE UNIQUE INDEX CONCURRENTLY migrate_note_one ON migrate_note (text)")
    } else {
        ("CREATE INDEX migrate_note_text ON migrate_note (text)", "CREATE UNIQUE INDEX migrate_note_one ON migrate_note (text)")
    };
    let migrations = Migrations::new(vec![
        first(),
        Migration::new(2, "index text", index).outside_transaction(),
        Migration::new(3, "one of each text", unique).outside_transaction(),
    ]);
    match migrations.run(db) {
        Err(error @ MigrateError::Failed { version: 3, kept: Kept::Part, .. }) => println!("failed: {}", error),
        other => return Err(format!("a unique index over two alike gave {:?}", other).into()),
    }
    match migrations.run(db) {
        Err(error @ MigrateError::Unfinished { version: 3, .. }) => println!("refused: {}", error),
        other => return Err(format!("the run after it gave {:?}", other).into()),
    }
    if is_postgres {
        expect(count(db, IS_VALID)? == 0, "PostgreSQL has left an invalid index")?;
        println!("the failure left an invalid index");
        db.execute_batch("DROP INDEX migrate_note_one")?;
    }
    db.execute_batch("DELETE FROM migrate_note WHERE id = 3; DELETE FROM keratine_migration WHERE version = 3")?;
    expect(migrations.run(db)? == vec![3], "it runs once the part is undone")?;
    if is_postgres {
        expect(count(db, IS_VALID)? == 1, "the index is valid now")?;
    }
    println!("undone by hand, it ran: 3");
    Ok(())
}

/// The lock itself, between two pools.
fn check_lock(db: &Database, url: &str) -> Result<(), Box<dyn Error>> {
    let other = open(url)?;
    let limit = Duration::from_millis(400);
    if db.target().system == "sqlite" {
        // sqld gives the lock to whoever waits once its holder has had it for five seconds, and undoes what that ran.
        let started = Instant::now();
        let lost: Result<(), DbError> = db.connection()?.with_lock("check", limit, |connection| {
            connection.execute("INSERT INTO migrate_note VALUES (100, 'lost')", params![])?;
            other.connection()?.with_lock("check", limit, |_| Ok::<(), DbError>(()))?;
            println!("the other connection got the lock after {} ms", started.elapsed().as_millis());
            Ok(())
        });
        let lost = lost.err().ok_or("the first holder wasn't told")?;
        println!("the first holder was told: {}", lost);
        expect(count(db, "SELECT count(*) FROM migrate_note WHERE id = 100")? == 0, "what it ran is undone")?;
        return Ok(());
    }
    let refused: DbError = db.connection()?.with_lock("check", limit, |_| {
        // Another name is another lock.
        other.connection()?.with_lock("check 2", limit, |_| Ok::<(), DbError>(()))?;
        let started = Instant::now();
        let refused = other.connection()?.with_lock("check", limit, |_| Ok::<(), DbError>(())).err();
        println!("a second connection waited {} ms", started.elapsed().as_millis());
        refused.ok_or(DbError::statement("two held the lock at once"))
    })?;
    println!("and was refused: {}", refused);
    expect(refused.is_concurrency_failure(), "it is a concurrency failure")?;
    // The first connection is back in its pool, open, and the lock is free.
    expect(db.state().idle > 0, "the connection is in its pool")?;
    other.connection()?.with_lock("check", Duration::ZERO, |_| Ok::<(), DbError>(()))?;

    // A holder whose session dies leaves no lock.
    let is_mysql = db.target().system == "mysql";
    let id = if is_mysql { "SELECT CONNECTION_ID()" } else { "SELECT pg_backend_pid()" };
    let died: Result<(), DbError> = db.connection()?.with_lock("check", limit, |connection| {
        let session: i64 = connection.query_one(id, params![])?.ok_or(DbError::statement("no id"))?.get_at(0)?;
        other.execute_batch(&if is_mysql { format!("KILL {}", session) } else { format!("SELECT pg_terminate_backend({})", session) })?;
        other.connection()?.with_lock("check", Duration::from_secs(5), |_| Ok::<(), DbError>(()))
    });
    println!("a session that was killed left the lock free, and was told: {}", died.err().ok_or("it wasn't told")?);
    Ok(())
}

fn check(url: &str, reader: Option<&str>) -> Result<(), Box<dyn Error>> {
    let db = open(url)?;
    println!("target {:?}", db.target());
    drop_tables(&db)?;
    check_pending(&db, url)?;
    if let Some(reader) = reader {
        check_reader(&db, reader)?;
    }
    check_list(&db)?;
    check_failure(&db)?;
    check_at_once(&db, url)?;
    check_lock(&db, url)?;
    check_outside(&db, url)?;
    drop_tables(&db)?;
    Ok(())
}

fn main() {
    let url = match std::env::args().nth(1) {
        Some(url) => url,
        None => {
            eprintln!("usage: live_check mysql://…, postgres://… or http://… of a scratch database [the same for a role that may only read]");
            std::process::exit(2);
        }
    };
    match check(&url, std::env::args().nth(2).as_deref()) {
        Ok(()) => println!("all checks passed"),
        Err(error) => {
            eprintln!("failed: {}", error);
            std::process::exit(1);
        }
    }
}
