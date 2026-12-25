# Testing: `keratine_test`

`keratine_test` (`@keratine//keratine-test:keratine_test`, in `test_deps`) calls an `App` the way a client would, without opening a socket.
It runs the same `App::handle` that the server calls, so filters, routing, error pages and `after` filters are all in the test.
An async handler runs too: the test's thread sleeps while its future waits, for as long as that takes.

## The build

Tests live in the crate they test, in a module that `#[cfg(test)]` guards, and `rattle_test` runs them.

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary", "rattle_test")

rattle_binary(
    name = "app",
    test_deps = ["@keratine//keratine-test:keratine_test"],
    deps = [
        "@keratine//keratine-core:keratine",
        "@rattle//library/std",
    ],
)

rattle_test(
    name = "app_test",
    size = "small",
    crate = ":app",
)
```

```rust
// src/main.rs
#[cfg(test)]
mod tests;
```

```sh
bazel test //:app_test
bazel test //... --test_output=errors
```

A program that links SQLite gives its test the same `cc_deps`, and `axioms` with the binary's own crate added: `axioms = ["keratine_sqlite", "app"]` ([setup.md](setup.md)).

- Each `#[test]` runs in its own process, so one that panics fails alone, and `unwrap()` and `assert!` are right in a test.
- A test passes if it returns, and may return a `Result`.
- Tests are proved with their crate: one with undefined behaviour fails the build, not the run.

## The client

```rust
use keratine::{App, Json};
use keratine_sqlite::SqliteOptions;
use keratine_test::TestClient;

fn app() -> App {
    let db = SqliteOptions::memory().pool(1);
    migrations().run(&db).unwrap();           // the scripts that main runs (database.md, "Migrations")
    routes::build(TodoRepository::new(db))
}

#[test]
fn creates_lists_and_deletes() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/api/todos").assert_status(200).assert_contains("[]");

    let created = client.post_json("/api/todos", &Json::object().with("title", "  write the manual  "));
    created.assert_status(201).assert_header("Location", "/api/todos/1");
    assert_eq!(created.json().str_field("title").unwrap(), "write the manual");

    let changed = client.patch_json("/api/todos/1", &Json::object().with("done", true));
    assert_eq!(changed.json().bool_field("done").unwrap(), true);
    assert_eq!(client.get("/api/todos?done=true").json().as_array().unwrap().len(), 1);

    client.delete("/api/todos/1").assert_status(204);
    client.get("/api/todos/1").assert_status(404);
}
```

| `TestClient` | |
|---|---|
| `TestClient::new(&app)` | A client for one app; it borrows the app, so keep the app in a variable |
| `with_header(name, value)` | A header that every later request carries, such as `Authorization` |
| `get(target)`, `delete(target)` | `target` is a path with an optional `?query` |
| `post_json(target, &json)`, `put_json`, `patch_json` | A JSON body with its content type |
| `post_form(target, &[("user", "kera")])` | A form body |
| `post_multipart(target, &form)` | A form with files, `keratine::Form::new().with_text("title", "a cat").with_file("photo", "cat.png", "image/png", bytes)` |
| `send(request)` | Any `keratine::Request`, for another method, a raw body or one request's headers |
| `cookie(name)` | A cookie that the client holds |

The client keeps the cookies that responses set and sends them back, and drops one that a response expires with a `Max-Age` of zero or less.
So a login flow is three calls:

```rust
client.get("/me").assert_status(401);
client.post_form("/login", &[("user", "kera")]).assert_status(302).assert_header("Location", "/me");
client.get("/me").assert_status(200).assert_contains("hello kera");
```

Redirects are not followed: the test asserts the status and the `Location`.

| `TestResponse` | |
|---|---|
| `status() -> u16`, `header(name)`, `text()` | The parts |
| `next_piece() -> Option<Vec<u8>>` | The next piece of a body made as it is sent, `None` at its end, for one that has no end; `text()` and what is built on it read such a body whole. Both panic if it fails or gives nothing for 5 seconds |
| `json()` | The body as `Json`; panics with the body if it is not JSON |
| `assert_status(u16)`, `assert_header(name, value)`, `assert_contains(text)` | Each panics with the body in the message, and returns the response so they chain |
| `response()` | The `keratine::Response` itself |

A request that needs more than the helpers give is built and sent:

```rust
use keratine::{Method, Request};

let response = client.send(Request::new(Method::Put, "/files/a.txt").with_header("Content-Type", "text/plain").with_body("hello"));
response.assert_status(204);
```

## Without the client

`App::handle` is public, so a test that needs no cookies calls it directly:

```rust
let response = app.handle(Request::new(Method::Get, "/hello/x"));
assert_eq!(response.status(), Status::OK);
assert_eq!(response.body_text(), "Hello, x");
```

A handler that is a named function can be called as one, with a `Request` built by hand.
Such a request has no path parameters, since no route matched it, so a handler that reads `req.path_param(...)` is tested through `app.handle` or the client.

## A database in tests

- **SQLite in memory** is the usual choice: `SqliteOptions::memory().pool(1)` is a fresh database for each test, since each test is its own process and each connection its own database.
  The pool has one connection, so a transaction that also calls the `Database` waits for itself; run statements on `tx`.
- **A test that must leave nothing behind** on a shared server marks its transaction: `tx.set_rollback_only()`.
- **The driver under test** on MySQL or PostgreSQL needs a live server, which `bazel test` does not start. Keep such checks in a separate binary that takes a URL, as the drivers' own `live_check` programs do.

## What a real socket adds

`TestClient` does not go through the HTTP parser or the server's limits.
For those, start the app on port 0 and connect to `server.port()`:

```rust
let server = app.start(0).unwrap();
let port = server.port();
// ... a TcpStream to ("127.0.0.1", port), or keratine_client::Client ...
server.stop();
```

Bazel's sandbox allows the loopback connection.
Most applications never need this: the parser and the server have their own tests and proofs in Keratine.
