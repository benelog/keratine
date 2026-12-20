//! The todo table: its definition for each database, and the statements that read and change it.

use keratine_db::{named_params, Database, DbError, Row};

use crate::todo::{Todo, TodoInput};

fn todo_from_row(row: &Row) -> Result<Todo, DbError> {
    Ok(Todo { id: row.get("id")?, title: row.get("title")?, done: row.get("done")?, created_at: row.get("created_at")? })
}

/// The SQL that differs between the databases: here, only the table's definition, chosen by the database that the
/// pool is connected to.
fn create_table(db: &Database) -> &'static str {
    match db.target().system.as_str() {
        "mysql" => {
            "CREATE TABLE IF NOT EXISTS todo (
                 id BIGINT AUTO_INCREMENT PRIMARY KEY,
                 title VARCHAR(200) NOT NULL,
                 done BOOLEAN NOT NULL DEFAULT FALSE,
                 created_at BIGINT NOT NULL
             )"
        }
        "postgresql" => {
            "CREATE TABLE IF NOT EXISTS todo (
                 id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                 title VARCHAR(200) NOT NULL,
                 done BOOLEAN NOT NULL DEFAULT FALSE,
                 created_at BIGINT NOT NULL
             )"
        }
        // SQLite, and a libSQL server, whose driver names its target `sqlite` since it takes SQLite's SQL.
        _ => {
            "CREATE TABLE IF NOT EXISTS todo (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 title TEXT NOT NULL,
                 done INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL
             )"
        }
    }
}

const COLUMNS: &str = "SELECT id, title, done, created_at FROM todo";

/// The todo table, in SQL that SQLite, MySQL and PostgreSQL all accept, with its parameters by name: `:id` in the
/// SQL and `id: id` in `named_params!`, which `keratine_db` binds by position before a driver sees the SQL.
#[derive(Clone)]
pub struct TodoRepository {
    db: Database,
}

impl TodoRepository {
    /// Creates the table if it is missing.
    pub fn create(db: Database) -> Result<TodoRepository, DbError> {
        db.execute_batch(create_table(&db))?;
        Ok(TodoRepository { db })
    }

    pub fn list(&self, done: Option<bool>) -> Result<Vec<Todo>, DbError> {
        match done {
            Some(done) => self.db.query_map(&format!("{} WHERE done = :done ORDER BY id", COLUMNS), named_params! { done: done }, todo_from_row),
            None => self.db.query_map(&format!("{} ORDER BY id", COLUMNS), named_params!(), todo_from_row),
        }
    }

    pub fn find(&self, id: i64) -> Result<Option<Todo>, DbError> {
        match self.db.query_one(&format!("{} WHERE id = :id", COLUMNS), named_params! { id: id })? {
            Some(row) => Ok(Some(todo_from_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Adds a todo created at `created_at`, in milliseconds since the Unix epoch; the caller reads the clock.
    pub fn add(&self, title: &str, created_at: i64) -> Result<Todo, DbError> {
        self.db.transaction(|tx| {
            let id = tx.insert(
                "INSERT INTO todo (title, created_at) VALUES (:title, :created_at)",
                named_params! { title: title, created_at: created_at },
                "id",
            )?;
            match tx.query_one(&format!("{} WHERE id = :id", COLUMNS), named_params! { id: id })? {
                Some(row) => todo_from_row(&row),
                None => Err(DbError::statement("the new todo vanished")),
            }
        })
    }

    /// Changes the fields that `input` has; `None` if there is no such todo.
    pub fn update(&self, id: i64, input: &TodoInput) -> Result<Option<Todo>, DbError> {
        self.db.transaction(|tx| {
            if let Some(title) = &input.title {
                tx.execute("UPDATE todo SET title = :title WHERE id = :id", named_params! { title: title, id: id })?;
            }
            if let Some(done) = input.done {
                tx.execute("UPDATE todo SET done = :done WHERE id = :id", named_params! { done: done, id: id })?;
            }
            match tx.query_one(&format!("{} WHERE id = :id", COLUMNS), named_params! { id: id })? {
                Some(row) => Ok(Some(todo_from_row(&row)?)),
                None => Ok(None),
            }
        })
    }

    /// Whether there was such a todo to delete.
    pub fn delete(&self, id: i64) -> Result<bool, DbError> {
        Ok(self.db.execute("DELETE FROM todo WHERE id = :id", named_params! { id: id })? > 0)
    }
}
