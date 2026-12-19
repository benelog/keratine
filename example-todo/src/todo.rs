use keratine::{FromJson, Json, JsonError, ToJson};
use keratine_db::{params, Database, DbError, Row};

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub id: i64,
    pub title: String,
    pub done: bool,
    pub created_at: String,
}

impl Todo {
    fn from_row(row: &Row) -> Result<Todo, DbError> {
        Ok(Todo { id: row.get("id")?, title: row.get("title")?, done: row.get("done")?, created_at: row.get("created_at")? })
    }
}

impl ToJson for Todo {
    fn to_json(&self) -> Json {
        Json::object().with("id", self.id).with("title", &self.title).with("done", self.done).with("createdAt", &self.created_at)
    }
}

/// What a client may send to create or change a todo: each field is optional, and a create needs a title.
#[derive(Debug, Default)]
pub struct TodoInput {
    pub title: Option<String>,
    pub done: Option<bool>,
}

impl FromJson for TodoInput {
    fn from_json(json: &Json) -> Result<TodoInput, JsonError> {
        if json.as_object().is_none() {
            return Err(JsonError::new("expected an object"));
        }
        Ok(TodoInput { title: json.opt_str_field("title")?, done: json.opt_bool_field("done")? })
    }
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
                     created_at TEXT NOT NULL DEFAULT (datetime('now'))
                 )"
            }
            Schema::MySql => {
                "CREATE TABLE IF NOT EXISTS todo (
                     id BIGINT AUTO_INCREMENT PRIMARY KEY,
                     title VARCHAR(200) NOT NULL,
                     done BOOLEAN NOT NULL DEFAULT FALSE,
                     created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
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
            Some(done) => self.db.query_map(&format!("{} WHERE done = ? ORDER BY id", COLUMNS), params![done], Todo::from_row),
            None => self.db.query_map(&format!("{} ORDER BY id", COLUMNS), params![], Todo::from_row),
        }
    }

    pub fn find(&self, id: i64) -> Result<Option<Todo>, DbError> {
        match self.db.query_one(&format!("{} WHERE id = ?", COLUMNS), params![id])? {
            Some(row) => Ok(Some(Todo::from_row(&row)?)),
            None => Ok(None),
        }
    }

    pub fn add(&self, title: &str) -> Result<Todo, DbError> {
        self.db.transaction(|tx| {
            let inserted = tx.execute("INSERT INTO todo (title) VALUES (?)", params![title])?;
            let id = match inserted.last_insert_id {
                Some(id) => id,
                None => return Err(DbError::statement("the database reported no id for the new todo")),
            };
            match tx.query_one(&format!("{} WHERE id = ?", COLUMNS), params![id])? {
                Some(row) => Todo::from_row(&row),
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
                Some(row) => Ok(Some(Todo::from_row(&row)?)),
                None => Ok(None),
            }
        })
    }

    /// Whether there was such a todo to delete.
    pub fn delete(&self, id: i64) -> Result<bool, DbError> {
        Ok(self.db.execute("DELETE FROM todo WHERE id = ?", params![id])?.rows_affected > 0)
    }
}
