//! The routes, and the JSON that they take and give.

use keratine::{json_fields, with, App, HandlerResult, Request, Response};

/// What the handlers share. `main` makes it, and `with` lends it to each handler.
#[derive(Clone)]
pub struct Greeter {
    pub greeting: String,
}

struct NewGreeting {
    name: String,
}

json_fields!(FromJson for NewGreeting { name: "name" });

struct Greeting {
    message: String,
}

json_fields!(ToJson for Greeting { message: "message" });

/// A body that isn't a JSON object with a `name` is answered with 400 by the `?`. Never `unwrap` what a client sent: a
/// panic ends the whole server.
fn greet(greeter: &Greeter, req: &Request) -> HandlerResult {
    let input: NewGreeting = req.body_as()?;
    Ok(Response::json(&Greeting { message: format!("{}, {}", greeter.greeting, input.name) }))
}

pub fn build(greeter: Greeter) -> App {
    let mut app = App::new();
    app.post("/greetings", with(&greeter, greet));
    app
}
