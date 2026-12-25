//! Changes to a database's schema, each run once and in order, and written down in the database, as Flyway and sqlx's
//! `migrate!` do it.
//!
//! The scripts are values in the program, numbered from low to high, and one may have other SQL for a database that
//! spells it another way, by `DbTarget::system`:
//!
//! ```ignore
//! let migrations = Migrations::new(vec![
//!     Migration::new(1, "create note", "CREATE TABLE note (id INTEGER PRIMARY KEY AUTOINCREMENT, text TEXT NOT NULL)")
//!         .on("mysql", "CREATE TABLE note (id BIGINT AUTO_INCREMENT PRIMARY KEY, text TEXT NOT NULL)")
//!         .on("postgresql", "CREATE TABLE note (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, text TEXT NOT NULL)"),
//!     Migration::new(2, "add due", "ALTER TABLE note ADD COLUMN due BIGINT"),
//! ]);
//! let ran = migrations.run(&db)?;   // the versions that it ran: [1, 2] on a new database, and then []
//! ```
//!
//! The table `keratine_migration` has a row for each script that ran, with its digest, so a script is changed by adding
//! another after it: one that was edited after it ran is an error.
//!
//! Each script runs under a lock by name, `PooledConnection::with_lock`, so programs that start at once run it once
//! between them, and in a transaction with its row in the table. Where the database takes a schema change back with its
//! transaction, as SQLite and PostgreSQL do, a script that fails leaves nothing. MySQL commits at each such statement, so
//! what ran before the failure stays, and so does the script's row, with no `finished_at`: nothing more runs then until a
//! person has looked.
//!
//! A statement that refuses to run in a transaction, as PostgreSQL's `CREATE INDEX CONCURRENTLY` does, is a script of its
//! own with `Migration::outside_transaction`, which can fail halfway on every database.
//!
//! `migrations.pending(&db)?` gives the versions that haven't run and changes nothing, for a program whose migrations are
//! run by another, and which refuses to start before they are.
//!
//! `notes/decisions/migrations.md` says why it is built this way.

mod error;
mod history;

use std::time::Duration;

use keratine_db::{Database, DbError, ErrorKind, PooledConnection};

pub use error::{Kept, MigrateError};

/// The lock that `Migrations::run` holds while it reads the table and runs one script.
pub const LOCK: &str = "keratine_migrate";

/// How long `run` waits for the lock, unless `lock_timeout` says otherwise, in seconds.
const LOCK_SECONDS: u64 = 60;

#[derive(Clone, Debug)]
struct Script {
    sql: String,
    is_outside: bool,
}

impl Script {
    fn new(sql: &str) -> Script {
        Script { sql: String::from(sql), is_outside: false }
    }

    fn is_empty(&self) -> bool {
        self.sql.trim().is_empty()
    }

    /// Whether it runs outside a transaction; one with nothing to run has no need to.
    fn runs_outside(&self) -> bool {
        self.is_outside && !self.is_empty()
    }
}

/// One change of the schema: a version, a name for people, and an SQL script.
#[derive(Clone, Debug)]
pub struct Migration {
    version: i64,
    name: String,
    script: Script,
    /// The scripts of the databases that have one of their own, by their systems.
    others: Vec<(String, Script)>,
}

impl Migration {
    /// The script `sql`, of one or more statements separated by `;`, as `Database::execute_batch` takes it.
    ///
    /// It has no `BEGIN` or `COMMIT` of its own, since it runs in a transaction, unless `outside_transaction` says
    /// otherwise.
    pub fn new(version: i64, name: &str, sql: &str) -> Migration {
        Migration { version, name: String::from(name), script: Script::new(sql), others: Vec::new() }
    }

    /// `sql` in place of the script on the databases whose `DbTarget::system` is `system`, such as `mysql`,
    /// `postgresql` or `sqlite`, which is a libSQL server's too. An empty one has nothing to run there, and is written
    /// down as the others are.
    pub fn on(mut self, system: &str, sql: &str) -> Migration {
        self.others.push((String::from(system), Script::new(sql)));
        self
    }

    /// Has the script given just before this, by `new` or by `on`, run outside a transaction, for a statement that
    /// refuses to run in one, as PostgreSQL's `CREATE INDEX CONCURRENTLY` does:
    ///
    /// ```ignore
    /// Migration::new(3, "index due", "CREATE INDEX note_due ON note (due)")
    ///     .on("postgresql", "CREATE INDEX CONCURRENTLY note_due ON note (due)")
    ///     .outside_transaction()          // PostgreSQL's alone
    /// ```
    ///
    /// The script is one statement: PostgreSQL runs several that are sent together in a transaction of their own. No
    /// database takes it back when it fails, so what it did stays, `Kept::Part`, and nothing more runs until a person has
    /// looked.
    ///
    /// SQLite and libSQL have no lock but their write transaction, so nothing can run there outside a transaction and
    /// once between several programs: `run` refuses the list with `MigrateError::List`, and runs nothing of it, while
    /// such a script of theirs is pending.
    pub fn outside_transaction(mut self) -> Migration {
        match self.others.last_mut() {
            Some((_, script)) => script.is_outside = true,
            None => self.script.is_outside = true,
        }
        self
    }

    pub fn version(&self) -> i64 {
        self.version
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The script for the databases of `system`.
    pub fn script(&self, system: &str) -> &str {
        &self.script_for(system).sql
    }

    fn script_for(&self, system: &str) -> &Script {
        match self.others.iter().rev().find(|(name, _)| name == system) {
            Some((_, script)) => script,
            None => &self.script,
        }
    }
}

/// A schema's whole list of migrations, from the first to the newest.
#[derive(Clone, Debug)]
pub struct Migrations {
    steps: Vec<Migration>,
    lock_timeout: Duration,
}

impl Migrations {
    /// `steps`, whose versions go up; `run` refuses a list whose versions don't.
    pub fn new(steps: Vec<Migration>) -> Migrations {
        Migrations { steps, lock_timeout: Duration::from_secs(LOCK_SECONDS) }
    }

    /// How long `run` waits for another program that is running a script, before it fails with
    /// `ErrorKind::Concurrency`: 60 seconds by default, for each script. A program that has to start while another one
    /// changes a large table gives it longer than that takes.
    pub fn lock_timeout(mut self, limit: Duration) -> Migrations {
        self.lock_timeout = limit;
        self
    }

    /// Runs the scripts that haven't run on `db`, in order, and returns their versions; it stops at the first that fails,
    /// and keeps those before it.
    ///
    /// Before each, it compares the table with the list, and runs nothing if a script has changed or is gone from the
    /// list, or didn't finish. Versions above the list's last are let be: a newer program has run them, and this one may
    /// be an older one that starts again during a rollout.
    ///
    /// It makes the table `keratine_migration` only where it isn't there, so where nothing is left to run, a role that
    /// may read that table and no more is enough. The lock takes no right of its own.
    pub fn run(&self, db: &Database) -> Result<Vec<i64>, MigrateError> {
        history::check_list(&self.steps)?;
        let system = db.target().system.clone();
        let mut connection = db.connection()?;
        let mut ran = Vec::new();
        loop {
            // The lock is taken for each script, so that a database whose lock is its write transaction keeps each as it
            // finishes, and lets other writers in between.
            let mut running = None;
            let outcome = connection.with_lock(LOCK, self.lock_timeout, |connection| self.run_next(connection, &system, &mut running));
            let step = match running {
                Some(step) => step,
                None => return outcome.map(|_| ran),
            };
            match outcome {
                Ok(()) => ran.push(step.version),
                // The script ran, and then its lock couldn't be let go, which is where SQLite commits it.
                Err(MigrateError::Database(error)) => return Err(MigrateError::failed(step, Kept::Unknown, error)),
                Err(error) => return Err(error),
            }
            if self.steps.last().map_or(true, |last| last.version == step.version) {
                return Ok(ran);
            }
        }
    }

    /// The versions of the scripts that haven't run on `db`, in order, which `run` would run now; none if the schema is up
    /// to date. A list that doesn't fit what ran gives the errors that `run` gives.
    ///
    /// It changes nothing, and takes a role that may read `keratine_migration` and no more. Where that table isn't there,
    /// everything is pending. It takes no lock and waits for nobody, so a script that another program is running now is
    /// pending still, or, where its first statement has committed, as on MySQL, `Unfinished`.
    pub fn pending(&self, db: &Database) -> Result<Vec<i64>, MigrateError> {
        history::check_list(&self.steps)?;
        let ran = history::look(&mut db.connection()?)?;
        let waiting = history::pending(&self.steps, &db.target().system, &ran)?;
        Ok(waiting.iter().map(|step| step.version).collect())
    }

    /// Runs the first script that hasn't run, if there is one, which it puts into `running`.
    fn run_next<'a>(&'a self, connection: &mut PooledConnection, system: &str, running: &mut Option<&'a Migration>) -> Result<(), MigrateError> {
        let history = history::read(connection)?;
        let waiting = history::pending(&self.steps, system, &history)?;
        if connection.in_transaction() {
            // The lock is the transaction. A list with a script that can't run in it is refused before any of it runs.
            if let Some(step) = waiting.iter().find(|step| step.script_for(system).runs_outside()) {
                return Err(MigrateError::List(format!(
                    "migration {} ({}) is to run outside a transaction, and this database has no lock but its write transaction, which keeps other \
                     programs from running the script too; give it a script for {} that runs in a transaction, or an empty one",
                    step.version, step.name, system
                )));
            }
        }
        if let Some(step) = waiting.first().copied() {
            *running = Some(step);
            let script = step.script_for(system);
            if script.runs_outside() {
                run_outside(connection, step, &script.sql)?;
            } else {
                run_step(connection, step, script)?;
            }
        }
        Ok(())
    }
}

/// Runs `step`'s script and writes it down, in one transaction.
///
/// The row that says that it began goes in first. A database whose schema changes commit, as MySQL's do, commits the row
/// with the first of them, so it is there if the script fails after that or the process dies, and nothing here has to
/// know which databases those are.
fn run_step(connection: &mut PooledConnection, step: &Migration, script: &Script) -> Result<(), MigrateError> {
    let mut has_started = false;
    let mut has_run = false;
    let mut is_noted = false;
    let outcome: Result<(), DbError> = connection.transaction(|tx| {
        history::begin(tx, step, &script.sql)?;
        has_started = true;
        if !script.is_empty() {
            tx.execute_batch(&script.sql)?;
        }
        has_run = true;
        history::finish(tx, step.version)?;
        is_noted = true;
        Ok(())
    });
    let error = match outcome {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    // The whole script ran, and committed on the way, so its transaction was over when it was to be noted. If its row is
    // there, it is noted now.
    if has_run && !is_noted && matches!(history::finish(connection, step.version), Ok(true)) {
        return Ok(());
    }
    let kept = match history::has_begun(connection, step.version) {
        Ok(true) => Kept::Part,
        // A script that rolled its transaction back by itself, and went on after it, has no row and may have changed
        // anything.
        Ok(false) if has_run && !is_noted => Kept::Unknown,
        Ok(false) => Kept::Nothing,
        // The table can't be asked, as where the lock is a transaction that ended with the failure. The database refused
        // the row, so the script never started. An error of the connection says no such thing.
        Err(_) if !has_started && error.kind() != ErrorKind::Connection => Kept::Nothing,
        Err(_) => Kept::Unknown,
    };
    Err(MigrateError::failed(step, kept, error))
}

/// Runs `step`'s script outside a transaction, between two statements that write down that it began and that it finished.
///
/// The first is committed before the script starts, so whatever ends it halfway, an error or the death of this process,
/// leaves the row unfinished, and nothing more runs until a person has looked.
fn run_outside(connection: &mut PooledConnection, step: &Migration, script: &str) -> Result<(), MigrateError> {
    if let Err(error) = history::begin(connection, step, script) {
        // The script hasn't run. Its row is there only if the connection broke after the server had written it.
        let kept = if error.kind() == ErrorKind::Connection { Kept::Unknown } else { Kept::Nothing };
        return Err(MigrateError::failed(step, kept, error));
    }
    let outcome = connection.execute_batch(script).and_then(|_| history::finish(connection, step.version));
    outcome.map(|_| ()).map_err(|error| MigrateError::failed(step, Kept::Part, error))
}

#[cfg(test)]
mod tests;
