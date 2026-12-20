# JSON: `kera-json`

`kera-json` is a JSON value, a parser and a writer, over Rattle's std alone.
A Keratine app gets it through `keratine` (`keratine::{Json, ToJson, FromJson, JsonError}` are the same types), and any other Rattle program takes it by itself.

```starlark
deps = [
    "@keratine//kera-json:kera_json",
    "@rattle//library/std",
]
```

```rust
use kera_json::{FromJson, Json, JsonError, ToJson};
```

The whole public API is `Json`, `JsonError`, `ToJson` and `FromJson`.
There is no derive, no `json!` macro, no `Serialize`/`Deserialize`, no `serde_json::Value`, no `Map` type and no streaming reader: nothing reflects over a type, and a type converts by code that it writes.

## The value

```rust
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),                       // written without a fraction or an exponent, and fits in an i64
    Float(f64),                     // any other number
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),    // fields in order, as a list of pairs
}
```

`Json` is `Clone`, `PartialEq`, `Debug` and `Display`; `to_string()` is the compact text.
An object is a list of pairs, not a map, so its fields keep the order they were added or parsed in.

## Building a value

```rust
let todo = Json::object()
    .with("id", 7)
    .with("title", "write the manual")
    .with("done", false)
    .with("tags", Json::array().with_item("docs").with_item("today"))
    .with("note", Json::Null);
```

| Call | What it does |
|---|---|
| `Json::object()`, `Json::array()` | An empty object or array |
| `.with(key, value)` | The object with `key` set, replacing an earlier field of that name; takes and returns the value |
| `.with_item(value)` | The array with `value` appended |
| `.insert(key, value) -> bool` | The same on `&mut self`; `false`, changing nothing, on anything but an object |
| `.push(value) -> bool` | Appends on `&mut self`; `false` on anything but an array |

`with` on a value that is not an object, and `with_item` on one that is not an array, return the value unchanged and say nothing.

A value is anything that is `Into<Json>`: `bool`, `i64`, `i32`, `u32`, `u64`, `usize`, `f64`, `&str`, `String`, `&String`, `Vec<Json>`, `Json` itself, and `Option<T>` of any of them, where `None` becomes `null`.
A `u64` above `i64::MAX` becomes a `Float`.
There is no `From` for `i8`, `i16`, `u8`, `u16`, `f32` or `Vec<String>`: cast the number, and build the array with `with_item` or through `ToJson`.

## Parsing and reading

```rust
let value = Json::parse(r#"{"title":"x","done":true,"count":3,"note":null}"#)?;   // Result<Json, JsonError>

value.str_field("title")?;        // String; an error that names the field if it is missing or not a string
value.i64_field("count")?;        // i64
value.bool_field("done")?;        // bool
value.f64_field("count")?;        // f64; an Int is read as a float too
value.opt_str_field("note")?;     // Option<String>: None if the field is missing or null
value.field("title")?;            // &Json, or "missing field 'title'"
value.get("title");               // Option<&Json>
```

| Reader | Returns |
|---|---|
| `get(key)`, `at(index)` | `Option<&Json>`; `None` on the wrong kind of value |
| `is_null()`, `as_bool()`, `as_i64()`, `as_f64()`, `as_str()` | `bool`, or an `Option` of the plain value |
| `as_array()` | `Option<&Vec<Json>>` |
| `as_object()` | `Option<&Vec<(String, Json)>>` |
| `field(key)` | `Result<&Json, JsonError>` |
| `str_field`, `i64_field`, `f64_field`, `bool_field` | `Result<T, JsonError>`, with `str_field` giving a `String` |
| `opt_str_field`, `opt_i64_field`, `opt_bool_field` | `Result<Option<T>, JsonError>` |

There is no `value["key"]` indexing, no `opt_f64_field`, and no reader for a nested array or object: go through `get` or `field` and then `as_array` or `as_object`.

```rust
for item in value.field("items")?.as_array().ok_or_else(|| JsonError::new("items is not an array"))? {
    let name = item.str_field("name")?;
}
for (key, member) in value.as_object().ok_or_else(|| JsonError::new("expected an object"))? {
    // keys that are data, in document order
}
```

`as_i64` is `None` for a `Float`, so `1.0` and `1e2` are not integers to `i64_field`; `as_f64` takes both.
A field helper on a value that is not an object reports the field as missing.

## A type converts itself

```rust
pub struct Todo { pub id: i64, pub title: String, pub done: bool }

impl ToJson for Todo {
    fn to_json(&self) -> Json {
        Json::object().with("id", self.id).with("title", &self.title).with("done", self.done)
    }
}

#[derive(Debug, Default)]
pub struct TodoInput { pub title: Option<String>, pub done: Option<bool> }

impl FromJson for TodoInput {
    fn from_json(json: &Json) -> Result<TodoInput, JsonError> {
        if json.as_object().is_none() {
            return Err(JsonError::new("expected an object"));
        }
        Ok(TodoInput { title: json.opt_str_field("title")?, done: json.opt_bool_field("done")? })
    }
}
```

`FromJson` also gives `T::from_json_text(text)`, which parses and reads in one call: `Vec::<Point>::from_json_text(&text)?`.

Both traits are implemented for `Json`, `bool`, `i64`, `f64`, `String`, `Vec<T>` and `Option<T>`, and for nothing else.
So `Vec<Todo>` and `Option<Todo>` convert once `Todo` does, and a `Vec<i32>` or a `HashMap` does not.
`Option<T>` reads `null` as `None`; a missing field is the `opt_*_field` readers' business, since `from_json` only sees a value that is there.

Check that the value is an object before reading optional fields, as `TodoInput` does: every `opt_*_field` gives `None` on an array or a string, so a wrong body would otherwise read as an empty input.

## Writing

```rust
value.to_string();    // compact: {"name":"Kera\"tine","tags":[1,2.0],"none":null}
value.to_compact();   // the same
value.to_pretty();    // two spaces a level, one item a line
```

- A `Float` always keeps a `.`, so `2.0` is written `2.0` and reads back as a `Float`.
- NaN and the infinities are written as `null`, as JavaScript writes them.
- A string escapes `"`, `\`, the control characters, and U+2028 and U+2029.

## Errors

`JsonError` has `message()` and `offset()`, the byte offset of a syntax error, which is `None` for an error a reader made.
It prints as `message at byte N`, and it is a `std::error::Error`, so `?` carries it into a `Box<dyn Error>` or, in a Keratine handler, into a 500.
In a handler prefer `req.body_json()` and `req.body_as::<T>()`, which answer 400 with the message instead.
`JsonError::new(message)` makes one in a `FromJson` impl.

## What the parser accepts

- Exactly RFC 8259: one value with nothing but whitespace around it, no comments, no trailing commas, no leading zeros, no bare `NaN`.
- Arrays and objects nest at most 128 levels, since the parser recurses and a stack overflow would kill the process; deeper text is an error.
- An integer too large for an `i64` becomes a `Float`, with the precision that costs: `9223372036854775808` reads as a float.
- A repeated key is kept, in order, and `get` returns the last one, as JavaScript does; `with` and `insert` replace the first field of that name.
- A `\u` escape pairs surrogates, and a lone one is refused.
- Nothing limits the text's size; bound it where it is read, as Keratine's server does with `max_body_bytes`.

## What is proved

`parse.rt` and `write.rt` are plain Rattle with contracts that the build proves:

- the parser ends and never panics, whatever the bytes, with the 128-level bound part of the proof;
- it accepts exactly what a twin of RFC 8259's grammar accepts;
- parsing what the writer wrote gives the value back, for every value of at most 128 levels without floats.

The accessors, `ToJson` and `FromJson` are dialect code, proved memory safe with no functional contract.
`notes/decisions/proofs.md` ("What is proved about JSON") in Keratine's repository lists each claim.

## What goes wrong by habit

| Habit | Here |
|---|---|
| `#[derive(Serialize, Deserialize)]` | Write `impl ToJson` and `impl FromJson` by hand |
| `json!({ "a": 1 })` | `Json::object().with("a", 1)` |
| `value["a"]["b"]` | `value.get("a").and_then(|a| a.get("b"))`, or `value.field("a")?.field("b")?` |
| `serde_json::from_str::<T>(text)` | `T::from_json_text(text)` |
| `serde_json::to_string(&value)` | `value.to_json().to_string()` |
| `Json::String`, `Json::Number` | `Json::Str`, and `Json::Int` or `Json::Float` |
| `.unwrap()` on a parse of input | Return the `Result`; a panic in Rattle aborts the process |
