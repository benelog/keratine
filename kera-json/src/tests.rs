use crate::*;

#[test]
fn parses_every_kind_of_value() {
    let value = Json::parse(r#" {"a": [1, -2.5, 3e2, true, false, null], "b": "x\"y\\z\u00e9\ud83d\ude00", "c": {}} "#).unwrap();
    let a = value.get("a").unwrap();
    assert_eq!(a.at(0), Some(&Json::Int(1)));
    assert_eq!(a.at(1), Some(&Json::Float(-2.5)));
    assert_eq!(a.at(2), Some(&Json::Float(300.0)));
    assert_eq!(a.at(3), Some(&Json::Bool(true)));
    assert_eq!(a.at(5), Some(&Json::Null));
    assert_eq!(value.get("b").unwrap().as_str(), Some("x\"y\\z\u{e9}\u{1f600}"));
    assert_eq!(value.get("c"), Some(&Json::Object(Vec::new())));
}

#[test]
fn refuses_malformed_text() {
    for text in ["", "{", "[1,]", "{\"a\" 1}", "01", "1.", "-", "\"\\x\"", "\"\\ud800\"", "nul", "[1] 2", "\"a\nb\""] {
        assert!(Json::parse(text).is_err(), "accepted {:?}", text);
    }
}

#[test]
fn refuses_deep_nesting() {
    let deep = "[".repeat(200) + &"]".repeat(200);
    assert!(Json::parse(&deep).is_err());
    let fine = "[".repeat(100) + &"]".repeat(100);
    assert!(Json::parse(&fine).is_ok());
}

#[test]
fn large_integers_become_floats() {
    assert_eq!(Json::parse("9223372036854775807").unwrap(), Json::Int(i64::MAX));
    assert!(matches!(Json::parse("9223372036854775808").unwrap(), Json::Float(_)));
}

#[test]
fn writes_compact_and_pretty() {
    let value = Json::object().with("name", "Kera\"tine").with("tags", Json::array().with_item(1).with_item(2.0)).with("none", Json::Null);
    assert_eq!(value.to_string(), r#"{"name":"Kera\"tine","tags":[1,2.0],"none":null}"#);
    assert_eq!(value.to_pretty(), "{\n  \"name\": \"Kera\\\"tine\",\n  \"tags\": [\n    1,\n    2.0\n  ],\n  \"none\": null\n}");
}

#[test]
fn escapes_control_characters() {
    assert_eq!(Json::from("a\u{01}\t\u{2028}").to_string(), "\"a\\u0001\\t\\u2028\"");
}

#[test]
fn round_trips() {
    let text = r#"{"a":[1,2.5,"x",null,{"b":false}],"c":-0.001}"#;
    assert_eq!(Json::parse(text).unwrap().to_string(), text);
}

#[test]
fn with_replaces_a_field() {
    let value = Json::object().with("a", 1).with("a", 2);
    assert_eq!(value.to_string(), r#"{"a":2}"#);
}

#[test]
fn field_helpers_name_the_field() {
    let value = Json::parse(r#"{"title":"x","done":true,"count":3,"note":null}"#).unwrap();
    assert_eq!(value.str_field("title").unwrap(), "x");
    assert_eq!(value.bool_field("done").unwrap(), true);
    assert_eq!(value.i64_field("count").unwrap(), 3);
    assert_eq!(value.opt_str_field("note").unwrap(), None);
    assert_eq!(value.str_field("missing").unwrap_err().message(), "missing field 'missing'");
    assert!(value.i64_field("title").is_err());
}

struct Point {
    x: i64,
    y: i64,
}

impl ToJson for Point {
    fn to_json(&self) -> Json {
        Json::object().with("x", self.x).with("y", self.y)
    }
}

impl FromJson for Point {
    fn from_json(json: &Json) -> Result<Point, JsonError> {
        Ok(Point { x: json.i64_field("x")?, y: json.i64_field("y")? })
    }
}

#[test]
fn a_type_converts_itself() {
    let points = vec![Point { x: 1, y: 2 }, Point { x: 3, y: 4 }];
    let text = points.to_json().to_string();
    assert_eq!(text, r#"[{"x":1,"y":2},{"x":3,"y":4}]"#);
    let back = Vec::<Point>::from_json_text(&text).unwrap();
    assert_eq!(back[1].y, 4);
}

/// A person with an address, and orders that each have a list of lines.
#[derive(Debug)]
struct Person {
    address: Option<Address>,
    orders: Vec<Order>,
}

#[derive(Debug)]
struct Address {
    city: String,
}

#[derive(Debug)]
struct Order {
    lines: Vec<Line>,
}

#[derive(Debug)]
struct Line {
    sku: String,
    count: i64,
}

impl FromJson for Person {
    fn from_json(json: &Json) -> Result<Person, JsonError> {
        Ok(Person { address: json.opt_field_as("address")?, orders: json.field_as("orders")? })
    }
}

impl FromJson for Address {
    fn from_json(json: &Json) -> Result<Address, JsonError> {
        if json.as_object().is_none() {
            return Err(JsonError::new("expected an object"));
        }
        Ok(Address { city: json.str_field("city")? })
    }
}

impl FromJson for Order {
    fn from_json(json: &Json) -> Result<Order, JsonError> {
        Ok(Order { lines: json.field_as("lines")? })
    }
}

impl FromJson for Line {
    fn from_json(json: &Json) -> Result<Line, JsonError> {
        let count = json.i64_field("count")?;
        if count < 1 {
            return Err(JsonError::new("a line needs a count of 1 or more"));
        }
        Ok(Line { sku: json.str_field("sku")?, count })
    }
}

/// What the error says when `text` is read as a `T`.
fn refusal<T: FromJson>(text: &str) -> String {
    match T::from_json_text(text) {
        Ok(_) => String::from("read"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn an_error_in_a_list_names_the_item() {
    assert_eq!(refusal::<Vec<Address>>(r#"[{"city":"a"},{"city":"b"},{"city":3}]"#), "field '[2].city' is not a string");
    assert_eq!(refusal::<Vec<Address>>(r#"[{"city":"a"},{}]"#), "missing field '[1].city'");
    assert_eq!(refusal::<Vec<Address>>(r#"[{"city":"a"},7]"#), "[1]: expected an object");
    assert_eq!(refusal::<Vec<i64>>("[1,2.5]"), "[1]: expected an integer");
    assert_eq!(refusal::<Vec<Vec<i64>>>("[[],[1,true]]"), "[1][1]: expected an integer");
    assert_eq!(refusal::<Vec<Vec<Address>>>(r#"[[{"city":null}]]"#), "field '[0][0].city' is not a string");
    assert_eq!(refusal::<Vec<Option<i64>>>(r#"[null,"x"]"#), "[1]: expected an integer");
}

#[test]
fn an_error_in_a_nested_object_names_the_way_to_it() {
    assert_eq!(refusal::<Person>(r#"{"address":{"city":1},"orders":[]}"#), "field 'address.city' is not a string");
    assert_eq!(refusal::<Person>(r#"{"address":{},"orders":[]}"#), "missing field 'address.city'");
    assert_eq!(refusal::<Person>(r#"{"address":"Seoul","orders":[]}"#), "address: expected an object");
    assert_eq!(refusal::<Person>(r#"{"orders":{}}"#), "orders: expected an array");
}

#[test]
fn an_error_in_a_list_in_an_object_in_a_list_has_the_whole_path() {
    let people = |line: &str| format!(r#"[{{"orders":[]}},{{"orders":[{{"lines":[]}},{{"lines":[{{"sku":"a","count":1}},{}]}}]}}]"#, line);
    assert_eq!(refusal::<Vec<Person>>(&people(r#"{"sku":"b","count":"2"}"#)), "field '[1].orders[1].lines[1].count' is not an integer");
    assert_eq!(refusal::<Vec<Person>>(&people(r#"{"count":2}"#)), "missing field '[1].orders[1].lines[1].sku'");
    assert_eq!(refusal::<Vec<Person>>(&people(r#"{"sku":"b","count":0}"#)), "[1].orders[1].lines[1]: a line needs a count of 1 or more");
}

#[test]
fn an_error_at_the_top_says_what_it_said() {
    assert_eq!(refusal::<Address>(r#"{"city":3}"#), "field 'city' is not a string");
    assert_eq!(refusal::<Address>("{}"), "missing field 'city'");
    assert_eq!(refusal::<Person>("{}"), "missing field 'orders'");
    assert_eq!(refusal::<Address>("[]"), "expected an object");
    assert_eq!(refusal::<Vec<i64>>("{}"), "expected an array");
    let error = Address::from_json_text("{}").unwrap_err();
    assert_eq!(error, JsonError::new("missing field 'city'"));
    assert_eq!(error.offset(), None);
    assert_ne!(error, JsonError::new("missing field 'address.city'"));
}

#[test]
fn reads_nested_values() {
    let text = r#"{"address":{"city":"Seoul"},"orders":[{"lines":[{"sku":"a","count":2}]}]}"#;
    let person = Person::from_json_text(text).unwrap();
    assert_eq!(person.address.unwrap().city, "Seoul");
    assert_eq!(person.orders[0].lines[0].sku, "a");
    assert_eq!(person.orders[0].lines[0].count, 2);
    assert!(Person::from_json_text(r#"{"orders":[]}"#).unwrap().address.is_none());
    assert!(Person::from_json_text(r#"{"address":null,"orders":[]}"#).unwrap().address.is_none());
    let value = Json::parse(r#"{"n":null}"#).unwrap();
    assert_eq!(value.field_as::<Option<i64>>("n"), Ok(None));
    assert_eq!(value.field_as::<i64>("n").unwrap_err().message(), "n: expected an integer");
}

/// Reads the JSON text that a string holds.
struct Quoted(i64);

impl FromJson for Quoted {
    fn from_json(json: &Json) -> Result<Quoted, JsonError> {
        Ok(Quoted(i64::from_json_text(json.as_str().unwrap_or(""))?))
    }
}

#[test]
fn a_syntax_error_keeps_its_offset_under_a_path() {
    let top = Json::parse("[1,]").unwrap_err();
    assert_eq!(top.offset(), Some(3));
    let value = Json::parse(r#"{"q":["1","[1,]"]}"#).unwrap();
    assert_eq!(value.field_as::<Vec<Quoted>>("q").map(|all| all[0].0).unwrap_err().offset(), Some(3));
    let nested = value.field_as::<Vec<Quoted>>("q").map(|_| ()).unwrap_err();
    assert_eq!(nested.to_string(), format!("q[1]: {}", top));
}
