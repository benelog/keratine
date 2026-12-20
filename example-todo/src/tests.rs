use keratine::{App, Json};
use keratine_sqlite::SqliteOptions;
use keratine_test::TestClient;

use crate::repository::TodoRepository;
use crate::routes;
use crate::todo::now_millis;

fn app() -> App {
    let repository = TodoRepository::create(SqliteOptions::memory().pool(1)).unwrap();
    routes::build(repository)
}

#[test]
fn creates_lists_updates_and_deletes() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/api/todos").assert_status(200).assert_contains("[]");

    let before = now_millis();
    let created = client.post_json("/api/todos", &Json::object().with("title", "  write the manual  "));
    let after = now_millis();
    created.assert_status(201).assert_header("Location", "/api/todos/1");
    let created_at = created.json().i64_field("createdAt").unwrap();
    assert!(before <= created_at && created_at <= after);
    assert_eq!(created.json().str_field("title").unwrap(), "write the manual");
    assert_eq!(created.json().bool_field("done").unwrap(), false);

    client.post_json("/api/todos", &Json::object().with("title", "ship it"));
    let changed = client.patch_json("/api/todos/1", &Json::object().with("done", true));
    changed.assert_status(200);
    assert_eq!(changed.json().bool_field("done").unwrap(), true);

    let done = client.get("/api/todos?done=true").json();
    assert_eq!(done.as_array().unwrap().len(), 1);
    assert_eq!(client.get("/api/todos").json().as_array().unwrap().len(), 2);

    client.delete("/api/todos/1").assert_status(204);
    client.get("/api/todos/1").assert_status(404);
    client.delete("/api/todos/1").assert_status(404);
}

#[test]
fn refuses_bad_input() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.post_json("/api/todos", &Json::object().with("title", "   ")).assert_status(422);
    client.post_json("/api/todos", &Json::object()).assert_status(422);
    client.post_json("/api/todos", &Json::object().with("title", 3)).assert_status(400);
    client.post_json("/api/todos", &Json::array()).assert_status(400);
    client.get("/api/todos/abc").assert_status(404);
    client.get("/api/todos?done=maybe").assert_status(400);
    client.patch_json("/api/todos/99", &Json::object().with("done", true)).assert_status(404);
}

#[test]
fn serves_the_page_with_safe_headers() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/").assert_status(200).assert_contains("<title>Todo").assert_header("X-Content-Type-Options", "nosniff");
}

#[test]
fn serves_the_stylesheet_from_static_with_its_tag() {
    let app = app();
    let mut client = TestClient::new(&app);
    let page = client.get("/");
    page.assert_contains(r#"<link rel="stylesheet" href="/static/style.css">"#);
    let style = client.get("/static/style.css");
    style.assert_status(200).assert_header("Content-Type", "text/css; charset=utf-8").assert_contains("--accent");
    let tag = style.header("ETag").unwrap().to_string();
    client.with_header("If-None-Match", &tag).get("/static/style.css").assert_status(304);
    TestClient::new(&app).get("/static/../templates/index.html").assert_status(404);
    TestClient::new(&app).get("/static/missing.css").assert_status(404);
}

#[test]
fn renders_the_list_on_the_server_with_titles_escaped() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/").assert_contains(r#"<li class="empty">Nothing to do.</li>"#);

    client.post_json("/api/todos", &Json::object().with("title", "<script>alert(1)</script>"));
    client.patch_json("/api/todos/1", &Json::object().with("done", true));
    let page = client.get("/");
    page.assert_contains(r#"<li class="done"><input type="checkbox" aria-label="Done" checked><span>&lt;script&gt;alert(1)&lt;/script&gt;</span>"#);
    assert!(!page.text().contains("Nothing to do.</li>"));
}
