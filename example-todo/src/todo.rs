//! A todo and what a client sends for one, with their JSON; this module knows neither HTTP nor a database.

use std::time::{SystemTime, UNIX_EPOCH};

use kera_json::{FromJson, Json, JsonError, ToJson};

/// The current time in milliseconds since the Unix epoch, which is how a todo keeps its creation time.
///
/// Rattle's std has no calendar type, and an integer is stored and read back the same by any database.
/// A clock set before 1970 gives 0.
pub fn now_millis() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_secs() as i64 * 1000 + elapsed.subsec_millis() as i64,
        Err(_) => 0,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub id: i64,
    pub title: String,
    pub done: bool,
    /// Milliseconds since the Unix epoch, in UTC, as JavaScript's `Date` takes them.
    pub created_at: i64,
}

impl ToJson for Todo {
    fn to_json(&self) -> Json {
        Json::object().with("id", self.id).with("title", &self.title).with("done", self.done).with("createdAt", self.created_at)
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
