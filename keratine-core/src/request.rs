use std::fmt::Display;
use std::str::FromStr;

use kera_json::{FromJson, Json};
use kera_multipart::{Form, MultipartError, Part};

use crate::{percent, url, Headers, HttpError, Method, Status};

/// An HTTP request, with its body read in full; for a handler of `App::upload`, which takes the body as it comes, its head
/// alone, with an empty body.
#[derive(Debug, Clone)]
pub struct Request {
    method: Method,
    raw_path: String,
    path: String,
    query: String,
    headers: Headers,
    body: Vec<u8>,
    path_params: Vec<(String, String)>,
    remote_addr: Option<String>,
    is_secure: bool,
}

impl Request {
    /// A request for `target`, a path with an optional `?query`, as a test builds one.
    pub fn new(method: Method, target: &str) -> Request {
        let (raw_path, query) = match target.find('?') {
            Some(at) => (&target[..at], &target[at + 1..]),
            None => (target, ""),
        };
        let path = match percent::percent_decode(raw_path, false) {
            Some(path) => path,
            None => String::from(raw_path),
        };
        Request {
            method,
            raw_path: String::from(raw_path),
            path,
            query: String::from(query),
            headers: Headers::new(),
            body: Vec::new(),
            path_params: Vec::new(),
            remote_addr: None,
            is_secure: false,
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Request {
        self.headers.add(name, value);
        self
    }

    pub fn with_body<B: Into<Vec<u8>>>(mut self, body: B) -> Request {
        self.body = body.into();
        self
    }

    /// A JSON body, with its content type.
    pub fn with_json(mut self, value: &Json) -> Request {
        self.headers.set("Content-Type", "application/json");
        self.body = value.to_string().into_bytes();
        self
    }

    /// A form body (`application/x-www-form-urlencoded`), with its content type.
    pub fn with_form(mut self, fields: &[(&str, &str)]) -> Request {
        let mut body = String::new();
        for (i, (key, value)) in fields.iter().enumerate() {
            if i > 0 {
                body.push('&');
            }
            body.push_str(&percent::percent_encode(key));
            body.push('=');
            body.push_str(&percent::percent_encode(value));
        }
        self.headers.set("Content-Type", "application/x-www-form-urlencoded");
        self.body = body.into_bytes();
        self
    }

    /// A form body with files (`multipart/form-data`), with its content type.
    pub fn with_multipart(mut self, form: &Form) -> Request {
        let (content_type, body) = form.encode();
        self.headers.set("Content-Type", &content_type);
        self.body = body;
        self
    }

    pub(crate) fn headers_mut(&mut self) -> &mut Headers {
        &mut self.headers
    }

    /// A request that came over TLS, or not, as a test builds one.
    pub fn with_secure(mut self, is_secure: bool) -> Request {
        self.is_secure = is_secure;
        self
    }

    pub(crate) fn set_secure(&mut self, is_secure: bool) {
        self.is_secure = is_secure;
    }

    pub(crate) fn set_remote_addr(&mut self, address: String) {
        self.remote_addr = Some(address);
    }

    pub(crate) fn drop_body(&mut self) {
        self.body = Vec::new();
    }

    pub(crate) fn take_body(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.body)
    }

    pub(crate) fn put_body(&mut self, body: Vec<u8>) {
        self.body = body;
    }

    pub(crate) fn set_path_params(&mut self, params: Vec<(String, String)>) {
        self.path_params = params;
    }

    pub(crate) fn raw_path(&self) -> &str {
        &self.raw_path
    }

    pub fn method(&self) -> Method {
        self.method
    }

    /// The path, percent-decoded.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The query string as it came, without the `?`.
    pub fn query_string(&self) -> &str {
        &self.query
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn content_type(&self) -> Option<&str> {
        self.headers.get("Content-Type")
    }

    /// The id of the last event that the client got before its stream of events broke, its `Last-Event-ID`; `None` for one
    /// that comes for the first time, or that got no event with an id. It is the client's text, as any header is, so what
    /// doesn't read as an id counts as none.
    pub fn last_event_id(&self) -> Option<&str> {
        self.header("Last-Event-ID").filter(|id| !id.is_empty())
    }

    /// The peer's address, for a request that came over the network.
    pub fn remote_addr(&self) -> Option<&str> {
        match &self.remote_addr {
            Some(address) => Some(address),
            None => None,
        }
    }

    /// Whether the request came over TLS, to the server itself: a proxy in front that ends TLS says so in a header,
    /// such as `X-Forwarded-Proto`, which the application reads if it trusts the proxy.
    pub fn is_secure(&self) -> bool {
        self.is_secure
    }

    /// `https` for a request that came over TLS, and `http` otherwise, as `is_secure` tells.
    pub fn scheme(&self) -> &'static str {
        scheme_of(self.is_secure)
    }

    /// Whether the client asked for JSON in its `Accept` header.
    pub fn accepts_json(&self) -> bool {
        match self.headers.get("Accept") {
            Some(accept) => accept.contains("application/json"),
            None => false,
        }
    }

    // Path parameters

    /// The value of `{name}` in the route's pattern. A route without that name is a bug in the app, so it gives a 500.
    pub fn path_param(&self, name: &str) -> Result<&str, HttpError> {
        for (key, value) in &self.path_params {
            if key == name {
                return Ok(value);
            }
        }
        Err(HttpError::new(Status::INTERNAL_SERVER_ERROR, &format!("the route has no path parameter '{}'", name)))
    }

    /// `{name}` read as a `T` through its `FromStr`. A value that isn't one names no resource, so it gives a 404.
    pub fn path_param_as<T: FromStr>(&self, name: &str) -> Result<T, HttpError> {
        let value = self.path_param(name)?;
        match value.parse::<T>() {
            Ok(read) => Ok(read),
            Err(_) => Err(HttpError::not_found(&format!("'{}' is not a valid {}", value, name))),
        }
    }

    /// `{name}` as an integer. A value that isn't one names no resource, so it gives a 404.
    pub fn path_param_i64(&self, name: &str) -> Result<i64, HttpError> {
        self.path_param_as(name)
    }

    // Query and form parameters

    /// The first value of `name` in the query string.
    pub fn query_param(&self, name: &str) -> Option<String> {
        first_of(url::parse_query(&self.query), name)
    }

    /// Every value of `name` in the query string.
    pub fn query_params(&self, name: &str) -> Vec<String> {
        all_of(url::parse_query(&self.query), name)
    }

    /// The first value of `name` in a form body, `application/x-www-form-urlencoded` or `multipart/form-data`, where
    /// only a text counts and a file is left to `multipart`. A body that doesn't parse has none.
    ///
    /// Each call reads the body again, so a form with a large file is better read once, with `multipart`.
    pub fn form_param(&self, name: &str) -> Option<String> {
        first_of(self.form_pairs(), name)
    }

    /// Every value of `name` in a form body.
    pub fn form_params(&self, name: &str) -> Vec<String> {
        all_of(self.form_pairs(), name)
    }

    fn form_pairs(&self) -> Vec<(String, String)> {
        let Some(kind) = self.content_type() else { return Vec::new() };
        if kera_multipart::is_form_data(kind) {
            return self.multipart_texts();
        }
        if !kind.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded") {
            return Vec::new();
        }
        match std::str::from_utf8(&self.body) {
            Ok(text) => url::parse_query(text),
            Err(_) => Vec::new(),
        }
    }

    fn multipart_texts(&self) -> Vec<(String, String)> {
        let Ok(parts) = self.multipart() else { return Vec::new() };
        let mut pairs = Vec::new();
        for part in parts {
            if part.is_file() {
                continue;
            }
            if let Some(text) = part.text() {
                pairs.push((part.name().into_owned(), String::from(text)));
            }
        }
        pairs
    }

    /// `name` from the query string, or else from a form body.
    pub fn param(&self, name: &str) -> Option<String> {
        match self.query_param(name) {
            Some(value) => Some(value),
            None => self.form_param(name),
        }
    }

    /// `param(name)`, or a 400 that names it.
    pub fn require_param(&self, name: &str) -> Result<String, HttpError> {
        match self.param(name) {
            Some(value) => Ok(value),
            None => Err(HttpError::bad_request(&format!("missing parameter '{}'", name))),
        }
    }

    /// `param(name)` read as a `T` through its `FromStr`, without the space around it: `None` if it is missing, and a
    /// 400 that names it and says what the `FromStr` said if it doesn't read. An empty value is there, so it is read.
    pub fn param_as<T>(&self, name: &str) -> Result<Option<T>, HttpError>
    where
        T: FromStr,
        T::Err: Display,
    {
        match self.param(name) {
            None => Ok(None),
            Some(value) => Ok(Some(read_param(name, &value)?)),
        }
    }

    /// `param_as(name)`, or a 400 that names it if it is missing.
    pub fn require_param_as<T>(&self, name: &str) -> Result<T, HttpError>
    where
        T: FromStr,
        T::Err: Display,
    {
        read_param(name, &self.require_param(name)?)
    }

    /// `param(name)` as an integer: `None` if it is missing, and a 400 if it isn't a number.
    pub fn param_i64(&self, name: &str) -> Result<Option<i64>, HttpError> {
        match self.param(name) {
            None => Ok(None),
            Some(value) => match value.trim().parse::<i64>() {
                Ok(number) => Ok(Some(number)),
                Err(_) => Err(HttpError::bad_request(&format!("parameter '{}' is not an integer", name))),
            },
        }
    }

    /// The value of cookie `name` from the `Cookie` header.
    pub fn cookie(&self, name: &str) -> Option<String> {
        for header in self.headers.get_all("Cookie") {
            for part in header.split(';') {
                let part = part.trim();
                if let Some(at) = part.find('=') {
                    if &part[..at] == name {
                        return Some(String::from(&part[at + 1..]));
                    }
                }
            }
        }
        None
    }

    // The body

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body as text, or a 400 if it isn't UTF-8.
    pub fn body_text(&self) -> Result<&str, HttpError> {
        match std::str::from_utf8(&self.body) {
            Ok(text) => Ok(text),
            Err(_) => Err(HttpError::bad_request("the body is not UTF-8 text")),
        }
    }

    /// The body parsed as JSON, or a 400 that says why it isn't.
    pub fn body_json(&self) -> Result<Json, HttpError> {
        match Json::parse(self.body_text()?) {
            Ok(value) => Ok(value),
            Err(error) => Err(HttpError::bad_request(&format!("the body is not JSON: {}", error))),
        }
    }

    /// The body read as a `T` through its own `FromJson`, or a 400 that says why it can't be.
    pub fn body_as<T: FromJson>(&self) -> Result<T, HttpError> {
        match T::from_json(&self.body_json()?) {
            Ok(value) => Ok(value),
            Err(error) => Err(HttpError::bad_request(&error.to_string())),
        }
    }

    /// The parts of a form that was sent with files (`multipart/form-data`), texts and files in the order they came, as
    /// slices of the body, or a 400 that says why it isn't one. It takes 1,000 parts with 8,192 bytes of header fields
    /// each; `kera_multipart::parse_within` takes other limits. A form whose files may not fit in memory is one for
    /// `App::upload` and `Upload::form`.
    pub fn multipart(&self) -> Result<Vec<Part<'_>>, HttpError> {
        match kera_multipart::parse(self.content_type().unwrap_or(""), &self.body) {
            Ok(parts) => Ok(parts),
            Err(error) => Err(not_a_form(&error)),
        }
    }
}

/// The answer to a body that isn't the form that its handler reads.
pub(crate) fn not_a_form(error: &MultipartError) -> HttpError {
    HttpError::bad_request(&format!("the body is not a multipart form: {}", error))
}

fn read_param<T>(name: &str, value: &str) -> Result<T, HttpError>
where
    T: FromStr,
    T::Err: Display,
{
    match value.trim().parse::<T>() {
        Ok(read) => Ok(read),
        Err(error) => Err(HttpError::bad_request(&format!("parameter '{}' is not valid: {}", name, error))),
    }
}

fn first_of(pairs: Vec<(String, String)>, name: &str) -> Option<String> {
    for (key, value) in pairs {
        if key == name {
            return Some(value);
        }
    }
    None
}

fn all_of(pairs: Vec<(String, String)>, name: &str) -> Vec<String> {
    let mut values = Vec::new();
    for (key, value) in pairs {
        if key == name {
            values.push(value);
        }
    }
    values
}

/// The URI scheme of a request, by whether it came over TLS.
pub(crate) fn scheme_of(is_secure: bool) -> &'static str {
    if is_secure {
        "https"
    } else {
        "http"
    }
}
