//! The table of the scripts that ran, and what it says of a list of them.

use std::time::{SystemTime, UNIX_EPOCH};

use keratine_db::{params, DbError, PooledConnection};

use crate::{MigrateError, Migration};

/// In SQL that every database takes. The times are milliseconds since the Unix epoch, and `finished_at` is NULL for a
/// script that began and didn't finish.
const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS keratine_migration (
    version BIGINT NOT NULL PRIMARY KEY,
    name VARCHAR(200) NOT NULL,
    digest VARCHAR(64) NOT NULL,
    started_at BIGINT NOT NULL,
    finished_at BIGINT
)";

/// The longest name that the table holds, in characters.
const MAX_NAME: usize = 200;

/// A row of the table.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    pub(crate) version: i64,
    pub(crate) name: String,
    pub(crate) digest: String,
    pub(crate) is_finished: bool,
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis().min(i64::MAX as u128) as i64)
}

/// The SHA-256 of a script's text, as it is written.
pub(crate) fn digest(script: &str) -> String {
    kera_sha::to_hex(&kera_sha::sha256(script.as_bytes()))
}

/// Refuses a list whose versions don't go up, or whose names don't fit the table.
pub(crate) fn check_list(steps: &[Migration]) -> Result<(), MigrateError> {
    let mut before: Option<i64> = None;
    for step in steps {
        if let Some(before) = before {
            if step.version <= before {
                return Err(MigrateError::List(format!("version {} comes after version {}, and versions go up", step.version, before)));
            }
        }
        if step.name.is_empty() || step.name.chars().count() > MAX_NAME {
            return Err(MigrateError::List(format!("the name of version {} has to have 1 to {} characters", step.version, MAX_NAME)));
        }
        before = Some(step.version);
    }
    Ok(())
}

/// The rows of the table, which it makes if it isn't there, and only then: a role that may do no more than read the table
/// can run a list of which nothing is left to run. It is called under the lock, so no other program makes the table
/// between the two.
pub(crate) fn read(connection: &mut PooledConnection) -> Result<Vec<Ran>, DbError> {
    if let Some(ran) = rows_if_there(connection)? {
        return Ok(ran);
    }
    connection.execute_batch(CREATE_TABLE)?;
    rows(connection)
}

/// The rows of the table, or none if it isn't there; it changes nothing.
pub(crate) fn look(connection: &mut PooledConnection) -> Result<Vec<Ran>, DbError> {
    Ok(rows_if_there(connection)?.unwrap_or_default())
}

/// The rows of the table, or `None` if there is no such table.
fn rows_if_there(connection: &mut PooledConnection) -> Result<Option<Vec<Ran>>, DbError> {
    match rows(connection) {
        Ok(ran) => Ok(Some(ran)),
        Err(error) if is_table_missing(connection, &error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `error`, of a query of the table, says that there is no such table, and not that the role may not read it,
/// that the file is locked, or the like.
///
/// Servers say it by an SQLSTATE. SQLite has none, and one code for this and for every other mistake in a statement, so
/// there its catalog is asked.
fn is_table_missing(connection: &mut PooledConnection, error: &DbError) -> bool {
    match error.sql_state() {
        // PostgreSQL's undefined_table, and MySQL's ER_NO_SUCH_TABLE.
        Some(state) => state == "42P01" || state == "42S02",
        None => {
            let sql = "SELECT count(*) FROM sqlite_master WHERE name = 'keratine_migration'";
            let count = connection.query_one(sql, params![]).ok().flatten().and_then(|row| row.get_at::<i64>(0).ok());
            count == Some(0)
        }
    }
}

fn rows(connection: &mut PooledConnection) -> Result<Vec<Ran>, DbError> {
    connection.query_map("SELECT version, name, digest, finished_at FROM keratine_migration ORDER BY version", params![], |row| {
        Ok(Ran {
            version: row.get("version")?,
            name: row.get("name")?,
            digest: row.get("digest")?,
            is_finished: row.get::<Option<i64>>("finished_at")?.is_some(),
        })
    })
}

/// Those of `steps` that haven't run, by the table's rows, which are in order; an error if they don't belong together.
pub(crate) fn pending<'a>(steps: &'a [Migration], system: &str, history: &[Ran]) -> Result<Vec<&'a Migration>, MigrateError> {
    if let Some(ran) = history.iter().find(|ran| !ran.is_finished) {
        return Err(MigrateError::Unfinished { version: ran.version, name: ran.name.clone() });
    }
    let last = match steps.last() {
        Some(step) => step.version,
        None => return Ok(Vec::new()),
    };
    for ran in history {
        match steps.iter().find(|step| step.version == ran.version) {
            Some(step) if digest(step.script(system)) != ran.digest => {
                return Err(MigrateError::Changed { version: step.version, name: step.name.clone() });
            }
            None if ran.version < last => return Err(MigrateError::Missing { version: ran.version, name: ran.name.clone() }),
            _ => {}
        }
    }
    let waiting: Vec<&Migration> = steps.iter().filter(|step| !history.iter().any(|ran| ran.version == step.version)).collect();
    if let (Some(step), Some(newest)) = (waiting.first(), history.last()) {
        if step.version < newest.version {
            return Err(MigrateError::OutOfOrder { version: step.version, name: step.name.clone(), after: newest.version });
        }
    }
    Ok(waiting)
}

/// Writes down that `step` begins.
pub(crate) fn begin(connection: &mut PooledConnection, step: &Migration, script: &str) -> Result<(), DbError> {
    let sql = "INSERT INTO keratine_migration (version, name, digest, started_at) VALUES (?, ?, ?, ?)";
    connection.execute(sql, params![step.version, step.name.as_str(), digest(script), now_millis()]).map(|_| ()).map_err(|error| refused("INSERT INTO", &error))
}

/// Writes down that a script has finished; `false` if nothing says that it began.
pub(crate) fn finish(connection: &mut PooledConnection, version: i64) -> Result<bool, DbError> {
    let sql = "UPDATE keratine_migration SET finished_at = ? WHERE version = ? AND finished_at IS NULL";
    let changed = connection.execute(sql, params![now_millis(), version]).map_err(|error| refused("UPDATE", &error))?;
    Ok(changed > 0)
}

/// `error` with the statement that it is of, `verb` on the table. PostgreSQL's `permission denied for table` leaves out
/// which right the role lacks, and an error of this table isn't to be taken for one of the script.
fn refused(verb: &str, error: &DbError) -> DbError {
    let message = format!("{} keratine_migration: {}", verb, error.message());
    match (error.code(), error.sql_state()) {
        (Some(code), state) => DbError::from_database(error.kind(), code, state, &message),
        (None, Some(state)) => DbError::with_sql_state(error.kind(), state, &message),
        (None, None) => DbError::new(error.kind(), &message),
    }
}

pub(crate) fn has_begun(connection: &mut PooledConnection, version: i64) -> Result<bool, DbError> {
    Ok(connection.query_one("SELECT version FROM keratine_migration WHERE version = ?", params![version])?.is_some())
}
