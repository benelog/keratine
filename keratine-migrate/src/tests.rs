use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keratine_db::{params, Connect, Connection, Database, DbError, ErrorKind, Lock, PoolConfig, Row, StatementEvent, StatementObserver, TransactionOptions, Value};
use keratine_sqlite::SqliteOptions;

use crate::{Kept, MigrateError, Migration, Migrations};

const NOTE: &str = "CREATE TABLE note (id INTEGER PRIMARY KEY, text TEXT NOT NULL); INSERT INTO note (text) VALUES ('first')";

fn first() -> Migration {
    Migration::new(1, "create note", NOTE)
}

fn second() -> Migration {
    Migration::new(2, "add due", "ALTER TABLE note ADD COLUMN due BIGINT")
}

fn memory() -> Database {
    SqliteOptions::memory().pool(1)
}

fn count(db: &Database, sql: &str) -> i64 {
    db.query_one(sql, params![]).unwrap().unwrap().get_at::<i64>(0).unwrap()
}

/// `version name` of each row, with `?` behind one that isn't finished.
fn history(db: &Database) -> Vec<String> {
    db.query_map("SELECT version, name, finished_at FROM keratine_migration ORDER BY version", params![], |row| {
        let mark = if row.get::<Option<i64>>("finished_at")?.is_some() { "" } else { "?" };
        Ok(format!("{} {}{}", row.get::<i64>("version")?, row.get::<String>("name")?, mark))
    })
    .unwrap()
}

#[test]
fn a_list_runs_once_and_a_step_added_to_it_runs_alone() {
    let db = memory();
    assert_eq!(Migrations::new(vec![first()]).run(&db).unwrap(), vec![1]);
    assert_eq!(Migrations::new(vec![first()]).run(&db).unwrap(), Vec::<i64>::new());
    assert_eq!(count(&db, "SELECT count(*) FROM note"), 1);
    let both = Migrations::new(vec![first(), second()]);
    assert_eq!(both.run(&db).unwrap(), vec![2]);
    assert_eq!(both.run(&db).unwrap(), Vec::<i64>::new());
    db.execute("INSERT INTO note (text, due) VALUES (?, ?)", params!["second", 5]).unwrap();
    assert_eq!(history(&db), vec!["1 create note", "2 add due"]);
    // Both from nothing.
    let db = memory();
    assert_eq!(both.run(&db).unwrap(), vec![1, 2]);
    // An empty list has nothing to run and nothing to say of what ran.
    assert_eq!(Migrations::new(Vec::new()).run(&db).unwrap(), Vec::<i64>::new());
}

#[test]
fn a_list_that_does_not_fit_what_ran_runs_nothing() {
    let db = memory();
    let third = Migration::new(3, "create tag", "CREATE TABLE tag (id INTEGER)");
    Migrations::new(vec![first(), third.clone()]).run(&db).unwrap();
    let fourth = Migration::new(4, "create more", "CREATE TABLE more (id INTEGER)");

    let changed = Migration::new(1, "create note", "CREATE TABLE note (id INTEGER PRIMARY KEY)");
    let refused = Migrations::new(vec![changed, third.clone(), fourth.clone()]).run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::Changed { version: 1, .. }), "{}", refused);
    assert!(refused.to_string().starts_with("migration 1 (create note) was changed after it ran"), "{}", refused);
    let refused = Migrations::new(vec![first(), fourth.clone()]).run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::Missing { version: 3, .. }), "{}", refused);
    let refused = Migrations::new(vec![first(), second(), third.clone(), fourth]).run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::OutOfOrder { version: 2, after: 3, .. }), "{}", refused);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name = 'more'"), 0);
    // An older program, which doesn't know of version 3, starts as it did; and a new name is no change.
    assert_eq!(Migrations::new(vec![Migration::new(1, "make note", NOTE)]).run(&db).unwrap(), Vec::<i64>::new());
}

/// All that `db` has: its schema, and the rows that say what ran.
fn everything(db: &Database) -> (Vec<String>, Vec<String>) {
    let schema = db.query_map("SELECT name || ' ' || coalesce(sql, '') FROM sqlite_master ORDER BY name", params![], |row| row.get_at(0)).unwrap();
    let ran = if schema.iter().any(|line: &String| line.starts_with("keratine_migration ")) {
        let sql = "SELECT version || name || digest || started_at || coalesce(finished_at, '?') FROM keratine_migration ORDER BY version";
        db.query_map(sql, params![], |row| row.get_at(0)).unwrap()
    } else {
        Vec::new()
    };
    (schema, ran)
}

/// What `pending` says of `steps`, once it has been seen to leave `db` as it was.
fn pending(db: &Database, steps: Vec<Migration>) -> Result<Vec<i64>, MigrateError> {
    let before = everything(db);
    let answer = Migrations::new(steps).pending(db);
    assert_eq!(everything(db), before);
    answer
}

#[test]
fn what_is_pending_is_said_and_nothing_is_changed() {
    let db = memory();
    let third = Migration::new(3, "create tag", "CREATE TABLE tag (id INTEGER)");
    let all = vec![first(), second(), third.clone()];
    // A new database, which has no table of versions and gets none.
    assert_eq!(pending(&db, all.clone()).unwrap(), vec![1, 2, 3]);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master"), 0);
    assert_eq!(pending(&db, Vec::new()).unwrap(), Vec::<i64>::new());
    // One that lacks the last two, and the last.
    Migrations::new(vec![first()]).run(&db).unwrap();
    assert_eq!(pending(&db, all.clone()).unwrap(), vec![2, 3]);
    Migrations::new(vec![first(), second()]).run(&db).unwrap();
    assert_eq!(pending(&db, all.clone()).unwrap(), vec![3]);
    // Up to date, and one that a newer program has migrated.
    Migrations::new(all.clone()).run(&db).unwrap();
    assert_eq!(pending(&db, all).unwrap(), Vec::<i64>::new());
    assert_eq!(pending(&db, vec![first(), second()]).unwrap(), Vec::<i64>::new());
}

#[test]
fn what_is_pending_has_the_errors_of_a_run() {
    let db = memory();
    assert!(matches!(pending(&db, vec![second(), first()]), Err(MigrateError::List(_))));
    let third = Migration::new(3, "create tag", "CREATE TABLE tag (id INTEGER)");
    Migrations::new(vec![first(), third.clone()]).run(&db).unwrap();
    let changed = pending(&db, vec![Migration::new(1, "create note", "CREATE TABLE note (id INTEGER)"), third.clone()]);
    assert!(matches!(&changed, Err(MigrateError::Changed { version: 1, .. })), "{:?}", changed);
    let missing = pending(&db, vec![first(), Migration::new(4, "create more", "CREATE TABLE more (id INTEGER)")]);
    assert!(matches!(&missing, Err(MigrateError::Missing { version: 3, .. })), "{:?}", missing);
    let out_of_order = pending(&db, vec![first(), second(), third.clone()]);
    assert!(matches!(&out_of_order, Err(MigrateError::OutOfOrder { version: 2, after: 3, .. })), "{:?}", out_of_order);
    db.execute("UPDATE keratine_migration SET finished_at = NULL WHERE version = 3", params![]).unwrap();
    let unfinished = pending(&db, vec![first(), third]);
    assert!(matches!(&unfinished, Err(MigrateError::Unfinished { version: 3, .. })), "{:?}", unfinished);
}

/// Keeps the first two words of each statement on the table of versions, with `!` behind one that failed.
struct Watcher {
    seen: Arc<Mutex<Vec<String>>>,
}

impl StatementObserver for Watcher {
    fn statement(&self, event: &StatementEvent<'_>) {
        if event.sql.contains("keratine_migration") {
            let words: Vec<&str> = event.sql.split_whitespace().take(2).collect();
            self.seen.lock().unwrap().push(format!("{}{}", words.join(" "), if event.error.is_some() { "!" } else { "" }));
        }
    }
}

/// What two runs of one script send about the table, the first on a new database.
fn statements_of_two_runs(db: Database) -> (Vec<String>, Vec<String>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone() });
    let list = Migrations::new(vec![first()]);
    assert_eq!(list.run(&db).unwrap(), vec![1]);
    let new = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(list.run(&db).unwrap(), Vec::<i64>::new());
    let again = std::mem::take(&mut *seen.lock().unwrap());
    (new, again)
}

#[test]
fn the_table_is_made_only_where_it_is_not_there() {
    // Under a lock that is a transaction, which the failed SELECT leaves open, and under one that is not.
    for db in [memory(), committing().0] {
        let (new, again) = statements_of_two_runs(db);
        // The failed SELECT, and the question to SQLite's catalog whether the table is there.
        assert_eq!(new, vec!["SELECT version,!", "SELECT count(*)", "CREATE TABLE", "SELECT version,", "INSERT INTO", "UPDATE keratine_migration"]);
        assert_eq!(again, vec!["SELECT version,"]);
    }
}

#[test]
fn a_file_that_may_only_be_read_runs_an_up_to_date_list_and_no_script() {
    let file = TempDb::new("read-only");
    Migrations::new(vec![first()]).run(&SqliteOptions::file(&file.path).pool(1)).unwrap();
    let reader = SqliteOptions::from_url(&format!("sqlite:file:{}?mode=ro", file.path)).unwrap().pool(1);
    assert_eq!(Migrations::new(vec![first()]).run(&reader).unwrap(), Vec::<i64>::new());
    let refused = Migrations::new(vec![first(), second()]).run(&reader).unwrap_err();
    assert!(matches!(&refused, MigrateError::Failed { version: 2, kept: Kept::Nothing, .. }), "{}", refused);
    assert!(refused.to_string().contains("INSERT INTO keratine_migration: "), "{}", refused);
}

#[test]
fn a_table_that_cannot_be_read_is_not_taken_for_one_that_is_not_there() {
    let db = memory();
    db.execute_batch("CREATE TABLE keratine_migration (version BIGINT)").unwrap();
    let unreadable = pending_error(&db);
    assert!(matches!(&unreadable, MigrateError::Database(error) if error.message().contains("name")), "{}", unreadable);
    // Nor is a database that can't be opened.
    let nowhere = SqliteOptions::file("/nonexistent/keratine.db").pool(1);
    let unreachable = pending_error(&nowhere);
    assert!(matches!(&unreachable, MigrateError::Database(error) if error.kind() == ErrorKind::Connection), "{}", unreachable);
}

fn pending_error(db: &Database) -> MigrateError {
    Migrations::new(vec![first()]).pending(db).unwrap_err()
}

#[test]
fn a_list_with_versions_out_of_order_or_a_name_too_long_is_refused() {
    let db = memory();
    let long = "x".repeat(201);
    for steps in [vec![second(), first()], vec![first(), first()], vec![Migration::new(1, "", "")], vec![Migration::new(1, &long, "")]] {
        assert!(matches!(Migrations::new(steps).run(&db), Err(MigrateError::List(_))));
    }
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master"), 0);
}

#[test]
fn a_script_is_chosen_by_the_databases_system() {
    let step = Migration::new(1, "create note", "not SQL").on("sqlite", NOTE).on("mysql", "not SQL either");
    let nothing_here = Migration::new(2, "an index", "not SQL").on("sqlite", " ");
    assert_eq!((step.script("mysql"), step.script("postgresql")), ("not SQL either", "not SQL"));
    let db = memory();
    assert_eq!(Migrations::new(vec![step, nothing_here.clone()]).run(&db).unwrap(), vec![1, 2]);
    assert_eq!(history(&db), vec!["1 create note", "2 an index"]);
    // The digest is of the script that this database ran.
    assert_eq!(Migrations::new(vec![first(), nothing_here]).run(&db).unwrap(), Vec::<i64>::new());
}

#[test]
fn a_script_that_fails_halfway_leaves_nothing_and_those_before_it_stay() {
    let db = memory();
    let failing = Migration::new(2, "create tag", "CREATE TABLE tag (id INTEGER); INSERT INTO note (text) VALUES ('x'); INSERT INTO missing VALUES (1)");
    let failed = Migrations::new(vec![first(), failing, Migration::new(3, "never", "CREATE TABLE never (id INTEGER)")]).run(&db).unwrap_err();
    match &failed {
        MigrateError::Failed { version: 2, kept: Kept::Nothing, error, .. } => assert!(error.message().contains("missing"), "{}", error),
        other => panic!("{}", other),
    }
    assert!(failed.to_string().starts_with("migration 2 (create tag) failed, and nothing of it was kept: "), "{}", failed);
    assert_eq!(history(&db), vec!["1 create note"]);
    assert_eq!(count(&db, "SELECT count(*) FROM note"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name IN ('tag', 'never')"), 0);
    // Corrected, it runs from its start.
    assert_eq!(Migrations::new(vec![first(), Migration::new(2, "create tag", "CREATE TABLE tag (id INTEGER)")]).run(&db).unwrap(), vec![2]);
}

#[test]
fn a_script_whose_commit_is_refused_leaves_nothing() {
    let db = memory();
    let child = Migration::new(
        2,
        "create child",
        "CREATE TABLE child (note INTEGER REFERENCES note(id) DEFERRABLE INITIALLY DEFERRED); INSERT INTO child VALUES (99)",
    );
    let failed = Migrations::new(vec![first(), child]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 2, error, .. } if error.kind() == ErrorKind::ForeignKeyViolation), "{}", failed);
    assert_eq!(history(&db), vec!["1 create note"]);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name = 'child'"), 0);
}

#[test]
fn a_script_that_ends_its_own_transaction_is_never_said_to_have_left_nothing() {
    let db = memory();
    let script = "CREATE TABLE a (id INTEGER); ROLLBACK; CREATE TABLE b (id INTEGER)";
    let failed = Migrations::new(vec![Migration::new(1, "rolls back", script)]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 1, kept: Kept::Unknown, .. }), "{}", failed);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name = 'b'"), 1);
}

/// SQLite in the shape of MySQL: a script that changes the schema commits what is open before each CREATE, and the lock is
/// the connection's own.
struct Committing {
    connection: Box<dyn Connection>,
    lock: Arc<AtomicBool>,
}

impl Connection for Committing {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        self.connection.execute(sql, params)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.connection.query(sql, params)
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.connection.insert(sql, params, key)
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        for statement in sql.split(';') {
            if statement.trim_start().starts_with("CREATE") && self.connection.in_transaction()? == Some(true) {
                self.connection.commit()?;
            }
            self.connection.execute_batch(statement)?;
        }
        Ok(())
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        self.connection.begin(options)
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.connection.commit()
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.connection.rollback()
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        self.connection.in_transaction()
    }

    fn lock(&mut self, _name: &str, _limit: Duration) -> Result<Lock, DbError> {
        Ok(if self.lock.swap(true, Ordering::SeqCst) { Lock::Busy } else { Lock::Held })
    }

    fn unlock(&mut self, _name: &str) -> Result<(), DbError> {
        self.lock.store(false, Ordering::SeqCst);
        Ok(())
    }
}

struct CommittingOpener {
    options: SqliteOptions,
    lock: Arc<AtomicBool>,
}

impl Connect for CommittingOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Committing { connection: self.options.connect()?, lock: self.lock.clone() }))
    }
}

fn committing() -> (Database, Arc<AtomicBool>) {
    let lock = Arc::new(AtomicBool::new(false));
    let opener = CommittingOpener { options: SqliteOptions::memory(), lock: lock.clone() };
    (Database::new(opener, PoolConfig { max_connections: 1, ..PoolConfig::default() }), lock)
}

#[test]
fn where_a_schema_change_commits_a_script_that_fails_halfway_waits_for_a_person() {
    let (db, lock) = committing();
    let failing = Migration::new(2, "create tags", "CREATE TABLE tag (id INTEGER); CREATE TABLE note (id INTEGER)");
    let failed = Migrations::new(vec![first(), failing]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 2, kept: Kept::Part, .. }), "{}", failed);
    assert!(failed.to_string().contains("what it did before the failure was kept: ") && failed.to_string().contains("delete its row"), "{}", failed);
    assert!(!lock.load(Ordering::SeqCst));
    assert_eq!(history(&db), vec!["1 create note", "2 create tags?"]);

    // Nothing runs now, with the script as it was or corrected.
    let corrected = Migrations::new(vec![first(), Migration::new(2, "create tags", "CREATE TABLE tag (id INTEGER)")]);
    let refused = corrected.run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::Unfinished { version: 2, .. }), "{}", refused);
    assert!(refused.to_string().contains("began earlier and hasn't finished") && refused.to_string().contains("finished_at"), "{}", refused);
    // A person undoes the part, and says so.
    db.execute_batch("DROP TABLE tag; DELETE FROM keratine_migration WHERE version = 2").unwrap();
    assert_eq!(corrected.run(&db).unwrap(), vec![2]);
    assert_eq!(history(&db), vec!["1 create note", "2 create tags"]);
}

#[test]
fn where_a_schema_change_commits_a_script_with_none_leaves_nothing() {
    let (db, _) = committing();
    let failing = Migration::new(2, "fill", "INSERT INTO note (text) VALUES ('x'); INSERT INTO missing VALUES (1)");
    let failed = Migrations::new(vec![first(), failing]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 2, kept: Kept::Nothing, .. }), "{}", failed);
    assert_eq!((history(&db), count(&db, "SELECT count(*) FROM note")), (vec!["1 create note".to_string()], 1));
}

/// SQLite in the shape of a libSQL server with a token that may only read: the row that says that version 2 begins is
/// refused, with an error of `kind`, and the transaction that is the lock ends over it.
struct Refusing {
    connection: Box<dyn Connection>,
    kind: ErrorKind,
}

impl Connection for Refusing {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        if sql.starts_with("INSERT INTO keratine_migration") && matches!(params.first(), Some(Value::Int(2))) {
            self.connection.rollback()?;
            return Err(DbError::new(self.kind, "no right to write"));
        }
        self.connection.execute(sql, params)
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        self.connection.query(sql, params)
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        self.connection.insert(sql, params, key)
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        self.connection.execute_batch(sql)
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        self.connection.begin(options)
    }

    fn commit(&mut self) -> Result<(), DbError> {
        self.connection.commit()
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        self.connection.rollback()
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        self.connection.in_transaction()
    }

    fn lock(&mut self, name: &str, limit: Duration) -> Result<Lock, DbError> {
        self.connection.lock(name, limit)
    }
}

struct RefusingOpener {
    kind: ErrorKind,
}

impl Connect for RefusingOpener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Refusing { connection: SqliteOptions::memory().connect()?, kind: self.kind }))
    }
}

#[test]
fn a_script_whose_first_row_is_refused_leaves_nothing_even_where_the_lock_ends_with_it() {
    // An error of the connection says nothing of what was done, so there it isn't known.
    for (kind, expected) in [(ErrorKind::Statement, Kept::Nothing), (ErrorKind::Connection, Kept::Unknown)] {
        let db = Database::new(RefusingOpener { kind }, PoolConfig { max_connections: 1, ..PoolConfig::default() });
        let failed = Migrations::new(vec![first(), second()]).run(&db).unwrap_err();
        match &failed {
            MigrateError::Failed { version: 2, kept, error, .. } => assert_eq!((*kept, error.kind()), (expected, kind), "{}", failed),
            _ => panic!("{}", failed),
        }
        assert!(failed.to_string().contains("INSERT INTO keratine_migration: no right to write"), "{}", failed);
        if expected == Kept::Nothing {
            assert_eq!(history(&db), vec!["1 create note"]);
        }
    }
}

#[test]
fn a_script_outside_a_transaction_is_written_down_before_it_runs_and_after() {
    // VACUUM is a statement that SQLite refuses in a transaction, as PostgreSQL does CREATE INDEX CONCURRENTLY.
    let (db, lock) = committing();
    let inside = Migration::new(2, "tidy", "VACUUM");
    let failed = Migrations::new(vec![first(), inside.clone()]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 2, kept: Kept::Nothing, .. }), "{}", failed);
    assert_eq!(Migrations::new(vec![first(), inside.outside_transaction(), Migration::new(3, "create tag", "CREATE TABLE tag (id INTEGER)")]).run(&db).unwrap(), vec![2, 3]);
    assert_eq!(history(&db), vec!["1 create note", "2 tidy", "3 create tag"]);
    assert!(!lock.load(Ordering::SeqCst));
}

#[test]
fn a_script_outside_a_transaction_that_fails_waits_for_a_person() {
    let (db, lock) = committing();
    let failing = Migration::new(2, "fill", "INSERT INTO note (text) VALUES ('x'); INSERT INTO missing VALUES (1)").outside_transaction();
    let failed = Migrations::new(vec![first(), failing.clone()]).run(&db).unwrap_err();
    assert!(matches!(&failed, MigrateError::Failed { version: 2, kept: Kept::Part, .. }), "{}", failed);
    assert!(failed.to_string().contains("the invalid index"), "{}", failed);
    assert!(!lock.load(Ordering::SeqCst));
    // The first statement stays, where `run_step` would have taken it back.
    assert_eq!((history(&db), count(&db, "SELECT count(*) FROM note")), (vec!["1 create note".to_string(), "2 fill?".to_string()], 2));
    let refused = Migrations::new(vec![first(), failing.clone()]).run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::Unfinished { version: 2, .. }), "{}", refused);
    // A person finishes it by hand, and says so.
    db.execute("UPDATE keratine_migration SET finished_at = 1 WHERE version = 2", params![]).unwrap();
    assert_eq!(Migrations::new(vec![first(), failing]).run(&db).unwrap(), Vec::<i64>::new());
}

#[test]
fn sqlite_refuses_a_list_with_a_script_outside_a_transaction_and_runs_none_of_it() {
    let db = memory();
    let tidy = Migration::new(2, "tidy", "VACUUM").outside_transaction();
    let refused = Migrations::new(vec![first(), tidy.clone()]).run(&db).unwrap_err();
    assert!(matches!(&refused, MigrateError::List(_)), "{}", refused);
    assert!(refused.to_string().contains("migration 2 (tidy) is to run outside a transaction"), "{}", refused);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name = 'note'"), 0);
    // With nothing to run here, or once it is written down as run by hand, the list runs.
    assert_eq!(Migrations::new(vec![first(), tidy.clone().on("sqlite", "")]).run(&db).unwrap(), vec![1, 2]);
    assert_eq!(Migrations::new(vec![first(), tidy.on("sqlite", "").outside_transaction()]).run(&db).unwrap(), Vec::<i64>::new());
}

#[test]
fn the_script_given_last_is_the_one_outside_a_transaction() {
    // PostgreSQL's runs outside one, so SQLite runs its own as any other.
    let index = Migration::new(2, "index text", "CREATE INDEX note_text ON note (text)")
        .on("postgresql", "CREATE INDEX CONCURRENTLY note_text ON note (text)")
        .outside_transaction();
    let outside = |system: &str| index.script_for(system).runs_outside();
    assert_eq!((outside("postgresql"), outside("mysql"), outside("sqlite")), (true, false, false));
    let db = memory();
    assert_eq!(Migrations::new(vec![first(), index.clone()]).run(&db).unwrap(), vec![1, 2]);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE name = 'note_text'"), 1);
}

/// A file in the temporary directory, removed with its WAL files when dropped.
struct TempDb {
    path: String,
}

impl TempDb {
    fn new(name: &str) -> TempDb {
        let path = std::env::temp_dir().join(format!("keratine-migrate-{}-{}.db", name, std::process::id())).to_string_lossy().to_string();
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
fn programs_that_start_at_once_run_each_script_once_between_them() {
    const PROGRAMS: usize = 6;
    let file = TempDb::new("at-once");
    // Options made apart share no turn to write, as programs don't, so they meet at SQLite's lock.
    let open = || SqliteOptions::file(&file.path).pool(2);
    let mut steps = vec![first()];
    for version in 2..=8 {
        steps.push(Migration::new(version, "add a note", "INSERT INTO note (text) VALUES ('another')"));
    }
    let migrations = Migrations::new(steps);
    let mut threads = Vec::new();
    for _ in 0..PROGRAMS {
        let (db, migrations) = (open(), migrations.clone());
        threads.push(std::thread::spawn(move || migrations.run(&db)));
    }
    let mut ran = Vec::new();
    for thread in threads {
        ran.extend(thread.join().unwrap().unwrap());
    }
    ran.sort();
    assert_eq!(ran, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    let db = open();
    assert_eq!((count(&db, "SELECT count(*) FROM note"), history(&db).len()), (8, 8));
}

#[test]
fn a_run_waits_for_the_lock_no_longer_than_it_is_told() {
    let file = TempDb::new("lock-timeout");
    let holder = SqliteOptions::file(&file.path).pool(1);
    let mut holder = holder.connection().unwrap();
    let refused = holder.with_lock(crate::LOCK, Duration::ZERO, |_| -> Result<MigrateError, DbError> {
        let db = SqliteOptions::file(&file.path).pool(1);
        Ok(Migrations::new(vec![first()]).lock_timeout(Duration::from_millis(200)).run(&db).unwrap_err())
    });
    let refused = refused.unwrap();
    assert!(matches!(&refused, MigrateError::Database(error) if error.is_concurrency_failure()), "{}", refused);
    assert!(refused.to_string().contains("the lock keratine_migrate didn't come free within 200 ms"), "{}", refused);
}
