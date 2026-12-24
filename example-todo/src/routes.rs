use keratine::{with, App, HandlerResult, HttpError, Request, Response, Status};
use keratine_static::StaticFiles;

use crate::repository::TodoRepository;
use crate::templates;
use crate::todo::{now_millis, TodoInput};

const MAX_TITLE: usize = 200;

fn checked_title(title: &str) -> Result<String, HttpError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(HttpError::new(Status::UNPROCESSABLE_ENTITY, "the title is empty"));
    }
    if trimmed.chars().count() > MAX_TITLE {
        return Err(HttpError::new(Status::UNPROCESSABLE_ENTITY, "the title is longer than 200 characters"));
    }
    Ok(trimmed.to_string())
}

fn not_found(id: i64) -> HttpError {
    HttpError::not_found(&format!("no todo {}", id))
}

fn index(todos: &TodoRepository, _: &Request) -> HandlerResult {
    Ok(Response::html(templates::index(&todos.list(None)?)))
}

fn list(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let done = match req.query_param("done").as_deref() {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(_) => return Err(HttpError::bad_request("done is true or false")),
    };
    Ok(Response::json(&todos.list(done)?))
}

fn add(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let input: TodoInput = req.body_as()?;
    let title = checked_title(input.title.as_deref().unwrap_or(""))?;
    let todo = todos.add(&title, now_millis())?;
    Ok(Response::json(&todo).with_status(Status::CREATED).with_header("Location", &format!("/api/todos/{}", todo.id)))
}

fn find(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    match todos.find(id)? {
        Some(todo) => Ok(Response::json(&todo)),
        None => Err(not_found(id)),
    }
}

fn update(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    let mut input: TodoInput = req.body_as()?;
    if let Some(title) = &input.title {
        input.title = Some(checked_title(title)?);
    }
    match todos.update(id, &input)? {
        Some(todo) => Ok(Response::json(&todo)),
        None => Err(not_found(id)),
    }
}

fn delete(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    if todos.delete(id)? { Ok(Response::no_content()) } else { Err(not_found(id)) }
}

/// The whole app: every route and filter, in one place, over the repository, which `with` hands each handler.
pub fn build(todos: TodoRepository) -> App {
    let mut app = App::new();
    app.get("/", with(&todos, index));
    // Liveness stays 200 while the server drains; readiness answers 503 from the drain's start, so that Kubernetes takes
    // the pod out of its Service sooner (#75). The handle comes from the app, not from a lookup by name.
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    let draining = app.draining();
    app.get("/ready", move |_: &Request| {
        if draining.is_on() {
            return Ok(Response::text("draining").with_status(Status::SERVICE_UNAVAILABLE));
        }
        Ok(Response::text("ready"))
    });
    // static/, which the build wrote into the program, with an ETag that the build computed.
    let files = StaticFiles::new(todo_static::files());
    app.get("/static/*", move |req: &Request| files.serve(req));

    app.path("/api/todos", |api| {
        // The todos change with each write, so no cache keeps what the API answers.
        api.after(|_: &Request, response: Response| response.with_header("Cache-Control", "no-store"));

        api.get("/", with(&todos, list));
        api.post("/", with(&todos, add));
        api.get("/{id}", with(&todos, find));
        api.patch("/{id}", with(&todos, update));
        api.delete("/{id}", with(&todos, delete));
    });

    app.after(|_: &Request, response: Response| {
        response.with_header("X-Content-Type-Options", "nosniff").with_header("Referrer-Policy", "same-origin")
    });
    app
}
