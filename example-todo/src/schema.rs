//! The database's tables, as the scripts that make them, which `keratine-migrate` runs once each.
//!
//! A change of the schema is another `Migration` at the end of the list. What has run stays as it is.

use keratine_migrate::{Migration, Migrations};

/// SQLite's, and a libSQL server's, whose driver names its target `sqlite` since it takes SQLite's SQL.
const CREATE_TODO: &str = "CREATE TABLE IF NOT EXISTS todo (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
)";

const CREATE_TODO_MYSQL: &str = "CREATE TABLE IF NOT EXISTS todo (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    title VARCHAR(200) NOT NULL,
    done BOOLEAN NOT NULL DEFAULT FALSE,
    created_at BIGINT NOT NULL
)";

const CREATE_TODO_POSTGRESQL: &str = "CREATE TABLE IF NOT EXISTS todo (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title VARCHAR(200) NOT NULL,
    done BOOLEAN NOT NULL DEFAULT FALSE,
    created_at BIGINT NOT NULL
)";

/// The first has `IF NOT EXISTS` since versions of this program before `keratine-migrate` made the table with the same
/// statement at each start: over their databases it changes nothing, and is written down. A later one goes without, so
/// that a table that shouldn't be there is an error.
pub fn migrations() -> Migrations {
    Migrations::new(vec![Migration::new(1, "create todo", CREATE_TODO).on("mysql", CREATE_TODO_MYSQL).on("postgresql", CREATE_TODO_POSTGRESQL)])
}
