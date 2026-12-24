use crate::{Json, JsonError};

/// A type that becomes JSON by code that it writes itself, or that `json_fields!` writes in its place.
pub trait ToJson {
    fn to_json(&self) -> Json;
}

/// A type that is read from JSON by code that it writes itself, or that `json_fields!` writes in its place.
pub trait FromJson: Sized {
    fn from_json(json: &Json) -> Result<Self, JsonError>;

    /// The field `key` of `object`, as `json_fields!` reads each of its fields.
    ///
    /// A missing field is an error, as in `field_as`, unless the type says what it stands for, as `Option` does with
    /// `None`. A type with a default of its own does it with
    /// `Ok(object.opt_field_as(key)?.unwrap_or_default())`.
    fn from_field(object: &Json, key: &str) -> Result<Self, JsonError> {
        object.field_as(key)
    }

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

macro_rules! int_to_json {
    ($($small:ty),+) => {
        $(
            impl ToJson for $small {
                fn to_json(&self) -> Json {
                    Json::Int(*self as i64)
                }
            }
        )+
    };
}

int_to_json!(i8, i16, i32, u8, u16, u32);

/// One above `i64::MAX` becomes a `Float`, as `From<u64>` has it, which `u64`'s `from_json` then refuses.
impl ToJson for u64 {
    fn to_json(&self) -> Json {
        Json::from(*self)
    }
}

/// As `u64`'s.
impl ToJson for usize {
    fn to_json(&self) -> Json {
        Json::from(*self)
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

    fn from_field(object: &Json, key: &str) -> Result<bool, JsonError> {
        object.bool_field(key)
    }
}

impl FromJson for i64 {
    fn from_json(json: &Json) -> Result<i64, JsonError> {
        json.as_i64().ok_or_else(|| JsonError::new("expected an integer"))
    }

    fn from_field(object: &Json, key: &str) -> Result<i64, JsonError> {
        object.i64_field(key)
    }
}

/// An integer reads as any integer type that it fits, and is refused by its value and the type when it doesn't, as a
/// database's column is.
macro_rules! int_from_json {
    ($($small:ty),+) => {
        $(
            impl FromJson for $small {
                fn from_json(json: &Json) -> Result<$small, JsonError> {
                    let number = i64::from_json(json)?;
                    match <$small>::try_from(number) {
                        Ok(fitting) => Ok(fitting),
                        Err(_) => Err(JsonError::new(&format!("the integer {} does not fit {}", number, stringify!($small)))),
                    }
                }

                fn from_field(object: &Json, key: &str) -> Result<$small, JsonError> {
                    // The field's own error if it isn't an integer, and `from_json`'s if it doesn't fit.
                    let number = object.i64_field(key)?;
                    match <$small>::try_from(number) {
                        Ok(fitting) => Ok(fitting),
                        Err(_) => object.field_as(key),
                    }
                }
            }
        )+
    };
}

int_from_json!(i8, i16, i32, u8, u16, u32, u64, usize);

impl FromJson for f64 {
    fn from_json(json: &Json) -> Result<f64, JsonError> {
        json.as_f64().ok_or_else(|| JsonError::new("expected a number"))
    }

    fn from_field(object: &Json, key: &str) -> Result<f64, JsonError> {
        object.f64_field(key)
    }
}

impl FromJson for String {
    fn from_json(json: &Json) -> Result<String, JsonError> {
        match json.as_str() {
            Some(text) => Ok(String::from(text)),
            None => Err(JsonError::new("expected a string")),
        }
    }

    fn from_field(object: &Json, key: &str) -> Result<String, JsonError> {
        object.str_field(key)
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

    /// `None` if the field is missing or null, and otherwise what `T` reads, with `T`'s error.
    fn from_field(object: &Json, key: &str) -> Result<Option<T>, JsonError> {
        match object.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(_) => Ok(Some(T::from_field(object, key)?)),
        }
    }
}
