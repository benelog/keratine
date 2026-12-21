use std::fmt;

use crate::DbError;

/// A value that goes into a statement or comes out of a row.
///
/// The variants are SQLite's storage classes, which MySQL's types also map onto: integers to `Int`, floating
/// point to `Float`, binary strings to `Blob` and the rest (DECIMAL and dates included) to `Text`.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "NULL",
            Value::Int(_) => "integer",
            Value::Float(_) => "float",
            Value::Text(_) => "text",
            Value::Blob(_) => "blob",
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Int(value) => write!(f, "{}", value),
            Value::Float(value) => write!(f, "{}", value),
            Value::Text(value) => f.write_str(value),
            Value::Blob(value) => write!(f, "<{} bytes>", value.len()),
        }
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Value {
        Value::Int(value)
    }
}

/// The integer types that an `i64` holds whole go in as they are. A `u64`, a `usize` and an `isize` have no `From`,
/// since one above `i64::MAX` has no `Int`: the caller converts with `i64::try_from` and decides what such a value
/// means.
macro_rules! int_from {
    ($($small:ty),+) => {
        $(
            impl From<$small> for Value {
                fn from(value: $small) -> Value {
                    Value::Int(value as i64)
                }
            }
        )+
    };
}

int_from!(i8, i16, i32, u8, u16, u32);

impl From<bool> for Value {
    fn from(value: bool) -> Value {
        Value::Int(if value { 1 } else { 0 })
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Value {
        Value::Float(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Value {
        Value::Text(String::from(value))
    }
}

impl From<String> for Value {
    fn from(value: String) -> Value {
        Value::Text(value)
    }
}

impl From<&String> for Value {
    fn from(value: &String) -> Value {
        Value::Text(value.clone())
    }
}

impl From<Vec<u8>> for Value {
    fn from(value: Vec<u8>) -> Value {
        Value::Blob(value)
    }
}

impl From<&[u8]> for Value {
    fn from(value: &[u8]) -> Value {
        Value::Blob(value.to_vec())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Value {
        match value {
            Some(value) => value.into(),
            None => Value::Null,
        }
    }
}

/// A Rust type that a column's value converts to, for `Row::get`.
///
/// The conversions are strict: a text column doesn't become a number, and a NULL becomes only an `Option`.
pub trait FromValue: Sized {
    fn from_value(value: &Value) -> Result<Self, DbError>;
}

fn mismatch(value: &Value, wanted: &str) -> DbError {
    DbError::conversion(&format!("cannot read a {} value as {}", value.type_name(), wanted))
}

impl FromValue for Value {
    fn from_value(value: &Value) -> Result<Value, DbError> {
        Ok(value.clone())
    }
}

impl FromValue for i64 {
    fn from_value(value: &Value) -> Result<i64, DbError> {
        match value {
            Value::Int(number) => Ok(*number),
            _ => Err(mismatch(value, "i64")),
        }
    }
}

/// An integer column reads as any integer type that its value fits, and fails as a conversion when it doesn't, so a
/// count reads as a `usize` and a negative number never becomes a large unsigned one.
macro_rules! int_from_value {
    ($($small:ty),+) => {
        $(
            impl FromValue for $small {
                fn from_value(value: &Value) -> Result<$small, DbError> {
                    match value {
                        Value::Int(number) => match <$small>::try_from(*number) {
                            Ok(fitting) => Ok(fitting),
                            Err(_) => Err(DbError::conversion(&format!("the integer {} does not fit {}", number, stringify!($small)))),
                        },
                        _ => Err(mismatch(value, stringify!($small))),
                    }
                }
            }
        )+
    };
}

int_from_value!(i8, i16, i32, u8, u16, u32, u64, usize);

/// 0 is false and any other integer true, which is how both SQLite and MySQL store a boolean.
impl FromValue for bool {
    fn from_value(value: &Value) -> Result<bool, DbError> {
        match value {
            Value::Int(number) => Ok(*number != 0),
            _ => Err(mismatch(value, "bool")),
        }
    }
}

impl FromValue for f64 {
    fn from_value(value: &Value) -> Result<f64, DbError> {
        match value {
            Value::Float(number) => Ok(*number),
            Value::Int(number) => Ok(*number as f64),
            _ => Err(mismatch(value, "f64")),
        }
    }
}

impl FromValue for String {
    fn from_value(value: &Value) -> Result<String, DbError> {
        match value {
            Value::Text(text) => Ok(text.clone()),
            _ => Err(mismatch(value, "String")),
        }
    }
}

impl FromValue for Vec<u8> {
    fn from_value(value: &Value) -> Result<Vec<u8>, DbError> {
        match value {
            Value::Blob(bytes) => Ok(bytes.clone()),
            Value::Text(text) => Ok(text.as_bytes().to_vec()),
            _ => Err(mismatch(value, "bytes")),
        }
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: &Value) -> Result<Option<T>, DbError> {
        if value.is_null() { Ok(None) } else { Ok(Some(T::from_value(value)?)) }
    }
}
