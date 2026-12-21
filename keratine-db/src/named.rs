//! Named parameters, as Spring's `NamedParameterJdbcTemplate` has them: SQL with `:name` in place of `?`, and the
//! values given by name.
//!
//! `Database` and `PooledConnection` take such SQL where they take SQL with `?`, by the kind of the parameters given:
//! `&NamedParams` implements `Params` beside `&[Value]`.
//! The SQL is turned into the `?` form that every driver takes before it is sent, so a driver never sees a name.
//! A name used twice binds its value twice, and a list given with `list` becomes one `?` per element, for `IN (:ids)`.

use crate::{DbError, Value};

/// What one name binds: a value, or a list that becomes `?, ?, ?` in the SQL.
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    One(Value),
    List(Vec<Value>),
}

/// A list for a name that stands inside `IN (...)`, as in `named_params! { ids: list(ids) }`.
pub fn list<V: Into<Value>, I: IntoIterator<Item = V>>(values: I) -> Param {
    Param::List(values.into_iter().map(|value: V| value.into()).collect())
}

/// Anything that a name can bind: a value that converts to `Value`, or a `Param` from `list`.
pub trait IntoParam {
    fn into_param(self) -> Param;
}

impl<T: Into<Value>> IntoParam for T {
    fn into_param(self) -> Param {
        Param::One(self.into())
    }
}

impl IntoParam for Param {
    fn into_param(self) -> Param {
        self
    }
}

/// The values of a statement's `:name` placeholders, by name.
///
/// Names are compared as written, so `:userId` and `:userid` are two names.
/// A name that the SQL doesn't use is ignored, and one that it uses but this lacks fails the statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NamedParams {
    entries: Vec<(String, Param)>,
}

impl NamedParams {
    pub fn new() -> NamedParams {
        NamedParams { entries: Vec::new() }
    }

    /// These parameters with `name` bound to `value`, in place of any value it had.
    pub fn add<P: IntoParam>(mut self, name: &str, value: P) -> NamedParams {
        self.set(name, value);
        self
    }

    /// Binds `name` to `value`, in place of any value it had.
    pub fn set<P: IntoParam>(&mut self, name: &str, value: P) {
        let param = value.into_param();
        for entry in self.entries.iter_mut() {
            if entry.0 == name {
                entry.1 = param;
                return;
            }
        }
        self.entries.push((String::from(name), param));
    }

    pub fn get(&self, name: &str) -> Option<&Param> {
        for (key, param) in &self.entries {
            if key == name {
                return Some(param);
            }
        }
        None
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The SQL with each `:name` turned into `?`, and the values in the order of the `?`s, as `Connection` takes them.
    ///
    /// A placeholder is a `:` followed by an ASCII letter or `_`, then letters, digits and `_`.
    /// Nothing inside `'...'`, `"..."` or `` `...` ``, or in a `--` or `/* */` comment, is a placeholder, and `::`
    /// is left alone, as PostgreSQL's cast is.
    /// A `\` doesn't escape a quote, as in SQLite and standard SQL; MySQL's `'it\'s'` should be written `'it''s'`.
    ///
    /// It fails with a `Usage` error, without running anything, if a name has no value, if a list is empty (`IN ()` is not SQL), or if the
    /// SQL also has a `?`, since mixing the two would bind values by position and by name at once.
    pub fn expand(&self, sql: &str) -> Result<(String, Vec<Value>), DbError> {
        let bytes = sql.as_bytes();
        let mut out = String::with_capacity(sql.len());
        let mut values = Vec::new();
        // `copied` is where the text not yet in `out` starts; every index here is at an ASCII byte, so a char boundary.
        let mut copied = 0;
        let mut i = 0;
        while i < bytes.len() {
            let byte = bytes[i];
            let next = bytes.get(i + 1).copied();
            if byte == b'\'' || byte == b'"' || byte == b'`' {
                i = after_quoted(bytes, i + 1, byte);
            } else if byte == b'-' && next == Some(b'-') {
                i = after_line(bytes, i + 2);
            } else if byte == b'/' && next == Some(b'*') {
                i = after_block_comment(bytes, i + 2);
            } else if byte == b'?' {
                return Err(DbError::usage("SQL with named parameters can't also have a ? placeholder"));
            } else if byte == b':' && next == Some(b':') {
                i += 2;
            } else if byte == b':' && matches!(next, Some(start) if is_name_start(start)) {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_name_byte(bytes[end]) {
                    end += 1;
                }
                let name = &sql[start..end];
                out.push_str(&sql[copied..i]);
                match self.get(name) {
                    Some(Param::One(value)) => {
                        out.push('?');
                        values.push(value.clone());
                    }
                    Some(Param::List(list)) => {
                        if list.is_empty() {
                            return Err(DbError::usage(&format!("the list for the SQL parameter :{} is empty", name)));
                        }
                        for (k, value) in list.iter().enumerate() {
                            out.push_str(if k == 0 { "?" } else { ", ?" });
                            values.push(value.clone());
                        }
                    }
                    None => return Err(DbError::usage(&format!("no value for the SQL parameter :{}", name))),
                }
                copied = end;
                i = end;
            } else {
                i += 1;
            }
        }
        out.push_str(&sql[copied..]);
        Ok((out, values))
    }
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The index after the quote that closes one opened just before `i`, or the end if none does.
/// A doubled quote inside, as in `'it''s'`, closes and opens again, which comes to the same.
fn after_quoted(bytes: &[u8], mut i: usize, quote: u8) -> usize {
    while i < bytes.len() {
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    i
}

/// The index of the line break that ends a `--` comment, or the end.
fn after_line(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

/// The index after the `*/` that ends a block comment, or the end.
fn after_block_comment(bytes: &[u8], mut i: usize) -> usize {
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}
