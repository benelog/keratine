use crate::{Json, JsonError};

/// A type that becomes JSON by code that it writes itself.
pub trait ToJson {
    fn to_json(&self) -> Json;
}

/// A type that is read from JSON by code that it writes itself.
pub trait FromJson: Sized {
    fn from_json(json: &Json) -> Result<Self, JsonError>;

    /// Parses `text` and reads the value from it.
    fn from_json_text(text: &str) -> Result<Self, JsonError> {
        Self::from_json(&Json::parse(text)?)
    }
}

impl ToJson for Json {
    fn to_json(&self) -> Json {
        self.clone()
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}

impl ToJson for i64 {
    fn to_json(&self) -> Json {
        Json::Int(*self)
    }
}

impl ToJson for f64 {
    fn to_json(&self) -> Json {
        Json::Float(*self)
    }
}

impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        let mut items = Vec::with_capacity(self.len());
        for item in self {
            items.push(item.to_json());
        }
        Json::Array(items)
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        match self {
            Some(value) => value.to_json(),
            None => Json::Null,
        }
    }
}

impl FromJson for Json {
    fn from_json(json: &Json) -> Result<Json, JsonError> {
        Ok(json.clone())
    }
}

impl FromJson for bool {
    fn from_json(json: &Json) -> Result<bool, JsonError> {
        json.as_bool().ok_or_else(|| JsonError::new("expected a boolean"))
    }
}

impl FromJson for i64 {
    fn from_json(json: &Json) -> Result<i64, JsonError> {
        json.as_i64().ok_or_else(|| JsonError::new("expected an integer"))
    }
}

impl FromJson for f64 {
    fn from_json(json: &Json) -> Result<f64, JsonError> {
        json.as_f64().ok_or_else(|| JsonError::new("expected a number"))
    }
}

impl FromJson for String {
    fn from_json(json: &Json) -> Result<String, JsonError> {
        match json.as_str() {
            Some(text) => Ok(String::from(text)),
            None => Err(JsonError::new("expected a string")),
        }
    }
}

impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(json: &Json) -> Result<Vec<T>, JsonError> {
        match json.as_array() {
            Some(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    match T::from_json(item) {
                        Ok(value) => out.push(value),
                        Err(error) => return Err(error.in_item(index)),
                    }
                }
                Ok(out)
            }
            None => Err(JsonError::new("expected an array")),
        }
    }
}

impl<T: FromJson> FromJson for Option<T> {
    fn from_json(json: &Json) -> Result<Option<T>, JsonError> {
        if json.is_null() { Ok(None) } else { Ok(Some(T::from_json(json)?)) }
    }
}
