use std::sync::Arc;

use crate::{DbError, FromValue, Value};

/// One row of a result, with the names of its columns.
#[derive(Clone, Debug)]
pub struct Row {
    columns: Arc<Vec<String>>,
    values: Vec<Value>,
}

impl Row {
    /// A row with these columns, which a driver shares among the rows of one result.
    pub fn new(columns: Arc<Vec<String>>, values: Vec<Value>) -> Row {
        Row { columns, values }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The value of the column `name`, compared without regard to ASCII case, as SQL compares names.
    /// If two columns have the name, as `a.id` and `b.id` of a join do, it is the first; give one an alias.
    ///
    /// The columns are scanned at each call. A result has few of them, and the scan costs less than the row's values
    /// did to make (`notes/decisions/keratine-db.md`, "keratine-db as a whole"); `get_at` skips it.
    pub fn value(&self, name: &str) -> Result<&Value, DbError> {
        for (i, column) in self.columns.iter().enumerate() {
            if column.eq_ignore_ascii_case(name) {
                return Ok(&self.values[i]);
            }
        }
        Err(DbError::conversion(&format!("no column named '{}'", name)))
    }

    pub fn value_at(&self, index: usize) -> Result<&Value, DbError> {
        match self.values.get(index) {
            Some(value) => Ok(value),
            None => Err(DbError::conversion(&format!("no column at index {}", index))),
        }
    }

    /// The column `name` as a `T`, as in `let title: String = row.get("title")?`.
    pub fn get<T: FromValue>(&self, name: &str) -> Result<T, DbError> {
        match T::from_value(self.value(name)?) {
            Ok(value) => Ok(value),
            Err(error) => Err(DbError::conversion(&format!("column '{}': {}", name, error.message()))),
        }
    }

    /// The column at `index` as a `T`.
    pub fn get_at<T: FromValue>(&self, index: usize) -> Result<T, DbError> {
        match T::from_value(self.value_at(index)?) {
            Ok(value) => Ok(value),
            Err(error) => Err(DbError::conversion(&format!("column {}: {}", index, error.message()))),
        }
    }
}
