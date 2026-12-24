//! `json_fields!`, called as another module calls it: with the macro's name alone in scope, beside a `Result` of its own.

use crate::{json_fields, Json};

#[allow(dead_code)]
type Result<T> = std::result::Result<T, String>;

/// Both ways, with a field of each kind that has a reader of its own.
#[derive(Debug, PartialEq)]
struct Todo {
    id: i64,
    title: String,
    done: bool,
    created_at: i64,
    weight: f64,
    note: Option<String>,
}

json_fields!(Todo { id: "id", title: "title", done: "done", created_at: "createdAt", weight: "weight", note: "note" });

/// Out alone.
struct Outgoing {
    id: u32,
    tags: Vec<String>,
}

json_fields!(ToJson for Outgoing {
    id: "id",
    tags: "tags",
});

/// In alone, where every field may be missing.
#[derive(Debug, PartialEq)]
struct Input {
    title: Option<String>,
    done: Option<bool>,
    count: Option<u8>,
}

json_fields!(FromJson for Input { title: "title", done: "done", count: "count" });

#[derive(Debug, PartialEq)]
struct Line {
    sku: String,
    count: u8,
}

json_fields!(Line { sku: "sku", count: "count" });

#[derive(Debug, PartialEq)]
struct Order {
    lines: Vec<Line>,
    gift: Option<Line>,
    extra: Json,
}

json_fields!(Order { lines: "lines", gift: "gift", extra: "extra" });

/// Fields named as the macro's own variables, and by a keyword.
#[derive(Debug, PartialEq)]
struct Awkward {
    json: i64,
    key: i64,
    r#type: String,
}

json_fields!(Awkward { json: "json", key: "a \"key\"", r#type: "type" });

struct Empty {}

json_fields!(Empty {});

fn read<T: crate::FromJson>(text: &str) -> T {
    T::from_json_text(text).unwrap()
}

fn refusal<T: crate::FromJson>(text: &str) -> String {
    match T::from_json_text(text) {
        Ok(_) => String::from("read"),
        Err(error) => error.to_string(),
    }
}

fn written<T: crate::ToJson>(value: &T) -> String {
    value.to_json().to_string()
}

#[test]
fn both_ways() {
    let text = r#"{"id":7,"title":"a","done":true,"createdAt":5,"weight":1.5,"note":"n"}"#;
    let todo: Todo = read(text);
    assert_eq!(todo, Todo { id: 7, title: String::from("a"), done: true, created_at: 5, weight: 1.5, note: Some(String::from("n")) });
    assert_eq!(written(&todo), text);
    let awkward = Awkward { json: 1, key: 2, r#type: String::from("t") };
    assert_eq!(written(&awkward), r#"{"json":1,"a \"key\"":2,"type":"t"}"#);
    assert_eq!(read::<Awkward>(&written(&awkward)), awkward);
}

#[test]
fn out_alone() {
    let outgoing = Outgoing { id: 3, tags: vec![String::from("a"), String::from("b")] };
    assert_eq!(written(&outgoing), r#"{"id":3,"tags":["a","b"]}"#);
    assert_eq!(written(&vec![outgoing]), r#"[{"id":3,"tags":["a","b"]}]"#);
}

#[test]
fn in_alone() {
    let input: Input = read(r#"{"done":false,"title":"a","count":255,"other":[]}"#);
    assert_eq!(input, Input { title: Some(String::from("a")), done: Some(false), count: Some(255) });
}

#[test]
fn an_option_may_be_missing_or_null_and_goes_out_as_null() {
    let none = Input { title: None, done: None, count: None };
    assert_eq!(read::<Input>("{}"), none);
    assert_eq!(read::<Input>(r#"{"title":null,"done":null,"count":null}"#), none);
    let todo: Todo = read(r#"{"id":7,"title":"a","done":true,"createdAt":5,"weight":2}"#);
    assert_eq!(todo.note, None);
    assert_eq!(written(&todo), r#"{"id":7,"title":"a","done":true,"createdAt":5,"weight":2.0,"note":null}"#);
}

#[test]
fn a_missing_field_is_named() {
    assert_eq!(refusal::<Todo>("{}"), "missing field 'id'");
    assert_eq!(refusal::<Todo>(r#"{"id":1,"title":"a","done":true,"created_at":5}"#), "missing field 'createdAt'");
    assert_eq!(refusal::<Line>(r#"{"sku":"a"}"#), "missing field 'count'");
    assert_eq!(refusal::<Order>(r#"{"extra":1}"#), "missing field 'lines'");
    assert_eq!(refusal::<Order>(r#"{"lines":[]}"#), "missing field 'extra'");
}

/// Word for word what `str_field` and its neighbours say, so a type that moves to the macro keeps its errors.
#[test]
fn a_null_or_another_kind_is_refused_in_the_readers_words() {
    let todo = |id: &str, title: &str, done: &str, weight: &str| {
        refusal::<Todo>(&format!(r#"{{"id":{},"title":{},"done":{},"createdAt":5,"weight":{}}}"#, id, title, done, weight))
    };
    assert_eq!(todo("1", "\"a\"", "true", "1"), "read");
    assert_eq!(todo("null", "\"a\"", "true", "1"), "field 'id' is not an integer");
    assert_eq!(todo("1", "null", "true", "1"), "field 'title' is not a string");
    assert_eq!(todo("1", "\"a\"", "null", "1"), "field 'done' is not a boolean");
    assert_eq!(todo("1", "\"a\"", "true", "null"), "field 'weight' is not a number");
    assert_eq!(refusal::<Input>(r#"{"title":3}"#), "field 'title' is not a string");
    assert_eq!(refusal::<Input>(r#"{"done":"yes"}"#), "field 'done' is not a boolean");
    assert_eq!(refusal::<Input>(r#"{"count":1.5}"#), "field 'count' is not an integer");
    assert_eq!(refusal::<Input>(r#"{"count":300}"#), "count: the integer 300 does not fit u8");
    assert_eq!(refusal::<Order>(r#"{"lines":null}"#), "lines: expected an array");
    assert_eq!(read::<Order>(r#"{"lines":[],"extra":null}"#).extra, Json::Null);
}

#[test]
fn an_error_in_a_nested_type_or_a_list_has_the_path() {
    let text = r#"{"lines":[{"sku":"a","count":1}],"gift":{"sku":"b","count":2},"extra":{"any":[1]}}"#;
    let order: Order = read(text);
    assert_eq!(order.gift, Some(Line { sku: String::from("b"), count: 2 }));
    assert_eq!(written(&order), text);
    assert_eq!(refusal::<Order>(r#"{"lines":[{"sku":"a","count":1},{"sku":2}]}"#), "field 'lines[1].sku' is not a string");
    assert_eq!(refusal::<Order>(r#"{"lines":[{"sku":"a"}]}"#), "missing field 'lines[0].count'");
    assert_eq!(refusal::<Order>(r#"{"lines":[7]}"#), "lines[0]: expected an object");
    assert_eq!(refusal::<Order>(r#"{"lines":[],"gift":{"sku":"b","count":-1}}"#), "gift.count: the integer -1 does not fit u8");
    assert_eq!(refusal::<Order>(r#"{"lines":[],"gift":"b"}"#), "gift: expected an object");
    assert_eq!(refusal::<Vec<Order>>(r#"[{"lines":[],"extra":0},{"lines":[{}]}]"#), "missing field '[1].lines[0].sku'");
}

#[test]
fn a_value_that_is_not_an_object_is_refused() {
    for text in ["[]", "null", "7", "\"title\"", "true"] {
        assert_eq!(refusal::<Input>(text), "expected an object");
        assert_eq!(refusal::<Todo>(text), "expected an object");
        assert_eq!(refusal::<Empty>(text), "expected an object");
    }
    assert_eq!(written(&read::<Empty>(r#"{"any":1}"#)), "{}");
}

/// A list that is empty when the field is missing, by a `from_field` of its own.
#[derive(Debug, Default, PartialEq)]
struct Tags(Vec<String>);

impl crate::FromJson for Tags {
    fn from_json(json: &Json) -> std::result::Result<Tags, crate::JsonError> {
        Ok(Tags(Vec::from_json(json)?))
    }

    fn from_field(object: &Json, key: &str) -> std::result::Result<Tags, crate::JsonError> {
        Ok(object.opt_field_as(key)?.unwrap_or_default())
    }
}

#[derive(Debug, PartialEq)]
struct Tagged {
    tags: Tags,
}

json_fields!(FromJson for Tagged { tags: "tags" });

#[test]
fn a_type_may_say_what_a_missing_field_stands_for() {
    assert_eq!(read::<Tagged>("{}").tags, Tags::default());
    assert_eq!(read::<Tagged>(r#"{"tags":["a"]}"#).tags, Tags(vec![String::from("a")]));
    assert_eq!(refusal::<Tagged>(r#"{"tags":["a",1]}"#), "tags[1]: expected a string");
}
