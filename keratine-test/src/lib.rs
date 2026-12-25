//! Calls a Keratine `App` the way a client would, without opening a socket.
//!
//! ```ignore
//! let mut client = TestClient::new(&app);
//! let created = client.post_json("/api/todos", &Json::object().with("title", "write tests"));
//! created.assert_status(201);
//! assert_eq!(created.json().str_field("title").unwrap(), "write tests");
//! ```
//!
//! An async handler runs on the test's own thread, which sleeps while its future waits.
//!
//! The assertions panic with the response's body in the message, which is what a test wants.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use keratine::{App, BodySource, BodyWaker, Form, Json, Method, Piece, Request, Response, Status};

/// How long a body made as it is sent may have nothing to give before the test fails.
const QUIET_SECONDS: u64 = 5;

/// A client for one app, which keeps the cookies that its responses set.
pub struct TestClient<'a> {
    app: &'a App,
    cookies: Vec<(String, String)>,
    headers: Vec<(String, String)>,
}

impl<'a> TestClient<'a> {
    pub fn new(app: &'a App) -> TestClient<'a> {
        TestClient { app, cookies: Vec::new(), headers: Vec::new() }
    }

    /// A header that every later request carries, such as `Authorization`.
    pub fn with_header(mut self, name: &str, value: &str) -> TestClient<'a> {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Sends a request, with this client's headers and cookies, and keeps the cookies of the response.
    pub fn send(&mut self, request: Request) -> TestResponse {
        let mut request = request;
        for (name, value) in &self.headers {
            request = request.with_header(name, value);
        }
        if !self.cookies.is_empty() {
            let mut header = String::new();
            for (i, (name, value)) in self.cookies.iter().enumerate() {
                if i > 0 {
                    header.push_str("; ");
                }
                header.push_str(name);
                header.push('=');
                header.push_str(value);
            }
            request = request.with_header("Cookie", &header);
        }
        let response = self.app.handle(request);
        for set in response.headers().get_all("Set-Cookie") {
            self.keep_cookie(set);
        }
        TestResponse::new(response)
    }

    fn keep_cookie(&mut self, set_cookie: &str) {
        let pair = match set_cookie.split(';').next() {
            Some(pair) => pair.trim(),
            None => return,
        };
        let at = match pair.find('=') {
            Some(at) => at,
            None => return,
        };
        let (name, value) = (pair[..at].to_string(), pair[at + 1..].to_string());
        self.cookies.retain(|(kept, _)| *kept != name);
        if !is_expired(set_cookie) {
            self.cookies.push((name, value));
        }
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        for (kept, value) in &self.cookies {
            if kept == name {
                return Some(value);
            }
        }
        None
    }

    pub fn get(&mut self, target: &str) -> TestResponse {
        self.send(Request::new(Method::Get, target))
    }

    pub fn delete(&mut self, target: &str) -> TestResponse {
        self.send(Request::new(Method::Delete, target))
    }

    pub fn post_json(&mut self, target: &str, body: &Json) -> TestResponse {
        self.send(Request::new(Method::Post, target).with_json(body))
    }

    pub fn put_json(&mut self, target: &str, body: &Json) -> TestResponse {
        self.send(Request::new(Method::Put, target).with_json(body))
    }

    pub fn patch_json(&mut self, target: &str, body: &Json) -> TestResponse {
        self.send(Request::new(Method::Patch, target).with_json(body))
    }

    pub fn post_form(&mut self, target: &str, fields: &[(&str, &str)]) -> TestResponse {
        self.send(Request::new(Method::Post, target).with_form(fields))
    }

    /// Posts a form with files, as `multipart/form-data`.
    pub fn post_multipart(&mut self, target: &str, form: &Form) -> TestResponse {
        self.send(Request::new(Method::Post, target).with_multipart(form))
    }
}

/// Whether a `Set-Cookie` field's `Max-Age` tells the client to drop the cookie, read as RFC 6265 (5.2.2) has a browser
/// read it: the last one counts, one that isn't a number is ignored, and zero or less drops.
fn is_expired(set_cookie: &str) -> bool {
    let mut expired = false;
    for attribute in set_cookie.split(';').skip(1) {
        let (name, value) = match attribute.split_once('=') {
            Some((name, value)) => (name.trim(), value.trim()),
            None => continue,
        };
        if !name.eq_ignore_ascii_case("max-age") {
            continue;
        }
        let (is_negative, digits) = match value.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, value),
        };
        // The digits are not parsed, since any number of them may come.
        if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            expired = is_negative || digits.bytes().all(|byte| byte == b'0');
        }
    }
    expired
}

/// A response, with assertions that show the body when they fail.
///
/// A body that is made as it is sent is made as the test reads it, on the test's thread: whole by `text` and what is built
/// on it, or a piece at a time by `next_piece`, for one that has no end.
pub struct TestResponse {
    response: Response,
    streamed: Option<RefCell<Streamed>>,
}

/// A body that is made as it is sent.
struct Streamed {
    /// `None` once it has ended.
    source: Option<Box<dyn BodySource>>,
    waker: BodyWaker,
    woken: Receiver<()>,
    /// What it has given.
    read: Vec<u8>,
}

impl Streamed {
    fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            match self.source.as_mut()?.next(&self.waker) {
                Ok(Piece::Bytes(bytes)) if bytes.is_empty() => {}
                Ok(Piece::Bytes(bytes)) => {
                    self.read.extend_from_slice(&bytes);
                    return Some(bytes);
                }
                Ok(Piece::NotYet) => {
                    if self.woken.recv_timeout(Duration::from_secs(QUIET_SECONDS)).is_err() {
                        panic!("the body gave nothing for {} seconds, after: {}", QUIET_SECONDS, String::from_utf8_lossy(&self.read));
                    }
                }
                Ok(Piece::End) => self.source = None,
                Err(error) => panic!("the body failed ({}), after: {}", error.message(), String::from_utf8_lossy(&self.read)),
            }
        }
    }
}

impl TestResponse {
    fn new(response: Response) -> TestResponse {
        // Out of a clone, so that `response` still says that its body isn't in memory.
        let streamed = response.clone().take_source().map(|source| {
            let (wake, woken) = channel();
            let waker = BodyWaker::new(move || {
                let _ = wake.send(());
            });
            RefCell::new(Streamed { source: Some(source), waker, woken, read: Vec::new() })
        });
        TestResponse { response, streamed }
    }

    /// The next piece of a body that is made as it is sent, or `None` at its end. It waits for one, and panics if the body
    /// fails, or gives nothing for 5 seconds. A body in memory has no pieces.
    pub fn next_piece(&self) -> Option<Vec<u8>> {
        self.streamed.as_ref()?.borrow_mut().next()
    }

    pub fn response(&self) -> &Response {
        &self.response
    }

    pub fn status(&self) -> u16 {
        self.response.status().code()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.response.header(name)
    }

    /// The whole body; one that is made as it is sent is read to its end, as `next_piece` reads it.
    pub fn text(&self) -> String {
        let Some(streamed) = &self.streamed else { return self.response.body_text() };
        let mut streamed = streamed.borrow_mut();
        while streamed.next().is_some() {}
        String::from_utf8_lossy(&streamed.read).into_owned()
    }

    /// The body as JSON; panics if it isn't.
    pub fn json(&self) -> Json {
        match Json::parse(&self.text()) {
            Ok(value) => value,
            Err(error) => panic!("the body is not JSON ({}): {}", error, self.text()),
        }
    }

    pub fn assert_status(&self, expected: u16) -> &TestResponse {
        if self.status() != expected {
            panic!("expected status {}, got {}: {}", expected, Status(self.status()), self.text());
        }
        self
    }

    pub fn assert_header(&self, name: &str, expected: &str) -> &TestResponse {
        match self.header(name) {
            Some(value) if value == expected => self,
            other => panic!("expected header {}: {}, got {:?}", name, expected, other),
        }
    }

    pub fn assert_contains(&self, text: &str) -> &TestResponse {
        if !self.text().contains(text) {
            panic!("expected the body to contain {:?}: {}", text, self.text());
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keratine::{body_channel, Cookie, HttpError};

    fn app() -> App {
        let mut app = App::new();
        app.post("/login", |req: &Request| {
            let user = req.require_param("user")?;
            Ok(Response::redirect("/me").with_cookie(&Cookie::new("user", &user)?))
        });
        app.get("/me", |req: &Request| match req.cookie("user") {
            Some(user) => Ok(Response::text(format!("hello {}", user))),
            None => Err(HttpError::unauthorized("log in first")),
        });
        app.post("/logout", |_: &Request| Response::no_content().expire_cookie("user"));
        app
    }

    #[test]
    fn keeps_cookies_between_requests() {
        let app = app();
        let mut client = TestClient::new(&app);
        client.get("/me").assert_status(401);
        client.post_form("/login", &[("user", "kera")]).assert_status(302).assert_header("Location", "/me");
        assert_eq!(client.cookie("user"), Some("kera"));
        client.get("/me").assert_status(200).assert_contains("hello kera");
        client.post_form("/logout", &[]).assert_status(204);
        client.get("/me").assert_status(401);
    }

    #[test]
    fn an_async_handler_runs_without_a_server() {
        async fn slow(reactor: &kera_async::Reactor, req: &Request) -> keratine::HandlerResult {
            reactor.sleep(Duration::from_millis(20)).await;
            Ok(Response::text(format!("slowly, {}", req.require_param("name")?)))
        }
        let reactor = kera_async::Reactor::start().unwrap();
        let mut app = App::new();
        app.get_async("/slow", keratine::with_async(&reactor, |reactor, req| Box::pin(slow(reactor, req))));
        let mut client = TestClient::new(&app);
        client.get("/slow?name=kera").assert_status(200).assert_contains("slowly, kera");
        client.get("/slow").assert_status(400);
        assert_eq!(reactor.waits().timers, 0);
    }

    #[test]
    fn drops_a_cookie_by_its_max_age_alone() {
        let mut app = App::new();
        app.post("/set", |req: &Request| Ok(Response::no_content().add_header("Set-Cookie", &req.require_param("cookie")?)));
        for (set, kept) in [
            ("a=max-age=0", Some("max-age=0")),
            ("a=max-age=0; Path=/; Max-Age=60", Some("max-age=0")),
            ("a=1; Path=/max-age=0", Some("1")),
            ("a=1; X-Max-Age=0", Some("1")),
            ("a=1; Max-Age=05", Some("1")),
            ("a=1; Max-Age=99999999999999999999999", Some("1")),
            ("a=1; Max-Age=0; Max-Age=60", Some("1")),
            // RFC 6265, 5.2.2: a value that isn't a number is ignored.
            ("a=1; Max-Age=0x", Some("1")),
            ("a=1; Max-Age=+0", Some("1")),
            ("a=1; Max-Age=-", Some("1")),
            ("a=1; Max-Age=", Some("1")),
            ("a=1; Max-Age", Some("1")),
            ("a=1; Max-Age=0", None),
            ("a=1;max-age = 00 ", None),
            ("a=1; Max-Age=-1", None),
            ("a=1; Max-Age=60; Max-Age=0", None),
        ] {
            let mut client = TestClient::new(&app);
            client.post_form("/set", &[("cookie", "a=old")]).assert_status(204);
            client.post_form("/set", &[("cookie", set)]).assert_status(204);
            assert_eq!(client.cookie("a"), kept, "{:?}", set);
        }
    }

    #[test]
    fn posts_a_form_with_a_file() {
        let mut app = App::new();
        app.post("/photos", |req: &Request| {
            let title = req.require_param("title")?;
            for part in req.multipart()? {
                if part.name() == "photo" && part.is_file() {
                    return Ok(Response::text(format!("{}: {} bytes", title, part.content().len())));
                }
            }
            Err(HttpError::bad_request("no photo"))
        });
        let mut client = TestClient::new(&app);
        let form = Form::new().with_text("title", "a cat");
        client.post_multipart("/photos", &form).assert_status(400).assert_contains("no photo");
        let form = form.with_file("photo", "cat.png", "image/png", vec![1, 2, 3]);
        client.post_multipart("/photos", &form).assert_status(200).assert_contains("a cat: 3 bytes");
    }

    #[test]
    fn reads_a_body_that_is_made_as_it_is_sent() {
        let mut app = App::new();
        app.get("/export", |_: &Request| {
            let mut left = 3;
            Ok(Response::stream("text/csv", move || {
                left -= 1;
                Ok(if left >= 0 { Some(format!("{}\n", left).into_bytes()) } else { None })
            }))
        });
        app.get("/events", |_: &Request| {
            let (sender, receiver) = body_channel(64);
            std::thread::spawn(move || {
                for text in ["one", "two"] {
                    std::thread::sleep(Duration::from_millis(20));
                    let _ = sender.send(text);
                }
                // Never ends, as long as someone listens.
                while !sender.is_closed() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            Ok(Response::from_source("text/plain", receiver.endless()))
        });
        let mut client = TestClient::new(&app);
        let export = client.get("/export");
        assert!(export.response().body().is_none());
        assert_eq!(export.next_piece(), Some(b"2\n".to_vec()));
        export.assert_status(200).assert_contains("2\n1\n0\n");
        assert_eq!((export.text(), export.next_piece()), ("2\n1\n0\n".to_string(), None));
        let events = client.get("/events");
        assert_eq!(events.next_piece(), Some(b"one".to_vec()));
        assert_eq!(events.next_piece(), Some(b"two".to_vec()));
    }

    /// This crate takes `keratine` and not `kera_json`, as most applications do, so the macro that `keratine` passes on
    /// has to find its names by itself.
    struct Note {
        id: i64,
        text: Option<String>,
    }

    keratine::json_fields!(Note { id: "id", text: "text" });

    #[test]
    fn json_fields_works_through_keratine_alone() {
        let mut app = App::new();
        app.post("/notes", |req: &Request| Ok(Response::json(&req.body_as::<Vec<Note>>()?)));
        let mut client = TestClient::new(&app).with_header("Accept", "application/json");
        let kept = client.post_json("/notes", &Json::parse(r#"[{"id":1,"text":"a"},{"id":2}]"#).unwrap());
        kept.assert_status(200);
        assert_eq!(kept.json().to_string(), r#"[{"id":1,"text":"a"},{"id":2,"text":null}]"#);
        let refused = client.post_json("/notes", &Json::parse(r#"[{"id":1},{"text":"b"}]"#).unwrap());
        refused.assert_status(400);
        assert_eq!(refused.json().str_field("error").unwrap(), "missing field '[1].id'");
    }
}
