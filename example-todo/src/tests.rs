use keratine::{App, Json};
use keratine_sqlite::SqliteOptions;
use keratine_test::TestClient;

use crate::routes;
use crate::todo::{Schema, TodoRepository};

fn app() -> App {
    let repository = TodoRepository::create(SqliteOptions::memory().pool(1), Schema::Sqlite).unwrap();
    routes::build(repository)
}

#[test]
fn creates_lists_updates_and_deletes() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/api/todos").assert_status(200).assert_contains("[]");

    let created = client.post_json("/api/todos", &Json::object().with("title", "  write the manual  "));
    created.assert_status(201).assert_header("Location", "/api/todos/1");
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
