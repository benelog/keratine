use std::fmt;

use crate::{parse, write, FromJson, Json, JsonError};

impl Json {
    /// Parses one JSON value, with nothing but whitespace around it.
    pub fn parse(text: &str) -> Result<Json, JsonError> {
        match parse::parse(text) {
            Ok(json) => Ok(json),
            Err(failure) => Err(JsonError::at(failure.problem.message(), failure.at)),
        }
    }

    /// An empty object, to fill with `with`.
    pub fn object() -> Json {
        Json::Object(Vec::new())
    }

    /// An empty array, to fill with `with_item`.
    pub fn array() -> Json {
        Json::Array(Vec::new())
    }

    /// This object with `key` set to `value`, replacing an earlier field of that name.
    /// On anything but an object, it returns the value unchanged.
    pub fn with<V: Into<Json>>(mut self, key: &str, value: V) -> Json {
        self.insert(key, value);
        self
    }

    /// This array with `value` appended. On anything but an array, it returns the value unchanged.
    pub fn with_item<V: Into<Json>>(mut self, value: V) -> Json {
        self.push(value);
        self
    }

    /// Sets `key` to `value` in an object; returns false, changing nothing, on anything else.
    pub fn insert<V: Into<Json>>(&mut self, key: &str, value: V) -> bool {
        match self {
            Json::Object(fields) => {
                let value = value.into();
                for field in fields.iter_mut() {
                    if field.0 == key {
                        field.1 = value;
                        return true;
                    }
                }
                fields.push((String::from(key), value));
                true
            }
            _ => false,
        }
    }

    /// Appends to an array; returns false, changing nothing, on anything else.
    pub fn push<V: Into<Json>>(&mut self, value: V) -> bool {
        match self {
            Json::Array(items) => {
                items.push(value.into());
                true
            }
            _ => false,
        }
    }

    /// The field `key` of an object. If the text repeated the key, the last one wins, as in JavaScript.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => {
                let mut i = fields.len();
                while i > 0 {
                    i -= 1;
                    if fields[i].0 == key {
                        return Some(&fields[i].1);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Element `index` of an array.
    pub fn at(&self, index: usize) -> Option<&Json> {
        match self {
            Json::Array(items) => items.get(index),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// The number as an `f64`, an `Int` included.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(value) => Some(*value as f64),
            Json::Float(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Object(fields) => Some(fields),
            _ => None,
        }
    }

    /// The field `key`, or an error that names it.
    pub fn field(&self, key: &str) -> Result<&Json, JsonError> {
        match self.get(key) {
            Some(value) => Ok(value),
            None => Err(JsonError::missing(key)),
        }
    }

    pub fn str_field(&self, key: &str) -> Result<String, JsonError> {
        match self.field(key)?.as_str() {
            Some(value) => Ok(String::from(value)),
            None => Err(JsonError::field_is_not(key, "a string")),
        }
    }

    pub fn i64_field(&self, key: &str) -> Result<i64, JsonError> {
        match self.field(key)?.as_i64() {
            Some(value) => Ok(value),
            None => Err(JsonError::field_is_not(key, "an integer")),
        }
    }

    pub fn f64_field(&self, key: &str) -> Result<f64, JsonError> {
        match self.field(key)?.as_f64() {
            Some(value) => Ok(value),
            None => Err(JsonError::field_is_not(key, "a number")),
        }
    }

    pub fn bool_field(&self, key: &str) -> Result<bool, JsonError> {
        match self.field(key)?.as_bool() {
            Some(value) => Ok(value),
            None => Err(JsonError::field_is_not(key, "a boolean")),
        }
    }

    /// A string field that may be missing or null.
    pub fn opt_str_field(&self, key: &str) -> Result<Option<String>, JsonError> {
        match self.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::Str(value)) => Ok(Some(value.clone())),
            Some(_) => Err(JsonError::field_is_not(key, "a string")),
        }
    }

    /// An integer field that may be missing or null.
    pub fn opt_i64_field(&self, key: &str) -> Result<Option<i64>, JsonError> {
        match self.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::Int(value)) => Ok(Some(*value)),
            Some(_) => Err(JsonError::field_is_not(key, "an integer")),
        }
    }

    /// A number field, an integer included, that may be missing or null.
    pub fn opt_f64_field(&self, key: &str) -> Result<Option<f64>, JsonError> {
        match self.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(value) => match value.as_f64() {
                Some(number) => Ok(Some(number)),
                None => Err(JsonError::field_is_not(key, "a number")),
            },
        }
    }

    /// A boolean field that may be missing or null.
    pub fn opt_bool_field(&self, key: &str) -> Result<Option<bool>, JsonError> {
        match self.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(JsonError::field_is_not(key, "a boolean")),
        }
    }

    /// The field `key` read as a `T` through its own `FromJson`, such as a nested object or a list.
    /// An error inside it has the path from here, as `address.city`.
    pub fn field_as<T: FromJson>(&self, key: &str) -> Result<T, JsonError> {
        match T::from_json(self.field(key)?) {
            Ok(value) => Ok(value),
            Err(error) => Err(error.in_field(key)),
        }
    }

    /// A field read as a `T` that may be missing or null.
    pub fn opt_field_as<T: FromJson>(&self, key: &str) -> Result<Option<T>, JsonError> {
        match self.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(value) => match T::from_json(value) {
                Ok(value) => Ok(Some(value)),
                Err(error) => Err(error.in_field(key)),
            },
        }
    }

    /// Compact JSON text. `to_string()` gives the same.
    pub fn to_compact(&self) -> String {
        write::text(self, false)
    }

    /// JSON text indented by two spaces a level.
    pub fn to_pretty(&self) -> String {
        write::text(self, true)
    }
}

// `json.rt` derives only `Drop`, which has to be total. These are what a derive would write, in the dialect.

impl Clone for Json {
    fn clone(&self) -> Json {
        match self {
            Json::Null => Json::Null,
            Json::Bool(value) => Json::Bool(*value),
            Json::Int(value) => Json::Int(*value),
            Json::Float(value) => Json::Float(*value),
            Json::Str(value) => Json::Str(value.clone()),
            Json::Array(items) => Json::Array(items.clone()),
            Json::Object(fields) => Json::Object(fields.clone()),
        }
    }
}

impl PartialEq for Json {
    fn eq(&self, other: &Json) -> bool {
        match (self, other) {
            (Json::Null, Json::Null) => true,
            (Json::Bool(a), Json::Bool(b)) => a == b,
            (Json::Int(a), Json::Int(b)) => a == b,
            (Json::Float(a), Json::Float(b)) => a == b,
            (Json::Str(a), Json::Str(b)) => a == b,
            (Json::Array(a), Json::Array(b)) => a == b,
            (Json::Object(a), Json::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Debug for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Json::Null => write!(f, "Null"),
            Json::Bool(value) => write!(f, "Bool({:?})", value),
            Json::Int(value) => write!(f, "Int({:?})", value),
            Json::Float(value) => write!(f, "Float({:?})", value),
            Json::Str(value) => write!(f, "Str({:?})", value),
            Json::Array(items) => write!(f, "Array({:?})", items),
            Json::Object(fields) => write!(f, "Object({:?})", fields),
        }
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_compact())
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Json {
        Json::Bool(value)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Json {
        Json::Int(value)
    }
}

impl From<i32> for Json {
    fn from(value: i32) -> Json {
        Json::Int(value as i64)
    }
}

impl From<u32> for Json {
    fn from(value: u32) -> Json {
        Json::Int(value as i64)
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Json {
        if value <= i64::MAX as u64 { Json::Int(value as i64) } else { Json::Float(value as f64) }
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Json {
        Json::from(value as u64)
    }
}

impl From<f64> for Json {
    fn from(value: f64) -> Json {
        Json::Float(value)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Json {
        Json::Str(String::from(value))
    }
}

impl From<String> for Json {
    fn from(value: String) -> Json {
        Json::Str(value)
    }
}

impl From<&String> for Json {
    fn from(value: &String) -> Json {
        Json::Str(value.clone())
    }
}

impl From<Vec<Json>> for Json {
    fn from(items: Vec<Json>) -> Json {
        Json::Array(items)
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Json {
        match value {
            Some(value) => value.into(),
            None => Json::Null,
        }
    }
}
