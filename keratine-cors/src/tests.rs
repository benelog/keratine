use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use keratine::{App, HttpError, Method, Request, Response, Status};

use crate::{is_origin, Cors};

const PAGE: &str = "https://app.example.com";
const OTHER: &str = "https://evil.example.com";

fn listed() -> Cors {
    Cors::origins(&[PAGE, "http://localhost:5173"])
        .methods(&[Method::Put, Method::Delete])
        .headers(&["Content-Type", "Authorization"])
        .expose(&["X-Total"])
        .max_age(600)
}

/// Routes that answer, fail and are missing, under `/api`, and one beside it.
fn add_routes(app: &mut App) {
    app.get("/", |_: &Request| Ok(Response::text("home")));
    app.path("/api", |api| {
        api.get("/todos", |_: &Request| Ok(Response::text("todos").with_header("X-Total", "3").with_header("Vary", "Cookie")));
        api.put("/todos/{id}", |_: &Request| Ok(Response::no_content()));
        api.get("/broken", |_: &Request| Err(HttpError::internal("the disk is on fire")));
    });
}

fn app_with(cors: Cors) -> App {
    let mut app = App::new();
    cors.add_to(&mut app);
    add_routes(&mut app);
    app
}

fn from(origin: &str, method: Method, path: &str) -> Request {
    Request::new(method, path).with_header("Origin", origin)
}

fn preflight(origin: &str, path: &str) -> Request {
    from(origin, Method::Options, path)
        .with_header("Access-Control-Request-Method", "PUT")
        .with_header("Access-Control-Request-Headers", "content-type")
}

/// A login check that no request in these tests passes.
fn refuse(_: &Request) -> Result<Option<Response>, HttpError> {
    Err(HttpError::unauthorized("log in first"))
}

fn allowed<'r>(response: &'r Response) -> Option<&'r str> {
    response.header("Access-Control-Allow-Origin")
}

fn assert_no_cors(response: &Response) {
    assert!(!response.headers().iter().any(|(name, _)| name.starts_with("Access-Control-")), "{:?}", response.headers());
}

/// The answer that a browser takes for a PUT with a JSON body from `PAGE`.
fn assert_preflight_passes(response: &Response) {
    assert_eq!(response.status(), Status::NO_CONTENT);
    assert_eq!(allowed(response), Some(PAGE));
    assert_eq!(response.headers().get_all("Access-Control-Allow-Origin").len(), 1);
    assert_eq!(response.header("Access-Control-Allow-Methods"), Some("PUT, DELETE"));
    assert_eq!(response.header("Access-Control-Allow-Headers"), Some("Content-Type, Authorization"));
    assert_eq!(response.header("Access-Control-Max-Age"), Some("600"));
    assert_eq!(response.headers().get_all("Vary"), vec!["Origin"]);
}

#[test]
fn an_allowed_origin_reads_the_response() {
    let app = app_with(listed());
    for origin in [PAGE, "http://localhost:5173"] {
        let response = app.handle(from(origin, Method::Get, "/api/todos"));
        assert_eq!(response.body_text(), "todos");
        assert_eq!(allowed(&response), Some(origin));
        assert_eq!(response.header("Access-Control-Expose-Headers"), Some("X-Total"));
        assert_eq!(response.headers().get_all("Vary"), vec!["Cookie", "Origin"]);
        // What only a preflight's answer says, and what only `credentials` does.
        assert_eq!(response.header("Access-Control-Allow-Methods"), None);
        assert_eq!(response.header("Access-Control-Max-Age"), None);
        assert_eq!(response.header("Access-Control-Allow-Credentials"), None);
    }
}

#[test]
fn a_refused_origin_gets_the_response_without_the_headers() {
    let app = app_with(listed());
    // The others differ from an allowed one in the scheme, the port, the end and the case.
    for origin in [OTHER, "null", "http://app.example.com", "https://app.example.com:8443", "https://app.example.com.evil.com", "https://APP.example.com", ""] {
        let response = app.handle(from(origin, Method::Get, "/api/todos"));
        assert_eq!(response.status(), Status::OK);
        assert_eq!(response.body_text(), "todos");
        assert_no_cors(&response);
        assert_eq!(response.headers().get_all("Vary"), vec!["Cookie", "Origin"]);
    }
    let response = app.handle(preflight(OTHER, "/api/todos/1"));
    assert_eq!(response.status(), Status::NO_CONTENT);
    assert_no_cors(&response);
    assert_eq!(response.header("Vary"), Some("Origin"));
}

#[test]
fn a_request_with_no_origin_still_varies_by_it() {
    let response = app_with(listed()).handle(Request::new(Method::Get, "/"));
    assert_eq!(response.body_text(), "home");
    assert_no_cors(&response);
    assert_eq!(response.header("Vary"), Some("Origin"));
}

#[test]
fn a_preflight_is_answered_with_a_route_and_without_one() {
    let app = app_with(listed());
    assert_preflight_passes(&app.handle(preflight(PAGE, "/api/todos/1")));
    assert_preflight_passes(&app.handle(preflight(PAGE, "/nowhere")));
}

#[test]
fn an_ordinary_options_still_gets_its_allow() {
    let app = app_with(listed());
    let response = app.handle(Request::new(Method::Options, "/api/todos/1"));
    assert_eq!(response.status(), Status::NO_CONTENT);
    assert_eq!(response.header("Allow"), Some("PUT"));
    assert_no_cors(&response);
    // With an origin alone, it is a page's own OPTIONS, whose answer the page may read.
    let response = app.handle(from(PAGE, Method::Options, "/api/todos/1"));
    assert_eq!(response.header("Allow"), Some("PUT"));
    assert_eq!(allowed(&response), Some(PAGE));
    assert_eq!(response.header("Access-Control-Allow-Methods"), None);
}

#[test]
fn a_preflight_passes_a_login_check_wherever_it_stands() {
    let mut after_it = App::new();
    listed().add_to(&mut after_it);
    after_it.before(refuse);

    let mut before_it = App::new();
    before_it.before(refuse);
    listed().add_to(&mut before_it);

    // The application's filters run before a group's, whatever the order of the code.
    let mut in_a_group = App::new();
    in_a_group.before(refuse);
    in_a_group.path("/api", |api| {
        listed().add_to(api);
    });

    let mut around_a_group = App::new();
    listed().add_to(&mut around_a_group);
    around_a_group.path("/api", |api| {
        api.before(refuse);
    });

    // One of the head alone runs before every filter of `before`, `Cors`' own too (#234).
    let mut of_the_head = App::new();
    listed().add_to(&mut of_the_head);
    of_the_head.before_body(refuse);

    for mut app in [after_it, before_it, in_a_group, around_a_group, of_the_head] {
        add_routes(&mut app);
        assert_preflight_passes(&app.handle(preflight(PAGE, "/api/todos/1")));
        // The request that follows it is checked, and the page can read why it was refused.
        let response = app.handle(from(PAGE, Method::Put, "/api/todos/1"));
        assert_eq!(response.status(), Status::UNAUTHORIZED);
        assert_eq!(allowed(&response), Some(PAGE));
    }
}

#[test]
fn a_preflight_passes_a_redirect_to_a_login_page() {
    let mut app = App::new();
    app.before(|_: &Request| Ok(Some(Response::redirect("/login").with_header("Set-Cookie", "back=/api"))));
    listed().add_to(&mut app);
    let response = app.handle(preflight(PAGE, "/api/todos/1"));
    assert_preflight_passes(&response);
    assert_eq!(response.header("Location"), None);
    assert_eq!(response.header("Set-Cookie"), None);
    let response = app.handle(from(PAGE, Method::Get, "/api/todos"));
    assert_eq!(response.status(), Status::FOUND);
    assert_eq!(allowed(&response), Some(PAGE));
}

#[test]
fn a_preflight_runs_no_later_filter_and_no_handler() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mut app = App::new();
    listed().add_to(&mut app);
    let filtered = runs.clone();
    app.before(move |_: &Request| {
        filtered.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    });
    let handled = runs.clone();
    app.route(Method::Options, "/api/todos/{id}", move |_: &Request| {
        handled.fetch_add(1, Ordering::SeqCst);
        Ok(Response::no_content())
    });
    assert_preflight_passes(&app.handle(preflight(PAGE, "/api/todos/1")));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    // An ordinary OPTIONS runs both.
    app.handle(from(PAGE, Method::Options, "/api/todos/1"));
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn errors_have_the_headers() {
    let app = app_with(listed());
    for (method, path, status) in [
        (Method::Get, "/api/nothing", Status::NOT_FOUND),
        (Method::Delete, "/api/todos", Status::METHOD_NOT_ALLOWED),
        (Method::Get, "/api/broken", Status::INTERNAL_SERVER_ERROR),
    ] {
        let response = app.handle(from(PAGE, method, path));
        assert_eq!(response.status(), status);
        assert_eq!(allowed(&response), Some(PAGE));
        assert_eq!(response.header("Vary"), Some("Origin"));
        let response = app.handle(from(OTHER, method, path));
        assert_eq!(response.status(), status);
        assert_no_cors(&response);
        assert_eq!(response.header("Vary"), Some("Origin"));
    }
}

#[test]
fn credentials_are_said_to_an_allowed_origin_alone() {
    let app = app_with(listed().credentials());
    for request in [from(PAGE, Method::Get, "/api/todos"), from(PAGE, Method::Get, "/api/broken"), preflight(PAGE, "/api/todos/1")] {
        let response = app.handle(request);
        assert_eq!(allowed(&response), Some(PAGE));
        assert_eq!(response.header("Access-Control-Allow-Credentials"), Some("true"));
    }
    for request in [from(OTHER, Method::Get, "/api/todos"), preflight(OTHER, "/api/todos/1")] {
        assert_no_cors(&app.handle(request));
    }
}

#[test]
fn any_origin_is_the_same_for_every_request() {
    let app = app_with(Cors::any().methods(&[Method::Put]).headers(&["*"]).expose(&["*"]));
    for request in [from(OTHER, Method::Get, "/"), from("null", Method::Get, "/"), Request::new(Method::Get, "/")] {
        let response = app.handle(request);
        assert_eq!(allowed(&response), Some("*"));
        assert_eq!(response.header("Access-Control-Expose-Headers"), Some("*"));
        // The headers are the same whatever the origin, so a cache may keep one copy.
        assert_eq!(response.header("Vary"), None);
    }
    let response = app.handle(preflight(OTHER, "/api/todos/1"));
    assert_eq!(response.status(), Status::NO_CONTENT);
    assert_eq!(allowed(&response), Some("*"));
    assert_eq!(response.header("Access-Control-Allow-Methods"), Some("PUT"));
    assert_eq!(response.header("Access-Control-Allow-Headers"), Some("*"));
    assert_eq!(response.header("Access-Control-Max-Age"), None);
}

#[test]
fn a_group_alone() {
    let mut app = App::new();
    app.path("/api", |api| {
        listed().add_to(api);
    });
    add_routes(&mut app);
    assert_preflight_passes(&app.handle(preflight(PAGE, "/api/todos/1")));
    assert_preflight_passes(&app.handle(preflight(PAGE, "/api/nowhere")));
    for path in ["/api/todos", "/api/broken", "/api/nowhere", "/api"] {
        assert_eq!(allowed(&app.handle(from(PAGE, Method::Get, path))), Some(PAGE));
    }
    let response = app.handle(from(PAGE, Method::Get, "/"));
    assert_eq!(response.status(), Status::OK);
    assert_no_cors(&response);
    assert_eq!(response.header("Vary"), None);
    // Outside the group a preflight is an ordinary OPTIONS, whose answer lets no page through.
    let response = app.handle(preflight(PAGE, "/"));
    assert_eq!(response.header("Allow"), Some("GET, HEAD"));
    assert_no_cors(&response);
}

#[test]
fn the_innermost_decides() {
    let mut app = App::new();
    Cors::any().methods(&[Method::Put]).add_to(&mut app);
    app.path("/api", |api| {
        listed().credentials().add_to(api);
    });
    add_routes(&mut app);
    assert_eq!(allowed(&app.handle(from(OTHER, Method::Get, "/"))), Some("*"));
    // The group's refusal isn't undone by the application's `*`.
    assert_no_cors(&app.handle(from(OTHER, Method::Get, "/api/todos")));
    assert_no_cors(&app.handle(preflight(OTHER, "/api/todos/1")));
    assert_preflight_passes(&app.handle(preflight(PAGE, "/api/todos/1")));
    let response = app.handle(from(PAGE, Method::Get, "/api/todos"));
    assert_eq!(response.headers().get_all("Access-Control-Allow-Origin"), vec![PAGE]);
    assert_eq!(response.header("Access-Control-Allow-Credentials"), Some("true"));
}

#[test]
fn a_handler_decides_for_itself() {
    let mut app = App::new();
    listed().add_to(&mut app);
    app.get("/font", |_: &Request| Ok(Response::text("font").with_header("Access-Control-Allow-Origin", "*")));
    let response = app.handle(from(OTHER, Method::Get, "/font"));
    assert_eq!(response.headers().get_all("Access-Control-Allow-Origin"), vec!["*"]);
}

#[test]
fn an_origin_as_a_browser_writes_it() {
    for origin in [
        PAGE,
        "http://localhost",
        "http://localhost:5173",
        "https://a.example.com:80",
        "http://127.0.0.1:65535",
        "http://[::1]",
        "http://[::1]:8080",
        "https://xn--bcher-kva.example",
        "chrome-extension://abcdefghijklmnop",
    ] {
        assert!(is_origin(origin), "{}", origin);
    }
    for origin in [
        "",
        "*",
        "null",
        "app.example.com",
        "//app.example.com",
        "://app.example.com",
        "https://",
        "https://app.example.com/",
        "https://app.example.com/path",
        "https://app.example.com?q",
        "https://user@app.example.com",
        "https://*.example.com",
        "https://App.example.com",
        "HTTPS://app.example.com",
        "https://bücher.example",
        "https://app.example.com:443",
        "http://app.example.com:80",
        "http://app.example.com:",
        "http://app.example.com:0",
        "http://app.example.com:080",
        "http://app.example.com:65536",
        "http://app.example.com:+80",
        "http://app.example.com:80:90",
        "http://[::1",
        "http://[]",
        "http://[::1]x",
        " https://app.example.com",
        "https://app.example.com, https://b.example.com",
    ] {
        assert!(!is_origin(origin), "{}", origin);
    }
}

/// An application's own list, from its configuration.
#[test]
fn origins_from_a_configuration() {
    let configured: Vec<String> = "https://a.example.com,https://b.example.com".split(',').map(String::from).collect();
    let app = app_with(Cors::origins(&configured));
    assert_eq!(allowed(&app.handle(from("https://b.example.com", Method::Get, "/"))), Some("https://b.example.com"));
}

#[test]
#[should_panic(expected = "CORS with credentials needs a list of origins: browsers refuse `*` with credentials")]
fn any_origin_with_credentials_is_refused() {
    Cors::any().credentials().add_to(&mut App::new());
}

#[test]
#[should_panic(expected = "CORS with credentials needs each header by its name: browsers take `*` for a header called `*` then")]
fn any_header_with_credentials_is_refused() {
    Cors::origins(&[PAGE]).headers(&["*"]).credentials().add_to(&mut App::new());
}

#[test]
#[should_panic(expected = "CORS with credentials needs each header by its name: browsers take `*` for a header called `*` then")]
fn exposing_any_header_with_credentials_is_refused() {
    Cors::origins(&[PAGE]).credentials().expose(&["*"]).add_to(&mut App::new());
}

#[test]
#[should_panic(expected = "a browser sends no such Origin, so it would never match: \"https://app.example.com/\"")]
fn an_origin_with_a_slash_is_refused() {
    let _ = Cors::origins(&["https://app.example.com/"]);
}

#[test]
#[should_panic(expected = "a CORS header's name has to be a token: \"X-One, X-Two\"")]
fn two_headers_in_one_name_are_refused() {
    let _ = Cors::any().headers(&["X-One, X-Two"]);
}
