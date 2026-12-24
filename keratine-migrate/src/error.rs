use std::fmt;

use keratine_db::DbError;

use crate::Migration;

/// How much of a script that failed is in the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Nothing: its transaction was rolled back, so a corrected script runs from its start.
    Nothing,
    /// What it did before the failure, since the script committed on the way, as MySQL does at each schema change, or ran
    /// outside a transaction. Its row is in the table, unfinished, so nothing more runs until a person has looked.
    Part,
    /// It couldn't be learnt, as when the connection was lost or the script ended its transaction by itself.
    Unknown,
}

/// Why `Migrations::run` stopped, or `Migrations::pending` has no answer. Nothing after the script that it names has run.
#[derive(Clone, Debug)]
pub enum MigrateError {
    /// The program's list can't be run: its versions don't go up, a name doesn't fit, or a script is to run outside a
    /// transaction on SQLite or libSQL, which can't.
    List(String),
    /// The script has another text than when it ran.
    Changed { version: i64, name: String },
    /// The script ran, and the list has later ones and no longer this one.
    Missing { version: i64, name: String },
    /// The script hasn't run, and the later one `after` has.
    OutOfOrder { version: i64, name: String, after: i64 },
    /// The script began in an earlier run, which failed or died before it finished, and kept a part of it. From
    /// `pending`, which takes no lock, it may also be a script that another program is running now.
    Unfinished { version: i64, name: String },
    /// The script failed, with `error`.
    Failed { version: i64, name: String, kept: Kept, error: DbError },
    /// The database failed outside a script. Of kind `Concurrency`, another program held the lock for too long.
    Database(DbError),
}

/// What a person does about a script of which a part is in the database.
const TO_REPAIR: &str = "compare the schema with the script; then undo what is there of it, such as the invalid index of a CREATE INDEX \
                         CONCURRENTLY, and delete its row from keratine_migration, to have it run again from its start, or finish it by \
                         hand and set the row's finished_at, to go on after it";

impl MigrateError {
    pub(crate) fn failed(step: &Migration, kept: Kept, error: DbError) -> MigrateError {
        MigrateError::Failed { version: step.version(), name: String::from(step.name()), kept, error }
    }
}

impl From<DbError> for MigrateError {
    fn from(error: DbError) -> MigrateError {
        MigrateError::Database(error)
    }
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrateError::List(why) => write!(f, "the list of migrations can't be run: {}", why),
            MigrateError::Changed { version, name } => {
                write!(f, "migration {} ({}) was changed after it ran; put it back as it was, and add the change as a new migration", version, name)
            }
            MigrateError::Missing { version, name } => write!(f, "migration {} ({}) has run, and the list no longer has it", version, name),
            MigrateError::OutOfOrder { version, name, after } => {
                write!(f, "migration {} ({}) hasn't run, and the later {} has; give it a version after that", version, name, after)
            }
            MigrateError::Unfinished { version, name } => {
                write!(f, "migration {} ({}) began earlier and hasn't finished; unless another program is running it now, a part of it may be in the database: {}", version, name, TO_REPAIR)
            }
            MigrateError::Failed { version, name, kept, error } => {
                write!(f, "migration {} ({}) failed", version, name)?;
                match kept {
                    Kept::Nothing => write!(f, ", and nothing of it was kept: {}", error),
                    Kept::Part => write!(f, ", and what it did before the failure was kept: {}; {}", error, TO_REPAIR),
                    Kept::Unknown => write!(f, ", and whether a part of it was kept isn't known: {}", error),
                }
            }
            MigrateError::Database(error) => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for MigrateError {}
