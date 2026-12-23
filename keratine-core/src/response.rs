use kera_json::{Json, ToJson};

use crate::{Headers, Status};

/// An HTTP response: a status, header fields and a body held in memory.
///
/// The constructors set the content type, and the `with_` methods return the changed response, so a handler writes
/// `Response::json(&todo).with_status(Status::CREATED)`.
#[derive(Debug, Clone)]
pub struct Response {
    status: Status,
    headers: Headers,
    body: Vec<u8>,
}

impl Response {
    /// An empty response with `status`.
    pub fn empty(status: Status) -> Response {
        Response { status, headers: Headers::new(), body: Vec::new() }
    }

    pub fn no_content() -> Response {
        Response::empty(Status::NO_CONTENT)
    }

    pub fn text<S: Into<String>>(body: S) -> Response {
        Response::bytes("text/plain; charset=utf-8", body.into().into_bytes())
    }

    pub fn html<S: Into<String>>(body: S) -> Response {
        Response::bytes("text/html; charset=utf-8", body.into().into_bytes())
    }

    /// A value written as JSON through its own `ToJson`.
    pub fn json<T: ToJson>(value: &T) -> Response {
        Response::json_value(&value.to_json())
    }

    pub fn json_value(value: &Json) -> Response {
        Response::bytes("application/json", value.to_string().into_bytes())
    }

    /// JSON text that the caller has already written.
    pub fn raw_json<S: Into<String>>(text: S) -> Response {
        Response::bytes("application/json", text.into().into_bytes())
    }

    pub fn bytes(content_type: &str, body: Vec<u8>) -> Response {
        let mut headers = Headers::new();
        headers.set("Content-Type", content_type);
        Response { status: Status::OK, headers, body }
    }

    /// A 302 to `location`.
    pub fn redirect(location: &str) -> Response {
        Response::redirect_with(location, Status::FOUND)
    }

    /// A redirect with another status, such as 303 after a form's POST.
    pub fn redirect_with(location: &str, status: Status) -> Response {
        Response::empty(status).with_header("Location", location)
    }

    pub fn with_status(mut self, status: Status) -> Response {
        self.status = status;
        self
    }

    /// Sets a header field, replacing any of the same name.
    pub fn with_header(mut self, name: &str, value: &str) -> Response {
        self.headers.set(name, value);
        self
    }

    /// Adds a header field, keeping any of the same name.
    pub fn add_header(mut self, name: &str, value: &str) -> Response {
        self.headers.add(name, value);
        self
    }

    pub fn without_header(mut self, name: &str) -> Response {
        self.headers.remove(name);
        self
    }

    pub fn with_content_type(self, content_type: &str) -> Response {
        self.with_header("Content-Type", content_type)
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Response {
        self.body = body;
        self
    }

    pub fn with_cookie(self, cookie: &Cookie) -> Response {
        let value = cookie.to_header_value();
        self.add_header("Set-Cookie", &value)
    }

    /// Tells the client to drop cookie `name`.
    pub fn expire_cookie(self, name: &str) -> Response {
        self.with_cookie(&Cookie::new(name, "").max_age(0))
    }

    /// `Content-Disposition: attachment`, so a browser saves the body as `filename`.
    ///
    /// Any name is taken. Quotes, backslashes and control characters are dropped from it, and one outside ASCII goes in
    /// `filename*` (RFC 6266, 4.3), after a `filename` with `_` in place of each character that ASCII lacks.
    pub fn attachment(self, filename: &str) -> Response {
        let safe: String = filename.chars().filter(|c| *c != '"' && *c != '\\' && !c.is_control()).collect();
        if safe.is_ascii() {
            return self.with_header("Content-Disposition", &format!("attachment; filename=\"{}\"", safe));
        }
        let fallback: String = safe.chars().map(|c| if c.is_ascii() { c } else { '_' }).collect();
        let value = format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", fallback, ext_value(&safe));
        self.with_header("Content-Disposition", &value)
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body as text, with any bytes that aren't UTF-8 replaced.
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub(crate) fn take_body(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.body)
    }
}

/// The `value-chars` of RFC 8187 (3.2.1): every byte of `text` but an `attr-char`, percent-encoded.
///
/// `percent_encode` escapes ``!#$&+^`|`` too, which are `attr-char`s.
fn ext_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

/// A `Set-Cookie` value. It starts as `Path=/; HttpOnly; SameSite=Lax`, the safe choice for a session cookie.
#[derive(Clone, Debug)]
pub struct Cookie {
    name: String,
    value: String,
    path: Option<String>,
    domain: Option<String>,
    max_age: Option<i64>,
    http_only: bool,
    secure: bool,
    same_site: Option<SameSite>,
}

impl Cookie {
    pub fn new(name: &str, value: &str) -> Cookie {
        Cookie {
            name: String::from(name),
            value: String::from(value),
            path: Some(String::from("/")),
            domain: None,
            max_age: None,
            http_only: true,
            secure: false,
            same_site: Some(SameSite::Lax),
        }
    }

    pub fn path(mut self, path: &str) -> Cookie {
        self.path = Some(String::from(path));
        self
    }

    pub fn domain(mut self, domain: &str) -> Cookie {
        self.domain = Some(String::from(domain));
        self
    }

    pub fn max_age(mut self, seconds: i64) -> Cookie {
        self.max_age = Some(seconds);
        self
    }

    pub fn http_only(mut self, is_on: bool) -> Cookie {
        self.http_only = is_on;
        self
    }

    pub fn secure(mut self, is_on: bool) -> Cookie {
        self.secure = is_on;
        self
    }

    pub fn same_site(mut self, same_site: Option<SameSite>) -> Cookie {
        self.same_site = same_site;
        self
    }

    pub fn to_header_value(&self) -> String {
        let mut text = format!("{}={}", self.name, self.value);
        if let Some(path) = &self.path {
            text.push_str("; Path=");
            text.push_str(path);
        }
        if let Some(domain) = &self.domain {
            text.push_str("; Domain=");
            text.push_str(domain);
        }
        if let Some(seconds) = self.max_age {
            text.push_str(&format!("; Max-Age={}", seconds));
        }
        if self.http_only {
            text.push_str("; HttpOnly");
        }
        // A browser drops SameSite=None without Secure.
        if self.secure || self.same_site == Some(SameSite::None) {
            text.push_str("; Secure");
        }
        match self.same_site {
            Some(SameSite::Strict) => text.push_str("; SameSite=Strict"),
            Some(SameSite::Lax) => text.push_str("; SameSite=Lax"),
            Some(SameSite::None) => text.push_str("; SameSite=None"),
            None => {}
        }
        text
    }
}
