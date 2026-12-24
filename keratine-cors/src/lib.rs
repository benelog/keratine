//! CORS for a Keratine application: what lets a page on another origin call it and read the answers (the Fetch
//! standard, "CORS protocol", https://fetch.spec.whatwg.org/#http-cors-protocol).
//!
//! ```ignore
//! Cors::origins(&["https://app.example.com"])
//!     .methods(&[Method::Put, Method::Delete])
//!     .headers(&["Content-Type", "Authorization"])
//!     .add_to(&mut app);
//!
//! app.path("/open", |open| {
//!     Cors::any().add_to(open);
//! });
//! ```
//!
//! `add_to` adds a `before`, which stops a preflight ahead of the routes, and an `after`, which puts the headers on every
//! response, an error page's included. The `after` also turns another filter's answer to a preflight, such as a login
//! check's 401, into the preflight's own, so a login check that runs first doesn't keep a page out.
//!
//! CORS is no access control. A request from an origin that isn't allowed is handled as any other, and the browser keeps
//! the response from the page; a client that is no browser sends what it likes. So a login check stays the application's.

use keratine::head::is_token;
use keratine::{App, Method, Request, Response, Routes, Status};

enum Origins {
    Any,
    /// Each as a browser writes it in `Origin`.
    Listed(Vec<String>),
}

/// Which pages may call the application, and what they may send and read.
///
/// A mistake that a browser would answer with silence is refused with a panic as the application starts, as a malformed
/// route is: an origin that no browser sends, a header's name that is no token, and any origin together with credentials.
pub struct Cors {
    origins: Origins,
    methods: Vec<Method>,
    headers: Vec<String>,
    exposed: Vec<String>,
    credentials: bool,
    max_age: Option<u32>,
}

impl Cors {
    /// Pages of these origins alone, compared whole with the request's `Origin`. Each is written as a browser sends it:
    /// a scheme, a host and a port that isn't the scheme's own, in lowercase and with no slash at the end, such as
    /// `https://app.example.com` or `http://localhost:5173`. Any other form would never match, so it panics, and so does
    /// `null`, which every sandboxed frame sends.
    pub fn origins<S: AsRef<str>>(origins: &[S]) -> Cors {
        let mut listed = Vec::with_capacity(origins.len());
        for origin in origins {
            let origin: &str = origin.as_ref();
            assert!(
                is_origin(origin),
                "a browser sends no such Origin, so it would never match: {:?} (one is like https://app.example.com or http://localhost:5173, and Cors::any() is every one)",
                origin
            );
            listed.push(String::from(origin));
        }
        Cors::of(Origins::Listed(listed))
    }

    /// Pages of any origin, for what is open to everyone. It can't be used with `credentials`.
    pub fn any() -> Cors {
        Cors::of(Origins::Any)
    }

    fn of(origins: Origins) -> Cors {
        Cors { origins, methods: Vec::new(), headers: Vec::new(), exposed: Vec::new(), credentials: false, max_age: None }
    }

    /// The methods that a page may use besides GET, HEAD and POST, which a browser always lets through.
    pub fn methods(mut self, methods: &[Method]) -> Cors {
        self.methods = methods.to_vec();
        self
    }

    /// The request headers that a page may set, such as `Content-Type`, which JSON needs, and `Authorization`. `*` is
    /// any but `Authorization`, and not with `credentials`.
    pub fn headers(mut self, names: &[&str]) -> Cors {
        self.headers = tokens(names);
        self
    }

    /// The response headers that a page may read, besides those that a browser always shows, such as `Content-Type`.
    /// `*` is every one, and not with `credentials`.
    pub fn expose(mut self, names: &[&str]) -> Cors {
        self.exposed = tokens(names);
        self
    }

    /// Lets a page send the user's cookies, and read what comes back, when its `fetch` asks with
    /// `credentials: "include"`. It needs a list of origins: any site could act as the user otherwise.
    pub fn credentials(mut self) -> Cors {
        self.credentials = true;
        self
    }

    /// How long a browser may keep a preflight's answer, in seconds. A browser keeps it for 5 with none, and has a limit
    /// of its own, such as two hours.
    pub fn max_age(mut self, seconds: u32) -> Cors {
        self.max_age = Some(seconds);
        self
    }

    /// Adds the `before` and the `after` to the whole application, with an `App`, or to a group, with its `Routes`.
    ///
    /// Added before the application's other `before` filters, it spares them the preflights. An `after` that makes a
    /// response anew, and runs later, has to keep its headers.
    pub fn add_to<T: Filtered>(self, target: &mut T) {
        if self.credentials {
            assert!(!matches!(self.origins, Origins::Any), "CORS with credentials needs a list of origins: browsers refuse `*` with credentials");
            assert!(
                !self.headers.iter().chain(self.exposed.iter()).any(|name| name == "*"),
                "CORS with credentials needs each header by its name: browsers take `*` for a header called `*` then"
            );
        }
        target.with_routes(|routes| {
            let policy = Policy::of(self);
            // The `after` writes the answer, so that an inner group's `Cors` decides before an outer one's.
            routes.before(|req: &Request| Ok(if is_preflight(req) { Some(Response::no_content()) } else { None }));
            routes.after(move |req: &Request, response: Response| policy.apply(req, response));
        });
    }
}

/// What `Cors::add_to` takes: the application, or one of its groups.
pub trait Filtered {
    /// Calls `add` with the routes whose filters are for all of it.
    fn with_routes<F: FnOnce(&mut Routes)>(&mut self, add: F);
}

impl Filtered for App {
    fn with_routes<F: FnOnce(&mut Routes)>(&mut self, add: F) {
        // The prefix `/` adds nothing, so these are the application's own.
        self.path("/", add);
    }
}

impl Filtered for Routes {
    fn with_routes<F: FnOnce(&mut Routes)>(&mut self, add: F) {
        add(self);
    }
}

/// A `Cors` as the filters use it, with each header's value written once.
struct Policy {
    origins: Origins,
    methods: String,
    headers: String,
    exposed: String,
    credentials: bool,
    max_age: Option<String>,
}

impl Policy {
    fn of(cors: Cors) -> Policy {
        let methods: Vec<&str> = cors.methods.iter().map(|method| method.as_str()).collect();
        Policy {
            origins: cors.origins,
            methods: methods.join(", "),
            headers: cors.headers.join(", "),
            exposed: cors.exposed.join(", "),
            credentials: cors.credentials,
            max_age: cors.max_age.map(|seconds| seconds.to_string()),
        }
    }

    /// `response` with the headers that let the page of `req` read it, if its origin is allowed. For a preflight, one
    /// that isn't a 204 is answered anew, since a browser takes no preflight that failed or that redirects.
    fn apply(&self, req: &Request, response: Response) -> Response {
        if is_decided(&response) {
            return response;
        }
        let preflight = is_preflight(req);
        let response = if preflight && response.status() != Status::NO_CONTENT { Response::no_content() } else { response };
        let (origin, response) = match &self.origins {
            Origins::Any => ("*", response),
            Origins::Listed(listed) => {
                let response = response.add_header("Vary", "Origin");
                match req.header("Origin").and_then(|origin| listed.iter().find(|one| one.as_str() == origin)) {
                    Some(origin) => (origin.as_str(), response),
                    None => return response,
                }
            }
        };
        let mut response = response.with_header("Access-Control-Allow-Origin", origin);
        if self.credentials {
            response = response.with_header("Access-Control-Allow-Credentials", "true");
        }
        if !preflight {
            return with_list(response, "Access-Control-Expose-Headers", &self.exposed);
        }
        response = with_list(response, "Access-Control-Allow-Methods", &self.methods);
        response = with_list(response, "Access-Control-Allow-Headers", &self.headers);
        match &self.max_age {
            Some(seconds) => response.with_header("Access-Control-Max-Age", seconds),
            None => response,
        }
    }
}

fn with_list(response: Response, name: &str, list: &str) -> Response {
    if list.is_empty() { response } else { response.with_header(name, list) }
}

/// Whether a handler, or the `Cors` of an inner group, has decided already: it named an origin, or said that it looked
/// at the request's. Every response of a `Cors` does one of the two, so the innermost one's refusal stands.
fn is_decided(response: &Response) -> bool {
    response.headers().contains("Access-Control-Allow-Origin")
        || response.headers().get_all("Vary").iter().any(|value| value.split(',').any(|name| name.trim().eq_ignore_ascii_case("Origin")))
}

/// Whether the request asks for leave to send another, as a browser does. An `OPTIONS` without the two headers is an
/// ordinary one, which `keratine-core` answers with `Allow`.
fn is_preflight(req: &Request) -> bool {
    req.method() == Method::Options && req.headers().contains("Origin") && req.headers().contains("Access-Control-Request-Method")
}

fn tokens(names: &[&str]) -> Vec<String> {
    let mut tokens = Vec::with_capacity(names.len());
    for name in names {
        assert!(is_token(name.as_bytes()), "a CORS header's name has to be a token: {:?}", name);
        tokens.push(String::from(*name));
    }
    tokens
}

/// Whether `text` is an origin as a browser writes it (the HTML standard, "serialization of an origin"): a scheme, a
/// host and a port that isn't the scheme's own.
fn is_origin(text: &str) -> bool {
    let Some((scheme, host)) = text.split_once("://") else { return false };
    let is_lower = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    if !scheme.starts_with(|c: char| c.is_ascii_lowercase()) || !scheme.bytes().all(|byte| is_lower(byte) || b"+-.".contains(&byte)) {
        return false;
    }
    // The colons of an IPv6 address stand in brackets, before the port's.
    let (host, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, after)) if !address.is_empty() && address.bytes().all(|byte| is_lower(byte) || b":.".contains(&byte)) => ("[]", after),
            _ => return false,
        },
        None => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    if host != "[]" && (host.is_empty() || !host.bytes().all(|byte| is_lower(byte) || b"-._".contains(&byte))) {
        return false;
    }
    port.is_empty() || port.strip_prefix(':').is_some_and(|port| is_port(scheme, port))
}

/// Whether a browser writes `port` after a host of `scheme`.
fn is_port(scheme: &str, port: &str) -> bool {
    let is_default = matches!((scheme, port), ("http", "80") | ("https", "443"));
    !is_default && !port.starts_with('0') && port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

#[cfg(test)]
mod tests;
