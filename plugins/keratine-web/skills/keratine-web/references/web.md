# The web tier: `keratine`

Everything here is in the crate `keratine`, whose label is `@keratine//keratine-core:keratine`.

Contents: [Routing](#routing), [Handlers and state](#handlers-and-state), [Request](#request), [A body taken as it comes](#a-body-taken-as-it-comes), [Response](#response), [A body made as it is sent](#a-body-made-as-it-is-sent), [Server-sent events](#server-sent-events), [Errors](#errors), [Filters](#filters), [CORS](#cors), [Cookies and a login](#cookies-and-a-login), [The server](#the-server), [How many workers](#how-many-workers), [Stopping](#stopping), [HTTPS](#https), [Observers](#observers), [Compression](#compression), [Static files](#static-files), [What core leaves out](#what-core-leaves-out).

## Routing

```rust
use keratine::{App, Method, Request, Response};

let mut app = App::new();
app.get("/todos", list);                                   // a function name
app.post("/todos", |req: &Request| create(req));           // or a closure
app.put("/todos/{id}", replace);
app.patch("/todos/{id}", update);
app.delete("/todos/{id}", remove);
app.route(Method::Options, "/todos", |_: &Request| Ok(Response::no_content()));   // any method
app.upload(Method::Put, "/files/{name}", 1 << 30, keep);     // its body as it comes, up to 1 GiB
```

Each of these returns `&mut App`, so calls chain.
`Method` is `Get`, `Head`, `Post`, `Put`, `Patch`, `Delete` or `Options`; a request with another method is answered 501 by the server.

**Patterns.**
A pattern starts with `/`, and each segment is a literal, `{name}`, or a final `*`.
`{name}` fills a whole segment and matches one that is not empty.
`*` matches one segment or more, and the handler reads the rest of the path as `req.path_param("*")`.
No two parameters of a pattern have the same name.
A pattern that breaks these rules panics when it is registered, which is at startup.

**Which route runs.**
The most specific one, compared segment by segment: a literal beats `{name}`, which beats `*`.
So `/todos/new` and `/todos/{id}` can both be registered, in either order.
A second route with the same method and the same shape panics when it is registered, with a message that names both patterns, since it could never run: `/todos/{name}` after `/todos/{id}`, whatever the parameters are called, or one path registered twice.
A trailing slash is a segment: `/todos/` does not match `/todos`.
Segments are percent-decoded before they are compared and before they become parameters.

**Methods.**
HEAD runs the GET route unless the path has a HEAD route of its own, and the server sends the head without the body, as it does when it refuses a HEAD itself.
A path that matches only under other methods answers 405 with an `Allow` header, and OPTIONS on such a path answers 204 with `Allow`.

**Prefixes.**

```rust
app.path("/api", |api| {
    api.get("/", |_: &Request| Ok(Response::text("root")));            // GET /api
    api.path("/v1", |v1| {
        v1.get("/ping", |_: &Request| Ok(Response::text("pong")));     // GET /api/v1/ping
    });
});
```

The closure gets a `&mut Routes`, which has `route`, `get`, `post`, `put`, `patch`, `delete`, `upload`, `path`, `before_body`, `before` and `after`, each under the prefix, and nothing that sets the application, such as `config` or `on_error`.
So a module can take its group as `pub fn routes(api: &mut Routes, todos: TodoRepository)`.
Inside a group, the pattern `"/"` is the prefix itself.
Its `before_body`, `before` and `after` are for the paths under the prefix alone ([Filters](#filters)).

## Handlers and state

A handler is `Fn(&Request) -> Result<Response, HttpError> + Send + Sync + 'static`, and `HandlerResult` names that result.
It owns what it uses, and `with(&state, handler)` makes one from the state and a function that takes it as its first argument:

```rust
use keratine::{with, App, HandlerResult, HttpError, Request, Response};

fn find(todos: &TodoRepository, req: &Request) -> HandlerResult {
    let id = req.path_param_i64("id")?;
    match todos.find(id)? {
        Some(todo) => Ok(Response::json(&todo)),
        None => Err(HttpError::not_found(&format!("no todo {}", id))),
    }
}

pub fn build(todos: TodoRepository) -> App {
    let mut app = App::new();
    app.get("/todos/{id}", with(&todos, find));
    app.get("/todos", with(&todos, |todos: &TodoRepository, _: &Request| Ok(Response::json(&todos.list()?))));
    app
}
```

- `with` clones the state once, as the route is registered, so the state is `Clone + Send + Sync + 'static`, and no request clones it.
- A closure writes the types of all its parameters; without them the build stops with `this needs a type annotation`.
- Two pieces of state are a tuple, `with(&(todos.clone(), log.clone()), add)` for `fn add((todos, log): &(TodoRepository, Logger), req: &Request) -> HandlerResult`, or a struct of the application's own that derives `Clone`.
- With a guard, the handler takes the state, the request and what the guard found: `guarded(guard, with(&todos, rename))` for `fn rename(todos: &TodoRepository, req: &Request, user: User) -> HandlerResult` ([Filters](#filters)).
- A guard and a filter take their state the same way: `with(&users, current_user)`, and `app.before(with(&keys, check))`.
- A closure that owns a clone, `move |req: &Request| ...`, is a handler as well; `with` is only the shorter way to write it.

A `Database` is a pool behind a cheap clone, and a repository that holds one derives `Clone`.
State that handlers change, such as a counter, is an `Arc<Mutex<...>>` or an atomic, as in any threaded program.
Building the app in a function of its dependencies, as above, lets a test build the same routes over a database of its own.

## An async handler

A handler that waits for another service, a timer or another request can be an `async fn`, and it holds no worker while it waits:

```rust
// BUILD.bazel: deps = ["@keratine//keratine-core:keratine", "@keratine//kera-async:kera_async", "@rattle//library/std"]

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use kera_async::{Limit, Reactor, TcpStream};
use keratine::{with_async, App, HandlerResult, HttpError, Request, Response, Shutdown, Status};

#[derive(Clone)]
struct Rates {
    reactor: Reactor,
    service: SocketAddr,
}

impl Rates {
    async fn ask(&self, code: &str) -> io::Result<Vec<u8>> {
        let limit = Some(Limit::new("read_timeout", Duration::from_secs(5)));     // each wait for the service
        let stream = TcpStream::connect(&self.reactor, self.service, limit).await?;
        stream.write_all(format!("{}\n", code).as_bytes(), limit).await?;
        let (mut answer, mut buffer) = (Vec::new(), [0u8; 1024]);
        loop {
            let count = stream.read(&mut buffer, limit).await?;
            if count == 0 {
                return Ok(answer);
            }
            answer.extend_from_slice(&buffer[..count]);
        }
    }
}

async fn rate(rates: &Rates, req: &Request) -> HandlerResult {
    let whole = Limit::new("rate_timeout", Duration::from_secs(2));               // all of it together
    match rates.reactor.timeout(whole, rates.ask(req.path_param("code")?)).await {
        Ok(answer) => Ok(Response::text(String::from_utf8_lossy(&answer?).into_owned())),
        Err(_) => Err(HttpError::new(Status(504), "the rate service took too long")),
    }
}

fn build(rates: Rates) -> App {
    let mut app = App::new();
    app.get_async("/rates/{code}", with_async(&rates, |rates, req| Box::pin(rate(rates, req))));
    app
}

fn main() {
    let shutdown = Shutdown::subscribe().expect("before any thread");             // the reactor starts one
    let rates = Rates { reactor: Reactor::start().expect("a thread"), service: SocketAddr::from(([127, 0, 0, 1], 7000)) };
    let mut app = build(rates);
    app.start(8080).expect("a free port").stop_on(shutdown);
}
```

- `get_async`, `post_async`, `put_async`, `patch_async`, `delete_async` and `route_async(method, path, handler)` are on `App` and on a group, beside the plain ones, and an application mixes both.
- **The closure boxes the future**, `|rates, req| Box::pin(rate(rates, req))`, since the future borrows the request. The bare name, `with_async(&rates, rate)`, doesn't compile. A handler with no state is `app.get_async("/quote", |req: &Request| Box::pin(quote(req)))`.
- `with_async(&state, handler)` is `with` for these, and needs no types on the closure's parameters. The state is cloned once, and the future borrows that clone.
- `guarded_async(&state, guard, handler)` is `guarded` and `with` in one, and both functions get the state first:

  ```rust
  // async fn current_user(app: &State, req: &Request) -> Result<User, HttpError>
  // async fn me(app: &State, req: &Request, user: User) -> HandlerResult
  app.get_async("/me", guarded_async(&state, |app, req| Box::pin(current_user(app, req)), |app, req, user: User| Box::pin(me(app, req, user))));
  ```

  A guard that waits for nothing is `|app, req| Box::pin(std::future::ready(check(app, req)))`. One for many routes is a function: `fn signed_in<'a>(app: &'a State, req: &'a Request) -> Answering<'a, User>`.
- **What it can wait for is `kera_async`'s**: timers, `timeout`, TCP sockets and names, which the keratine-foundation skill describes. The server polls futures and wakes none. Another thread may wake one by its `Waker`.
- **A call to another service** is `keratine_client`'s `get_async`, `send_async`, `send_streaming_async` or `upload_async`, with a sample in [client.md](client.md#in-an-async-handler).
- **A call that blocks holds the worker, as in a plain handler**: `keratine_client`'s `get` and `send`, a `Database` of any driver, `std::thread::sleep`, a file. A handler that only does those stays a plain one, with [`workers`](#how-many-workers) as many as wait at once. PostgreSQL, MySQL and libSQL have an `AsyncDatabase` whose queries hold no worker, and SQLite one that waits for another writer without holding it ([database.md](database.md#in-an-async-handler)).
- **Bytes that come faster than they are read hold no worker**: a large result or body is read with the worker given back once in 256 KiB. What the handler does with the bytes between two reads holds it, as any work does.
- **Any `.await` may be the last.** The future is dropped where it waits when its client leaves, resets the stream, or `stop_timeout` runs out, so what has to happen after a wait belongs in a `Drop`, such as a counter taken down or a file removed, and not on the line after it. Over HTTP/1.1 a client that ends only its sending side counts as gone.
- The future is `Send`, and each poll may be on another worker. A `MutexGuard` or a `Rc` held over an `.await` doesn't compile; let go of the guard first.
- **The server puts no limit on a wait**, neither `head_timeout` nor any other, so set one: `reactor.timeout(limit, future)`.
- How many wait at once is bounded by `max_connections` over HTTP/1.1, one on each, and over HTTP/2 by `max_concurrent_streams` on each connection besides. Each keeps its request in memory, whose body counts against `max_buffered_bytes` until the answer.
- `before` filters run first, and `after` filters, the request log and observers once the future is ready, so the log's time has the wait in it. Filters themselves have no async form.
- Start the `Reactor` after `Shutdown::subscribe()`, which refuses once any thread has started, and hand out clones by constructors.
- `app.handle` and `keratine_test` run it without a server, on the caller's thread, which sleeps while the future waits.

### When to use one

Measured with 1,000 connections and handlers that wait 100 ms, an async handler on 32 workers answers as many requests as a plain one on 1,024, about 9,700 a second, and it goes on where the threads end: with 4,000 connections 38,700 against 10,000.
It costs more where there is little to wait for.

| The handler | Use |
|---|---|
| Computes, or runs queries of a millisecond or so | A plain one. Over PostgreSQL the async one answered 22 to 31% fewer requests, and took 2 to 4 times the processor time for each |
| Waits long, with up to about 1,000 waiting at once | A plain one, with [`workers`](#how-many-workers) to match: the same rate and the same times. It takes some 80 MiB more memory with 1,024 workers |
| Waits long, with more than that at once, or for something that may hang, beside routes that have to stay fast | An async one: its waits hold no worker, so nothing else is late, however many there are |
| Waits long for a database | Whichever, with a pool that is large enough: the pool bounds the queries that run at once, and an `async fn` doesn't change that ([database.md](database.md#plain-or-async)) |

An application mixes both, one route at a time.
Each has its own way to wait, so give an async handler an `AsyncDatabase` and `get_async`, and a plain one a `Database` and `get`.

## Request

The body has been read in full before the handler runs, but on a route of `app.upload` ([A body taken as it comes](#a-body-taken-as-it-comes)), where `body()` is empty.

| Read | Method | When the input is wrong |
|---|---|---|
| The method, the decoded path, the raw query string | `method()`, `path()`, `query_string()` | |
| A header, in any case | `header(name) -> Option<&str>`, `headers()`, `content_type()` | |
| Where a stream of events broke off, for a client that comes back | `last_event_id() -> Option<&str>` ([Server-sent events](#server-sent-events)) | `None`; any text of the client's may come, so parse it |
| The peer's address | `remote_addr() -> Option<&str>` | `None` for a request that a test built |
| Whether it came over TLS, to this server | `is_secure() -> bool`, `scheme() -> &str` (`"https"` or `"http"`) | `false` for a request that a test built, unless `with_secure(true)` |
| Whether `Accept` names JSON | `accepts_json()` | |
| `{name}` of the route | `path_param(name) -> Result<&str, HttpError>` | 500 if the pattern has no such name |
| `{name}` as an integer | `path_param_i64(name) -> Result<i64, HttpError>` | 404 |
| `{name}` as a type | `path_param_as::<T>(name) -> Result<T, HttpError>`, for `T: FromStr` | 404 |
| A query parameter | `query_param(name) -> Option<String>`, `query_params(name) -> Vec<String>` | |
| A form field, of a plain form or a text of a multipart one | `form_param(name)`, `form_params(name)` | `None` |
| A form with files (`multipart/form-data`) | `multipart() -> Result<Vec<Part>, HttpError>` ([Forms with files](#forms-with-files)) | 400 saying why |
| Either, the query string first | `param(name) -> Option<String>` | |
| One that has to be there | `require_param(name) -> Result<String, HttpError>` | 400 naming it |
| One as an integer | `param_i64(name) -> Result<Option<i64>, HttpError>` | `None` if missing, 400 if not a number |
| One as a type | `param_as::<T>(name) -> Result<Option<T>, HttpError>`, for `T: FromStr` whose `Err` is `Display` | `None` if missing, 400 naming it if it doesn't parse |
| One as a type that has to be there | `require_param_as::<T>(name) -> Result<T, HttpError>`, for the same `T` | 400 naming it, if missing or if it doesn't parse |
| A cookie | `cookie(name) -> Option<String>` | |
| The body | `body() -> &[u8]`, `body_text() -> Result<&str, HttpError>` | 400 if not UTF-8 |
| The body as JSON | `body_json() -> Result<Json, HttpError>` | 400 saying why |
| The body as a type | `body_as::<T>() -> Result<T, HttpError>`, for `T: FromJson` | 400 with the `JsonError`'s message, which has the path, as `field '[2].title' is not a string` |

The `_as` methods for parameters read any type with a `FromStr`: the integers, `f64`, `bool`, and an application's own.

```rust
let done: Option<bool> = req.param_as("done")?;           // ?done=maybe: 400 "parameter 'done' is not valid: provided string was not `true` or `false`"
let size = req.param_as::<u32>("size")?.unwrap_or(20);    // ?size=-1 and ?size= answer 400
let sort: Sort = req.require_param_as("sort")?;           // missing: 400 "missing parameter 'sort'"

impl std::str::FromStr for Sort {
    type Err = String;                                    // sent to the client after "parameter 'sort' is not valid: "

    fn from_str(text: &str) -> Result<Sort, String> {
        match text {
            "name" => Ok(Sort::Name),
            "date" => Ok(Sort::Date),
            _ => Err(String::from("it is name or date")),
        }
    }
}
```

`param_as`, `require_param_as` and `param_i64` drop the space around the value, and the path's methods don't.
`bool` is `true` or `false` alone, so a checkbox, which sends `on`, is `req.param("agree").is_some()`.
`f64` takes `nan` and `inf` too, as Rust's does, so check `is_finite()` where that matters.

Validation is ordinary code that returns an `HttpError`, and 422 is `HttpError::new(Status::UNPROCESSABLE_ENTITY, "the title is empty")`.

A request is also a value that a test or a filter's test builds:

```rust
let request = Request::new(Method::Post, "/todos?draft=1")
    .with_header("Authorization", "Bearer abc")
    .with_json(&Json::object().with("title", "write"));      // sets Content-Type
// also: with_body(bytes or text), with_form(&[("q", "a b")]), with_multipart(&Form::new().with_file("doc", "a.txt", "text/plain", "text"))
let response = app.handle(request);
```

`percent_decode`, `percent_encode` and `parse_query` are public for code that handles a URL itself.

### Forms with files

A page sends a file with `<form method="post" enctype="multipart/form-data">` and an `<input type="file" name="photo">`, and the handler gets the parts as slices of the body:

```rust
app.post("/photos", with(&photos, |photos: &PhotoStore, req: &Request| {
    let title = req.require_param("title")?;                    // a text of the form, as in any other
    for part in req.multipart()? {
        // An input that was left empty sends a file with no name and no bytes.
        if part.name() == "photo" && part.filename().is_some_and(|name| !name.is_empty()) {
            let id = photos.keep(&title, part.content())?;      // under a key of the application's own
            return Ok(Response::redirect(&format!("/photos/{}", id)));
        }
    }
    Err(HttpError::bad_request("choose a photo"))
}));
```

- `part.filename()` is `Some` for a file and `None` for a text. It is what the client says, as `../../etc/passwd`, so keep it as data and never use it as a path. `part.content_type()` is the client's word too: serve a kept file with a type of your own choosing, and with `Response::attachment` when it can be HTML or SVG.
- `part.content()` is `&[u8]`, and `part.text()` an `Option<&str>`, `None` if it isn't UTF-8.
- The whole body is in memory, up to `max_body_bytes` (10 MiB by default, 413 beyond), so raise that for larger files. A form whose files may not fit in memory goes to a route of `app.upload` ([A form taken as it comes](#a-form-taken-as-it-comes)).
- Each `form_param`, `param` and `multipart` reads the body again. For files of many megabytes call `multipart` once and take the texts from its parts.
- 1,000 parts and 8,192 bytes of header fields in each are the most. `kera_multipart::parse_within(req.content_type().unwrap_or(""), req.body(), &limits)` takes other limits, with `@keratine//kera-multipart:kera_multipart` in `deps`; the keratine-foundation skill has the rest of that crate.

## A body taken as it comes

For an upload that may not fit in memory, `app.upload(method, path, max_bytes, handler)` runs the handler once the request's head has come, and the handler returns an `Upload` that takes the body:

```rust
use keratine::{HttpError, Method, Request, Response, Upload};

// curl -T big.iso http://127.0.0.1:8080/files/big
app.upload(Method::Put, "/files/{name}", 8 << 30, with(&files, |files: &Files, req: &Request| {
    let id = files.check_name(req.path_param("name")?)?;         // an error here answers before the body is sent
    let state = (files.create(&id)?, Sha256::new());             // what the pieces add to
    let piece = |(file, hash): &mut (Draft, Sha256), piece: &[u8]| {
        hash.update(piece);
        file.write_all(piece)?;                                  // an error answers and drops the state
        Ok(())
    };
    Ok(Upload::fold(state, piece, move |(file, hash)| {          // the body is whole
        file.keep()?;
        Ok(Response::text(to_hex(&hash.finish())).with_status(Status::CREATED))
    }))
}));
```

- `max_bytes` is this route's own limit, a `u64`, in place of `max_body_bytes`: 413 before the handler runs when `Content-Length` says more, and in the middle when a body without one passes it.
- The handler, the `before_body` and `before` filters and `guarded` see the head alone, so a request that they refuse is refused before its body is sent, and a client that waits for `100 Continue` gets it only once the handler has returned a sink. `guarded(guard, handler)` and `with(&state, handler)` work as for any handler.
- A piece is what has come: at most some 64 KiB, never empty, cut anywhere (in the middle of a line or of a UTF-8 character), and borrowed for the call alone.
- A worker is held only while a piece is handled, so uploads don't use up `workers`. The next piece is read when the last has been taken, so a slow handler holds its client back.
- The state is dropped without the end when the client leaves halfway, stops sending for `body_timeout` (408), passes the limit, or a piece fails. Undo there, in the state's `Drop`, what only a whole body should leave, as `Draft` above removes its file unless `keep` was called; the drop runs on a worker, or, once `stop_timeout` has run out, before `stop` returns, which waits up to 250 ms for one that a worker has in hand.
- An end that waits, as one that tells another service what came, is `Upload::fold_async(state, piece, end)`, whose `end` gives a boxed future, `move |(file, hash)| Box::pin(async move { … })`; it owns what it uses, and holds no worker while it waits ([An async handler](#an-async-handler)). `Upload::form_async` is the same for a form. The handler on the head and the pieces have no async form.
- `Upload::answer(response)` answers without the body, as for a file that is there already. The rest of the body is dropped, and an HTTP/1.1 connection closes.
- A handler that needs more than two closures implements `BodySink` and returns `Upload::to(sink)`:

```rust
use keratine::{BodySink, BodyWaker, HandlerResult, HttpError, Response, Taken};

impl BodySink for Relay {
    fn take(&mut self, piece: &[u8], waker: &BodyWaker) -> Result<Taken, HttpError> {
        if !self.looks_right(piece) {
            return Ok(Taken::Answer(Response::text("not an image").with_status(Status(415))));   // before the body ends
        }
        self.queue.push(piece.to_vec());                    // the piece is always taken whole
        if self.queue.is_full() {
            self.queue.wake_when_empty(waker.clone());      // another thread calls waker.wake()
            return Ok(Taken::NotYet);                       // no more pieces and no finish until then, and no worker is held
        }
        Ok(Taken::More)
    }

    fn finish(self: Box<Self>) -> HandlerResult {           // only for a whole body
        Ok(Response::no_content())
    }
}
```

- A wake may come for a `NotYet` that is over, so `take` can be called a little before the sink is ready: keep the piece, or say `NotYet` again.
- In a test, `app.handle(Request::new(Method::Put, "/files/a").with_body(bytes))` gives the sink the body in pieces of 64 KiB.

### A form taken as it comes

A page's `<form method="post" enctype="multipart/form-data">` sends its files inside a form, and `Upload::form` reads that as it comes, so a file in it can be larger than memory:

```rust
use keratine::{FormPiece, HttpError, Method, Request, Response, Upload};
use kera_sha::{to_hex, Sha256};

struct Hashing { title: String, filename: String, hash: Sha256, lines: String }

app.upload(Method::Post, "/hashes", 8 << 30, |req: &Request| {
    let state = Hashing { title: String::new(), filename: String::new(), hash: Sha256::new(), lines: String::new() };
    let found = |state: &mut Hashing, found: FormPiece| {
        match found {
            FormPiece::Text(text) if text.name() == "title" => state.title = text.text().unwrap_or("").to_string(),
            FormPiece::Text(_) => {}
            FormPiece::File(file) => state.filename = file.filename().into_owned(),   // a file begins; the name is data, never a path
            FormPiece::Content(bytes) => state.hash.update(bytes),                    // its next bytes, cut anywhere
            FormPiece::End => {                                                       // it is whole
                let hash = std::mem::replace(&mut state.hash, Sha256::new()).finish();
                state.lines.push_str(&format!("{}  {}\n", to_hex(&hash), state.filename));
            }
        }
        Ok(())                                                                        // an error answers and drops the state
    };
    Upload::form(req, state, found, |state| Ok(Response::text(format!("{}\n{}", state.title, state.lines))))
});
```

- The parts come in the order of the page's inputs, so put a text that a file needs, such as a title or a CSRF token, before the file's input, and refuse there.
- Between `File` and `End`, `Content` is that file's. To pass a file over, ignore its `Content`. An input that was left empty is a `File` whose `filename()` is empty, and its `End`.
- `Text` is a `Part`, with `name()`, `text()` and `content()`, whole, and at most 64 KiB. There are at most 1,000 parts with 8,192 bytes of header fields each, and `max_bytes` of the route bounds the whole body.
- A request that isn't `multipart/form-data` is a 400 before its body comes, and a body that isn't a form a 400 that says why at the first thing wrong, when some of its files may have come already. Only the last closure has the whole form, so undo in the state's `Drop` what a file left before it, as for `Upload::fold`.
- On such a route `req.form_param` and `req.multipart` find nothing, since `body()` is empty.
- Other limits, or `Taken::NotYet`, take a `BodySink` that holds a `keratine::FormReader`: `push(piece)` and `while let Some(found) = form.next()? { .. }` in `take`, and `form.finish()?` in `finish`, with its `MultipartError` made a 400 by `HttpError::bad_request(&error.to_string())`; the keratine-foundation skill has the type.

## Response

The constructors set the content type, and the `with_` methods return the changed response.

```rust
Response::text("ok")                                  // text/plain; charset=utf-8
Response::html(page)                                  // text/html; charset=utf-8
Response::json(&todo)                                 // through ToJson
Response::json_value(&Json::object().with("ok", true))
Response::raw_json(text)                              // JSON that is already text
Response::bytes("image/png", bytes)                   // a Vec<u8>, or a &'static [u8], which isn't copied
Response::no_content()                                // 204
Response::empty(Status::ACCEPTED)
Response::redirect("/login")                          // 302
Response::redirect_with("/todos", Status::SEE_OTHER)  // 303 after a form's POST
```

```rust
Response::json(&todo)
    .with_status(Status::CREATED)
    .with_header("Location", "/todos/7")      // replaces a field of that name
    .add_header("Link", "</a>; rel=next")     // keeps the others of that name
    .with_cookie(&Cookie::new("seen", "1")?)
    .attachment("todo.json")                  // Content-Disposition: attachment
```

`attachment` takes any name, such as `"한글 문서.pdf"`: one outside ASCII is written in `filename*` as RFC 6266 says, after a `filename` with `_` in place of each character that ASCII lacks, and quotes, backslashes and control characters are dropped.

Also `with_content_type`, `with_body(bytes)`, which takes what `Response::bytes` does, `without_header(name)` and `expire_cookie(name)`, which returns a `Result` ("Cookies and a login" below).
Both take a `keratine::Body`, which is made by `From`, so `collect()` and `into()` in their argument need a type: `.collect::<Vec<u8>>()`.
A filter or a test reads a response with `status()`, `header(name)`, `headers()`, `body() -> Option<&[u8]>` and `body_text() -> String`.
`body()` is `None` for a body made as it is sent (below); a filter that reads bodies passes such a response on as it came.
`body_text()` is for tests and logs: it replaces what isn't UTF-8, so a filter that changes a body starts from `body()`.

`Status` is a `u16` in a struct with constants: `Status::OK`, `CREATED`, `ACCEPTED`, `NO_CONTENT`, `MOVED_PERMANENTLY`, `FOUND`, `SEE_OTHER`, `NOT_MODIFIED`, `TEMPORARY_REDIRECT`, `PERMANENT_REDIRECT`, `BAD_REQUEST`, `UNAUTHORIZED`, `FORBIDDEN`, `NOT_FOUND`, `METHOD_NOT_ALLOWED`, `NOT_ACCEPTABLE`, `REQUEST_TIMEOUT`, `CONFLICT`, `GONE`, `LENGTH_REQUIRED`, `PAYLOAD_TOO_LARGE`, `UNSUPPORTED_MEDIA_TYPE`, `UNPROCESSABLE_ENTITY`, `TOO_MANY_REQUESTS`, `REQUEST_HEADER_FIELDS_TOO_LARGE`, `INTERNAL_SERVER_ERROR`, `NOT_IMPLEMENTED`, `BAD_GATEWAY`, `SERVICE_UNAVAILABLE`, `HTTP_VERSION_NOT_SUPPORTED`.
Another code is `Status(418)`.
It has `code()`, `reason()`, `is_success()`, `is_client_error()` and `is_server_error()`.

What the server does with a response:

- It writes `Content-Length` (or chunks, for a body made as it is sent), `Date` and `Connection` itself, and drops those and `Transfer-Encoding` if a handler set them.
- It leaves out a header whose name is not a token or whose line holds a CR, an LF or a NUL. No value taken from input can add a header to a response; the build proves it.
  Each response that loses one logs a line at `WARN` to `keratine.app` with the method, the path and the header's name, never its value: `keratine: GET /go was answered without Location: a header's name has to be a token, and its value can't have a CR, an LF or a NUL`.
  The server's own four get no line. `TestClient` and `App::handle` have no server, so there the header is still in the response, and nothing is logged.
- A status that forbids a body (1xx, 204, 304) is sent without one.

## A body made as it is sent

For an export too large for memory, or whose first rows should show before the last are read, `Response::stream` takes a closure that gives the next piece, and `None` at the end:

```rust
app.get("/export", with(&todos, |todos: &TodoRepository, _: &Request| {
    let (todos, mut last) = (todos.clone(), 0);
    let response = Response::stream("text/csv; charset=utf-8", move || {
        let page = todos.after(last, 500)?;             // WHERE id > ? ORDER BY id LIMIT ?
        let Some(end) = page.last() else { return Ok(None) };
        last = end.id;
        Ok(Some(page.iter().map(csv_line).collect::<String>().into_bytes()))
    });
    Ok(response.attachment("todos.csv"))
}));
```

A worker calls it when the client has taken most of what came before, so a body of any length holds a piece or two in memory and needs no thread; while it runs, it holds that worker.
Give some KiB at a time: each piece goes as it is, never joined with the next.

What other threads push goes through `body_channel(max_bytes)`, which makes a `BodySender` and the source that gives what was sent:

```rust
use keratine::{body_channel, BodySender, Response, SendError};

let (sender, receiver) = body_channel(64 * 1024);
std::thread::spawn(move || {
    let result = database.query_each("SELECT id, title FROM todo", params![], |row| {
        sender.send(csv_line(row)?).map_err(|gone| DbError::usage(&gone.to_string()))
    });
    match result {
        Ok(_) => sender.finish(),
        Err(error) => sender.fail(error.into()),        // the client sees a body cut short; the log has the error
    }
});
Ok(Response::from_source("text/csv; charset=utf-8", receiver))
```

| `BodySender` | |
|---|---|
| `send(bytes)` | Waits for room while the queue is full: for a thread of the body's own. Never in the handler before it returns the response, where nothing takes from the queue yet and the worker would wait for ever |
| `try_send(bytes)` | `Err(SendError::Full)` at once instead, with nothing queued: for a thread that tells many clients, which then skips the message or drops the sender, and for a handler |
| `finish()` | Ends the body in good order. A sender (and its clones) dropped without it cuts the body short, so an early return never makes a part look whole |
| `fail(error)` | Ends it short, and logs the error |
| `is_closed()` | Whether the client has gone or the body ended; `send` and `try_send` say `SendError::Closed` then, so the thread stops |

Events for a page go through `event_stream`, over such a channel ([Server-sent events](#server-sent-events)).
Another stream with no end of its own is `Response::from_source("text/plain", receiver.endless())`: a server that stops ends it at once and in good order, and dropping its last sender ends it so too.
One that waits for its sender holds no worker, over HTTP/1.1 or HTTP/2, so there can be many more listeners than `workers`; each takes a connection of `max_connections`, or a stream of its HTTP/2 connection's `max_concurrent_streams`.
`example-stream` in Keratine's repository has both, to watch with `curl -N`.

A source of the program's own implements `BodySource`: `next(&mut self, waker: &BodyWaker) -> Result<Piece, HttpError>` gives `Piece::Bytes(vec)`, `Piece::End`, or `Piece::NotYet` after keeping `waker.clone()`, whose `wake()` has the server ask again.
One that says something when nothing has happened for a while gives that time as `longest_quiet() -> Option<Duration>`, after which the server asks again by itself.

- The status and the headers go first, so check the input and run what may fail in the handler. An error after that cuts the body: over HTTP/1.1 the connection closes with no last chunk, over HTTP/2 the stream is reset, and `keratine.app` logs it at `ERROR` with the bytes that went.
- There is no `Content-Length`, and no way to give one. The body goes in chunks over HTTP/1.1, and until the connection closes to an HTTP/1.0 client.
- A `HEAD` drops the source without asking it.
- When the client leaves, the source is dropped, and with it what it holds. A client that vanished without closing is noticed about a minute later by the defaults, also while the body is quiet (see [The server](#the-server)). A stream that may be quiet for long still sends something now and then if a proxy is in front, which closes a quiet connection, as `event_stream` does by itself.
- `body()` is `None` for such a response, so `keratine_gzip::filter` sends it as it is. A filter that changes one takes the source and wraps it: `let source = response.take_source();`, then `response.with_body(Body::from_source(wrapped))`.
- An observer's `elapsed` and the request log's time are to the head, and the log's line ends with `streamed`. Queries that the source runs come after the request's span.
- Clones of the response share the one source, and only the first that is sent has it.

## Server-sent events

A page that shows something as it happens, such as progress or a notification, listens with the browser's `EventSource`.
`event_stream()` makes the response of such a stream, and the sender that any thread sends into it with:

```rust
use std::sync::{Arc, Mutex};
use keratine::{event_stream, with, App, Event, EventSender, HandlerResult, HttpError, Request};

/// The notes, oldest first, and who listens for more.
#[derive(Clone, Default)]
struct Notes {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    texts: Vec<String>,                                     // or a table, whose key is the event's id
    listeners: Vec<EventSender>,
}

fn event(id: usize, text: &str) -> Result<Event, HttpError> {
    Event::new(text).with_name("note")?.with_id(id)         // data, event and id; with_retry(Duration) too
}

impl Notes {
    /// The handler of `GET /notes/events`: first what the client missed, then what comes.
    fn listen(&self, req: &Request) -> HandlerResult {
        let (sender, response) = event_stream();
        // One lock for both, so that no note falls between them.
        let mut inner = self.inner.lock().unwrap();
        let seen = req.last_event_id().and_then(|id| id.parse::<usize>().ok()).unwrap_or(inner.texts.len());
        for (index, text) in inner.texts.iter().enumerate().skip(seen) {
            if sender.send(&event(index + 1, text)?).is_err() {
                break;                                      // too much at once: the browser comes back for the rest
            }
        }
        inner.listeners.push(sender);
        Ok(response)
    }

    /// From any handler or thread.
    fn add(&self, text: &str) -> Result<(), HttpError> {
        let mut inner = self.inner.lock().unwrap();
        inner.texts.push(String::from(text));
        let event = event(inner.texts.len(), text)?;
        inner.listeners.retain(|listener| listener.send(&event).is_ok());     // forgets those that have gone
        Ok(())
    }
}

app.get("/notes/events", with(&notes, |notes: &Notes, req: &Request| notes.listen(req)));
```

```js
const events = new EventSource("/notes/events");
events.addEventListener("note", event => show(event.data));   // onmessage for an event with no name
```

| | |
|---|---|
| `Event::new(data)` | Any text, such as `value.to_json().to_string()`. A line break in it, CR, LF or both, arrives as an LF |
| `.with_name(name)?`, `.with_id(id)?` | A `Result`: a control character, such as a line break, is refused, so no input adds a field, and so is an id with a space at an end. `with_id` takes a number too |
| `.with_retry(duration)` | How long the browser waits before it comes back, a few seconds by itself |
| `sender.send(&event)` | Never waits, so it is fine in the handler and under a lock. After an `Err`, drop the sender |
| `sender.is_closed()` | Whether the client has gone or the stream has ended |

- **A listener that falls behind is ended, and comes back.** Once 64 KiB wait for a client, `send` gives `SendError::Full` and ends its stream after what waits, rather than leave a gap that nobody sees. The browser comes back with the last id that it got, so an application whose events have ids and that sends what came after them loses nothing, and one without ids loses what came meanwhile.
- `Last-Event-ID` comes only from a client that got an event with an id. It is the client's text: parse it, and take what doesn't parse for a first visit.
- A listener holds no worker, over HTTP/1.1 or HTTP/2, so there can be many more than `workers`. Each takes a connection of `max_connections`, or over HTTP/2 one of its connection's `max_concurrent_streams` (100).
- **A browser opens at most six HTTP/1.1 connections to a host, over all of its tabs,** so with six tabs that listen, the seventh page doesn't load. Serve such pages over HTTP/2, which a browser speaks only over TLS (see [HTTPS](#https)) or to a proxy that has it.
- After 15 seconds with nothing to send, the server sends a comment, which the page never sees: it keeps a proxy from closing a quiet stream, and shows when a client has vanished without closing: its stream ends about a minute after the first thing sent to it since, an event or a comment, by the defaults. The program needs no thread for it.
- A proxy that buffers holds events back. nginx does by default: `proxy_buffering off;` for the route, or `response.with_header("X-Accel-Buffering", "no")`. `keratine_gzip::filter` passes a stream on as it is.
- A stop on SIGTERM ends each stream at once and in good order, and the browser comes back by itself to the server that follows; a drain (`drain_after_signal`) ends none. To tell a browser to stay away, answer its next request with 204.
- Dropping every clone of the sender ends the stream, and a browser then comes back, so a stream that has said its last sends an event that has the page call `events.close()`.
- `EventSource` sends cookies and no header of the page's, so a listener is known by its cookie. From another origin it needs [CORS](#cors), and `{withCredentials: true}` for the cookies.
- A test reads a stream with `TestClient::get` and `next_piece()`, which gives what was sent since the last as one piece.
- `example-stream` in Keratine's repository has a page and its events.

## Errors

`HttpError` is a status and a message, with the header fields and the code that the failure needs, and a handler returns one to answer with an error.

```rust
HttpError::bad_request("done is true or false")       // 400
HttpError::unauthorized("log in first")               // 401
HttpError::forbidden("not yours")                     // 403
HttpError::not_found(&format!("no todo {}", id))      // 404
HttpError::conflict("that name is taken")             // 409
HttpError::new(Status::UNPROCESSABLE_ENTITY, "the title is empty")
HttpError::internal(cause)                            // 500, from anything that is Display

HttpError::unauthorized("log in first").with_header("WWW-Authenticate", "Bearer")
HttpError::new(Status::TOO_MANY_REQUESTS, "slow down").with_header("Retry-After", "30")
HttpError::conflict("that name is taken").with_code("name_taken")
```

- **Any `std::error::Error` converts with `?`,** as a 500. That covers `DbError`, `JsonError`, `keratine_client::ClientError` and `std::io::Error`.
  `HttpError` itself is not a `std::error::Error`, which is what lets that conversion exist.
- **What is not such an error needs `map_err`:** a `String` or a `&str`.
  `.map_err(HttpError::internal)?` makes a 500 of anything that prints.
- **An error whose type has a parameter needs it too,** such as `SendError<Job>` or a `Box<io::Error>`, and so does one that borrows.
  The conversion keeps the type's name, and Rattle can't prove that for a type with parameters: the build says `no proof can be generated yet for `Any``.
  A `Mutex`'s `lock()` is `.lock().unwrap()`, which can't fail, since a panic ends the process before it poisons a lock.
- **A 4xx's message is shown to the client.** Say what was wrong with the request, and nothing about the server.
- **A 5xx's message is logged and hidden.** It goes to the logger `keratine.app` at `ERROR`, with the method and the path, and the client sees the reason phrase.
- **A 401 has to have `WWW-Authenticate`** (RFC 9110, 15.5.2), and only the application knows its scheme, so the handler sets it.
  `with_header` replaces a field of the same name, as `Response`'s does, and its fields go on the default page and on `on_error`'s, unless the page has one of that name itself.
- **`with_code` is a name for the failure that a client can test,** where the message is for people.
  The default page puts it in its JSON, as `{"status":409,"error":"that name is taken","code":"name_taken"}`, a 5xx's too, and `code()` gives it to an `on_error` page.
- **An error that `?` converted keeps its type's name,** such as `keratine_db::error::DbError`, which goes to the log record's `exception.type` and to the request's span.
  `cause_type()` gives it, and is `None` for an error that a constructor made, `internal` too; don't show it to the client.
- **An error that the client caused is the handler's to name.** A unique violation on insert is a 409, not a 500:

  ```rust
  match users.add(&name) {
      Ok(user) => Ok(Response::json(&user).with_status(Status::CREATED)),
      Err(error) if error.is_unique_violation() => Err(HttpError::conflict("that name is taken")),
      Err(error) => Err(error.into()),
  }
  ```

The default page for an `HttpError`, and for the router's own 404 and 405, is `{"status":404,"error":"no route for /x"}` when the request's `Accept` contains `application/json`, and the message as plain text otherwise.
`on_error` replaces it for every error:

```rust
app.on_error(|req: &Request, error: &HttpError| {
    let status = error.status();
    let shown = if status.is_server_error() { status.reason() } else { error.message() };
    if req.path().starts_with("/api/") {
        Response::json_value(&Json::object().with("status", status.code() as i64).with("error", shown)).with_status(status)
    } else {
        Response::html(templates::error(status.code(), shown)).with_status(status)
    }
});
```

The page function gets the whole message, so hiding a 5xx's is its job, as above.
A 5xx is logged whether or not `on_error` is set.

## Filters

```rust
// A filter that needs nothing of the body, as a login check does: a client that waits to send it hears of a refusal first.
// Ok(None) goes on, and an error answers as a handler's does. `token` is a String read at startup, from a file or the
// environment, and `equal_in_constant_time` is @keratine//kera-aead:kera_aead's: `==` would tell a client, by its time,
// how much of a guess was right.
app.before_body(move |req: &Request| match req.header("Authorization").and_then(|field| field.strip_prefix("Bearer ")) {
    Some(given) if equal_in_constant_time(given.as_bytes(), token.as_bytes()) => Ok(None),
    _ => Err(HttpError::unauthorized("log in first").with_header("WWW-Authenticate", "Bearer")),
});

// `before` is for a filter that reads the body, as a check of a sender's signature over it does.
// `hmac_sha256` and `to_hex` are @keratine//kera-sha:kera_sha's.
app.path("/hooks", |hooks| {
    hooks.before(move |req: &Request| {
        let expected = to_hex(&hmac_sha256(&key, req.body()));
        match req.header("X-Signature") {
            Some(given) if equal_in_constant_time(given.as_bytes(), expected.as_bytes()) => Ok(None),
            _ => Err(HttpError::unauthorized("bad signature").with_header("WWW-Authenticate", "Signature")),
        }
    });
    hooks.post("/payments", payment);
});

// In a group, for its prefix and every path under it. Ok(Some(response)) answers in place of the handler.
// This only sends a browser with no cookie to log in; whose session it is, `guarded` below checks.
app.path("/admin", |admin| {
    admin.before_body(|req: &Request| match req.cookie("session") {
        Some(_) => Ok(None),
        None => Ok(Some(Response::redirect("/login"))),
    });
    admin.get("/", dashboard);
    admin.get("/users", users);
});

// After the handler, an error page or a before filter's answer. It returns the response to send.
app.after(|_: &Request, response: Response| {
    response.with_header("X-Content-Type-Options", "nosniff").with_header("Referrer-Policy", "same-origin")
});
```

- **`before_body` is for a filter that needs the head alone, as a login check does, and `before` for one that may read the body**, as a check of a signature over it.
  `example-stream` in Keratine's repository has a login filter of a bearer token, behind `--token-file`, with the `curl` runs that show the 401 with no 100.
  Each is registered on `app` or in a group, for the same paths, and returns the same.
- Every `before_body` filter runs before any `before` filter, an inner group's before the application's own too. Each kind runs from the outside in.
  So a `before_body` filter can't count on a `before` having let the request through; move the outer check to `before_body` as well.
- A `before_body` filter runs once for each request, whatever its route: also for one of `app.upload`, for an async handler, for a path with no route, and for a request with no body.
  `req.body()` is always empty in it, and so are `form_param` and the form's part of `param`, even where the body has come, so that its first test shows that it needs the body.
- What it gains is for a client that sends `Expect: 100-continue` and waits, as `curl` does by itself over HTTP/1.1 with a large file: it gets the filter's 401 with nothing of its body sent, and is told to send it once every `before_body` filter has let the request through.
  Any other client's body is on its way already; it is read whole first, up to `max_body_bytes`, and then the filters run, so an HTTP/1.1 connection is kept after a refusal.
  An `app.upload` route runs its filters and its handler on the head whether or not the client waits.
- For a client that waits, the 413 for its `Content-Length` and the 503 for want of room come before the filter, and nothing of the request has begun then.
  Once the filter has let it through, a body that then turns out too long, too late (408), malformed or without room is answered through `on_error` and the `after` filters, and an observer hears of it as `finished` with that error, as on an `app.upload` route. `elapsed` and the request log's time have the wait for the body in them.
- What a `before_body` filter leaves in a thread-local doesn't reach the handler if the client waited, since that may run on another worker.
- `before` filters run from the outside in: those of `app`, then an outer group's, then an inner one's, wherever each was registered.
  `after` filters run from the inside out, so those of `app` see the response last.
  Filters of one prefix run in the order they were registered, `before` and `after` alike.
- A `before` filter returns `Result<Option<Response>, HttpError>`, which `BeforeResult` names.
  Its error goes where a handler's goes: to `on_error`, or the default page, then through the `after` filters, and to an observer as `Outcome::error`; a `DbError` passed on with `?` is a 500 whose message is in the log alone.
  So a filter passes on a function that checks the session with `?`, and builds a `Response` only for what is no error, such as a redirect to a login page.
- A filter of either kind runs before the router looks, so it guards a path with no route too, and it cannot read path parameters.
- A `before` filter runs once the body has come, and finds the whole of it in `req.body()`, but for two kinds of request, whose body it finds empty: one for an `app.upload` route, and one with `Expect: 100-continue` whose path has no route, or none for its method. That client waits to hear whether to send its body, and gets the filter's answer, the 404 or the 405 (or an `OPTIONS`' 204) in place of the `100`. An `after` filter, `on_error` and an observer find it empty there too. So give a path whose answer needs the body a route, and don't answer it from a `before` filter. With a route, or without the field, or over HTTP/1.1 with some of the body sent along with the head, the body is there as ever.
- If a filter of either kind answers, the ones after it don't run, and every `after` that is for the path does.
- A group's filter goes by the path and not by where a route was registered: `/admin`, `/admin/`, `/admin/users`, a path under `/admin` with no route, and a route that `app.get("/admin/x", ...)` added are all its, and `/administrators` is not.
  A path is decoded first, so `/%61dmin/users` is under `/admin`, and so is `/admin%2Fusers`, which a wildcard route beside the group would give its handler as `admin/users`.
- A group may hold filters alone, to guard paths whose routes are elsewhere: `app.path("/files/private", |files| { files.before(guard); })`.
- A prefix may have parameters, as `app.path("/teams/{id}", ...)`, though a `before` filter can't read them.
- A filter gets `&Request` and cannot change it, so it has no way to hand a handler what it worked out; a guarded handler does that, as below.
- A header that every response carries goes in `after`. Responses that the server sends before a request is whole (a 400 for a head it cannot parse, 408, 413, 431, 501) pass no filter.

**A handler that needs what the check found.**
`guarded(guard, handler)` makes a handler from two functions: the guard is `Fn(&Request) -> Result<T, HttpError>`, and the handler `Fn(&Request, T) -> HandlerResult`.

```rust
use keratine::{guarded, with, App, HttpError, Request, Response};

// The guard takes the store it asks from `with`, as a handler takes its state.
fn current_user(users: &Users, req: &Request) -> Result<User, HttpError> {
    let token = req.cookie("session").ok_or_else(|| HttpError::unauthorized("log in first"))?;
    users.by_session(&token)?.ok_or_else(|| HttpError::unauthorized("log in again"))
}

app.get("/me", guarded(with(&users, current_user), |_: &Request, user: User| Ok(Response::json(&user))));
// A handler with state of its own: fn rename(items: &Items, req: &Request, user: User) -> HandlerResult
app.post("/items/{id}", guarded(with(&users, current_user), with(&items, rename)));
```

- The session is looked up once for each request, and the handler can't be registered without a guard that gives its `User`.
- The guard's error answers as the handler's own does, through `on_error`, and the handler does not run.
- The guard is part of its route: it runs once the body has come (but on an `app.upload` route), can read path parameters, an observer sees the route's pattern with its error, and it guards no other path. A path with no route is a 404 without it.
  To refuse every path under a prefix, or before a waiting client sends its body, use a group's `before_body`; with both on one route, the session is looked up twice, so give a group whose routes are all guarded no such filter.
- `T` is owned: it can't borrow from the request.
- Two guards for one route are one function that calls both and returns a tuple, where the second can use what the first found, and the handler takes the tuple apart:

  ```rust
  fn admin_and_item(users: &Users, req: &Request) -> Result<(User, i64), HttpError> {
      let user = current_user(users, req)?;
      if !user.is_admin {
          return Err(HttpError::forbidden("for administrators"));
      }
      Ok((user, req.path_param_i64("id")?))
  }
  app.delete("/items/{id}", guarded(with(&users, admin_and_item), |_: &Request, (user, item): (User, i64)| remove(&user, item)));
  ```

## CORS

A page on another origin calls the application through `keratine-cors`, which adds a `before` and an `after` in one call:

```rust
// BUILD.bazel: deps += "@keratine//keratine-cors:keratine_cors"
use keratine::Method;
use keratine_cors::Cors;

Cors::origins(&["https://app.example.com", "http://localhost:5173"])   // or a &Vec<String> from the configuration
    .methods(&[Method::Put, Method::Delete])        // besides GET, HEAD and POST, which need no leave
    .headers(&["Content-Type", "Authorization"])    // Content-Type is needed for a JSON body
    .expose(&["X-Total"])                           // response headers that the page's code reads
    .credentials()                                  // the page's fetch says credentials: "include"
    .max_age(600)                                   // seconds that a browser keeps a preflight's answer
    .add_to(&mut app);

app.path("/open", |open| {
    Cors::any().add_to(open);                       // a group: any origin, without credentials
});
```

- Only the origins are required. Methods, headers and exposed headers that aren't listed are refused by the browser, whose console names the one that is missing.
- An origin is written as a browser sends it: scheme, host and a port that isn't the scheme's own, in lowercase, with no slash at the end and no `*` in it.
  `https://app.example.com/`, `https://app.example.com:443`, `https://*.example.com` and `null` panic at startup, and so do `any()` with `credentials()`, and `*` among the headers with `credentials()`.
- A preflight (an `OPTIONS` with `Origin` and `Access-Control-Request-Method`) gets a 204 under every path that the call covers, a path with no route included, and also where a login check of the application or of a group runs first.
  Call `add_to` before the other `before` filters to spare them the preflights. A `before_body` filter sees each preflight all the same, and what it answers is replaced by the 204.
  Any other `OPTIONS` still gets its `Allow`.
- Every response has the headers, a 401, a 404 and a 500 included, but for those that the server sends before a request is whole, such as a 413, which pass no filter and look like a network failure to the page.
- With a list, every response says `Vary: Origin`; with `any()`, `Access-Control-Allow-Origin` is `*` for every request and nothing varies.
- An origin that isn't listed gets the response without the headers, and its handler has run: CORS is no access control, and a check of who may do what stays the application's.
- An inner group's `Cors` decides in place of an outer one, and a handler that sets `Access-Control-Allow-Origin` or `Vary: Origin` itself decides in place of both.
- A `Cookie` is `SameSite=Lax` unless it says otherwise, so a browser sends it with a `fetch` from another origin of the same site, such as `app.example.com` to `api.example.com`, and with one from another site only if it has `SameSite::None`.

## Cookies and a login

```rust
use keratine::{with, Cookie, Request, Response, Status};

app.post("/login", with(&sessions, |sessions: &Sessions, req: &Request| {
    let name = req.require_param("user")?;
    let token = sessions.start(&name)?;                    // the application's own store
    Ok(Response::redirect_with("/", Status::SEE_OTHER).with_cookie(&Cookie::new("session", &token)?.secure(true).max_age(86400)))
}));
app.post("/logout", |_: &Request| Response::redirect_with("/", Status::SEE_OTHER).expire_cookie("session"));
```

A `Cookie` starts as `Path=/; HttpOnly; SameSite=Lax`, and `path`, `domain`, `max_age`, `http_only`, `secure` and `same_site(Option<SameSite>)` change it.
`SameSite::None` adds `Secure` by itself, since a browser drops the cookie otherwise.
A name that starts with `__Host-` or `__Secure-`, in any case, adds `Secure` by itself too, in `expire_cookie` as well, for the same reason; `secure(false)` doesn't take it off, so such a cookie works over HTTPS alone.
With `__Host-`, `path` fails for anything but `/`, and `domain` always, since a browser ignores the cookie with either.
No other name gets `Secure` unasked, and `__Http-`, which browsers hold to rules too, is one of those: set and expire such a cookie with `with_cookie` and `secure(true)`.
Core has no session store and no CSRF token: a session is a random token in a cookie and a row or a map on the server, which the application writes.
A cookie's text is checked, so a value from input cannot add an attribute such as `; Domain=example.com`: `Cookie::new`, `path`, `domain` and `expire_cookie` return a `Result`, whose error is a 500 that names the cookie in the log and not its value.
A name is a token, and a value is ASCII with no control character, space, `"`, `,`, `;` or `\`, or such text in double quotes, as RFC 6265 has it; base64url and hex pass as they are, and anything else is encoded first, as with `percent_encode`, and decoded after `req.cookie`, which gives the value as it came, quotes included.
A path or a domain has no control character and no `;`.

`expire_cookie(name)` drops the cookie with `Path=/` and no domain alone, since a browser tells cookies apart by name, domain and path.
It sends `Secure` for the two prefixes alone, since a browser ignores a `Secure` cookie over cleartext HTTP; a cookie of another name that was set with `Secure` is dropped without it over HTTPS.
For another, expire it with the path and the domain that it was set with:

```rust
Ok(response.with_cookie(&Cookie::new("seen", "")?.path("/admin")?.max_age(0)))
```

## The server

```rust
use std::time::Duration;
use keratine::ServerConfig;

app.config(ServerConfig { workers: 8, max_body_bytes: 1 << 20, ..ServerConfig::default() });
let server = app.start(8080)?;            // every interface; start_at("127.0.0.1:8080") for one; it logs the address
server.join();                            // waits for it; server.stop() ends it instead, stop_after(drain) after a drain, and stop_on on a signal
```

| Field | Default | What it bounds |
|---|---|---|
| `workers` | 4 a processor, 8 to 256 (32 on 8 cores; 8 under `docker run --cpus 1`, since a container's CPU quota counts as its processors, rounded up) | Requests being read, handled and answered at once. A connection that waits for bytes holds no worker. Workers past the processors cover handlers that wait, such as on a database, and cost the others little: see [How many workers](#how-many-workers) |
| `max_head_bytes` | 16 KiB | The request line and header fields together; 431 beyond |
| `max_body_bytes` | 10 MiB | The body; 413 beyond. A route of `app.upload` has its own limit instead |
| `head_timeout` | 10 s | The whole head; 408 when it runs out. A client that has sent bytes which no worker has read by then isn't late, but waits for a worker: see below |
| `body_timeout` | 60 s | The whole body; 408. On a route of `app.upload`, each wait for more of it, and not the whole. Also how much longer a client waits for a worker once its time is up |
| `write_timeout` | 30 s | How long a response waits with its client taking none of it, before the connection is cut; it starts again each time the client takes some, so a slow download goes on. Over HTTP/2 it holds for each stream, which is reset with `CANCEL`; streams that wait for the connection's window alone share it in turns, and any of them that sends starts it again for all. A response that waits holds no worker, but stays in memory until its client has read it, within `max_unsent_bytes`. A body made as it is sent is held to the same while a piece of it waits, and to nothing while it has none. A client that vanishes without closing follows it too: see below |
| `idle_timeout` | 10 s | A kept-alive connection waiting for its next request: one that hasn't begun it `head_timeout` after that is closed, without a response. A request that begins, however late, has `head_timeout` for its head from its first byte |
| `http2` | `false` | Also serve HTTP/2 with prior knowledge on a cleartext port (a client that opens with the preface), as a proxy or a gRPC client without TLS speaks. A TLS port offers HTTP/2 by ALPN whatever this says |
| `max_concurrent_streams` | 100 | Streams open at once on one HTTP/2 connection, counting those being handled. Of these, one connection's handlers take at most `workers_per_connection` workers at once, and connections with requests waiting take turns for the workers, one request a turn |
| `workers_per_connection` | `None`: all but a quarter of `workers`, the quarter rounded up (24 of 32, 3 of 4, 1 of 2) | Requests of one HTTP/2 connection handled at once, so that one connection's streams leave workers to read the others. `Some(n)` is held to 1 to `workers`: `Some(usize::MAX)` gives one connection every worker, as behind a single proxy connection with long handlers, and a lower one a tighter share |
| `stop_timeout` | 5 s | How long `stop`, `stop_after` and `stop_on` let the requests in hand finish before they cut what is left |
| `drain_after_signal` | 0 | How long `stop_on` goes on accepting and serving after the signal, telling each client to go elsewhere, before it stops; for Kubernetes, see [Stopping](#stopping) |
| `max_connections` | `ulimit -n` less a quarter, at most 1,024 less | Connections open at once over every listener. At the limit the server stops accepting, and new connections wait in the kernel's backlog until one closes, one that was refused or sent away with GOAWAY included, which may stay open for a second or more to drop what its client still sends; the descriptors left over are the program's, for files and database connections. `usize::MAX` for none but the descriptors. It follows the soft limit, which the server can't raise to the hard one, so when the soft one is lower (1,024 under systemd's default) the server logs at startup a warning that names the `ulimit -n` or `LimitNOFILE=` that raises it |
| `max_buffered_bytes` | A quarter of the memory (the control group's limit, `memory.max` or v1's `memory.limit_in_bytes`, or the machine's), 1 GiB if unknown; at least `max_body_bytes` | Request bodies held at once over every connection, HTTP/1.1 and HTTP/2: each counts from its head, at its `Content-Length` or as it comes, until its response is written. One that doesn't fit gets 503 with `Retry-After: 1`, before it is sent if the client waits for `100 Continue`. A body that an `app.upload` route takes as it comes counts for 64 KiB at most, and over HTTP/2 for up to 4 MiB while its client is far away and its sink keeps up, as long as no more than half of the limit is held. It doesn't count what the process keeps for reuse once bodies are gone, such as buffers for uploads over HTTP/2, an eighth of the limit and 64 MiB at most. Raise it with `max_body_bytes` for large bodies from many clients |
| `max_queued_requests` | 4,096 | HTTP/2 requests that have come whole and wait for a worker, over every connection; 503 with `Retry-After: 1` past it. An HTTP/1.1 request waits in its socket, unread, which costs nothing, so `workers` bounds HTTP/1.1 alone |
| `max_unsent_bytes` | A quarter of the memory, as `max_buffered_bytes`; 1 GiB if unknown | Responses held at once for clients that read slowly, over every connection, HTTP/1.1 and HTTP/2, besides the largest of them, so that a single one of any size always goes. Past it, the one that would wait longest at the rate its client has taken it is cut: its connection over HTTP/1.1, its stream over HTTP/2, with `CANCEL`. A response that goes as it is written doesn't count. A `&'static [u8]` body, as a static file's, counts only for what is copied of it to be sent: up to 64 KiB, and over HTTP/2 the frames that wait for the socket. Raise it for large downloads to many slow clients; `usize::MAX` for no limit |

- A timeout of `Duration::MAX` is no timeout: what it bounds may then take for ever, and hold its connection as long.
- A client that vanishes without closing, as one whose machine lost power or network, is found out by what was sent to it: Linux ends the connection once that has gone unacknowledged for twice `write_timeout` and a second, 61 s by default, over every protocol; its timer may run some 20 s late. A client that is alive but reads nothing for that long is ended the same way, even when all that waits for it is in the socket's buffer. With a `write_timeout` of more than about 7 minutes, `Duration::MAX` included, Linux's own time holds, 13 to 15 minutes.
- A connection to which nothing is sent, as while a streamed body is quiet, is covered too: Linux probes it (`SO_KEEPALIVE`) after 30 quiet seconds, and ends it once its client hasn't been heard of for those 61 s, or some 10 s more; a shorter `write_timeout` shortens both, and with one of more than about 7 minutes it takes about 70 s. A client that is alive answers by its kernel, even if its program is suspended, and keeps a quiet body for as long as it likes; one whose machine sleeps, or is off the network for longer than that, loses it. Behind a proxy it is the proxy that answers.
- Port 0 picks a free port, which `server.port()` tells and the log shows; a test that needs a real socket uses it.
- `stop` stops the server within `stop_timeout`; see [Stopping](#stopping).
- With `http2` on, a connection that opens with HTTP/2's preface (`curl --http2-prior-knowledge`) is served over HTTP/2, and others over HTTP/1.1 as before. Handlers, filters and observers see the same `Request`: `:authority` arrives as `Host`, split `cookie` fields as one. A malformed HTTP/2 head is reset with `PROTOCOL_ERROR`; what HTTP/1.1 answers with 400, 408, 413 or 501 is answered alike, and a client that waits with `Expect: 100-continue` gets the interim `100` over both, or, if its head is refused (400, 413, 501, 503) or a `before_body` filter refuses it, or no route takes it (404, 405, or a `before` filter's answer), that answer alone, before it sends its body; an HTTP/1.1 connection closes after it.
- HTTPS comes from `keratine-tls` (`@keratine//keratine-tls:keratine_tls`), a crate beside core, with a P-256 certificate and its chain in PEM; see [HTTPS](#https).
- A plain handler blocks its worker, so `workers` is also the most of them running at once, and one that waits on a slow service holds one for that long ([How many workers](#how-many-workers)). An [async handler](#an-async-handler) holds one only while it runs, and not while it waits.
- When every worker is held, what a client sends waits unread, and its response comes late, once a worker is free. If its time (`head_timeout`, `body_timeout`, or `idle_timeout` and `head_timeout` on a kept-alive connection) runs out meanwhile, it waits up to `body_timeout` more, 70 s in all for a new connection by default, and then gets 503 with `Retry-After: 1`, over HTTP/1.1 and HTTP/2, with no handler run; observers hear of that one as `Refused`. Only a client whose TLS handshake no worker got to is closed without a response. A client that sent nothing, or stopped halfway, is closed or answered 408 on time as ever. The log has a `WARN` with their counts to `keratine.server`, a line a second at most, as `keratine: no worker read what clients had sent before their time ran out: …`: raise `workers`, or bound what the handlers wait for. For a 503 sooner, lower `body_timeout`.
- A 503 for `max_buffered_bytes`, `max_queued_requests` or a wait for a worker is refused before any filter or handler runs, and observers hear of it as `Refused`, as of a 413, unless a `before_body` filter let the request through before its body came; over HTTP/1.1 the connection closes after it.
- Over HTTP/1.1, a client that sends its whole body before it reads still sees a refusal (400, 408, 413, 431, 503): the server answers, ends its side, and drops what still comes until the client closes, sends nothing for a second, or `body_timeout` is up. Such a connection counts against `max_connections`, holds no worker and no `max_buffered_bytes`, and `stop` doesn't wait for it. Nor does an HTTP/2 connection that broke the protocol hold any, but for the bodies that handlers have in hand.
- An address that can't be opened comes back from `start`, `start_at` and `serve` as an `io::Error` that names it, as `cannot listen on 0.0.0.0:8080: Address already in use (os error 98)`. Its `kind()` is the cause's, such as `AddrInUse` or `PermissionDenied`, and its `raw_os_error()` is `None`.
- The parser refuses what two HTTP implementations could read two ways: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, two `Host` fields (over HTTP/2 too), HTTP/1.1 without one, and an absolute-form target (`GET http://a/x`) whose authority has no host or has user information. Those get a 400 before any filter runs.
- `req.header("Host")` is the host that was asked for: with an absolute-form target it is the target's authority, over HTTP/1.1 and 1.0, and the `Host` that came is ignored, as RFC 9112 (3.2.2) has it. `None` only from an HTTP/1.0 request that names no host.
- `start` and `serve` log what the server chose at `INFO` to `keratine.server`, as `keratine: 32 workers in 8 shards` (`keratine: 8 workers in 1 shard` under `docker run --cpus 1`), so the workers that the defaults gave show in every program's log, and then the bytes of request bodies that it holds at most, as `keratine: request bodies held to 67108864 bytes (64 MiB) at once` under `docker run --memory 256m`, the same of the responses that wait for slow clients, and last a line for each listener with the address it is bound to, as `keratine: listening on http://0.0.0.0:8080`, or `https://` over TLS, so a program needn't print it. Responses that were cut for `max_unsent_bytes` show as a `WARN` with their count, a line a second at most; an HTTP/2 connection that was closed with all of its responses counts as one.
- `app.log_requests()` logs each request's method, decoded path, status and time at `INFO` to `keratine.requests`, with the path's control characters percent-encoded so that a request is one line, and `app.logger(logger)` says where Keratine's own messages go; see [observability-and-pages.md](observability-and-pages.md).

## How many workers

The default, four for each processor, is for handlers that compute or wait for a database for some milliseconds.
A plain handler that waits holds its worker, so 32 workers whose handlers each wait 100 ms answer 320 requests a second, whatever the processors could do.

**The rule:** the requests a second at the peak, times the seconds that each waits, and the default for the rest.
200 requests a second that call a service of 500 ms are 100 waiting at once, so 132 workers on 8 processors:

```rust
app.config(ServerConfig { workers: 132, ..ServerConfig::default() });
```

- **What more cost:** about 72 KiB of memory for each worker that has served, so 256 take about 20 MiB and 1,024 about 75, and more if the handlers use more stack. On 8 processors a fast route took about a tenth more processor time a request with 256 workers than with 32, and a quarter more with 1,024.
- **With too few,** requests queue, each connection waits its turn, and those that wait past their time and `body_timeout` more get a 503 ("When every worker is held" above). 1,000 connections on 32 workers whose handlers wait 100 ms get an answer every 3.2 s or so.
- **`workers_per_connection` follows `workers`**, so one HTTP/2 connection, such as a proxy's, may have three quarters of them.
- **A database's pool doesn't follow it.** Handlers that wait for one of its connections gain nothing past `PoolConfig::max_connections`, so raise both.
- For more than about 1,000 requests that wait at once, or where the wait has no bound that is known, use an [async handler](#an-async-handler).

## Stopping

```rust
use keratine::Shutdown;

let shutdown = Shutdown::subscribe()?;    // first in main, before anything starts a thread
// ... the logger, tracing, the database, the app
let server = app.start(8080)?;
let stopped = server.stop_on(shutdown);   // waits for SIGTERM or SIGINT, then stops
// stopped.took, stopped.cut, stopped.signal; flush the traces and metrics (otel.flush), then every appender (root.flush), then return
```

- `Shutdown::subscribe()` takes SIGTERM and SIGINT, and fails once any thread has started (`Otel::start`, a database pool, a `thread::spawn`), since every thread has to block them and a thread blocks only what its parent blocked when it started. A signal that comes before `stop_on` waits for it, so one sent during startup stops the server as soon as it has started.
- `stop_on(shutdown)` waits for one, logs `keratine: SIGTERM came; stopping within 5000 ms` to `keratine.server`, and stops as `stop()` does. A second signal while it stops ends the process at once with status 128 + the signal's number (143 for SIGTERM), skipping the flush.
- With `drain_after_signal`, `stop_on` first drains for that long, and logs `keratine: SIGTERM came; draining for 15000 ms, then stopping within 5000 ms`. While it drains, the port stays open and every connection is served, new ones included, but each HTTP/1.1 response says `Connection: close`, and each HTTP/2 connection gets a GOAWAY that names stream 2^31 - 1 (at once, or after its first answer if it opened during the drain), so clients go elsewhere without a failed request. Then it stops as above, with `stop_timeout` counted from the drain's end, and `stopped.took` from the signal. A second signal while it drains ends the drain and stops at once; a third ends the process.
- Stopping closes the ports at once, so a new connection is refused, and closes the connections that wait for a request or are halfway through a head. A request whose head has come, its body still arriving included, is served, with `Connection: close`. An HTTP/2 connection sends GOAWAY naming the last stream it answers, and answers its streams, a response that waits for the client's flow-control windows included; a request that no worker began is refused with `REFUSED_STREAM`, which the client may send again.
- What is still open when `stop_timeout` (5 s) runs out is cut, both ways, with no close_notify over TLS, so its client sees a response end short or not at all; `stopped.cut` counts those. A body made as it is sent goes on until then, but one that says it is endless is ended in good order as the stop begins. A plain handler still running then is left to the process's end, which follows when `main` returns; an async one that waits is dropped, and `stop` waits up to 250 ms for one that a worker is dropping.
- An idle server stops within milliseconds. The 5 s leave room, under Cloud Run's 10 s, for the traces and logs that `main` flushes after: stop the server, then `otel.flush(Duration::from_secs(1))` for the spans and metrics, which no logger holds, then the logs with `root.flush(Duration::from_secs(1))`, which writes what `kera_log::Async` still holds and sends what the `Otel` appender still holds, then return. A program that leaves out `otel.flush` loses the last spans, but no log record.
- A program that stops for a reason of its own, such as a deploy hook, drains with `server.stop_after(Duration::from_secs(15))`: the same drain and stop as `stop_on`'s after its signal, with `stop_timeout` counted from the drain's end, and no signal watched, so it runs its whole length. It takes the server, so there is no second call, and with a drain of 0 it is `stop()`. `stop_on` and `stop_after` each wait on one thing, so a program that stops on a signal and also from a handler builds the second itself, as a channel that `main` reads, and can't wait on both at once.
- A readiness route reads whether the server drains with `app.draining()`, taken before the app starts and held by the route as a repository is, never looked up: `is_on()` is false until the drain begins, or the stop for `stop()` and `stop_on` with no drain, and true from then on. Answer 503 while it is on, so that Kubernetes takes the pod out of its Service's endpoints sooner, while the drain still serves what comes:

```rust
use keratine::{Request, Response, Status};

let draining = app.draining();                    // before app.start; every clone reads the same server
app.get("/ready", move |_: &Request| {
    if draining.is_on() {
        return Ok(Response::text("draining").with_status(Status::SERVICE_UNAVAILABLE));
    }
    Ok(Response::text("ready"))
});
app.get("/health", |_: &Request| Ok(Response::text("ok")));   // liveness stays 200 while it drains
```

- The drain, `stop_timeout` and the flushes come one after another, and all of them have to end within the platform's grace period. Leave `drain_after_signal` at 0 on Cloud Run, which sends nothing after SIGTERM and gives 10 s in all. Under Kubernetes, whose default grace period is 30 s, `ServerConfig { drain_after_signal: Duration::from_secs(15), ..ServerConfig::default() }` ends within 23 s with the 5 s `stop_timeout` and the flushes above; raise `terminationGracePeriodSeconds` with a longer drain.

## HTTPS

```rust
use keratine::{Listen, ServerConfig};
use keratine_tls::Tls;

let tls = Tls::from_pem_files("fullchain.pem", "privkey.pem")?;   // TlsSetupError for a wrong file, chain or key
let server = app.serve(vec![Listen::plain("0.0.0.0:8080"), Listen::tls("0.0.0.0:8443", tls)])?;
server.join();
```

- `serve` takes one or more listeners, each cleartext or TLS, served by the same workers; `start(port)` is `serve` with one cleartext listener. Every TLS listener starts before any port opens, so a failure leaves nothing listening. `server.addresses()` gives each bound address in order, and `server.port()` the first's.
- The certificate is P-256 (ECDSA), leaf first, then its chain; the key is PKCS #8 or SEC 1 (`openssl ecparam -genkey`). RSA certificates and TLS 1.2 are not served. `Tls::from_pem(chain, key)` takes bytes, and `Tls::new(config)` a `kera_tls::ServerConfig` built otherwise.
- ALPN offers `h2` then `http/1.1`, so a browser and `curl` get HTTP/2 with no setting; `Tls::http2(false)` offers `http/1.1` alone. `ServerConfig::http2` is about cleartext only and stays off by default: there the first bytes choose for any client, while over TLS the client asks.
- The handshake counts against `head_timeout`: a client that stalls in it is closed then, and holds no worker meanwhile. Each handshake costs the server about 2 ms of one core; a flood is bounded by `workers` and is a firewall's or a proxy's to limit by address.
- A client whose bytes TLS refuses (cleartext on the TLS port, nothing in common, a record that doesn't open) gets the alert, even one that is still sending: the server ends its side and drops what comes until the client closes, sends nothing for a second, or its time is up (`head_timeout`, or `body_timeout` in a body; over HTTP/2 a second after the alert). No handler runs for it and no observer hears of it; it counts against `max_connections`, and `stop` doesn't wait for it.
- `req.is_secure()` and `req.scheme()` tell a handler that its request came over TLS, for a redirect or a `Secure` cookie. Behind a proxy that ends TLS, read its `X-Forwarded-Proto` instead, if the proxy is trusted.
- Redirecting cleartext to HTTPS is a `before` filter on the cleartext app's requests: `if req.is_secure() { Ok(None) } else { Ok(Some(Response::redirect(..))) }`.
- Left to a proxy in front: reloading a certificate without a restart, several certificates by host name, ACME, client certificates, TLS 1.2 and RSA certificates.

## Observers

`RequestObserver` sees each request start and finish without changing it, as a tracer or a metrics counter does.
`keratine_otel::Otel` is one, and most applications need no other.

```rust
use keratine::{Outcome, Request, RequestObserver};

struct Slow;

impl RequestObserver for Slow {
    fn finished(&self, request: &Request, outcome: &Outcome<'_>) {
        if outcome.elapsed.as_millis() > 500 {
            // Not eprintln!, which panics when standard error can't be written, as on a full disk, and a panic ends the server.
            let _ = writeln!(std::io::stderr(), "slow: {} {} took {} ms", request.method(), outcome.route.unwrap_or("(no route)"), outcome.elapsed.as_millis());
        }
    }
}

app.observe(Slow);
```

`Outcome` has `response`, `route` (the pattern that ran, such as `/api/todos/{id}`, or `None`), `error` and `elapsed`, which for a body made as it is sent is the time to its head.
`started(&self, &Request)` and `refused(&self, &Refused)` have empty defaults; `refused` is called for a request that the server answered before it was whole.
`Refused` has `status`, `method` and `target` (`None` if the head couldn't be read), `peer`, `is_secure`, with `scheme()` over it as `Request` has, and `elapsed`.
`started` and `finished` come on the thread that runs the request, with nothing else on it in between, but on a route of `app.upload`, whose pieces go to whichever worker is free, on one of an async handler, whose future any worker polls, and between a `before_body` filter and the rest for a client that waited to send its body.
There the server calls `set_aside(&self) -> Option<Box<dyn Any + Send>>` as it lets go of the request on a thread, and `take_up(&self, kept)` with what it gave on the next, so an observer that keeps something in a thread-local moves it with them; both do nothing by default.
An upload whose client left halfway, an async handler whose client left while it waited, and a request whose client left once a `before_body` filter had let it through, before its body was whole, have no `finished`.
An observer must not panic.

## Compression

Behind nginx or Caddy the proxy compresses.
Where nothing in front does, as on Cloud Run, whose front end passes on what the container answers, `keratine-gzip` sends responses as gzip:

```rust
// BUILD.bazel: deps += "@keratine//keratine-gzip:keratine_gzip"
let mut app = routes::build(repository);
app.after(keratine_gzip::filter);                 // last, after the filters that set headers or change a body
```

- A response goes out as gzip when the request's `Accept-Encoding` takes gzip (not `gzip;q=0`; `x-gzip` and `*` count), it has no `Content-Encoding`, its status is not 1xx, 204, 206 or 304, its body has at least `keratine_gzip::MIN_SIZE` (512) bytes, its `Content-Type` is `text/*`, JSON, JavaScript, XML, XHTML, a web manifest or SVG, and the gzip is smaller.
- Every response gets `Vary: Accept-Encoding`, added beside any other `Vary` (such as `Cookie`) unless one already names it.
- A response with `Content-Encoding` is sent as it is, so a handler that compressed ahead sets `Content-Encoding: gzip` itself, checking `keratine_gzip::accepts_gzip(req)` and `keratine_gzip::compressible(content_type)` first. Static files need no such handler: `embedded_files(..., gzip = True)` makes their copies at build time (see [Static files](#static-files)).
- A HEAD is compressed as its GET, so its `Content-Length` is the compressed one. A strong `ETag` goes out weak (`W/"x"`) on a compressed response; a handler that answers `If-None-Match` compares weakly.
- There are no settings and no level. A page of 4 KB takes about 0.25 ms of CPU time, and one of 156 KB about 2.3 ms.
- A body made as it is sent (`Response::stream`) is never compressed, and gets the `Vary` alone.
- Responses that the server writes before a request is whole (400, 408, 413, 431, 501) pass no filter, so they are never compressed.

## Static files

Rattle has no `include_bytes!`, and a file read with `std::fs` at run time isn't there under `bazel run`, whose working directory is the runfiles tree.
So the build writes the files into a crate, and `keratine-static` serves them from memory:

```starlark
load("@keratine//kera-embed:embed.bzl", "embedded_files")

# Each file of static/ is found by its path without "static/", as "style.css" or "img/logo.png".
# gzip = True keeps a gzip copy of each file that shrinks, made at build time, for clients that take gzip.
embedded_files(name = "app_static", srcs = glob(["static/**"]), strip_prefix = "static/", gzip = True)

rattle_binary(
    name = "app",
    deps = [":app_static", "@keratine//keratine-static:keratine_static", ...],
)
```

```rust
use keratine::{with, Request};
use keratine_static::StaticFiles;

let files = StaticFiles::new(app_static::files())       // app_static is the crate's name
    .with_type("glb", "model/gltf-binary");             // adds to, or overrides, the table by extension
app.get("/static/*", with(&files, StaticFiles::serve));
app.get("/favicon.ico", with(&files, |files: &StaticFiles, req: &Request| files.serve_path(req, "favicon.ico")));
```

- `serve` takes the path from `req.path_param("*")`, so its route ends in `*`; `serve_path` takes one that the code gives. Both return a `HandlerResult`.
- A file is looked up in a table that the build wrote, so a path with `..`, an empty segment, a leading `/`, or any other that the build didn't write answers 404. Nothing is read from the disk.
- `Content-Type` comes from the extension, case aside: CSS, JavaScript, HTML, text and CSV with `charset=utf-8`, JSON, `.webmanifest` as `application/manifest+json`, XML, SVG, PNG, JPEG, GIF, WebP, AVIF, ICO, fonts, WebAssembly, PDF, MP3, MP4 and WebM, as `TYPES` in `keratine-static/src/lib.rs` lists them. Any other is `application/octet-stream` (`keratine_static::UNKNOWN_TYPE`).
- `ETag` is the file's SHA-256 in quotes, which the build computed. `If-None-Match` with that tag, its weak form `W/"..."`, or `*` gets a 304 with no body; a malformed one gets the file.
- A GET's `Range` with one byte range (`bytes=0-499`, `bytes=9500-`, `bytes=-500`) gets a 206 with `Content-Range`, of the gzip copy's bytes when the copy is sent; a range past the end gets a 416 with `Content-Range: bytes */LENGTH`; several ranges, or a `Range` that doesn't parse, get the whole file in a 200, as `keratine_static::byte_range` reads it. `If-Range` holds only for the strong `ETag` of what is sent, and `If-None-Match` is read before it. 200s and 206s say `Accept-Ranges: bytes`; a HEAD's `Range` is ignored.
- There is no `Last-Modified`, no `Cache-Control` and no directory index. A route that wants `Cache-Control` maps the result: `files.serve(req).map(|r| r.with_header("Cache-Control", "public, max-age=31536000, immutable"))`, which suits only names that change with their content.
- With `gzip = True`, a request whose `Accept-Encoding` takes gzip (as `keratine_gzip::accepts_gzip` reads it) gets the build's copy, with `Content-Encoding: gzip` and the copy's own strong `ETag` (`keratine_static::gzip_etag`), and every response for a file with a copy, 304s too, says `Vary: Accept-Encoding`; nothing is compressed at run time. A file whose gzip isn't shorter, such as a PNG, has no copy.
- `app.after(keratine_gzip::filter)` passes the copy on as it is. Without `gzip = True`, the filter compresses a text file of 512 bytes or more on each request, with its `ETag` weakened, and a 304 still follows, since the comparison is weak.
- A path in `embedded_files` has only letters, digits and `- . _ ~ /`, and the build stops on any other. The files and their gzip copies have at most 524,288 bytes together, and the build stops on more and names the largest: raise it with `max_bytes = 1048576` on `embedded_files`, which takes a proof with up to 5.2 GB of memory for each MiB, or serve large images and videos from the proxy, a CDN or an object store. `proved = False`, on `embedded_files` and on every crate above it, lifts the limit. Changing a file means rebuilding: no directory is read at run time, even in development.
- `app_static::files()` returns a `kera_embed::Files`, which the keratine-foundation skill describes, for a program that wants the bytes without serving them.

## What core leaves out

None of these has a method in `keratine`, so do not write one from memory of another framework.

| Wanted | What to do |
|---|---|
| TLS on the server, HTTP/2 for browsers | `keratine-tls` (see [HTTPS](#https)), or a proxy in front (nginx, Caddy, a load balancer) for what it leaves out; `http2: true` lets such a proxy speak HTTP/2 to the server in cleartext |
| Compression | A proxy in front, or `app.after(keratine_gzip::filter)` where none compresses (see [Compression](#compression)) |
| Static files | The proxy, or `keratine-static` over files that the build writes into the program (see [Static files](#static-files)) |
| Sessions, CSRF tokens | Application code over `Cookie` and a store |
| Uploads that go past the server | A signed URL of an object store; `app.upload` takes one of any size through the server ([A body taken as it comes](#a-body-taken-as-it-comes)) |
| WebSocket, a request's body as it comes | Not offered. A page that only listens takes [server-sent events](#server-sent-events) and sends with ordinary requests |
| CORS | `keratine-cors` (see [CORS](#cors)) |
| Request attributes set by a filter | `guarded`, whose guard hands the handler what it found (see [Filters](#filters)) |
| `async` handlers | `app.get_async` and its like ([An async handler](#an-async-handler)); the HTTP client has futures too ([client.md](client.md#in-an-async-handler)), and so has a database on PostgreSQL, MySQL or libSQL, and SQLite for its waits for a lock ([database.md](database.md#in-an-async-handler)). An `async` filter, or an `async` handler on the head of `app.upload`: not offered |
| Dates and time zones | `kera_time` (`@keratine//kera-time:kera_time`), a `kera-*` crate that the keratine-foundation skill covers: `Instant::parse_rfc3339` and `to_rfc3339`, dates and weekdays, and zones as fixed offsets such as `+09:00`, with no zone database, so `Asia/Seoul` is refused. `example-todo` keeps times as milliseconds since the Unix epoch, an `i64` that every database stores alike |
