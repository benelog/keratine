//! The routes, and the JSON that they take.

use keratine::{json_fields, with, App, HandlerResult, Request, Response, Status};

use crate::notes::Notes;

struct NewNote {
    text: String,
}

json_fields!(FromJson for NewNote { text: "text" });

/// A body that isn't a JSON object with a `text` is answered with 400 by the `?`. Never `unwrap` what a client sent: a
/// panic ends the whole server.
fn add(notes: &Notes, req: &Request) -> HandlerResult {
    let input: NewNote = req.body_as()?;
    Ok(Response::json(&notes.add(&input.text)?).with_status(Status::CREATED))
}

fn list(notes: &Notes, _: &Request) -> HandlerResult {
    Ok(Response::json(&notes.list()?))
}

/// Every route, over the notes, which `with` lends to each handler.
pub fn build(notes: Notes) -> App {
    let mut app = App::new();
    app.get("/notes", with(&notes, list));
    app.post("/notes", with(&notes, add));
    app
}
