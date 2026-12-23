use keratine::{App, HttpError, Request, Response, Status};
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

/// The whole app: every route and filter, in one place, as plain closures over the repository.
pub fn build(todos: TodoRepository) -> App {
    let mut app = App::new();
    let page = todos.clone();
    app.get("/", move |_: &Request| Ok(Response::html(templates::index(&page.list(None)?))));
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

        let list = todos.clone();
        api.get("/", move |req: &Request| {
            let done = match req.query_param("done").as_deref() {
                None => None,
                Some("true") => Some(true),
                Some("false") => Some(false),
                Some(_) => return Err(HttpError::bad_request("done is true or false")),
            };
            Ok(Response::json(&list.list(done)?))
        });

        let add = todos.clone();
        api.post("/", move |req: &Request| {
            let input: TodoInput = req.body_as()?;
            let title = checked_title(input.title.as_deref().unwrap_or(""))?;
            let todo = add.add(&title, now_millis())?;
            Ok(Response::json(&todo).with_status(Status::CREATED).with_header("Location", &format!("/api/todos/{}", todo.id)))
        });

        let find = todos.clone();
        api.get("/{id}", move |req: &Request| {
            let id = req.path_param_i64("id")?;
            match find.find(id)? {
                Some(todo) => Ok(Response::json(&todo)),
                None => Err(not_found(id)),
            }
        });

        let update = todos.clone();
        api.patch("/{id}", move |req: &Request| {
            let id = req.path_param_i64("id")?;
            let mut input: TodoInput = req.body_as()?;
            if let Some(title) = &input.title {
                input.title = Some(checked_title(title)?);
            }
            match update.update(id, &input)? {
                Some(todo) => Ok(Response::json(&todo)),
                None => Err(not_found(id)),
            }
        });

        let delete = todos.clone();
        api.delete("/{id}", move |req: &Request| {
            let id = req.path_param_i64("id")?;
            if delete.delete(id)? { Ok(Response::no_content()) } else { Err(not_found(id)) }
        });
    });

    app.after(|_: &Request, response: Response| {
        response.with_header("X-Content-Type-Options", "nosniff").with_header("Referrer-Policy", "same-origin")
    });
    app
}
