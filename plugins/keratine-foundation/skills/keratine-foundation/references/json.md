# JSON: `kera-json`

`kera-json` is a JSON value, a parser and a writer, over Rattle's std alone.
A Keratine app gets it through `keratine` (`keratine::{json_fields, Json, ToJson, FromJson, JsonError}` are the same items), and any other Rattle program takes it by itself.

```starlark
deps = [
    "@keratine//kera-json:kera_json",
    "@rattle//library/std",
]
```

```rust
use kera_json::{json_fields, FromJson, Json, JsonError, ToJson};
```

The whole public API is `Json`, `JsonError`, `ToJson`, `FromJson` and the macro `json_fields!`.
There is no derive, no `json!` macro, no `Serialize`/`Deserialize`, no `serde_json::Value`, no `Map` type and no streaming reader: nothing reflects over a type, and a type converts by code that it writes or that `json_fields!` writes for it.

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
There is no `From` for `i8`, `i16`, `u8`, `u16`, `f32` or `Vec<String>`: write `n.to_json()` for the integers, cast an `f32`, and build the array with `with_item` or through `ToJson`.

## Parsing and reading

```rust
let value = Json::parse(r#"{"title":"x","done":true,"count":3,"note":null,"tags":["a"]}"#)?;   // Result<Json, JsonError>

value.str_field("title")?;        // String; an error that names the field if it is missing or not a string
value.i64_field("count")?;        // i64
value.bool_field("done")?;        // bool
value.f64_field("count")?;        // f64; an Int is read as a float too
value.opt_str_field("note")?;     // Option<String>: None if the field is missing or null
value.field("title")?;            // &Json, or "missing field 'title'"
value.field_as::<Vec<String>>("tags")?;       // any FromJson type, such as a nested object or a list
value.opt_field_as::<Address>("address")?;    // Option<Address>: None if the field is missing or null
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
| `opt_str_field`, `opt_i64_field`, `opt_f64_field`, `opt_bool_field` | `Result<Option<T>, JsonError>` |
| `field_as::<T>(key)`, for `T: FromJson` | `Result<T, JsonError>`; a `null` goes to `T`, so `field_as::<Option<T>>` is a field that must be there and may be null |
| `opt_field_as::<T>(key)`, for `T: FromJson` | `Result<Option<T>, JsonError>`; `None` if the field is missing or null |

There is no `value["key"]` indexing.
An integer of another size is read with `field_as::<u32>(key)` or `opt_field_as::<u32>(key)`.
A nested object or list is read with `field_as`, whose errors say where they are; an object whose keys are data goes through `as_object`.

```rust
let items: Vec<Item> = value.field_as("items")?;   // an error in one reads "field 'items[2].name' is not a string"
for (key, member) in value.as_object().ok_or_else(|| JsonError::new("expected an object"))? {
    // keys that are data, in document order
}
```

`as_i64` is `None` for a `Float`, so `1.0` and `1e2` are not integers to `i64_field`; `as_f64` takes both.
A field helper on a value that is not an object reports the field as missing.

## A struct converts by a list of its fields

```rust
use kera_json::json_fields;      // or keratine::json_fields; nothing else has to be imported

pub struct Todo { pub id: i64, pub title: String, pub created_at: i64 }
json_fields!(Todo { id: "id", title: "title", created_at: "createdAt" });       // ToJson and FromJson

pub struct Summary { pub count: usize, pub tags: Vec<String> }
json_fields!(ToJson for Summary { count: "count", tags: "tags" });              // out alone

pub struct TodoInput { pub title: Option<String>, pub done: Option<bool> }
json_fields!(FromJson for TodoInput { title: "title", done: "done" });          // in alone
```

Each entry is a field of the struct and its key as a string literal.
The macro writes the impls at compile time, and refuses to compile a list that leaves out a field of the struct, names one twice or names one that isn't there, or a field whose type isn't `ToJson` or `FromJson`.
It doesn't notice two fields with the same key, the second of which replaces the first on the way out.

| What comes in | What `from_json` gives |
|---|---|
| Not an object | `expected an object`, also where every field is an `Option` |
| A field that is missing | `missing field 'id'`, or `None` for an `Option` |
| A field that is `null` | `None` for an `Option`, and an error for any other type but `Json` |
| A field of another kind | `field 'title' is not a string`, as `str_field` and its neighbours say it |
| An error inside a nested type or a list | Its path, as `missing field 'lines[1].sku'` |
| A key that isn't in the list | Nothing: it is left alone |

What goes out has every field in the list's order, with a `None` as `null`.
The macro takes structs with named fields, one of a generic type at a time, as `json_fields!(Page<Todo> { … })`.
There is no renaming by a rule, no default and no enum: write the impls by hand for those, and for a type that checks what it reads or leaves a field out.

## A type converts itself

An impl by hand is the way for everything that the macro doesn't do.

```rust
pub enum Priority { Low, High }

impl ToJson for Priority {                                      // an enum, as a string
    fn to_json(&self) -> Json {
        Json::from(match self { Priority::Low => "low", Priority::High => "high" })
    }
}

impl FromJson for Priority {
    fn from_json(json: &Json) -> Result<Priority, JsonError> {
        match json.as_str() {
            Some("low") => Ok(Priority::Low),
            Some("high") => Ok(Priority::High),
            _ => Err(JsonError::new("expected low or high")),
        }
    }
}

pub struct Contact { pub name: String, pub phone: Option<String> }

impl ToJson for Contact {
    fn to_json(&self) -> Json {
        let json = Json::object().with("name", &self.name);
        match &self.phone {
            Some(phone) => json.with("phone", phone),
            None => json,                                       // left out, where the macro writes null
        }
    }
}

pub struct Search { pub text: Option<String>, pub limit: u32 }

impl FromJson for Search {
    fn from_json(json: &Json) -> Result<Search, JsonError> {
        if json.as_object().is_none() {
            return Err(JsonError::new("expected an object"));
        }
        let limit = json.opt_field_as("limit")?.unwrap_or(20);  // a default
        if limit > 100 {
            return Err(JsonError::new("the limit is at most 100"));     // a check
        }
        Ok(Search { text: json.opt_str_field("text")?, limit })
    }
}
```

`FromJson` also gives `T::from_json_text(text)`, which parses and reads in one call: `Vec::<Point>::from_json_text(&text)?`.

Both traits are implemented for `Json`, `bool`, `i8` to `i64`, `u8` to `u64`, `usize`, `f64`, `String`, `Vec<T>` and `Option<T>`, and for nothing else.
So `Vec<Todo>` and `Option<Todo>` convert once `Todo` does, a `Vec<u32>` from a query converts as it is, and a `HashMap` or an `f32` does not.
An integer that doesn't fit the type is refused, as `the integer 300 does not fit u8`.
A `u64` or a `usize` above `i64::MAX` goes out as a `Float`, which loses its low digits, and doesn't read back: send such an id as a string.
A `Vec<u8>` goes out as an array of numbers.
`Option<T>` reads `null` as `None`; a missing field is the `opt_*_field` readers' business, since `from_json` only sees a value that is there.

`FromJson` also has `from_field(object, key)`, which `json_fields!` calls for each field.
Its default is `field_as`, and `Option` gives `None` for a missing field.
An impl leaves it alone, unless a missing field stands for something, as an empty list:

```rust
impl FromJson for Tags {
    fn from_json(json: &Json) -> Result<Tags, JsonError> { Ok(Tags(Vec::from_json(json)?)) }
    fn from_field(object: &Json, key: &str) -> Result<Tags, JsonError> {
        Ok(object.opt_field_as(key)?.unwrap_or_default())         // Tags: Default
    }
}
```

A type with another inside, or a list of them, is no reason for an impl by hand, since the macro reads each field through its own type's impl:

```rust
pub struct Order { pub address: Address, pub lines: Vec<Line>, pub gift: Option<Gift> }
json_fields!(FromJson for Order { address: "address", lines: "lines", gift: "gift" });     // Address, Line and Gift: FromJson
```

An impl by hand reads the same three with `json.field_as("address")?`, `json.field_as("lines")?` and `json.opt_field_as("gift")?`.

Check that the value is an object before reading optional fields, as `Search` does: every `opt_*_field` gives `None` on an array or a string, so a wrong body would otherwise read as an empty input.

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

The message has the path to what was wrong, from the value that was read: `field_as` and `opt_field_as` add the key, and `Vec<T>` adds the index of the item.

| Where | Message |
|---|---|
| A field of the value itself | `field 'title' is not a string`, `missing field 'title'` |
| A field of an item, or of a nested object | `field '[2].title' is not a string`, `missing field 'address.city'` |
| Deeper | `field '[1].orders[0].count' is not an integer` |
| An item or a field as a whole, and an error made with `JsonError::new` | `[1]: expected an integer`, `age: the integer 300 does not fit u8`, `address: expected an object` |

`T::from_json(value.field("address")?)` and `value.field("a")?.str_field("b")` lose the key of the outer field, so write `value.field_as("address")?`.
Two `JsonError`s are equal if their messages and offsets are.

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

The accessors, `ToJson`, `FromJson` and what `json_fields!` writes are dialect code, proved memory safe with no functional contract.
`notes/decisions/proofs.md` ("What is proved about JSON") in Keratine's repository lists each claim.

## What goes wrong by habit

| Habit | Here |
|---|---|
| `#[derive(Serialize, Deserialize)]` | `json_fields!(Todo { id: "id", title: "title" })`, or `impl ToJson` and `impl FromJson` by hand |
| `json!({ "a": 1 })` | `Json::object().with("a", 1)` |
| `value["a"]["b"]` | `value.get("a").and_then(|a| a.get("b"))`, or `value.field("a")?.field("b")?`, whose error names only the last key |
| `serde_json::from_str::<T>(text)` | `T::from_json_text(text)` |
| `serde_json::to_string(&value)` | `value.to_json().to_string()` |
| `Json::String`, `Json::Number` | `Json::Str`, and `Json::Int` or `Json::Float` |
| `.unwrap()` on a parse of input | Return the `Result`; a panic in Rattle aborts the process |
