//! What a statement's parameters can be: a list of values for `?` placeholders, or values by name for `:name`
//! ones. The methods that run a statement take either, so the form of the placeholders is said by the argument and
//! needs no type of its own.

use crate::{DbError, NamedParams, Value};

/// The parameters of one statement.
///
/// `&[Value]`, which `params!` makes, binds the SQL's `?` placeholders in order.
/// `&NamedParams`, which `named_params!` makes, binds its `:name` placeholders, by turning the SQL into the `?` form
/// first, so that a driver never sees a name.
pub trait Params {
    /// Calls `run` with the SQL in its `?` form and the values in the order of its `?`s.
    /// It fails without calling `run` if the parameters don't fit the SQL, such as a `:name` with no value.
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>;
}

impl Params for &[Value] {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>,
    {
        run(sql, self)
    }
}

impl Params for &Vec<Value> {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>,
    {
        run(sql, self.as_slice())
    }
}

impl<const N: usize> Params for &[Value; N] {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>,
    {
        run(sql, self.as_slice())
    }
}

impl Params for &NamedParams {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>,
    {
        let (positional, values) = self.expand(sql)?;
        run(&positional, &values)
    }
}

/// The parameters of a batch, for `execute_many`: one list of values for each run of the statement, or one
/// `NamedParams` for each.
pub trait BatchParams {
    /// Calls `run` with the SQL in its `?` form and each run's values in the order of its `?`s.
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>;
}

impl BatchParams for &[Vec<Value>] {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        run(sql, self)
    }
}

impl<const N: usize> BatchParams for &[Vec<Value>; N] {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        run(sql, self.as_slice())
    }
}

impl BatchParams for &Vec<Vec<Value>> {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        run(sql, self.as_slice())
    }
}

/// Every element has to make the same SQL, so a list bound in one has the same length in all.
impl BatchParams for &[NamedParams] {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        let mut positional = String::new();
        let mut rows = Vec::with_capacity(self.len());
        for (i, params) in self.iter().enumerate() {
            let (expanded, values) = params.expand(sql)?;
            if i == 0 {
                positional = expanded;
            } else if expanded != positional {
                return Err(DbError::usage("the lists bound in a batch differ in length, so its statements differ"));
            }
            rows.push(values);
        }
        // An empty batch runs nothing, so its SQL goes as it was written.
        if rows.is_empty() {
            return run(sql, &rows);
        }
        run(&positional, &rows)
    }
}

impl BatchParams for &Vec<NamedParams> {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        BatchParams::bind(self.as_slice(), sql, run)
    }
}
