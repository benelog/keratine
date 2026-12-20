use keratine::{App, Method, Request};
use keratine_test::TestClient;

use crate::{none_match, StaticFiles, UNKNOWN_TYPE};

/// SHA-256 of "abc", the content of testdata/abc.txt, from FIPS 180-2, Appendix B.1.
const ABC_TAG: &str = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"";

fn files() -> StaticFiles {
    StaticFiles::new(keratine_static_testdata::files())
}

fn app(files: StaticFiles) -> App {
    let mut app = App::new();
    let icon = files.clone();
    app.get("/static/*", move |req: &Request| files.serve(req));
    app.get("/abc", move |req: &Request| icon.serve_path(req, "abc.txt"));
    app
}

#[test]
fn serves_a_file_with_its_type_and_tag() {
    let app = app(files());
    let response = TestClient::new(&app).get("/static/abc.txt");
    response.assert_status(200).assert_header("Content-Type", "text/plain; charset=utf-8").assert_header("ETag", ABC_TAG);
    assert_eq!(response.text(), "abc");

    let style = TestClient::new(&app).get("/static/style.css");
    style.assert_status(200).assert_header("Content-Type", "text/css; charset=utf-8");
    assert!(style.text().starts_with("/* A stylesheet"));
    let tag = style.header("ETag").unwrap();
    assert!(tag.len() == 66 && tag.starts_with('"') && tag.ends_with('"') && tag != ABC_TAG);
}

#[test]
fn serves_a_nested_file_and_one_at_a_fixed_path() {
    let app = app(files());
    TestClient::new(&app).get("/static/nested/page.HTML").assert_status(200).assert_header("Content-Type", "text/html; charset=utf-8");
    let fixed = TestClient::new(&app).get("/abc");
    fixed.assert_status(200).assert_header("ETag", ABC_TAG);
    assert_eq!(fixed.text(), "abc");
}

#[test]
fn a_missing_file_is_not_found() {
    let app = app(files());
    for target in ["/static/missing.css", "/static/", "/static/nested", "/static/nested/", "/static/ABC.TXT", "/static/abc.txt/x"] {
        TestClient::new(&app).get(target).assert_status(404);
    }
}

#[test]
fn a_path_with_dots_finds_nothing() {
    let app = app(files());
    for target in [
        "/static/../BUILD.bazel",
        "/static/../testdata/abc.txt",
        "/static/nested/../abc.txt",
        "/static/./abc.txt",
        "/static/%2e%2e/abc.txt",
        "/static/nested%2F..%2Fabc.txt",
        "/static/..%2fsrc%2flib.rs",
        "/static//abc.txt",
    ] {
        TestClient::new(&app).get(target).assert_status(404);
    }
}

#[test]
fn an_unknown_extension_is_sent_as_bytes() {
    let app = app(files());
    let blob = TestClient::new(&app).get("/static/blob.xyz");
    blob.assert_status(200).assert_header("Content-Type", UNKNOWN_TYPE);
    assert_eq!(blob.text(), "not a known type\n");
    TestClient::new(&app).get("/static/LICENSE").assert_status(200).assert_header("Content-Type", UNKNOWN_TYPE);
}

#[test]
fn the_table_of_types_takes_an_application_s_own() {
    let files = files().with_type(".XYZ", "application/x-test").with_type("css", "text/css");
    assert_eq!(files.content_type("blob.xyz"), "application/x-test");
    assert_eq!(files.content_type("style.css"), "text/css");
    assert_eq!(files.content_type("app.webmanifest"), "application/manifest+json");
    assert_eq!(files.content_type("a.b/LICENSE"), UNKNOWN_TYPE);
    assert_eq!(files.content_type("noname."), UNKNOWN_TYPE);
    let again = files.with_type("xyz", "application/x-other");
    assert_eq!(again.content_type("blob.xyz"), "application/x-other");
    let app = app(again);
    TestClient::new(&app).get("/static/blob.xyz").assert_header("Content-Type", "application/x-other");
}

#[test]
fn the_same_tag_gets_a_304_with_no_body() {
    let app = app(files());
    for value in [
        ABC_TAG.to_string(),
        format!("W/{}", ABC_TAG),
        format!("\"other\", {}", ABC_TAG),
        format!("W/\"a,b\",{} , \"c\"", ABC_TAG),
        "*".to_string(),
    ] {
        let response = TestClient::new(&app).with_header("If-None-Match", &value).get("/static/abc.txt");
        response.assert_status(304).assert_header("ETag", ABC_TAG);
        assert!(response.response().body().is_empty(), "{}", value);
    }
}

#[test]
fn another_tag_gets_the_file() {
    let app = app(files());
    let other = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ae\"";
    for value in [other, "", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "W/ \"x\"", "\"unclosed", "**"] {
        let response = TestClient::new(&app).with_header("If-None-Match", value).get("/static/abc.txt");
        response.assert_status(200);
        assert_eq!(response.text(), "abc", "{}", value);
    }
}

#[test]
fn reads_every_if_none_match_field() {
    let tag = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(none_match(&["\"x\"", &format!("\"{}\"", tag)], tag));
    assert!(!none_match(&["\"x\"", "\"y\""], tag));
    assert!(!none_match(&[], tag));
    // A malformed item ends its field, and the next field is read anew.
    assert!(!none_match(&[&format!("junk, \"{}\"", tag)], tag));
    assert!(none_match(&["junk", &format!("\"{}\"", tag)], tag));
}

#[test]
fn a_head_gets_the_same_fields() {
    let app = app(files());
    let response = TestClient::new(&app).send(Request::new(Method::Head, "/static/abc.txt"));
    response.assert_status(200).assert_header("ETag", ABC_TAG).assert_header("Content-Type", "text/plain; charset=utf-8");
}

#[test]
fn a_file_compressed_by_keratine_gzip_still_gets_a_304() {
    let mut app = app(files());
    app.after(keratine_gzip::filter);
    let first = TestClient::new(&app).with_header("Accept-Encoding", "gzip").get("/static/style.css");
    first.assert_status(200).assert_header("Content-Encoding", "gzip");
    let weak = first.header("ETag").unwrap().to_string();
    assert!(weak.starts_with("W/\""));
    let again = TestClient::new(&app).with_header("Accept-Encoding", "gzip").with_header("If-None-Match", &weak).get("/static/style.css");
    again.assert_status(304);
    assert!(again.response().body().is_empty());
}
