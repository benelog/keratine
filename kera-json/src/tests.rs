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
