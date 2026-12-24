//! The notes, and the table that keeps them.

use keratine::json_fields;
use keratine_db::{named_params, Database, DbError};
use keratine_migrate::{MigrateError, Migration, Migrations};

/// The schema, as scripts that each run once. A change of it is another one at the end: what has run stays as it is.
fn migrations() -> Migrations {
    Migrations::new(vec![Migration::new(
        1,
        "create note",
        "CREATE TABLE note (id INTEGER PRIMARY KEY AUTOINCREMENT, text TEXT NOT NULL)",
    )])
}

pub struct Note {
    pub id: i64,
    pub text: String,
}

json_fields!(ToJson for Note { id: "id", text: "text" });

#[derive(Clone)]
pub struct Notes {
    db: Database,
}

impl Notes {
    /// The notes in `db`, once the scripts that it lacks have run.
    pub fn open(db: Database) -> Result<Notes, MigrateError> {
        migrations().run(&db)?;
        Ok(Notes { db })
    }

    pub fn add(&self, text: &str) -> Result<Note, DbError> {
        let id = self.db.insert("INSERT INTO note (text) VALUES (:text)", named_params! { text: text }, "id")?;
        Ok(Note { id, text: text.to_string() })
    }

    pub fn list(&self) -> Result<Vec<Note>, DbError> {
        self.db.query_map("SELECT id, text FROM note ORDER BY id", named_params!(), |row| {
            Ok(Note { id: row.get("id")?, text: row.get("text")? })
        })
    }
}
