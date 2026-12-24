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
//! `migrations.pending(&db)?` gives the versions that haven't run and changes nothing, for a program whose migrations are
//! run by another, and which refuses to start before they are.
//!
//! `notes/decisions/migrations.md` says why it is built this way.

mod error;
mod history;

use std::time::Duration;

use keratine_db::{Database, DbError, PooledConnection};

pub use error::{Kept, MigrateError};

/// The lock that `Migrations::run` holds while it reads the table and runs one script.
pub const LOCK: &str = "keratine_migrate";

/// How long `run` waits for the lock, unless `lock_timeout` says otherwise, in seconds.
const LOCK_SECONDS: u64 = 60;

/// One change of the schema: a version, a name for people, and an SQL script.
#[derive(Clone, Debug)]
pub struct Migration {
    version: i64,
    name: String,
    sql: String,
    /// The scripts of the databases that have one of their own, by their systems.
    others: Vec<(String, String)>,
}

impl Migration {
    /// The script `sql`, of one or more statements separated by `;`, as `Database::execute_batch` takes it.
    ///
    /// It has no `BEGIN` or `COMMIT` of its own, since it runs in a transaction.
    pub fn new(version: i64, name: &str, sql: &str) -> Migration {
        Migration { version, name: String::from(name), sql: String::from(sql), others: Vec::new() }
    }

    /// `sql` in place of the script on the databases whose `DbTarget::system` is `system`, such as `mysql`,
    /// `postgresql` or `sqlite`, which is a libSQL server's too. An empty one has nothing to run there, and is written
    /// down as the others are.
    pub fn on(mut self, system: &str, sql: &str) -> Migration {
        self.others.push((String::from(system), String::from(sql)));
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
        match self.others.iter().rev().find(|(name, _)| name == system) {
            Some((_, sql)) => sql,
            None => &self.sql,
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
        if let Some(step) = history::pending(&self.steps, system, &history)?.first().copied() {
            *running = Some(step);
            run_step(connection, step, step.script(system))?;
        }
        Ok(())
    }
}

/// Runs `step`'s script and writes it down, in one transaction.
///
/// The row that says that it began goes in first. A database whose schema changes commit, as MySQL's do, commits the row
/// with the first of them, so it is there if the script fails after that or the process dies, and nothing here has to
/// know which databases those are.
fn run_step(connection: &mut PooledConnection, step: &Migration, script: &str) -> Result<(), MigrateError> {
    let mut has_run = false;
    let mut is_noted = false;
    let outcome: Result<(), DbError> = connection.transaction(|tx| {
        history::begin(tx, step, script)?;
        if !script.trim().is_empty() {
            tx.execute_batch(script)?;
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
        Err(_) => Kept::Unknown,
    };
    Err(MigrateError::failed(step, kept, error))
}

#[cfg(test)]
mod tests;
