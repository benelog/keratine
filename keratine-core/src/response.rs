use kera_json::{Json, ToJson};

use crate::head::is_token;
use crate::stream::Pulled;
use crate::{Body, BodySource, Headers, HttpError, Status};

/// An HTTP response: a status, header fields and a body.
///
/// The constructors set the content type, and the `with_` methods return the changed response, so a handler writes
/// `Response::json(&todo).with_status(Status::CREATED)`.
#[derive(Debug, Clone)]
pub struct Response {
    status: Status,
    headers: Headers,
    body: Body,
}

impl Response {
    /// An empty response with `status`.
    pub fn empty(status: Status) -> Response {
        Response { status, headers: Headers::new(), body: Body::default() }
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

    /// `body` is a `Vec<u8>`, or a `&'static [u8]`, which isn't copied.
    pub fn bytes<B: Into<Body>>(content_type: &str, body: B) -> Response {
        let mut headers = Headers::new();
        headers.set("Content-Type", content_type);
        Response { status: Status::OK, headers, body: body.into() }
    }

    /// A response whose body is made as it is sent, for an export too large for memory, or one whose first rows should
    /// show before the last are read.
    ///
    /// `next` gives the next piece, some KiB at best, and `None` at the end. A worker calls it once the client has taken
    /// most of what came before, so it needs no thread, and no more than a piece or two is in memory; while it runs, as for
    /// a query, it holds that worker. An error ends the body short and goes to the log, since the status has gone. A
    /// source that has nothing for a while, or that other threads push into, goes through `from_source`.
    ///
    /// The body has no `Content-Length`: it goes in chunks over HTTP/1.1, and until the connection's end to an HTTP/1.0
    /// client. The handler checks what it can before it returns, since only then can it still answer an error.
    pub fn stream<F>(content_type: &str, next: F) -> Response
    where
        F: FnMut() -> Result<Option<Vec<u8>>, HttpError> + Send + 'static,
    {
        Response::from_source(content_type, Pulled { next })
    }

    /// A response whose body `source` makes as it is sent, such as the receiver of `body_channel`, which other threads push
    /// into.
    pub fn from_source<S: BodySource + 'static>(content_type: &str, source: S) -> Response {
        Response::bytes(content_type, Body::from_source(source))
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

    pub fn with_body<B: Into<Body>>(mut self, body: B) -> Response {
        self.body = body.into();
        self
    }

    pub fn with_cookie(self, cookie: &Cookie) -> Response {
        let value = cookie.to_header_value();
        self.add_header("Set-Cookie", &value)
    }

    /// Tells the client to drop the cookie `name` that has `Path=/` and no domain, or fails if `name` isn't a token.
    ///
    /// A browser tells cookies apart by name, domain and path, so one with another path or a domain is dropped with
    /// both as it was set: `with_cookie(&Cookie::new(name, "")?.path("/admin")?.max_age(0))`.
    ///
    /// A name with the prefix `__Host-` or `__Secure-` gets `Secure`, as every such `Cookie` does. Any other goes
    /// without, even for a cookie that was set with it, since a browser ignores a `Secure` cookie over cleartext HTTP.
    pub fn expire_cookie(self, name: &str) -> Result<Response, HttpError> {
        Ok(self.with_cookie(&Cookie::new(name, "")?.max_age(0)))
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

    /// The body's bytes, or `None` for one that isn't in memory whole, which a filter passes on as it came.
    ///
    /// `None` is for one made as it is sent (`stream`, `from_source`); a filter that changes such a body starts from
    /// `take_source`.
    pub fn body(&self) -> Option<&[u8]> {
        self.body.whole()
    }

    /// The body as text to look at, in a test or a log, with any bytes that aren't UTF-8 replaced, and empty where `body`
    /// is `None`. A filter that changes a body starts from `body`.
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(self.body().unwrap_or_default()).to_string()
    }

    /// Takes what makes the body as it is sent, and leaves the response an empty body; `None` for a body in memory.
    /// A filter that changes such a body puts a source of its own around it: `response.with_body(Body::from_source(..))`.
    ///
    /// The clones of a response share one source, which goes with the first that is sent or asked; what the others get
    /// fails when it is asked for a piece.
    pub fn take_source(&mut self) -> Option<Box<dyn BodySource>> {
        self.body.take_source()
    }

    pub(crate) fn take_body(&mut self) -> Body {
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
///
/// What takes text checks it, so that text from input can't add an attribute: a bad one is a 500 whose message, for the
/// log, names the cookie and not its value.
///
/// A name that starts with `__Host-` or `__Secure-`, in any case, gets what a browser asks of it
/// (draft-ietf-httpbis-rfc6265bis, 4.1.3 and 5.4), since the browser ignores the cookie otherwise: both get `Secure`,
/// whatever `secure` says, and `path` and `domain` refuse what `__Host-` rules out.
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
    /// `name` has to be a token, and `value` made of RFC 6265's `cookie-octet`s (4.1.1), in double quotes or not:
    /// ASCII with no control character, space, `"`, `,`, `;` or `\`. Encode any other value first.
    pub fn new(name: &str, value: &str) -> Result<Cookie, HttpError> {
        if !is_token(name.as_bytes()) {
            return Err(HttpError::internal(format!("the cookie name {:?} is not a token", name)));
        }
        if !is_cookie_value(value.as_bytes()) {
            return Err(HttpError::internal(format!("the value of cookie '{}' has a character that a cookie can't hold", name)));
        }
        Ok(Cookie {
            name: String::from(name),
            value: String::from(value),
            path: Some(String::from("/")),
            domain: None,
            max_age: None,
            http_only: true,
            secure: false,
            same_site: Some(SameSite::Lax),
        })
    }

    /// Fails if `path` has a control character or a `;`, or if it isn't `/` and the name starts with `__Host-`.
    pub fn path(mut self, path: &str) -> Result<Cookie, HttpError> {
        if !is_attribute_value(path) {
            return Err(HttpError::internal(format!("the path of cookie '{}' has a control character or a semicolon", self.name)));
        }
        if self.is_host_only() && path != "/" {
            return Err(HttpError::internal(format!("cookie '{}' needs the path '/', or browsers ignore it", self.name)));
        }
        self.path = Some(String::from(path));
        Ok(self)
    }

    /// Fails if `domain` has a control character or a `;`, or if the name starts with `__Host-`.
    pub fn domain(mut self, domain: &str) -> Result<Cookie, HttpError> {
        if !is_attribute_value(domain) {
            return Err(HttpError::internal(format!("the domain of cookie '{}' has a control character or a semicolon", self.name)));
        }
        if self.is_host_only() {
            return Err(HttpError::internal(format!("cookie '{}' can't have a domain, or browsers ignore it", self.name)));
        }
        self.domain = Some(String::from(domain));
        Ok(self)
    }

    pub fn max_age(mut self, seconds: i64) -> Cookie {
        self.max_age = Some(seconds);
        self
    }

    pub fn http_only(mut self, is_on: bool) -> Cookie {
        self.http_only = is_on;
        self
    }

    /// `false` counts for nothing where a browser asks for `Secure`: with `SameSite::None`, and with a name that starts
    /// with `__Host-` or `__Secure-`.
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
        // A browser ignores SameSite=None without Secure, and either prefix without it.
        if self.secure || self.same_site == Some(SameSite::None) || self.is_host_only() || starts_with(&self.name, b"__Secure-") {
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

    /// Whether the name says that the cookie is for one host alone, with `Path=/` and no domain.
    fn is_host_only(&self) -> bool {
        starts_with(&self.name, b"__Host-")
    }
}

/// Whether `name` starts with `prefix` in any case, as a browser compares a cookie's prefix.
fn starts_with(name: &str, prefix: &[u8]) -> bool {
    name.as_bytes().get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// RFC 6265's `cookie-value` (4.1.1): `cookie-octet`s, which may stand in double quotes.
fn is_cookie_value(value: &[u8]) -> bool {
    let octets = match value {
        [b'"', inner @ .., b'"'] => inner,
        _ => value,
    };
    octets.iter().all(|byte| byte.is_ascii_graphic() && !b"\",;\\".contains(byte))
}

fn is_attribute_value(text: &str) -> bool {
    !text.chars().any(|c| c == ';' || c.is_control())
}
