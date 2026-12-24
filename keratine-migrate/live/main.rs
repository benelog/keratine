//! Runs migrations against a live server, given as a URL: from nothing, again, with a step added, changed and failing,
//! halfway on a server that commits at each schema change, by several programs at once, and with a holder that dies.

use std::error::Error;
use std::time::{Duration, Instant};

use keratine_db::{params, Database, DbError, Drivers, PoolConfig};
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

fn check(url: &str) -> Result<(), Box<dyn Error>> {
    let db = open(url)?;
    println!("target {:?}", db.target());
    drop_tables(&db)?;
    check_list(&db)?;
    check_failure(&db)?;
    check_at_once(&db, url)?;
    check_lock(&db, url)?;
    drop_tables(&db)?;
    Ok(())
}

fn main() {
    let url = match std::env::args().nth(1) {
        Some(url) => url,
        None => {
            eprintln!("usage: live_check mysql://…, postgres://… or http://… of a scratch database");
            std::process::exit(2);
        }
    };
    match check(&url) {
        Ok(()) => println!("all checks passed"),
        Err(error) => {
            eprintln!("failed: {}", error);
            std::process::exit(1);
        }
    }
}
