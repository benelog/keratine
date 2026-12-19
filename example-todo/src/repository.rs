//! The todo table: its definition for each database, and the statements that read and change it.

use keratine_db::{params, Database, DbError, Row};

use crate::todo::{Todo, TodoInput};

fn todo_from_row(row: &Row) -> Result<Todo, DbError> {
    Ok(Todo { id: row.get("id")?, title: row.get("title")?, done: row.get("done")?, created_at: row.get("created_at")? })
}

/// The SQL that differs between the databases: here, only the table's definition.
#[derive(Clone, Copy, Debug)]
pub enum Schema {
    Sqlite,
    MySql,
}

impl Schema {
    fn create_table(self) -> &'static str {
        match self {
            Schema::Sqlite => {
                "CREATE TABLE IF NOT EXISTS todo (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     title TEXT NOT NULL,
                     done INTEGER NOT NULL DEFAULT 0,
                     created_at INTEGER NOT NULL
                 )"
            }
            Schema::MySql => {
                "CREATE TABLE IF NOT EXISTS todo (
                     id BIGINT AUTO_INCREMENT PRIMARY KEY,
                     title VARCHAR(200) NOT NULL,
                     done BOOLEAN NOT NULL DEFAULT FALSE,
                     created_at BIGINT NOT NULL
                 )"
            }
        }
    }
}

const COLUMNS: &str = "SELECT id, title, done, created_at FROM todo";

/// The todo table, in SQL that both SQLite and MySQL accept.
#[derive(Clone)]
pub struct TodoRepository {
    db: Database,
}

impl TodoRepository {
    /// Creates the table if it is missing.
    pub fn create(db: Database, schema: Schema) -> Result<TodoRepository, DbError> {
        db.execute_batch(schema.create_table())?;
        Ok(TodoRepository { db })
    }

    pub fn list(&self, done: Option<bool>) -> Result<Vec<Todo>, DbError> {
        match done {
            Some(done) => self.db.query_map(&format!("{} WHERE done = ? ORDER BY id", COLUMNS), params![done], todo_from_row),
            None => self.db.query_map(&format!("{} ORDER BY id", COLUMNS), params![], todo_from_row),
        }
    }

    pub fn find(&self, id: i64) -> Result<Option<Todo>, DbError> {
        match self.db.query_one(&format!("{} WHERE id = ?", COLUMNS), params![id])? {
            Some(row) => Ok(Some(todo_from_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Adds a todo created at `created_at`, in milliseconds since the Unix epoch; the caller reads the clock.
    pub fn add(&self, title: &str, created_at: i64) -> Result<Todo, DbError> {
        self.db.transaction(|tx| {
            let inserted = tx.execute("INSERT INTO todo (title, created_at) VALUES (?, ?)", params![title, created_at])?;
            let id = match inserted.last_insert_id {
                Some(id) => id,
                None => return Err(DbError::statement("the database reported no id for the new todo")),
            };
            match tx.query_one(&format!("{} WHERE id = ?", COLUMNS), params![id])? {
                Some(row) => todo_from_row(&row),
                None => Err(DbError::statement("the new todo vanished")),
            }
        })
    }

    /// Changes the fields that `input` has; `None` if there is no such todo.
    pub fn update(&self, id: i64, input: &TodoInput) -> Result<Option<Todo>, DbError> {
        self.db.transaction(|tx| {
            if let Some(title) = &input.title {
                tx.execute("UPDATE todo SET title = ? WHERE id = ?", params![title, id])?;
            }
            if let Some(done) = input.done {
                tx.execute("UPDATE todo SET done = ? WHERE id = ?", params![done, id])?;
            }
            match tx.query_one(&format!("{} WHERE id = ?", COLUMNS), params![id])? {
                Some(row) => Ok(Some(todo_from_row(&row)?)),
                None => Ok(None),
            }
        })
    }

    /// Whether there was such a todo to delete.
    pub fn delete(&self, id: i64) -> Result<bool, DbError> {
        Ok(self.db.execute("DELETE FROM todo WHERE id = ?", params![id])?.rows_affected > 0)
    }
}
