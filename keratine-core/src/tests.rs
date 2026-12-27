use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::date::http_date;
use crate::*;

fn hello_app() -> App {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    app.get("/todos/{id}", |req: &Request| Ok(Response::text(format!("todo {}", req.path_param_i64("id")?))));
    app.get("/todos/new", |_: &Request| Ok(Response::text("form")));
    app.post("/todos", |req: &Request| {
        let body = req.body_json()?;
        let title = body.str_field("title").map_err(|e| HttpError::bad_request(e.message()))?;
        Ok(Response::json_value(&Json::object().with("title", title)).with_status(Status::CREATED))
    });
    app.get("/files/*", |req: &Request| Ok(Response::text(req.path_param("*")?.to_string())));
    app.get("/search", |req: &Request| {
        let page = req.param_i64("page")?.unwrap_or(1);
        Ok(Response::text(format!("{} {}", req.require_param("q")?, page)))
    });
    app.get("/boom", |_: &Request| Err(HttpError::internal("secret detail")));
    app
}

fn get(app: &App, target: &str) -> Response {
    app.handle(Request::new(Method::Get, target))
}

#[test]
fn routes_with_path_parameters() {
    let app = hello_app();
    let response = get(&app, "/hello/silk%20road");
    assert_eq!(response.status(), Status::OK);
    assert_eq!(response.body_text(), "Hello, silk road");
    assert_eq!(response.header("content-type"), Some("text/plain; charset=utf-8"));
}

#[test]
fn a_literal_segment_beats_a_parameter() {
    let app = hello_app();
    assert_eq!(get(&app, "/todos/new").body_text(), "form");
    assert_eq!(get(&app, "/todos/7").body_text(), "todo 7");
    assert_eq!(get(&app, "/todos/x").status(), Status::NOT_FOUND);
}

fn ok(_: &Request) -> HandlerResult {
    Ok(Response::text("ok"))
}

#[test]
#[should_panic(expected = "two GET routes match the same paths, so the second would never run: /todos/{id} and /todos/{name}")]
fn a_second_route_with_other_names_panics() {
    App::new().get("/todos/{id}", ok).get("/users/{id}", ok).get("/todos/{name}", ok);
}

#[test]
#[should_panic(expected = "two POST routes match the same paths, so the second would never run: /api/todos and /api/todos")]
fn a_path_registered_twice_panics() {
    App::new().post("/api/todos", ok).path("/api", |api| {
        api.post("/todos", ok);
    });
}

#[test]
#[should_panic(expected = "two GET routes match the same paths, so the second would never run: /{user}/files/* and /{owner}/files/*")]
fn a_second_wildcard_in_the_same_place_panics() {
    App::new().get("/{user}/files/*", ok).get("/{owner}/files/*", ok);
}

#[test]
#[should_panic(expected = "'id' names two parameters of a path pattern: /a/{id}/b/{id}")]
fn a_name_given_twice_in_a_pattern_panics() {
    App::new().get("/a/{id}/b/{id}", ok);
}

#[test]
#[should_panic(expected = "'*' names two parameters of a path pattern: /{*}/*")]
fn a_parameter_named_as_the_wildcard_beside_it_panics() {
    App::new().get("/{*}/*", ok);
}

#[test]
fn routes_that_differ_in_method_or_shape_register() {
    let mut app = App::new();
    // Each matches a path that another matches too, or has another's text in another place.
    for pattern in ["/{a}/{b}", "/todos/{id}", "/{kind}/new", "/todos/new", "/todos/*", "/todos/{id}/*", "/todos", "/todos/", "/{a}", "/*"] {
        let text = String::from(pattern);
        app.get(pattern, move |_: &Request| Ok(Response::text(text.clone())));
    }
    app.post("/todos/{id}", ok);
    for (target, route) in [
        ("/todos/new", "/todos/new"),
        ("/todos/7", "/todos/{id}"),
        ("/users/new", "/{kind}/new"),
        ("/users/7", "/{a}/{b}"),
        ("/todos/7/a", "/todos/{id}/*"),
        ("/todos", "/todos"),
        ("/users", "/{a}"),
        ("/users/7/a", "/*"),
    ] {
        assert_eq!(get(&app, target).body_text(), route, "{}", target);
    }
}

#[test]
fn a_wildcard_takes_the_rest() {
    let app = hello_app();
    assert_eq!(get(&app, "/files/a/b.txt").body_text(), "a/b.txt");
    assert_eq!(get(&app, "/files").status(), Status::NOT_FOUND);
}

#[test]
fn missing_routes_and_methods() {
    let app = hello_app();
    assert_eq!(get(&app, "/nothing").status(), Status::NOT_FOUND);
    let response = app.handle(Request::new(Method::Delete, "/todos/1"));
    assert_eq!(response.status(), Status::METHOD_NOT_ALLOWED);
    assert_eq!(response.header("Allow"), Some("GET, HEAD"));
    let options = app.handle(Request::new(Method::Options, "/todos"));
    assert_eq!(options.status(), Status::NO_CONTENT);
    assert_eq!(options.header("Allow"), Some("POST"));
}

#[test]
fn head_falls_back_to_get() {
    let app = hello_app();
    let response = app.handle(Request::new(Method::Head, "/hello/x"));
    assert_eq!(response.status(), Status::OK);
}

#[test]
fn a_head_route_registers_beside_get_and_overrides_it() {
    // In either order, and whatever the parameters are called.
    let mut app = App::new();
    app.get("/a/{id}", ok).route(Method::Head, "/a/{name}", |_: &Request| Ok(Response::no_content()));
    app.route(Method::Head, "/b", |_: &Request| Ok(Response::no_content())).get("/b", ok);
    for target in ["/a/1", "/b"] {
        assert_eq!(app.handle(Request::new(Method::Head, target)).status(), Status::NO_CONTENT);
        assert_eq!(get(&app, target).status(), Status::OK);
    }
}

#[test]
fn json_bodies_in_and_out() {
    let app = hello_app();
    let request = Request::new(Method::Post, "/todos").with_json(&Json::object().with("title", "write"));
    let response = app.handle(request);
    assert_eq!(response.status(), Status::CREATED);
    assert_eq!(response.body_text(), r#"{"title":"write"}"#);

    let broken = app.handle(Request::new(Method::Post, "/todos").with_body("{oops"));
    assert_eq!(broken.status(), Status::BAD_REQUEST);
    assert!(broken.body_text().starts_with("the body is not JSON"));
}

struct Titled(String);

impl FromJson for Titled {
    fn from_json(json: &Json) -> Result<Titled, JsonError> {
        Ok(Titled(json.str_field("title")?))
    }
}

#[test]
fn a_body_read_as_a_type_says_where_it_is_wrong() {
    let mut app = App::new();
    app.post("/all", |req: &Request| {
        let all: Vec<Titled> = req.body_as()?;
        Ok(Response::text(all.iter().map(|one| one.0.as_str()).collect::<Vec<_>>().join(",")))
    });
    app.post("/one", |req: &Request| Ok(Response::text(req.body_as::<Titled>()?.0)));
    let post = |target: &str, body: &str| {
        let response = app.handle(Request::new(Method::Post, target).with_header("Accept", "application/json").with_body(body));
        (response.status(), response.body_text().to_string())
    };
    assert_eq!(post("/all", r#"[{"title":"a"},{"title":"b"}]"#), (Status::OK, "a,b".to_string()));
    let (status, body) = post("/all", r#"[{"title":"a"},{"title":"b"},{"title":3}]"#);
    assert_eq!(status, Status::BAD_REQUEST);
    assert_eq!(Json::parse(&body).unwrap().str_field("error").unwrap(), "field '[2].title' is not a string");
    let (status, body) = post("/one", r#"{"title":3}"#);
    assert_eq!(status, Status::BAD_REQUEST);
    assert_eq!(Json::parse(&body).unwrap().str_field("error").unwrap(), "field 'title' is not a string");
}

/// An application's own type of parameter, whose error says what it takes.
#[derive(Debug, PartialEq)]
enum Sort {
    Name,
    Date,
}

impl std::str::FromStr for Sort {
    type Err = String;

    fn from_str(text: &str) -> Result<Sort, String> {
        match text {
            "name" => Ok(Sort::Name),
            "date" => Ok(Sort::Date),
            _ => Err(String::from("it is name or date")),
        }
    }
}

/// The status and the message of the error in `result`.
fn refused<T>(result: Result<T, HttpError>) -> (Status, String) {
    match result {
        Ok(_) => panic!("it was read"),
        Err(error) => (error.status(), error.message().to_string()),
    }
}

fn bad(message: &str) -> (Status, String) {
    (Status::BAD_REQUEST, String::from(message))
}

#[test]
fn a_typed_parameter_is_present_missing_or_wrong() {
    let query = Request::new(Method::Get, "/?done=true&page=+7+&sort=date&ratio=0.5&low=-1&high=4294967296&none=&bad=maybe");
    let form = Request::new(Method::Post, "/").with_form(&[
        ("done", "true"),
        ("page", " 7 "),
        ("sort", "date"),
        ("ratio", "0.5"),
        ("low", "-1"),
        ("high", "4294967296"),
        ("none", ""),
        ("bad", "maybe"),
    ]);
    for req in [query, form] {
        assert_eq!(req.param_as::<bool>("done").unwrap(), Some(true));
        assert_eq!(req.param_as::<u32>("page").unwrap(), Some(7));
        assert_eq!(req.param_as::<Sort>("sort").unwrap(), Some(Sort::Date));
        assert_eq!(req.param_as::<f64>("ratio").unwrap(), Some(0.5));
        assert_eq!(req.param_as::<bool>("missing").unwrap(), None);
        assert_eq!(refused(req.param_as::<bool>("bad")), bad("parameter 'bad' is not valid: provided string was not `true` or `false`"));
        assert_eq!(refused(req.param_as::<u32>("bad")), bad("parameter 'bad' is not valid: invalid digit found in string"));
        assert_eq!(refused(req.param_as::<u32>("low")), bad("parameter 'low' is not valid: invalid digit found in string"));
        assert_eq!(refused(req.param_as::<u32>("high")), bad("parameter 'high' is not valid: number too large to fit in target type"));
        assert_eq!(refused(req.param_as::<u32>("none")), bad("parameter 'none' is not valid: cannot parse integer from empty string"));
        assert_eq!(refused(req.param_as::<Sort>("bad")), bad("parameter 'bad' is not valid: it is name or date"));

        assert_eq!(req.require_param_as::<bool>("done").unwrap(), true);
        assert_eq!(req.require_param_as::<u32>("page").unwrap(), 7);
        assert_eq!(refused(req.require_param_as::<bool>("missing")), bad("missing parameter 'missing'"));
        assert_eq!(refused(req.require_param_as::<Sort>("bad")), bad("parameter 'bad' is not valid: it is name or date"));
    }
}

#[test]
fn a_typed_path_parameter_is_present_missing_or_wrong() {
    let mut app = App::new();
    app.get("/pages/{page}", |req: &Request| Ok(Response::text(format!("{}", req.path_param_as::<u32>("page")?))));
    app.get("/by/{sort}", |req: &Request| {
        let sort: Sort = req.path_param_as("sort")?;
        Ok(Response::text(format!("{:?}", sort)))
    });
    app.get("/bug/{page}", |req: &Request| Ok(Response::text(format!("{}", req.path_param_as::<u32>("pages")?))));
    assert_eq!(get(&app, "/pages/7").body_text(), "7");
    assert_eq!(get(&app, "/by/name").body_text(), "Name");
    for wrong in ["/pages/x", "/pages/-1", "/pages/4294967296", "/pages/%207", "/by/size"] {
        assert_eq!(get(&app, wrong).status(), Status::NOT_FOUND, "{}", wrong);
    }
    assert!(get(&app, "/pages/x").body_text().contains("'x' is not a valid page"));
    assert_eq!(get(&app, "/bug/7").status(), Status::INTERNAL_SERVER_ERROR);
}

#[test]
fn parameters_from_query_and_form() {
    let app = hello_app();
    assert_eq!(get(&app, "/search?q=a+b&page=3").body_text(), "a b 3");
    assert_eq!(get(&app, "/search?q=x").body_text(), "x 1");
    assert_eq!(get(&app, "/search").status(), Status::BAD_REQUEST);
    assert_eq!(get(&app, "/search?q=x&page=two").status(), Status::BAD_REQUEST);
    let form = Request::new(Method::Get, "/search").with_form(&[("q", "from form")]);
    assert_eq!(app.handle(form).body_text(), "from form 1");
}

#[test]
fn a_multipart_form_gives_its_parts_and_its_texts_as_parameters() {
    let form = Form::new()
        .with_text("title", "고양이")
        .with_text("page", " 7 ")
        .with_text("tag", "a")
        .with_text("tag", "b")
        .with_file("photo", "../a \"cat\".png", "image/png", vec![0, 255, 13, 10])
        .with_file("notes", "notes.txt", "text/plain", "text");
    let req = Request::new(Method::Post, "/?tag=query").with_multipart(&form);
    let parts = req.multipart().unwrap();
    assert_eq!(parts.len(), 6);
    assert_eq!(parts[4].name(), "photo");
    assert_eq!(parts[4].filename().as_deref(), Some("../a \"cat\".png"));
    assert_eq!(parts[4].content_type(), Some("image/png"));
    assert_eq!(parts[4].content(), &[0, 255, 13, 10]);

    assert_eq!(req.form_param("title").as_deref(), Some("고양이"));
    assert_eq!(req.require_param_as::<u32>("page").unwrap(), 7);
    assert_eq!(req.form_params("tag"), ["a", "b"]);
    assert_eq!(req.param("tag").as_deref(), Some("query"));
    // A file is no text, even one whose bytes are.
    assert_eq!(req.form_param("photo"), None);
    assert_eq!(req.form_param("notes"), None);
}

#[test]
fn a_body_that_is_no_multipart_form_is_a_400_that_says_why() {
    let error = Request::new(Method::Post, "/").with_form(&[("a", "b")]).multipart().unwrap_err();
    assert_eq!(error.status(), Status::BAD_REQUEST);
    assert_eq!(error.message(), "the body is not a multipart form: the content type is not multipart/form-data");
    assert_eq!(Request::new(Method::Post, "/").multipart().unwrap_err().status(), Status::BAD_REQUEST);

    let cut = Request::new(Method::Post, "/")
        .with_header("Content-Type", "multipart/form-data; boundary=b")
        .with_body("--b\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\ntext");
    let error = cut.multipart().unwrap_err();
    assert_eq!(error.status(), Status::BAD_REQUEST);
    assert_eq!(error.message(), "the body is not a multipart form: part 1: the body ends before its closing boundary");
    assert_eq!(cut.form_param("a"), None);
}

#[test]
fn server_errors_hide_their_message() {
    let app = hello_app();
    let response = get(&app, "/boom");
    assert_eq!(response.status(), Status::INTERNAL_SERVER_ERROR);
    assert_eq!(response.body_text(), "Internal Server Error");
    let json = app.handle(Request::new(Method::Get, "/nothing").with_header("Accept", "application/json"));
    assert_eq!(json.body_text(), r#"{"status":404,"error":"no route for /nothing"}"#);
}

/// `/me` fails with a header that is set twice and the page's own type, `/name` with a code, `/full` with a code and a
/// `Retry-After` in a 503, and `/nul` with a header that can't be sent.
fn failing_app() -> App {
    let mut app = App::new();
    app.get("/me", |_: &Request| {
        let error = HttpError::unauthorized("log in first").with_header("WWW-Authenticate", "Basic");
        Err(error.with_header("www-authenticate", "Bearer realm=\"todos\"").with_header("Content-Type", "text/csv"))
    });
    app.get("/name", |_: &Request| Err(HttpError::conflict("that name is taken").with_code("name_taken")));
    app.get("/full", |_: &Request| {
        Err(HttpError::new(Status::SERVICE_UNAVAILABLE, "secret detail").with_code("try_later").with_header("Retry-After", "5"))
    });
    app.get("/nul", |_: &Request| Err(HttpError::bad_request("no").with_header("X-Nul", "secret\0").with_header("X-Fine", "yes")));
    app
}

fn get_json(app: &App, target: &str) -> Response {
    app.handle(Request::new(Method::Get, target).with_header("Accept", "application/json"))
}

#[test]
fn an_errors_headers_go_on_the_default_page() {
    let app = failing_app();
    let text = get(&app, "/me");
    assert_eq!((text.status(), text.body_text().as_str()), (Status::UNAUTHORIZED, "log in first"));
    let json = get_json(&app, "/me");
    assert_eq!(json.body_text(), r#"{"status":401,"error":"log in first"}"#);
    for (response, content_type) in [(text, "text/plain; charset=utf-8"), (json, "application/json")] {
        // RFC 9110, 15.5.2: a 401 has to have one.
        assert_eq!(response.headers().get_all("WWW-Authenticate"), vec!["Bearer realm=\"todos\""]);
        // The page's own field stays.
        assert_eq!(response.headers().get_all("Content-Type"), vec![content_type]);
    }
    assert_eq!(get(&app, "/full").header("Retry-After"), Some("5"));
}

#[test]
fn an_errors_headers_go_on_the_applications_page() {
    let mut app = failing_app();
    app.on_error(|_: &Request, error: &HttpError| {
        let page = Response::html(format!("<p>{}", error.code().unwrap_or("-"))).with_status(error.status());
        if error.status() == Status::SERVICE_UNAVAILABLE { page.with_header("retry-after", "60") } else { page }
    });
    let me = get(&app, "/me");
    assert_eq!((me.status(), me.body_text().as_str()), (Status::UNAUTHORIZED, "<p>-"));
    assert_eq!(me.header("WWW-Authenticate"), Some("Bearer realm=\"todos\""));
    assert_eq!(me.headers().get_all("Content-Type"), vec!["text/html; charset=utf-8"]);
    assert_eq!(get(&app, "/name").body_text(), "<p>name_taken");
    // One that the page set, whatever the case of its name, isn't set again.
    let full = get(&app, "/full");
    assert_eq!((full.body_text().as_str(), full.headers().get_all("Retry-After")), ("<p>try_later", vec!["60"]));
}

#[test]
fn an_errors_code_is_in_the_default_json() {
    let app = failing_app();
    assert_eq!(get_json(&app, "/name").body_text(), r#"{"status":409,"error":"that name is taken","code":"name_taken"}"#);
    // A 5xx's code is for the client too, and its message still isn't.
    assert_eq!(get_json(&app, "/full").body_text(), r#"{"status":503,"error":"Service Unavailable","code":"try_later"}"#);
    assert_eq!(get(&app, "/name").body_text(), "that name is taken");
}

#[test]
fn filters_run_around_handlers() {
    let mut app = hello_app();
    app.path("/todos", |todos| {
        todos.before(|req: &Request| {
            if req.header("Authorization").is_none() { Ok(Some(Response::text("login first").with_status(Status::UNAUTHORIZED))) } else { Ok(None) }
        });
    });
    app.after(|_: &Request, response: Response| response.with_header("X-Frame-Options", "DENY"));
    let refused = get(&app, "/todos/1");
    assert_eq!(refused.status(), Status::UNAUTHORIZED);
    assert_eq!(refused.header("X-Frame-Options"), Some("DENY"));
    let allowed = app.handle(Request::new(Method::Get, "/todos/1").with_header("Authorization", "yes"));
    assert_eq!(allowed.body_text(), "todo 1");
    assert_eq!(get(&app, "/hello/a").status(), Status::OK);
}

/// Records what each request's observer saw, as `started METHOD PATH` and `finished STATUS ROUTE ERROR`.
#[derive(Clone)]
struct Watcher {
    seen: Arc<Mutex<Vec<String>>>,
}

impl RequestObserver for Watcher {
    fn started(&self, request: &Request) {
        self.seen.lock().unwrap().push(format!("started {} {}", request.method(), request.path()));
    }

    fn finished(&self, _request: &Request, outcome: &Outcome<'_>) {
        let route = outcome.route.unwrap_or("-");
        let error = match outcome.error {
            Some(error) => error.message().to_string(),
            None => "-".to_string(),
        };
        self.seen.lock().unwrap().push(format!("finished {} {} {}", outcome.response.status().code(), route, error));
    }

    fn refused(&self, refused: &Refused<'_>) {
        let method = match refused.method {
            Some(method) => method.as_str().to_string(),
            None => "-".to_string(),
        };
        let peer_is_local = refused.peer.starts_with("127.0.0.1:");
        self.seen.lock().unwrap().push(format!("refused {} {} {} {}", refused.status.code(), method, refused.target.unwrap_or("-"), peer_is_local));
    }
}

#[test]
fn observers_see_the_route_and_the_error() {
    let watcher = Watcher { seen: Arc::new(Mutex::new(Vec::new())) };
    let mut app = hello_app();
    app.path("/api", |api| {
        api.get("/items/{id}", |req: &Request| Ok(Response::text(req.path_param("id")?.to_string())));
    });
    app.path("/private", |private| {
        private.before(|_: &Request| Ok(Some(Response::text("no").with_status(Status::FORBIDDEN))));
    });
    app.after(|_: &Request, response: Response| response.with_status(Status::ACCEPTED));
    app.observe(watcher.clone());

    get(&app, "/api/items/7");
    get(&app, "/boom");
    get(&app, "/nowhere");
    get(&app, "/private/x");
    app.handle(Request::new(Method::Delete, "/hello/x"));

    let seen = watcher.seen.lock().unwrap().clone();
    let expected: Vec<String> = [
            "started GET /api/items/7",
            "finished 202 /api/items/{id} -",
            "started GET /boom",
            "finished 202 /boom secret detail",
            "started GET /nowhere",
            "finished 202 - no route for /nowhere",
            "started GET /private/x",
            "finished 202 - -",
            "started DELETE /hello/x",
            "finished 202 - DELETE is not allowed here",
    ]
    .iter()
    .map(|line: &&str| line.to_string())
    .collect();
    assert_eq!(seen, expected);
}

/// A login check as an application writes it, whose error a filter passes on with `?`.
fn user_of(req: &Request) -> Result<String, HttpError> {
    req.cookie("user").ok_or_else(|| HttpError::unauthorized("log in first"))
}

#[test]
fn a_filter_s_error_goes_to_on_error_the_after_filters_and_the_observers() {
    let watcher = Watcher { seen: Arc::new(Mutex::new(Vec::new())) };
    let mut app = hello_app();
    app.before(|req: &Request| {
        let user = user_of(req)?;
        if user == "guest" { Ok(Some(Response::redirect("/welcome"))) } else { Ok(None) }
    });
    app.after(|_: &Request, response: Response| response.with_header("X-Frame-Options", "DENY"));
    app.on_error(|_: &Request, error: &HttpError| Response::text(format!("page: {}", error.message())).with_status(error.status()));
    app.observe(watcher.clone());

    let refused = get(&app, "/hello/a");
    assert_eq!(refused.status(), Status::UNAUTHORIZED);
    assert_eq!(refused.body_text(), "page: log in first");
    assert_eq!(refused.header("X-Frame-Options"), Some("DENY"));
    let guest = app.handle(Request::new(Method::Get, "/hello/a").with_header("Cookie", "user=guest"));
    assert_eq!(guest.header("Location"), Some("/welcome"));
    let allowed = app.handle(Request::new(Method::Get, "/hello/a").with_header("Cookie", "user=ann"));
    assert_eq!(allowed.body_text(), "Hello, a");

    let seen = watcher.seen.lock().unwrap().clone();
    let finished: Vec<&str> = seen.iter().filter(|line| line.starts_with("finished")).map(|line| line.as_str()).collect();
    assert_eq!(finished, vec!["finished 401 - log in first", "finished 302 - -", "finished 200 /hello/{name} -"]);
}

#[derive(Clone, Debug)]
struct User {
    name: String,
    is_admin: bool,
}

/// An application's users by their sessions' tokens, which counts its lookups as a table's log would.
#[derive(Clone)]
struct Users {
    lookups: Arc<Mutex<usize>>,
}

impl Users {
    fn new() -> Users {
        Users { lookups: Arc::new(Mutex::new(0)) }
    }

    fn by_session(&self, token: &str) -> Result<Option<User>, StoreError> {
        *self.lookups.lock().unwrap() += 1;
        match token {
            "a1" => Ok(Some(User { name: String::from("ann"), is_admin: true })),
            "b2" => Ok(Some(User { name: String::from("bob"), is_admin: false })),
            "broken" => Err(StoreError),
            _ => Ok(None),
        }
    }

    fn lookups(&self) -> usize {
        *self.lookups.lock().unwrap()
    }
}

/// The guard of a route, over the application's own store, as a handler is over its repository.
fn current_user(users: &Users) -> impl Fn(&Request) -> Result<User, HttpError> + Send + Sync + 'static {
    let users = users.clone();
    move |req: &Request| {
        let token = req.cookie("session").ok_or_else(|| HttpError::unauthorized("log in first"))?;
        users.by_session(&token)?.ok_or_else(|| HttpError::unauthorized("log in again"))
    }
}

fn get_as(app: &App, target: &str, token: &str) -> Response {
    app.handle(Request::new(Method::Get, target).with_header("Cookie", &format!("session={}", token)))
}

#[test]
fn a_guarded_handler_gets_what_its_guard_found() {
    let users = Users::new();
    let runs = Arc::new(Mutex::new(0));
    let watcher = Watcher { seen: Arc::new(Mutex::new(Vec::new())) };
    let mut app = App::new();
    let counted = runs.clone();
    app.path("/api", |api| {
        api.get("/me", guarded(current_user(&users), move |_: &Request, user: User| {
            *counted.lock().unwrap() += 1;
            Ok(Response::text(user.name))
        }));
    });
    app.on_error(|_: &Request, error: &HttpError| Response::text(format!("page: {}", error.message())).with_status(error.status()));
    app.observe(watcher.clone());

    assert_eq!(get_as(&app, "/api/me", "a1").body_text(), "ann");
    assert_eq!(get_as(&app, "/api/me", "b2").body_text(), "bob");
    assert_eq!((users.lookups(), *runs.lock().unwrap()), (2, 2));

    // Refused by the guard: the page is `on_error`'s, and the handler didn't run.
    let stranger = get(&app, "/api/me");
    assert_eq!((stranger.status(), stranger.body_text()), (Status::UNAUTHORIZED, String::from("page: log in first")));
    let expired = get_as(&app, "/api/me", "old");
    assert_eq!((expired.status(), expired.body_text()), (Status::UNAUTHORIZED, String::from("page: log in again")));
    assert_eq!(get_as(&app, "/api/me", "broken").status(), Status::INTERNAL_SERVER_ERROR);
    assert_eq!((users.lookups(), *runs.lock().unwrap()), (4, 2));

    // The route did run, so an observer has it with the guard's error.
    let seen = watcher.seen.lock().unwrap().clone();
    assert_eq!(seen[5], "finished 401 /api/me log in first");
}

/// A handler by its name, which can't be registered without a guard that gives its user.
fn rename(req: &Request, user: User) -> HandlerResult {
    Ok(Response::text(format!("{} renames {}", user.name, req.path_param("id")?)))
}

#[test]
fn two_guards_give_a_tuple() {
    let users = Users::new();
    let mut app = App::new();
    app.post("/items/{id}", guarded(current_user(&users), rename));
    let user = current_user(&users);
    let admin_and_item = move |req: &Request| {
        let user = user(req)?;
        if !user.is_admin {
            return Err(HttpError::forbidden("for administrators"));
        }
        Ok((user, req.path_param_i64("id")?))
    };
    app.delete("/items/{id}", guarded(admin_and_item, |_: &Request, (user, item): (User, i64)| {
        Ok(Response::text(format!("{} deletes {}", user.name, item)))
    }));

    let renamed = app.handle(Request::new(Method::Post, "/items/7").with_header("Cookie", "session=b2"));
    assert_eq!(renamed.body_text(), "bob renames 7");
    let delete = |target: &str, token: &str| app.handle(Request::new(Method::Delete, target).with_header("Cookie", &format!("session={}", token)));
    assert_eq!(delete("/items/7", "a1").body_text(), "ann deletes 7");
    assert_eq!(delete("/items/7", "b2").status(), Status::FORBIDDEN);
    assert_eq!(delete("/items/x", "a1").status(), Status::NOT_FOUND);
    assert_eq!(users.lookups(), 4);
}

/// State that handlers share and change, as a repository is.
#[derive(Clone)]
struct Names(Arc<Mutex<Vec<String>>>);

fn count_names(names: &Names, _: &Request) -> HandlerResult {
    Ok(Response::text(format!("{}", names.0.lock().unwrap().len())))
}

/// A handler with its state and what a guard found.
fn add_name(names: &Names, req: &Request, user: User) -> HandlerResult {
    let name = req.path_param("name")?;
    names.0.lock().unwrap().push(String::from(name));
    Ok(Response::text(format!("{} adds {}", user.name, name)))
}

/// A guard whose store is its state.
fn session_user(users: &Users, req: &Request) -> Result<User, HttpError> {
    let token = req.cookie("session").ok_or_else(|| HttpError::unauthorized("log in first"))?;
    users.by_session(&token)?.ok_or_else(|| HttpError::unauthorized("log in again"))
}

#[test]
fn a_handler_gets_its_state_as_a_function_and_as_a_closure() {
    let names = Names(Arc::new(Mutex::new(vec![String::from("ann")])));
    let mut app = App::new();
    app.path("/names", |api| {
        api.get("/", with(&names, count_names));
        api.get("/{at}", with(&names, |names: &Names, req: &Request| {
            let at = req.path_param_i64("at")?;
            let names = names.0.lock().unwrap();
            let name = usize::try_from(at).ok().and_then(|at| names.get(at)).ok_or_else(|| HttpError::not_found("no such name"))?;
            Ok(Response::text(name.clone()))
        }));
    });
    // Two pieces of state are a tuple.
    app.get("/greeting", with(&(names.clone(), String::from("hello")), |(names, word): &(Names, String), _: &Request| {
        Ok(Response::text(format!("{} {}", word, names.0.lock().unwrap().join(" "))))
    }));

    assert_eq!(get(&app, "/names").body_text(), "1");
    names.0.lock().unwrap().push(String::from("bob"));
    assert_eq!(get(&app, "/names").body_text(), "2");
    assert_eq!(get(&app, "/names/1").body_text(), "bob");
    assert_eq!(get(&app, "/names/2").status(), Status::NOT_FOUND);
    assert_eq!(get(&app, "/names/x").status(), Status::NOT_FOUND);
    assert_eq!(get(&app, "/greeting").body_text(), "hello ann bob");
}

#[test]
fn state_goes_with_a_guard() {
    let users = Users::new();
    let names = Names(Arc::new(Mutex::new(Vec::new())));
    let mut app = App::new();
    app.post("/names/{name}", guarded(with(&users, session_user), with(&names, add_name)));
    app.get("/names", guarded(current_user(&users), with(&names, |names: &Names, _: &Request, user: User| {
        Ok(Response::text(format!("{} of {}", names.0.lock().unwrap().len(), user.name)))
    })));

    let added = app.handle(Request::new(Method::Post, "/names/cho").with_header("Cookie", "session=a1"));
    assert_eq!(added.body_text(), "ann adds cho");
    assert_eq!(get_as(&app, "/names", "b2").body_text(), "1 of bob");
    // Refused by the guard, so the handler didn't touch its state.
    assert_eq!(app.handle(Request::new(Method::Post, "/names/dan")).status(), Status::UNAUTHORIZED);
    assert_eq!(names.0.lock().unwrap().len(), 1);
    assert_eq!(users.lookups(), 2);
}

#[test]
fn filters_take_state_too() {
    let names = Names(Arc::new(Mutex::new(Vec::new())));
    let mut app = App::new();
    app.before(with(&names, |names: &Names, req: &Request| {
        names.0.lock().unwrap().push(String::from(req.path()));
        Ok(None)
    }));
    app.after(with(&names, |names: &Names, _: &Request, response: Response| {
        response.with_header("X-Seen", &format!("{}", names.0.lock().unwrap().len()))
    }));
    app.get("/", |_: &Request| Ok(Response::text("ok")));

    assert_eq!(get(&app, "/").header("X-Seen"), Some("1"));
    assert_eq!(get(&app, "/nowhere").header("X-Seen"), Some("2"));
}

/// An error of a crate below the application, as `DbError` is.
#[derive(Debug)]
struct StoreError;

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no such table: session")
    }
}

impl std::error::Error for StoreError {}

#[test]
fn a_filter_s_other_error_is_a_500_that_is_logged_and_hidden() {
    use kera_log::Logger;
    fn session() -> Result<Option<Response>, StoreError> {
        Err(StoreError)
    }
    let memory = Captured::new("%-5level %logger %msg");
    let mut app = hello_app();
    app.before(|_: &Request| Ok(session()?));
    app.logger(Logger::builder().appender(memory.clone()).build());
    let response = get(&app, "/hello/a");
    assert_eq!(response.status(), Status::INTERNAL_SERVER_ERROR);
    assert_eq!(response.body_text(), "Internal Server Error");
    assert_eq!(memory.lines(), vec!["ERROR keratine.app keratine: GET /hello/a failed with 500: no such table: session"]);
}

#[test]
fn groups_prefix_their_routes() {
    let mut app = App::new();
    app.path("/api", |api| {
        api.get("/", |_: &Request| Ok(Response::text("root")));
        api.path("/v1", |v1| {
            v1.get("/ping", |_: &Request| Ok(Response::text("pong")));
        });
    });
    assert_eq!(get(&app, "/api").body_text(), "root");
    assert_eq!(get(&app, "/api/v1/ping").body_text(), "pong");
}

#[test]
fn a_prefix_and_a_path_join_with_one_slash() {
    let mut app = App::new();
    app.path("/", |root| {
        root.get("/", |_: &Request| Ok(Response::text("root")));
        root.get("/nested", |_: &Request| Ok(Response::text("nested")));
        root.path("/deep/", |deep| {
            deep.get("/", |_: &Request| Ok(Response::text("deep")));
            deep.get("/x", |_: &Request| Ok(Response::text("deep x")));
        });
    });
    app.path("/api/", |api| {
        api.get("/", |_: &Request| Ok(Response::text("api")));
        api.get("/x", |_: &Request| Ok(Response::text("api x")));
        api.get("y", |_: &Request| Ok(Response::text("api y")));
        // A slash that ends a route's own path is another path, as it is with no prefix.
        api.get("/z/", |_: &Request| Ok(Response::text("api z")));
        api.path("/", |same| {
            same.get("/w", |_: &Request| Ok(Response::text("api w")));
        });
        api.path("/secret/", |secret| {
            secret.before(|_: &Request| Ok(Some(Response::text("no").with_status(Status::FORBIDDEN))));
        });
        api.get("/secret/a", |_: &Request| Ok(Response::text("secret")));
    });
    for (target, body) in [
        ("/", "root"),
        ("/nested", "nested"),
        ("/deep", "deep"),
        ("/deep/x", "deep x"),
        ("/api", "api"),
        ("/api/x", "api x"),
        ("/api/y", "api y"),
        ("/api/z/", "api z"),
        ("/api/w", "api w"),
        ("/api/secret/a", "no"),
    ] {
        assert_eq!(get(&app, target).body_text(), body, "{}", target);
    }
    assert_eq!(get(&app, "/api/z").status(), Status::NOT_FOUND);
}

/// Refuses a request that has no `X-Key`.
fn keyed(req: &Request) -> BeforeResult {
    if req.header("X-Key").is_some() { Ok(None) } else { Err(HttpError::unauthorized("no key")) }
}

/// The paths that a group at `/api` is for, however they are written, and those that only look like them.
const UNDER_API: [&str; 16] = [
    "/api", "/api/", "/api?q=1", "/api/x", "/api/x/", "/api/outside", "/api/nothing", "/api//x", "/%61pi", "/%61%70%69/", "/a%70i/x", "/%61pi/nothing",
    "/api%2Fx", "/api%2fnothing", "/api%2F", "/api/%ZZ",
];
const OUTSIDE_API: [&str; 10] = ["/", "/apiary", "/apiary/x", "/ap", "/API", "/other/api", "/other%2Fapi", "/%2561pi", "/api%20", "/api%ZZ"];

#[test]
fn a_group_s_before_guards_its_prefix_and_every_path_under_it() {
    for prefix in ["/api", "/api/"] {
        let mut app = App::new();
        app.get("/", ok).get("/apiary", ok).get("/api/outside", ok);
        app.path(prefix, |api| {
            api.get("/", ok).get("/x", ok);
            api.before(keyed);
        });
        for target in UNDER_API {
            assert_eq!(get(&app, target).status(), Status::UNAUTHORIZED, "{}", target);
        }
        for method in [Method::Head, Method::Post, Method::Options] {
            assert_eq!(app.handle(Request::new(method, "/api/x")).status(), Status::UNAUTHORIZED, "{}", method);
        }
        for target in OUTSIDE_API {
            let expected = if target == "/" || target == "/apiary" { Status::OK } else { Status::NOT_FOUND };
            assert_eq!(get(&app, target).status(), expected, "{}", target);
        }
        for (target, status) in [("/api", Status::OK), ("/%61pi/x", Status::OK), ("/api/outside", Status::OK), ("/api/nothing", Status::NOT_FOUND)] {
            assert_eq!(app.handle(Request::new(Method::Get, target).with_header("X-Key", "1")).status(), status, "{}", target);
        }
    }
}

#[test]
fn a_group_s_after_sees_its_prefix_and_every_path_under_it() {
    let mut app = App::new();
    app.get("/", ok).get("/apiary", ok).get("/api/outside", ok);
    app.path("/api", |api| {
        api.get("/", ok).get("/x", ok);
        api.after(|_: &Request, response: Response| response.with_header("X-Api", "1"));
    });
    for target in UNDER_API {
        assert_eq!(get(&app, target).header("X-Api"), Some("1"), "{}", target);
    }
    for target in OUTSIDE_API {
        assert_eq!(get(&app, target).header("X-Api"), None, "{}", target);
    }
}

#[test]
fn a_guard_runs_for_what_a_wildcard_beside_it_would_serve() {
    let mut app = App::new();
    app.get("/files/*", |req: &Request| Ok(Response::text(req.path_param("*")?.to_string())));
    app.path("/files/private", |private| {
        private.before(keyed);
    });
    for target in ["/files/private/a", "/files/private%2Fa", "/files/%70rivate%2fa", "/files%2Fprivate/a", "/files/private"] {
        assert_eq!(get(&app, target).status(), Status::UNAUTHORIZED, "{}", target);
    }
    assert_eq!(get(&app, "/files/public%2Fa").body_text(), "public/a");
}

#[test]
fn a_guard_runs_where_a_parameter_and_a_wildcard_both_have_an_encoded_slash() {
    let mut app = App::new();
    app.get("/{team}/files/*", |req: &Request| Ok(Response::text(format!("{} {}", req.path_param("team")?, req.path_param("*")?))));
    app.path("/{team}/files/private", |private| {
        private.before(keyed);
    });
    // The parameter takes its segment whole, and the wildcard gives its handler the rest with the slash in it.
    for target in ["/a/files/private/x", "/a%2Fb/files/private/x", "/a/files/private%2Fx", "/a%2Fb/files/private%2Fx", "/a%2Fb/files/%70rivate%2fx/%ZZ"] {
        assert_eq!(get(&app, target).status(), Status::UNAUTHORIZED, "{}", target);
    }
    assert_eq!(get(&app, "/a%2Fb/files/public%2Fx").body_text(), "a/b public/x");
}

#[test]
fn a_group_s_filters_take_parameters_in_its_prefix() {
    let mut app = App::new();
    app.path("/users/{id}", |user| {
        user.before(keyed);
    });
    app.path("/{tenant}/admin", |admin| {
        admin.before(keyed);
    });
    app.path("/static/*", |files| {
        files.before(keyed);
    });
    for target in ["/users/7", "/users/7/", "/users/7/x", "/users/a%2Fb", "/users/%ZZ", "/a/admin", "/a/admin/x", "/a%2Fadmin", "/a%2Fb/admin", "/static/a", "/static/a/b"] {
        assert_eq!(get(&app, target).status(), Status::UNAUTHORIZED, "{}", target);
    }
    for target in ["/users", "/users/", "/a/b", "/a/b/admin", "/admin", "/static"] {
        assert_eq!(get(&app, target).status(), Status::NOT_FOUND, "{}", target);
    }
}

#[test]
#[should_panic(expected = "a path pattern starts with '/': admin")]
fn a_filter_under_a_prefix_with_no_slash_panics() {
    App::new().path("admin", |admin| {
        admin.before(keyed);
    });
}

/// Each filter's name, in the order they ran.
#[derive(Clone)]
struct Ran {
    names: Arc<Mutex<Vec<&'static str>>>,
}

impl Ran {
    fn before(&self, name: &'static str) -> impl Fn(&Request) -> BeforeResult + Send + Sync + 'static {
        let names = self.names.clone();
        move |req: &Request| {
            names.lock().unwrap().push(name);
            if req.header("X-Stop") == Some(name) { Ok(Some(Response::text(name))) } else { Ok(None) }
        }
    }

    fn after(&self, name: &'static str) -> impl Fn(&Request, Response) -> Response + Send + Sync + 'static {
        let names = self.names.clone();
        move |_: &Request, response: Response| {
            names.lock().unwrap().push(name);
            response
        }
    }

    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.names.lock().unwrap())
    }
}

#[test]
fn an_outer_group_s_filters_run_around_an_inner_one_s() {
    let ran = Ran { names: Arc::new(Mutex::new(Vec::new())) };
    let mut app = App::new();
    // The inner ones first, so that the order comes from the prefixes and not from the code's.
    app.path("/api", |api| {
        api.path("/v1", |v1| {
            v1.get("/x", ok);
            v1.before(ran.before("v1")).after(ran.after("v1 after"));
        });
        api.before(ran.before("api")).after(ran.after("api after"));
        api.before(ran.before("api 2")).after(ran.after("api after 2"));
    });
    app.before(ran.before("app")).after(ran.after("app after"));
    app.before(ran.before("app 2")).after(ran.after("app after 2"));
    // A group of its own under the same prefix is as deep, wherever it is written.
    app.path("/api/v1", |v1| {
        v1.before(ran.before("v1 again")).after(ran.after("v1 after again"));
    });

    assert_eq!(get(&app, "/api/v1/x").body_text(), "ok");
    assert_eq!(
        ran.take(),
        vec![
            "app", "app 2", "api", "api 2", "v1", "v1 again", "v1 after", "v1 after again", "api after", "api after 2", "app after", "app after 2"
        ]
    );
    // One that answers ends the `before` filters, and the response still passes every `after` that is for the path.
    assert_eq!(app.handle(Request::new(Method::Get, "/api/v1/x").with_header("X-Stop", "api")).body_text(), "api");
    assert_eq!(ran.take(), vec!["app", "app 2", "api", "v1 after", "v1 after again", "api after", "api after 2", "app after", "app after 2"]);
    get(&app, "/api/v2");
    assert_eq!(ran.take(), vec!["app", "app 2", "api", "api 2", "api after", "api after 2", "app after", "app after 2"]);
    get(&app, "/apiary");
    assert_eq!(ran.take(), vec!["app", "app 2", "app after", "app after 2"]);
}

#[test]
fn cookies() {
    let request = Request::new(Method::Get, "/").with_header("Cookie", "a=1; session=xyz");
    assert_eq!(request.cookie("session"), Some("xyz".to_string()));
    let response = Response::text("").with_cookie(&Cookie::new("session", "abc").unwrap().max_age(60));
    assert_eq!(response.header("Set-Cookie"), Some("session=abc; Path=/; Max-Age=60; HttpOnly; SameSite=Lax"));
}

#[test]
fn cookie_text_is_checked() {
    // The signs of base64url with its padding, then RFC 6265's quoted form (4.1.1), an empty one, and each end of the
    // ranges of its cookie-octet.
    for value in ["", "eyJhbGciOiJIUzI1NiJ9.e30_-w==", "\"abc\"", "\"\"", "!#+-:<[]~"] {
        let response = Response::text("").with_cookie(&Cookie::new("session", value).unwrap());
        assert_eq!(response.header("Set-Cookie"), Some(format!("session={}; Path=/; HttpOnly; SameSite=Lax", value).as_str()));
    }
    for value in [
        "x; Domain=example.com", "s3cret;", "s3 cret", "s3cret\r", "s3\ncret", "s3\0cret", "s3\u{7f}cret", "s3,cret", "s3\\cret", "s3cr\u{e9}t",
        "\"", "\"s3cret", "s3cret\"", "\"s3\"cret\"", "\"s3;cret\"",
    ] {
        let error = Cookie::new("session", value).unwrap_err();
        assert_eq!(error.status(), Status::INTERNAL_SERVER_ERROR, "{:?}", value);
        assert_eq!(error.message(), "the value of cookie 'session' has a character that a cookie can't hold", "{:?}", value);
    }
    for name in ["", "a=b", "a b", "a;b", "a\r\nb", "\u{e9}"] {
        assert!(Cookie::new(name, "1").is_err(), "{:?}", name);
        assert!(Response::text("").expire_cookie(name).is_err(), "{:?}", name);
    }
    for text in ["/a; Secure", "/a\r\nb", "/a\0"] {
        let cookie = Cookie::new("session", "1").unwrap();
        assert_eq!(cookie.clone().path(text).unwrap_err().message(), "the path of cookie 'session' has a control character or a semicolon");
        assert_eq!(cookie.domain(text).unwrap_err().message(), "the domain of cookie 'session' has a control character or a semicolon");
    }
    let expired = Response::text("").expire_cookie("session").unwrap();
    assert_eq!(expired.header("Set-Cookie"), Some("session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"));
    let elsewhere = Cookie::new("session", "").unwrap().path("/admin").unwrap().domain("example.com").unwrap().max_age(0);
    assert_eq!(elsewhere.to_header_value(), "session=; Path=/admin; Domain=example.com; Max-Age=0; HttpOnly; SameSite=Lax");
}

#[test]
fn a_cookie_with_a_prefix_gets_what_a_browser_asks_of_it() {
    // draft-ietf-httpbis-rfc6265bis, 4.1.3 and 5.4: both prefixes ask for Secure, in any case, and __Host- for Path=/ and no domain.
    for name in ["__Host-session", "__Secure-session", "__HOST-session", "__secure-session", "__Host-"] {
        let expired = Response::text("").expire_cookie(name).unwrap();
        assert_eq!(expired.header("Set-Cookie"), Some(format!("{}=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Lax", name).as_str()));
        let cookie = Cookie::new(name, "1").unwrap().secure(false);
        assert_eq!(cookie.to_header_value(), format!("{}=1; Path=/; HttpOnly; Secure; SameSite=Lax", name));
    }
    for name in ["session", "__Host", "__Secure", "_Host-session", "x__Host-session", "Secure-session"] {
        let expired = Response::text("").expire_cookie(name).unwrap();
        assert_eq!(expired.header("Set-Cookie"), Some(format!("{}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax", name).as_str()));
    }
    for name in ["__Host-session", "__hOST-session"] {
        let cookie = Cookie::new(name, "s3cret").unwrap();
        assert!(cookie.clone().path("/").is_ok());
        for path in ["/admin", "", " /"] {
            let error = cookie.clone().path(path).unwrap_err();
            assert_eq!(error.status(), Status::INTERNAL_SERVER_ERROR);
            assert_eq!(error.message(), format!("cookie '{}' needs the path '/', or browsers ignore it", name));
        }
        let error = cookie.domain("example.com").unwrap_err();
        assert_eq!(error.message(), format!("cookie '{}' can't have a domain, or browsers ignore it", name));
    }
    let shared = Cookie::new("__Secure-session", "1").unwrap().path("/admin").unwrap().domain("example.com").unwrap();
    assert_eq!(shared.to_header_value(), "__Secure-session=1; Path=/admin; Domain=example.com; HttpOnly; Secure; SameSite=Lax");
}

#[test]
fn attachments() {
    for (name, expected) in [
        ("report 1.pdf", "attachment; filename=\"report 1.pdf\""),
        ("한글 문서.pdf", "attachment; filename=\"__ __.pdf\"; filename*=UTF-8''%ED%95%9C%EA%B8%80%20%EB%AC%B8%EC%84%9C.pdf"),
        // RFC 8187, 3.2.3, which writes the same bytes with lowercase digits; a recipient takes both.
        ("£ and € rates", "attachment; filename=\"_ and _ rates\"; filename*=UTF-8''%C2%A3%20and%20%E2%82%AC%20rates"),
        ("a\"b\\c\r\nd.txt", "attachment; filename=\"abcd.txt\""),
        ("한\"\r\n글\\.txt", "attachment; filename=\"__.txt\"; filename*=UTF-8''%ED%95%9C%EA%B8%80.txt"),
        // Every ASCII sign: RFC 8187's attr-char (3.2.1) stays, and `'()*,/:;<=>?@[]{}%` are escaped.
        (
            "é!#$&+-.^_`|~%'()*,/:;<=>?@[]{}",
            "attachment; filename=\"_!#$&+-.^_`|~%'()*,/:;<=>?@[]{}\"; filename*=UTF-8''%C3%A9!#$&+-.^_`|~%25%27%28%29%2A%2C%2F%3A%3B%3C%3D%3E%3F%40%5B%5D%7B%7D",
        ),
    ] {
        let response = Response::text("").attachment(name);
        assert_eq!(response.header("Content-Disposition"), Some(expected), "{:?}", name);
    }
}

#[test]
fn http_dates() {
    assert_eq!(http_date(784111777), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
    assert_eq!(http_date(1_709_251_200), "Fri, 01 Mar 2024 00:00:00 GMT");
}

#[test]
fn percent_coding() {
    assert_eq!(percent_decode("a%20b+c", true), Some("a b c".to_string()));
    assert_eq!(percent_decode("a+b", false), Some("a+b".to_string()));
    assert_eq!(percent_decode("%e2%82%ac", false), Some("\u{20ac}".to_string()));
    assert_eq!(percent_decode("%zz", false), None);
    assert_eq!(percent_decode("%2", false), None);
    assert_eq!(percent_encode("a b/é"), "a%20b%2F%C3%A9");
}

/// Sends raw bytes to a running server and reads until it closes the connection.
fn exchange(port: u16, raw: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    String::from_utf8_lossy(&out).to_string()
}

#[test]
fn serves_over_the_network() {
    let mut app = hello_app();
    // Any other path says what was read of the target.
    app.get("/", |req: &Request| Ok(Response::text(format!("{} {}", req.path(), req.query_string()))));
    app.get("/{any}", |req: &Request| Ok(Response::text(format!("{} {}", req.path(), req.query_string()))));
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();

    // Two requests on one connection, the second asking to close it.
    let reply = exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\nGET /hello/b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{}", reply);
    assert!(reply.contains("Hello, a") && reply.contains("Hello, b"), "{}", reply);
    assert!(reply.contains("Connection: close\r\n"));

    let chunked = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\n{\"titl\r\n9\r\ne\":\"cut\"}\r\n0\r\n\r\n");
    assert!(chunked.starts_with("HTTP/1.1 201 Created\r\n"), "{}", chunked);
    assert!(chunked.ends_with("{\"title\":\"cut\"}"), "{}", chunked);

    let head = exchange(port, "HEAD /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(head.contains("Content-Length: 8\r\n") && head.ends_with("\r\n\r\n"), "{}", head);

    let smuggled = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
    assert!(smuggled.starts_with("HTTP/1.1 400 "), "{}", smuggled);

    let no_host = exchange(port, "GET /hello/a HTTP/1.1\r\n\r\n");
    assert!(no_host.starts_with("HTTP/1.1 400 "), "{}", no_host);

    let old = exchange(port, "GET /hello/a HTTP/1.0\r\n\r\n");
    assert!(old.starts_with("HTTP/1.1 200 OK\r\n") && old.contains("Connection: close"), "{}", old);

    // Empty lines before a request are skipped, and an absolute-form target is read as its path.
    let blank = exchange(port, "\r\n\r\nGET http://x/hello/c HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(blank.starts_with("HTTP/1.1 200 OK\r\n") && blank.ends_with("Hello, c"), "{}", blank);

    // An absolute form's authority ends at its query too, whose slash starts no path (#116).
    for (target, seen) in [
        ("http://a?x=/ping", "/ x=/ping"),
        ("HTTPS://a:1?x", "/ x"),
        ("http://a/b?x=/ping", "/b x=/ping"),
        ("http://a", "/ "),
    ] {
        let answer = exchange(port, &format!("GET {} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n", target));
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with(&format!("\r\n\r\n{}", seen)), "{}: {}", target, answer);
    }

    // Chunk extensions and trailer fields are read and dropped.
    let extended = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6;a=b\r\n{\"titl\r\n9\r\ne\":\"cut\"}\r\n0\r\nX-Sum: 1\r\n\r\n");
    assert!(extended.starts_with("HTTP/1.1 201 Created\r\n"), "{}", extended);

    // `Expect: 100-continue` gets its interim answer before the body is sent.
    let mut asking = TcpStream::connect(("127.0.0.1", port)).unwrap();
    asking.write_all(b"POST /todos HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 13\r\nConnection: close\r\n\r\n").unwrap();
    let mut interim = [0u8; 25];
    asking.read_exact(&mut interim).unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    asking.write_all(b"{\"title\":\"c\"}").unwrap();
    let mut out = Vec::new();
    asking.read_to_end(&mut out).unwrap();
    let continued = String::from_utf8_lossy(&out).to_string();
    assert!(continued.starts_with("HTTP/1.1 201 Created\r\n"), "{}", continued);

    // A body larger than one read, and a response larger than a socket's buffer.
    let title = "t".repeat(300_000);
    let json = format!("{{\"title\":\"{}\"}}", title);
    let large = exchange(port, &format!("POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", json.len(), json));
    assert!(large.starts_with("HTTP/1.1 201 Created\r\n") && large.ends_with(&json), "{}", &large[..large.len().min(200)]);

    for refused in [
        // a folded line
        "GET /hello/a HTTP/1.1\r\nHost: x\r\nX-A: a\r\n b\r\n\r\n",
        // a space before the colon
        "GET /hello/a HTTP/1.1\r\nHost : x\r\n\r\n",
        // two different lengths
        "POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd",
        // a bare LF inside a chunk's size line, which another reader could take for its end
        "POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n3;a\nb\r\nabc\r\n0\r\n\r\n",
        // two Host fields, of which a proxy may have read the other one, even when they are the same (#115)
        "GET /hello/a HTTP/1.1\r\nHost: x\r\nHost: y\r\n\r\n",
        "GET /hello/a HTTP/1.1\r\nHost: x\r\nAccept: */*\r\nhOST: x\r\n\r\n",
        "GET /hello/a HTTP/1.0\r\nHost: x\r\nHost: x\r\n\r\n",
        // an absolute form with a fragment where its path would start, which no request target has
        "GET http://a#/ping HTTP/1.1\r\nHost: a\r\n\r\n",
        // a target that is no path
        "GET hello HTTP/1.1\r\nHost: x\r\n\r\n",
    ] {
        let reply = exchange(port, refused);
        assert!(reply.starts_with("HTTP/1.1 400 "), "{:?}: {}", refused, reply);
    }

    server.stop();
}

#[test]
fn a_refused_head_gets_no_body() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_head_bytes: 256, max_body_bytes: 16, head_timeout: Duration::from_millis(400), ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let long = "a".repeat(300);
    for (request, status) in [
        ("HEAD /hello/a HTTP/1.1\r\nHost: x\r\nHost: x\r\n\r\n".to_string(), Status::BAD_REQUEST),
        ("\r\nHEAD hello HTTP/1.1\r\nHost: x\r\n\r\n".to_string(), Status::BAD_REQUEST),
        ("HEAD /hello/a HTTP/1.1\r\nHost: x\r\nContent-Length: 17\r\n\r\n".to_string(), Status::PAYLOAD_TOO_LARGE),
        // Too long, come whole and not, and one that never ends.
        (format!("HEAD /hello/a HTTP/1.1\r\nHost: x\r\nX-Long: {}\r\n\r\n", long), Status::REQUEST_HEADER_FIELDS_TOO_LARGE),
        (format!("HEAD /hello/a HTTP/1.1\r\nHost: x\r\nX-Long: {}", long), Status::REQUEST_HEADER_FIELDS_TOO_LARGE),
        ("HEAD /hello/a HTTP/1.1\r\nHost: x\r\n".to_string(), Status::REQUEST_TIMEOUT),
    ] {
        let (line, length) = (format!("HTTP/1.1 {} ", status.code()), format!("Content-Length: {}\r\n", status.reason().len()));
        let reply = exchange(port, &request);
        assert!(reply.starts_with(&line) && reply.contains(&length) && reply.ends_with("\r\n\r\n"), "{:?}: {}", request, reply);
        // The same refusal of a GET says why.
        let reply = exchange(port, &request.replace("HEAD ", "GET "));
        assert!(reply.starts_with(&line) && reply.contains(&length) && reply.ends_with(status.reason()), "{:?}: {}", request, reply);
    }
    // A request before it on the connection says nothing of the next.
    let reply = exchange(port, "HEAD /hello/a HTTP/1.1\r\nHost: x\r\n\r\nGET hello HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(reply.starts_with("HTTP/1.1 200 ") && reply.ends_with("Bad Request"), "{}", reply);
    server.stop();
}

#[test]
fn an_http10_request_gets_no_interim_answer() {
    let app = hello_app();
    let server = app.start_at("127.0.0.1:0").unwrap();
    // RFC 9110, 10.1.1 and 15.2: an HTTP/1.0 client knows no 1xx, so its `Expect` is ignored (#135).
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream.write_all(b"POST /todos HTTP/1.0\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 13\r\n\r\n").unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut early = [0u8; 64];
    let before = stream.read(&mut early);
    assert!(before.is_err(), "{:?} bytes came before the body: {}", before, String::from_utf8_lossy(&early));
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(b"{\"title\":\"c\"}").unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    let answer = String::from_utf8_lossy(&out).to_string();
    assert!(answer.starts_with("HTTP/1.1 201 Created\r\n") && answer.ends_with("{\"title\":\"c\"}"), "{}", answer);
    assert!(!answer.contains("100 Continue"), "{}", answer);
    server.stop();
}

#[test]
fn an_absolute_form_s_authority_is_the_one_host() {
    let mut app = App::new();
    // Every `Host` that the handler sees, and the other fields' names.
    app.get("/*", |req: &Request| {
        let mut seen = String::from(req.path());
        for (name, value) in req.headers().iter() {
            if name.eq_ignore_ascii_case("host") {
                seen.push_str(&format!(" [{}]", value));
            } else {
                seen.push_str(&format!(" {}", name));
            }
        }
        Ok(Response::text(seen))
    });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();

    // RFC 9112, 3.2.2: the `Host` that came with an absolute form is ignored, and its authority taken (#136).
    for (head, seen) in [
        ("GET http://a/x HTTP/1.1\r\nX-A: 1\r\nHost: b\r\nConnection: close", "/x [a] X-A Connection"),
        ("GET HTTPS://a.example:8443?q HTTP/1.1\r\nHost:\r\nConnection: close", "/ [a.example:8443] Connection"),
        ("GET http://[::1]:80/x HTTP/1.1\r\nhost: b\r\nConnection: close", "/x [[::1]:80] Connection"),
        ("GET http://a/x HTTP/1.0\r\nHost: b", "/x [a]"),
        ("GET http://a/x HTTP/1.0\r\nX-A: 1", "/x [a] X-A"),
        // an origin form keeps the `Host` that came, or none
        ("GET /x HTTP/1.1\r\nHost: b\r\nConnection: close", "/x [b] Connection"),
        ("GET /http://a/x HTTP/1.0\r\nHost: b", "/http://a/x [b]"),
        ("GET /x HTTP/1.0\r\nX-A: 1", "/x X-A"),
    ] {
        let answer = exchange(port, &format!("{}\r\n\r\n", head));
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with(&format!("\r\n\r\n{}", seen)), "{:?}: {}", head, answer);
    }

    for refused in [
        // no host (RFC 9110, 4.2.1)
        "GET http:///x HTTP/1.1\r\nHost: b",
        "GET http://?x HTTP/1.0\r\nHost: b",
        "GET http://:80/x HTTP/1.1\r\nHost: b",
        // user information (4.2.4)
        "GET http://b@a/x HTTP/1.1\r\nHost: a",
        "GET http://b:c@a/x HTTP/1.0\r\nHost: a",
        "GET http://@a/x HTTP/1.1\r\nHost: a",
        // what no URI has
        "GET http://a\tb/x HTTP/1.1\r\nHost: a",
        "GET http://a\0b/x HTTP/1.1\r\nHost: a",
        "GET http://\u{e9}/x HTTP/1.1\r\nHost: a",
        // none, and two, are refused whatever the target says
        "GET http://a/x HTTP/1.1\r\nX-A: 1",
        "GET http://a/x HTTP/1.1\r\nHost: a\r\nHost: a",
        "GET http://a/x HTTP/1.0\r\nHost: a\r\nHost: b",
    ] {
        let reply = exchange(port, &format!("{}\r\n\r\n", refused));
        assert!(reply.starts_with("HTTP/1.1 400 "), "{:?}: {}", refused, reply);
    }

    server.stop();
}

#[test]
fn a_header_value_cannot_add_a_header() {
    let lines = vec![b"HTTP/1.1 200 OK".to_vec(), b"X-A: a\r\nX-Injected: 1".to_vec(), b"X-B: b\x00".to_vec(), Vec::new(), b"X-C: c".to_vec()];
    let head = crate::wire::head_bytes(&lines);
    assert_eq!(String::from_utf8(head).unwrap(), "HTTP/1.1 200 OK\r\nX-C: c\r\n\r\n");
}

/// A server that logs to `memory`, over both protocols: `/go/{to}` redirects to its parameter, `/two` has a header with
/// a NUL and one whose name has a line break, and `/own` has those that the server writes itself or that HTTP/2 lacks.
pub(crate) fn left_out_app(memory: &Captured) -> Server {
    let mut app = App::new();
    app.get("/go/{to}", |req: &Request| Ok(Response::redirect(&format!("https://secret.example/{}", req.path_param("to")?))));
    app.get("/two", |_: &Request| {
        Ok(Response::text("two").with_header("X\r\nForged", "secret").with_header("X-Nul", "secret\0").with_header("X-Fine", "yes"))
    });
    app.get("/own", |_: &Request| {
        let response = Response::text("own").with_header("Content-Length", "99").with_header("Date", "today").with_header("Connection", "a\r\nb");
        Ok(response.with_header("Transfer-Encoding", "chunked"))
    });
    app.logger(kera_log::Logger::builder().spec("info,keratine.server=warn").unwrap().appender(memory.clone()).build());
    app.config(ServerConfig { workers: 2, http2: true, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

/// What `left_out_app` logs for `/go/a%0D%0AX-Injected:%201` and then `/two`, over either protocol.
pub(crate) const LEFT_OUT_LINES: [&str; 2] = [
    "WARN keratine.app keratine: GET /go/a%0D%0AX-Injected: 1 was answered without Location: a header's name has to be a token, and its value can't have a CR, an LF or a NUL",
    "WARN keratine.app keratine: GET /two was answered without X%0D%0AForged, X-Nul: a header's name has to be a token, and its value can't have a CR, an LF or a NUL",
];

#[test]
fn a_header_that_cannot_be_sent_is_logged_by_its_name() {
    let memory = Captured::new("%level %logger %msg");
    let server = left_out_app(&memory);
    let ask = |path: &str| exchange(server.port(), &format!("GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", path));

    let fine = ask("/go/home");
    assert!(fine.contains("\r\nLocation: https://secret.example/home\r\n"), "{}", fine);
    // The headers that the server writes itself are left out with no line, even one with a line break.
    let own = ask("/own");
    assert!(own.contains("\r\nContent-Length: 3\r\n") && !own.contains("99") && !own.contains("chunked"), "{}", own);
    assert_eq!(memory.lines(), Vec::<String>::new());

    let redirect = ask("/go/a%0D%0AX-Injected:%201");
    assert!(redirect.starts_with("HTTP/1.1 302 ") && !redirect.contains("Location") && !redirect.contains("Injected"), "{}", redirect);
    let two = ask("/two");
    assert!(two.contains("\r\nX-Fine: yes\r\n") && two.ends_with("two") && !two.contains("secret") && !two.contains("Forged"), "{}", two);
    server.stop();
    assert_eq!(memory.lines(), LEFT_OUT_LINES);
}

#[test]
fn an_errors_header_that_cannot_be_sent_is_logged_by_its_name() {
    let memory = Captured::new("%level %logger %msg");
    let mut app = failing_app();
    app.logger(kera_log::Logger::builder().spec("info,keratine.server=warn").unwrap().appender(memory.clone()).build());
    let server = app.start_at("127.0.0.1:0").unwrap();
    let ask = |path: &str| exchange(server.port(), &format!("GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", path));
    let me = ask("/me");
    assert!(me.starts_with("HTTP/1.1 401 ") && me.contains("\r\nwww-authenticate: Bearer realm=\"todos\"\r\n"), "{}", me);
    let nul = ask("/nul");
    assert!(nul.starts_with("HTTP/1.1 400 ") && nul.contains("\r\nX-Fine: yes\r\n") && !nul.contains("secret"), "{}", nul);
    server.stop();
    let lines = memory.lines();
    assert_eq!(lines.len(), 1, "{:?}", lines);
    assert!(lines[0].starts_with("WARN keratine.app keratine: GET /nul was answered without X-Nul: "), "{}", lines[0]);
}

#[test]
fn small_chunks_and_requests_are_taken_without_moving_the_rest() {
    use crate::wire::{Chunk, Inbox};
    // One MiB on the wire in chunks of one byte, all in the inbox at once: moving what follows for each of the 175,000
    // copied some 90 GB, and took 8 seconds (#117).
    let count = 1024 * 1024 / 6;
    let mut inbox = Inbox::new();
    inbox.extend(&b"1\r\nx\r\n".repeat(count));
    inbox.extend(b"0\r\n\r\nGET");
    let started = Instant::now();
    let mut body = Vec::new();
    while inbox.take_chunk(&mut body, count) == Chunk::Data {}
    assert_eq!((body.len(), inbox.len()), (count, 3));
    // The same of requests that a client sent ahead, with the bytes that come between two of them.
    inbox.take(3).unwrap();
    let head = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";
    inbox.extend(&head.repeat(30_000));
    inbox.extend(b"POST");
    let mut heads = 0;
    while let Some(taken) = inbox.take_head() {
        assert_eq!(taken.as_slice(), &head[..]);
        heads += 1;
        if heads == 7 {
            inbox.extend(b" /");
        }
    }
    assert_eq!(heads, 30_000);
    assert_eq!(inbox.take(6).unwrap().as_slice(), b"POST /");
    assert_eq!(inbox.len(), 0);
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
}

#[test]
fn a_slow_client_cannot_keep_a_worker() {
    let mut app = hello_app();
    let quick = Duration::from_millis(300);
    app.config(ServerConfig { workers: 1, head_timeout: quick, body_timeout: quick, idle_timeout: quick, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let started = Instant::now();

    // Half a head, then nothing: 408 once the head's time is up.
    let stalled = exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\n");
    assert!(stalled.starts_with("HTTP/1.1 408 "), "{}", stalled);

    // A byte at a time, each well within any one read's patience, still runs out of time for the whole head.
    // It stops sending as soon as an answer comes, so that the server's close doesn't reset the connection first.
    let mut drip = TcpStream::connect(("127.0.0.1", port)).unwrap();
    drip.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let mut sent = 0;
    let mut out = Vec::new();
    for byte in "GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n".bytes() {
        let mut chunk = [0u8; 256];
        if let Ok(count) = drip.read(&mut chunk) {
            out.extend_from_slice(&chunk[..count]);
            break;
        }
        drip.write_all(&[byte]).unwrap();
        sent += 1;
    }
    drip.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let _ = drip.read_to_end(&mut out);
    let reply = String::from_utf8_lossy(&out).to_string();
    assert!(sent < 20 && reply.starts_with("HTTP/1.1 408 "), "sent {}: {}", sent, reply);

    // A body that never arrives in full.
    let body = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\n{\"ti");
    assert!(body.starts_with("HTTP/1.1 408 "), "{}", body);

    // A kept-alive connection that goes quiet is closed without a word, and the one worker serves the next client.
    let mut idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
    idle.write_all(b"GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut out = Vec::new();
    let _ = idle.read_to_end(&mut out);
    let reply = String::from_utf8_lossy(&out).to_string();
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && !reply.contains("408"), "{}", reply);
    let next = exchange(port, "GET /hello/b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(next.contains("Hello, b"), "{}", next);

    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    server.stop();
}

#[test]
fn a_timeout_of_duration_max_is_no_timeout() {
    let config = ServerConfig {
        workers: 2,
        http2: true,
        head_timeout: Duration::MAX,
        body_timeout: Duration::MAX,
        write_timeout: Duration::MAX,
        idle_timeout: Duration::MAX,
        stop_timeout: Duration::MAX,
        drain_after_signal: Duration::MAX,
        ..ServerConfig::default()
    };
    // Every deadline is made with a sum that an `Instant` doesn't hold, which ended the process at its first (#137).
    let server = large_app(config.clone());
    let port = server.port();
    let mut kept = TcpStream::connect(("127.0.0.1", port)).unwrap();
    kept.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    for _ in 0..2 {
        // The body comes after its head, so that it is waited for.
        kept.write_all(b"POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 13\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        kept.write_all(b"{\"title\":\"c\"}").unwrap();
        assert!(read_response(&mut kept).starts_with("HTTP/1.1 201 Created\r\n"));
    }
    assert_eq!(crate::h2_tests::post(port, "/todos", b"{\"title\":\"h2\"}"), ("201".to_string(), b"{\"title\":\"h2\"}".to_vec()));
    // A response that waits for its client has a deadline too.
    let mut slow = begin_large(port, "GET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    std::thread::sleep(Duration::from_millis(100));
    let (body, rest) = large_and_rest(&mut slow);
    assert!(body == large_body() && rest.ends_with("Hello, next"), "{} bytes, then {}", body.len(), rest);
    let stopped = server.stop();
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took < Duration::from_secs(2), "took {:?}", stopped.took);

    // A drain without an end goes on serving; its thread ends with the test's process.
    let server = large_app(config);
    let port = server.port();
    let _draining = std::thread::spawn(move || server.stop_after(Duration::MAX));
    std::thread::sleep(Duration::from_millis(200));
    let fresh = exchange(port, "GET /hello/b HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(fresh.contains("Connection: close\r\n") && fresh.ends_with("Hello, b"), "{}", fresh);
}

/// A connection that has had one answer and waits for its next request.
fn kept_alive(port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(b"GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    assert!(read_response(&mut stream).ends_with("Hello, a"));
    stream
}

#[test]
fn a_request_that_begins_late_in_the_idle_time_has_head_timeout_for_its_head() {
    let mut app = hello_app();
    let (idle_timeout, head_timeout) = (Duration::from_millis(300), Duration::from_millis(1500));
    app.config(ServerConfig { workers: 2, idle_timeout, head_timeout, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let mut late = kept_alive(server.port());
    // The connection would be closed 1.8 seconds after its answer. The head begins at 1.4, and ends at 2.3 (#132).
    std::thread::sleep(Duration::from_millis(1400));
    late.write_all(b"GET /hello/late HTTP/1.1\r\nHo").unwrap();
    std::thread::sleep(Duration::from_millis(900));
    late.write_all(b"st: x\r\n\r\n").unwrap();
    let reply = read_response(&mut late);
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with("Hello, late"), "{}", reply);
    server.stop();
}

/// Sends `pieces` in turn, one each 50 ms, until the server closes, and gives what it said and how long that took.
fn drip(stream: &mut TcpStream, pieces: &[&[u8]]) -> (String, Duration) {
    let started = Instant::now();
    stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let mut out = Vec::new();
    for piece in pieces.iter().cycle() {
        let mut chunk = [0u8; 1024];
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => out.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
        if started.elapsed() > Duration::from_secs(5) || (out.is_empty() && stream.write_all(piece).is_err()) {
            break;
        }
    }
    (String::from_utf8_lossy(&out).to_string(), started.elapsed())
}

#[test]
fn neither_empty_lines_nor_a_slow_head_keep_an_idle_connection_open() {
    let mut app = hello_app();
    let (idle_timeout, head_timeout) = (Duration::from_millis(300), Duration::from_millis(500));
    app.config(ServerConfig { workers: 2, idle_timeout, head_timeout, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    // Empty lines, whole and in halves, are no request: the connection is closed as a silent one is, without a word.
    for lines in [&[&b"\r\n"[..]][..], &[&b"\r"[..], &b"\n"[..]][..]] {
        let (said, took) = drip(&mut kept_alive(server.port()), lines);
        assert!(said.is_empty(), "{}", said);
        assert!(took >= Duration::from_millis(600) && took < Duration::from_secs(2), "took {:?}", took);
    }
    // A head that comes a byte at a time has `head_timeout` once, not once for each byte.
    let (said, took) = drip(&mut kept_alive(server.port()), &[&b"G"[..]]);
    assert!(said.starts_with("HTTP/1.1 408 "), "{}", said);
    assert!(took < Duration::from_secs(2), "took {:?}", took);
    server.stop();
}

/// `hello_app` with `/slow`, which takes `millis` to answer.
fn slow_app(millis: u64, config: ServerConfig) -> Server {
    let mut app = hello_app();
    app.get("/slow", move |_: &Request| {
        std::thread::sleep(Duration::from_millis(millis));
        Ok(Response::text("slow"))
    });
    app.config(config);
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn stop_lets_a_request_in_hand_finish_and_refuses_new_connections() {
    let server = slow_app(600, ServerConfig { workers: 2, ..ServerConfig::default() });
    let port = server.port();
    // A kept-alive connection that has had its answer and waits for its next request.
    let mut idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
    idle.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    idle.write_all(b"GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut reply = [0u8; 512];
    let count = idle.read(&mut reply).unwrap();
    assert!(reply[..count].ends_with(b"Hello, a"), "{}", String::from_utf8_lossy(&reply[..count]));
    // A request in hand, on a connection that asks to be kept alive.
    let asking = std::thread::spawn(move || exchange(port, "GET /slow HTTP/1.1\r\nHost: x\r\n\r\n"));
    std::thread::sleep(Duration::from_millis(200));

    let stopping = std::thread::spawn(move || server.stop());
    std::thread::sleep(Duration::from_millis(100));
    // The port is closed while the request is still being handled, and the idle connection with it.
    let refused = TcpStream::connect(("127.0.0.1", port));
    assert!(refused.is_err(), "a new connection was taken while stopping");
    assert!(matches!(idle.read(&mut reply), Ok(0)), "the idle connection stayed open");
    // The request in hand gets its whole response, and the connection closes after it.
    let answer = asking.join().unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.contains("Connection: close\r\n") && answer.ends_with("\r\n\r\nslow"), "{}", answer);
    let stopped = stopping.join().unwrap();
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took >= Duration::from_millis(200) && stopped.took < Duration::from_secs(2), "took {:?}", stopped.took);
}

#[test]
fn stop_cuts_what_is_left_at_its_deadline() {
    let server = slow_app(5000, ServerConfig { workers: 2, stop_timeout: Duration::from_millis(300), ..ServerConfig::default() });
    let port = server.port();
    let asking = std::thread::spawn(move || exchange(port, "GET /slow HTTP/1.1\r\nHost: x\r\n\r\n"));
    std::thread::sleep(Duration::from_millis(200));
    let stopped = server.stop();
    assert_eq!(stopped.cut, 1);
    assert!(stopped.took >= Duration::from_millis(300) && stopped.took < Duration::from_secs(1), "took {:?}", stopped.took);
    // The client sees the connection end with no response.
    assert_eq!(asking.join().unwrap(), "");
}

#[test]
fn a_drain_keeps_accepting_and_says_connection_close_then_stops() {
    let server = slow_app(300, ServerConfig { workers: 2, ..ServerConfig::default() });
    let port = server.port();
    // A kept-alive connection that has had its answer and waits for its next request.
    let mut kept = TcpStream::connect(("127.0.0.1", port)).unwrap();
    kept.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    kept.write_all(b"GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let first = read_response(&mut kept);
    assert!(!first.contains("Connection: close"), "{}", first);
    // A request in hand as the drain begins.
    let asking = std::thread::spawn(move || exchange(port, "GET /slow HTTP/1.1\r\nHost: x\r\n\r\n"));
    std::thread::sleep(Duration::from_millis(100));

    let stopping = std::thread::spawn(move || server.stop_after(Duration::from_millis(600)));
    std::thread::sleep(Duration::from_millis(100));
    // During the drain, a new connection is accepted and served, and told to close.
    let fresh = exchange(port, "GET /hello/b HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(fresh.starts_with("HTTP/1.1 200 OK\r\n") && fresh.contains("Connection: close\r\n") && fresh.ends_with("Hello, b"), "{}", fresh);
    // So is the kept-alive connection's next request, which then closes.
    kept.write_all(b"GET /hello/c HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let next = read_response(&mut kept);
    assert!(next.contains("Connection: close\r\n") && next.ends_with("Hello, c"), "{}", next);
    let mut rest = [0u8; 16];
    assert!(matches!(kept.read(&mut rest), Ok(0)), "the connection stayed open after Connection: close");
    // The request in hand as the drain began is told to close too.
    let answer = asking.join().unwrap();
    assert!(answer.contains("Connection: close\r\n") && answer.ends_with("slow"), "{}", answer);
    // After the drain, the port is closed.
    let stopped = stopping.join().unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "a new connection was taken after the drain");
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took >= Duration::from_millis(600) && stopped.took < Duration::from_millis(1500), "took {:?}", stopped.took);
}

#[test]
fn a_drain_from_code_fails_a_readiness_route_and_says_connection_close() {
    let mut app = hello_app();
    // The handle comes from the app before it starts, and the route holds a clone of its own (#75).
    let draining = app.draining();
    app.get("/ready", move |_: &Request| {
        if draining.is_on() {
            return Ok(Response::text("draining").with_status(Status::SERVICE_UNAVAILABLE));
        }
        Ok(Response::text("ready"))
    });
    let seen = app.draining();
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    // Before the drain: ready, on a connection that stays open.
    let mut kept = TcpStream::connect(("127.0.0.1", port)).unwrap();
    kept.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    kept.write_all(b"GET /ready HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let before = read_response(&mut kept);
    assert!(before.starts_with("HTTP/1.1 200 OK\r\n") && !before.contains("Connection: close") && before.ends_with("ready"), "{}", before);
    assert!(!seen.is_on());

    let stopping = std::thread::spawn(move || server.stop_after(Duration::from_millis(600)));
    std::thread::sleep(Duration::from_millis(150));
    assert!(seen.is_on());
    // During the drain: the kept-alive connection's next request is answered 503 and told to close.
    kept.write_all(b"GET /ready HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let during = read_response(&mut kept);
    assert!(during.starts_with("HTTP/1.1 503 Service Unavailable\r\n") && during.contains("Connection: close\r\n") && during.ends_with("draining"), "{}", during);
    let mut rest = [0u8; 16];
    assert!(matches!(kept.read(&mut rest), Ok(0)), "the connection stayed open after Connection: close");
    // A new connection is still accepted: its readiness fails, and its other requests are served, each told to close.
    let probe = exchange(port, "GET /ready HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(probe.starts_with("HTTP/1.1 503 Service Unavailable\r\n") && probe.contains("Connection: close\r\n"), "{}", probe);
    let fresh = exchange(port, "GET /hello/b HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(fresh.starts_with("HTTP/1.1 200 OK\r\n") && fresh.contains("Connection: close\r\n") && fresh.ends_with("Hello, b"), "{}", fresh);
    // After the drain, the port is closed, and the handle still reads true.
    let stopped = stopping.join().unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "a new connection was taken after the drain");
    assert!(seen.is_on());
    assert_eq!(stopped.cut, 0);
    assert!(stopped.signal.is_none());
    assert!(stopped.took >= Duration::from_millis(600) && stopped.took < Duration::from_millis(1500), "took {:?}", stopped.took);
}

#[test]
fn a_stop_with_no_drain_sets_the_handle_too() {
    let mut app = hello_app();
    let seen = app.draining();
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    assert!(!seen.is_on());
    server.stop();
    assert!(seen.is_on());
}

#[test]
fn stop_timeout_counts_from_the_drain_s_end() {
    let server = slow_app(5000, ServerConfig { workers: 2, stop_timeout: Duration::from_millis(300), ..ServerConfig::default() });
    let port = server.port();
    let asking = std::thread::spawn(move || exchange(port, "GET /slow HTTP/1.1\r\nHost: x\r\n\r\n"));
    std::thread::sleep(Duration::from_millis(200));
    let stopped = server.stop_after(Duration::from_millis(400));
    assert_eq!(stopped.cut, 1);
    assert!(stopped.took >= Duration::from_millis(700) && stopped.took < Duration::from_millis(1400), "took {:?}", stopped.took);
    assert_eq!(asking.join().unwrap(), "");
}

#[test]
fn an_idle_server_stops_at_once() {
    let server = slow_app(0, ServerConfig { workers: 4, ..ServerConfig::default() });
    let port = server.port();
    assert!(exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").ends_with("Hello, a"));
    // Connected and silent, or halfway through a head: neither has a request in hand.
    let _silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut half = TcpStream::connect(("127.0.0.1", port)).unwrap();
    half.write_all(b"GET /hello/h HTTP/1.1\r\nHost: x\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let stopped = server.stop();
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took < Duration::from_millis(500), "took {:?}", stopped.took);
}

/// How many descriptors this process may have open, as `ulimit -n` sets it.
fn open_files_limit() -> u64 {
    const RLIMIT_NOFILE: u32 = 7;
    let mut limits = [0u8; 16];
    if std::os::linux::prlimit64(0, RLIMIT_NOFILE, 0, &mut limits) != 0 {
        return 0;
    }
    let mut current = [0u8; 8];
    current.copy_from_slice(&limits[..8]);
    u64::from_le_bytes(current)
}

#[test]
fn waiting_clients_hold_no_worker() {
    // Each client is two descriptors here, its own socket and the server's, so a thousand of them need more than the
    // 1024 that some shells allow; this test can only read the limit, not raise it.
    let limit = open_files_limit();
    assert!(limit >= 2200, "this test opens 2000 sockets; raise the limit with `ulimit -n 4096` (it is {})", limit);

    let mut app = hello_app();
    app.config(ServerConfig { workers: 4, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();

    // Kept-alive connections that have had their answer and stay open: the old server gave each a worker.
    let mut waiting = Vec::new();
    for _ in 0..8 {
        let mut kept = TcpStream::connect(("127.0.0.1", port)).unwrap();
        kept.write_all(b"GET /hello/k HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut reply = [0u8; 512];
        let count = kept.read(&mut reply).unwrap();
        assert!(reply[..count].starts_with(b"HTTP/1.1 200 OK\r\n"));
        waiting.push(kept);
    }
    // A thousand clients that connect and send nothing, and some that stop halfway through a head or a body.
    for _ in 0..1000 {
        waiting.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
    }
    for _ in 0..8 {
        let mut half = TcpStream::connect(("127.0.0.1", port)).unwrap();
        half.write_all(b"GET /hello/h HTTP/1.1\r\nHost: x\r\n").unwrap();
        waiting.push(half);
        let mut part = TcpStream::connect(("127.0.0.1", port)).unwrap();
        part.write_all(b"POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\n{\"ti").unwrap();
        waiting.push(part);
    }

    // With four workers, the old server served none of these until head_timeout (10 seconds) freed a worker.
    let started = Instant::now();
    for index in 0..50 {
        let reply = exchange(port, &format!("GET /hello/{} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", index));
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with(&format!("Hello, {}", index)), "{}", reply);
    }
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "50 requests took {:?}", elapsed);

    // The waiting clients are all still connected: none was closed to make room.
    for stream in &waiting {
        stream.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        let mut byte = [0u8; 1];
        let mut reader: &TcpStream = stream;
        let result = reader.read(&mut byte);
        assert!(result.is_err(), "a waiting client was answered or closed: {:?}", result);
    }
    // And a kept-alive one is still served on its connection.
    let mut kept = &waiting[0];
    kept.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    kept.write_all(b"GET /hello/again HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = Vec::new();
    let _ = kept.read_to_end(&mut out);
    let reply = String::from_utf8_lossy(&out).to_string();
    assert!(reply.ends_with("Hello, again"), "{}", reply);

    // The clients go first: a body that is still arriving would hold `stop` until its `stop_timeout`.
    drop(waiting);
    server.stop();
}

#[test]
fn connections_past_the_limit_wait_and_are_served_once_others_close() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_connections: 2, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let shared = server.shared();
    // Two kept-alive connections that have had their answer: the server is at its limit.
    let mut kept = Vec::new();
    for name in ["a", "b"] {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.write_all(format!("GET /hello/{} HTTP/1.1\r\nHost: x\r\n\r\n", name).as_bytes()).unwrap();
        assert!(read_response(&mut stream).ends_with(&format!("Hello, {}", name)));
        kept.push(stream);
    }
    // A third connects, since the kernel takes it into the backlog, and sends its request, which isn't read.
    let mut third = TcpStream::connect(("127.0.0.1", port)).unwrap();
    third.write_all(b"GET /hello/c HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    third.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
    let mut byte = [0u8; 1];
    assert!(third.read(&mut byte).is_err(), "a connection past the limit was served");
    assert_eq!(shared.connections(), 2);
    // A kept-alive one is still served meanwhile.
    kept[1].write_all(b"GET /hello/again HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    assert!(read_response(&mut kept[1]).ends_with("Hello, again"));
    // Once one closes, the third is accepted and answered at once.
    let closed = Instant::now();
    drop(kept.remove(0));
    third.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut out = Vec::new();
    let _ = third.read_to_end(&mut out);
    let reply = String::from_utf8_lossy(&out).to_string();
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with("Hello, c"), "{}", reply);
    assert!(closed.elapsed() < Duration::from_millis(200), "took {:?}", closed.elapsed());
    drop(kept);
    server.stop();
}

/// Waits up to 2 seconds until the server holds `bytes` of bodies.
fn wait_until_held(shared: &crate::server::Shared, bytes: usize) {
    let started = Instant::now();
    while shared.budget.held() != bytes && started.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shared.budget.held(), bytes);
}

/// A JSON body for `POST /todos` of exactly `length` bytes.
fn todo_body(length: usize) -> String {
    let padding = length - r#"{"title":""}"#.len();
    format!(r#"{{"title":"{}"}}"#, "x".repeat(padding))
}

#[test]
fn bodies_past_the_byte_limit_get_503_until_room_comes_back() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_buffered_bytes: 100, max_body_bytes: 100, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let shared = server.shared();
    // A body of 80 whose head has come holds 80 of the 100, though only part of it has.
    let body = todo_body(80);
    let mut slow = TcpStream::connect(("127.0.0.1", port)).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    slow.write_all(format!("POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 80\r\n\r\n{}", &body[..10]).as_bytes()).unwrap();
    wait_until_held(&shared, 80);
    // A body of 30 that waits for `100 Continue` is refused before it is sent, and asked to come back.
    let refused = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 30\r\nExpect: 100-continue\r\n\r\n");
    assert!(refused.starts_with("HTTP/1.1 503 Service Unavailable\r\n") && refused.contains("Retry-After: 1\r\n"), "{}", refused);
    assert!(!refused.contains("100 Continue"), "{}", refused);
    assert!(refused.contains("Connection: close\r\n"), "{}", refused);
    // A chunked body takes its room as it comes, and is refused once it doesn't fit.
    let chunked = exchange(port, "POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n0123456789abcdef\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n");
    assert!(chunked.starts_with("HTTP/1.1 503 "), "{}", chunked);
    // A request with no body still goes.
    assert!(exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").ends_with("Hello, a"));
    // Once the first body has been answered its room comes back, and the next one fits.
    slow.write_all(body[10..].as_bytes()).unwrap();
    assert!(read_response(&mut slow).starts_with("HTTP/1.1 201 Created\r\n"));
    wait_until_held(&shared, 0);
    let fits = exchange(port, &format!("POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 30\r\nConnection: close\r\n\r\n{}", todo_body(30)));
    assert!(fits.starts_with("HTTP/1.1 201 Created\r\n"), "{}", fits);
    // A connection that goes with its body half sent gives its room back too.
    let mut gone = TcpStream::connect(("127.0.0.1", port)).unwrap();
    gone.write_all(b"POST /todos HTTP/1.1\r\nHost: x\r\nContent-Length: 90\r\n\r\n{").unwrap();
    wait_until_held(&shared, 90);
    drop(gone);
    wait_until_held(&shared, 0);
    drop(slow);
    server.stop();
}

#[test]
fn an_unfinished_chunk_counts_against_the_byte_limit_as_it_comes() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_buffered_bytes: 100, max_body_bytes: 100, body_timeout: Duration::from_secs(3), ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let shared = server.shared();
    // 60 bytes of a chunk of 80 and the 4 of its size line wait for the rest, and count (#98).
    let body = todo_body(80);
    let mut slow = TcpStream::connect(("127.0.0.1", port)).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    slow.write_all(format!("POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n50\r\n{}", &body[..60]).as_bytes()).unwrap();
    wait_until_held(&shared, 64);
    // Another unfinished chunk that doesn't fit beside it is refused before its end.
    let refused = exchange(port, &format!("POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n50\r\n{}", &body[..60]));
    assert!(refused.starts_with("HTTP/1.1 503 ") && refused.contains("Retry-After: 1\r\n"), "{}", refused);
    assert_eq!(shared.budget.held(), 64);
    // Once the first has been answered its room comes back.
    slow.write_all(format!("{}\r\n0\r\n\r\n", &body[60..]).as_bytes()).unwrap();
    assert!(read_response(&mut slow).starts_with("HTTP/1.1 201 Created\r\n"));
    wait_until_held(&shared, 0);
    // A chunk of the largest body fits when no other is held, its size line and its CR LF not counted past the limit.
    let whole = todo_body(100);
    slow.write_all(format!("POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n64\r\n{}", whole).as_bytes()).unwrap();
    wait_until_held(&shared, 100);
    slow.write_all(b"\r\n0\r\n\r\n").unwrap();
    assert!(read_response(&mut slow).starts_with("HTTP/1.1 201 Created\r\n"));
    wait_until_held(&shared, 0);
    // And a connection that goes with its chunk unfinished gives its room back.
    slow.write_all(b"POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n50\r\n0123456789").unwrap();
    wait_until_held(&shared, 14);
    drop(slow);
    wait_until_held(&shared, 0);
    server.stop();
}

#[test]
fn the_limits_default_to_the_descriptors_and_the_memory() {
    let config = ServerConfig::default();
    // `ulimit -n` less a quarter, at most 1,024.
    let descriptors = open_files_limit();
    if descriptors > 0 && descriptors < u64::MAX {
        let kept = (descriptors / 4).min(1024);
        assert_eq!(config.max_connections as u64, descriptors - kept);
    }
    assert!(config.max_buffered_bytes >= config.max_body_bytes, "{}", config.max_buffered_bytes);
    // `/proc/meminfo` gives kB.
    let meminfo = "MemTotal:       31803428 kB\nMemFree:          602332 kB\n";
    assert_eq!(crate::server::mem_total(meminfo), Some(31_803_428 * 1024));
    assert_eq!(crate::server::mem_total("MemFree: 1 kB\n"), None);
    assert_eq!(config.max_queued_requests, 4096);
}

#[test]
fn the_byte_limit_is_a_quarter_of_the_memory_and_is_logged_at_startup() {
    use crate::server::{buffered_bytes_for, buffered_note, default_max_buffered_bytes, mem_total};
    const MIB: u64 = 1 << 20;
    // `docker run --memory 256m` and `512m` on a machine of 30 GiB, as #80 ran `example-todo`.
    assert_eq!(buffered_bytes_for(Some(256 * MIB), Some(30 * 1024 * MIB)), 64 << 20);
    assert_eq!(buffered_bytes_for(Some(512 * MIB), Some(30 * 1024 * MIB)), 128 << 20);
    // A group's limit above the machine's memory, or none, leaves the machine's; neither known is 1 GiB.
    assert_eq!(buffered_bytes_for(Some(64 * 1024 * MIB), Some(8 * 1024 * MIB)), 2 << 30);
    assert_eq!(buffered_bytes_for(None, Some(8 * 1024 * MIB)), 2 << 30);
    assert_eq!(buffered_bytes_for(None, None), 1 << 30);
    assert_eq!(buffered_bytes_for(Some(2), None), 1);
    // Here, what this process's control group and `/proc/meminfo` say.
    let machine = std::fs::read_to_string("/proc/meminfo").ok().and_then(|text| mem_total(&text));
    assert_eq!(default_max_buffered_bytes(), buffered_bytes_for(kera_cgroup::memory_limit(), machine));
    assert_eq!(buffered_note(64 << 20), "keratine: request bodies held to 67108864 bytes (64 MiB) at once");
}

/// An app that logs to `memory` alone.
fn logging_to(memory: &Captured) -> App {
    let mut app = App::new();
    app.logger(kera_log::Logger::builder().appender(memory.clone()).build());
    app
}

/// The lines of `memory` that say where the server listens.
fn listening_lines(memory: &Captured) -> Vec<String> {
    memory.lines().into_iter().filter(|line| line.contains("listening on")).collect()
}

#[test]
fn each_listener_is_logged_with_the_address_that_it_is_bound_to() {
    // Port 0, by the port that it became (#169).
    let memory = Captured::new("%level %logger %msg");
    let server = logging_to(&memory).start(0).unwrap();
    assert_ne!(server.port(), 0);
    assert_eq!(listening_lines(&memory), vec![format!("INFO keratine.server keratine: listening on http://0.0.0.0:{}", server.port())]);
    server.stop();
    // Two, in cleartext and under a secure layer, in the order that they were given.
    let memory = Captured::new("%msg");
    let server = logging_to(&memory).serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", Through)]).unwrap();
    let ports: Vec<u16> = server.addresses().iter().map(|address| address.port()).collect();
    let expected = vec![
        format!("keratine: listening on http://127.0.0.1:{}", ports[0]),
        format!("keratine: listening on https://127.0.0.1:{}", ports[1]),
    ];
    assert_eq!(listening_lines(&memory), expected);
    server.stop();
}

#[test]
fn an_address_that_cannot_be_listened_on_is_named_in_the_error() {
    use std::io::ErrorKind;
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = holder.local_addr().unwrap().to_string();
    // The second of two listeners: the error says which, and a caller can still test for the kind (#169).
    let memory = Captured::new("%msg");
    let error = logging_to(&memory).serve(vec![Listen::plain("127.0.0.1:0"), Listen::plain(&taken)]).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    assert_eq!(error.to_string(), format!("cannot listen on {}: Address already in use (os error 98)", taken));
    // What `unwrap` prints.
    assert!(format!("{:?}", error).contains(&taken), "{:?}", error);
    assert!(listening_lines(&memory).is_empty());
    // One that is no address; a name that doesn't resolve goes the same way, but would ask a name server here.
    let error = App::new().start_at("localhost:http").err().unwrap();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.to_string().starts_with("cannot listen on localhost:http: "), "{}", error);
}

#[test]
fn a_soft_descriptor_limit_below_the_hard_one_is_noted_at_startup() {
    use crate::server::{connections_under, descriptor_limits, soft_limit_note};
    // The default follows the soft limit, which `prlimit64` reads with the hard one (#79).
    if let Some((soft, hard)) = descriptor_limits() {
        assert!(soft <= hard, "{} {}", soft, hard);
        assert_eq!(ServerConfig::default().max_connections, connections_under(soft));
    }
    // systemd's default for a service: 768 connections where the hard limit would allow 523,264.
    let note = soft_limit_note(1024, 524_288, 768).unwrap();
    assert!(note.contains("soft limit of 1024 descriptors holds max_connections' default at 768"), "{}", note);
    assert!(note.contains("hard limit of 524288 would allow 523264"), "{}", note);
    assert!(note.contains("`ulimit -n 524288`"), "{}", note);
    // A program that asked for no limit runs out of descriptors at the soft limit too.
    assert!(soft_limit_note(1024, 524_288, usize::MAX).is_some());
    // Nothing to say when the limits are the same, or the program chose fewer connections.
    assert_eq!(soft_limit_note(524_288, 524_288, 523_264), None);
    assert_eq!(soft_limit_note(1024, 524_288, 100), None);
    assert_eq!(connections_under(1024), 768);
    assert_eq!(connections_under(524_288), 523_264);
    assert_eq!(connections_under(u64::MAX), usize::MAX);
}

#[test]
fn the_workers_and_shards_follow_the_processors_that_the_process_may_use() {
    // The processors are the affinity mask's, no more than the control group's CPU quota (#67).
    let processors = kera_cgroup::available_parallelism().map_or(8, |cores| cores.get());
    assert_eq!(ServerConfig::default().workers, (4 * processors).clamp(8, 256));
    // `docker run --cpus 1`: 8 workers in one shard; 64 processors: 256 in 64; 8 processors: 32 in 8.
    assert_eq!(crate::server::shards_for(8, 1), 1);
    assert_eq!(crate::server::shards_for(256, 64), 64);
    assert_eq!(crate::server::shards_for(32, 8), 8);
    // At least four workers in each shard, and at most 64 shards.
    assert_eq!(crate::server::shards_for(8, 8), 2);
    assert_eq!(crate::server::shards_for(1, 8), 1);
    assert_eq!(crate::server::shards_for(1024, 128), 64);
}

#[test]
fn a_client_that_sends_its_whole_body_before_it_reads_sees_the_refusal() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_body_bytes: 1024 * 1024, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    // Past the socket's buffers on both sides, so that the client can't have written it all unless the server read it.
    let body = vec![b'x'; 20 * 1024 * 1024];
    let length = format!("Content-Length: {}", body.len());
    for (fields, status) in [
        (format!("{}\r\n\r\n", length), Status::PAYLOAD_TOO_LARGE),
        (format!("Transfer-Encoding: chunked\r\n\r\n{:x}\r\n", body.len()), Status::PAYLOAD_TOO_LARGE),
        (format!("Host: x\r\n{}\r\n\r\n", length), Status::BAD_REQUEST),
    ] {
        for _ in 0..3 {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream.write_all(format!("POST /todos HTTP/1.1\r\nHost: x\r\n{}", fields).as_bytes()).unwrap();
            for piece in body.chunks(64 * 1024) {
                stream.write_all(piece).unwrap();
            }
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            let reply = String::from_utf8_lossy(&out).to_string();
            assert!(reply.starts_with(&format!("HTTP/1.1 {} ", status.code())) && reply.ends_with(status.reason()), "{}", reply);
        }
    }
    // Each was closed as its client closed it.
    let shared = server.shared();
    wait_until(|| shared.connections() == 0);
    server.stop();
}

/// Sends a chunked body whose second chunk is past the limit of `lingering_app`, and reads the 413 and the server's end.
fn refused_halfway(port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let body = "x".repeat(50);
    stream.write_all(format!("POST /todos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n32\r\n{}\r\nff\r\n{}", body, body).as_bytes()).unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    assert!(out.starts_with(b"HTTP/1.1 413 "), "{}", String::from_utf8_lossy(&out));
    stream
}

fn lingering_app(body_timeout: Duration) -> Server {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 2, max_body_bytes: 100, body_timeout, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn a_refused_connection_is_let_go_when_its_client_is_silent_and_when_it_goes_on_sending() {
    // Silent: closed after a second, long before the body's time is up. Until then it counts, and holds no room.
    let server = lingering_app(Duration::from_secs(60));
    let shared = server.shared();
    let started = Instant::now();
    let silent = refused_halfway(server.port());
    // The client may see the server's end before the worker that shut the socket lets the body's room go (#165). A
    // connection that closes stops counting before its room goes back, so this holds only if it lingers without any.
    wait_until(|| shared.budget.held() == 0);
    assert_eq!(shared.connections(), 1);
    wait_until(|| shared.connections() == 0);
    assert!(started.elapsed() >= Duration::from_millis(900), "took {:?}", started.elapsed());
    drop(silent);
    server.stop();

    // Sending all the time: closed once the body's time is up, which is past the second.
    let server = lingering_app(Duration::from_millis(1500));
    let shared = server.shared();
    let started = Instant::now();
    let mut busy = refused_halfway(server.port());
    let mut piece = 0;
    while busy.write_all(&[b'x'; 1000]).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(5), "still taken after {:?}", started.elapsed());
        piece += 1;
        // At times faster than the server's turns, at times not.
        if piece % 100 == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(started.elapsed() >= Duration::from_millis(1400), "took {:?}", started.elapsed());
    wait_until(|| shared.connections() == 0);
    server.stop();
}

#[test]
fn stop_does_not_wait_for_a_connection_that_lingers() {
    let server = lingering_app(Duration::from_secs(60));
    let mut busy = refused_halfway(server.port());
    let sending = std::thread::spawn(move || {
        while busy.write_all(b"x").is_ok() {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.shared().connections(), 1);
    let stopped = server.stop();
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took < Duration::from_secs(1), "took {:?}", stopped.took);
    sending.join().unwrap();
}

/// Reads one response from a kept-alive connection, by its `Content-Length`.
pub(crate) fn read_response(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&out).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|line| line.strip_prefix("Content-Length: ")).and_then(|value| value.parse::<usize>().ok());
            if length.is_some_and(|length| body.len() >= length) {
                return text;
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return text,
            Ok(count) => out.extend_from_slice(&chunk[..count]),
        }
    }
}

#[test]
fn a_shard_whose_workers_are_all_held_is_helped_by_the_others() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Eight workers wait in two shards of four, and the connections go to the shards in turn (#59); with one processor
    // there is one shard, and nothing to show.
    if kera_cgroup::available_parallelism().map_or(1, |cores| cores.get()) < 2 {
        return;
    }
    // A handler of `/held` counts itself and waits until the test lets it go.
    let running = Arc::new(AtomicUsize::new(0));
    let is_open = Arc::new(AtomicUsize::new(0));
    let mut app = hello_app();
    let (held_running, held_open) = (running.clone(), is_open.clone());
    app.get("/held", move |_: &Request| {
        held_running.fetch_add(1, Ordering::SeqCst);
        let started = Instant::now();
        while held_open.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        held_running.fetch_sub(1, Ordering::SeqCst);
        Ok(Response::text("held"))
    });
    app.config(ServerConfig { workers: 8, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let mut conns = Vec::new();
    for index in 0..9 {
        let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        conn.write_all(format!("GET /hello/{} HTTP/1.1\r\nHost: x\r\n\r\n", index).as_bytes()).unwrap();
        let reply = read_response(&mut conn);
        assert!(reply.ends_with(&format!("Hello, {}", index)), "{}", reply);
        conns.push(conn);
    }
    // Three times, each once the poller has stopped looking at the shards, 250 ms after it last found one held, and
    // gone back to its sleep of up to 250 ms, which help waited out before #68.
    let mut slowest = Duration::ZERO;
    for round in 0..3 {
        std::thread::sleep(Duration::from_millis(600));
        // The first shard's four workers are each held by a handler.
        is_open.store(0, Ordering::SeqCst);
        for index in [0, 2, 4, 6] {
            conns[index].write_all(b"GET /held HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        }
        let waited = Instant::now();
        while running.load(Ordering::SeqCst) < 4 && waited.elapsed() < Duration::from_secs(2) {
            std::thread::yield_now();
        }
        assert_eq!(running.load(Ordering::SeqCst), 4);
        // The ninth connection is in that shard too, and a worker of the other shard answers it.
        let started = Instant::now();
        conns[8].write_all(format!("GET /hello/late{} HTTP/1.1\r\nHost: x\r\n\r\n", round).as_bytes()).unwrap();
        let reply = read_response(&mut conns[8]);
        slowest = slowest.max(started.elapsed());
        assert!(reply.ends_with(&format!("Hello, late{}", round)), "{}", reply);
        is_open.store(1, Ordering::SeqCst);
        for index in [0, 2, 4, 6] {
            assert!(read_response(&mut conns[index]).ends_with("held"));
        }
    }
    // Help starts two looks of 20 ms after the shard's last worker is taken, not after the rest of the poller's sleep of
    // up to 250 ms (#68).
    assert!(slowest < Duration::from_millis(100), "took {:?}", slowest);
    drop(conns);
    server.stop();
}

#[test]
fn the_shards_of_a_held_server_share_its_workers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Twelve workers wait in three shards of four, and the connections go to the shards in turn. With two shards the
    // workers of each would help the other alone, in whatever order.
    const SHARDS: usize = 3;
    const ANSWERS: usize = 480;
    if kera_cgroup::available_parallelism().map_or(1, |cores| cores.get()) < SHARDS {
        return;
    }
    let mut app = App::new();
    app.get("/wait", |_: &Request| {
        std::thread::sleep(Duration::from_millis(50));
        Ok(Response::text("waited"))
    });
    app.config(ServerConfig { workers: 4 * SHARDS, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    // Twenty connections of each shard ask again and again, five times as many as there are workers, until all of them
    // together have had 480 answers, 40 for each worker, which takes 2 seconds.
    let conns: Vec<TcpStream> = (0..20 * SHARDS).map(|_| TcpStream::connect(("127.0.0.1", server.port())).unwrap()).collect();
    let answers: Arc<Vec<AtomicUsize>> = Arc::new((0..SHARDS).map(|_| AtomicUsize::new(0)).collect());
    let total = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::new();
    for (index, mut conn) in conns.into_iter().enumerate() {
        let (answers, total) = (answers.clone(), total.clone());
        clients.push(std::thread::spawn(move || {
            conn.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            while total.load(Ordering::SeqCst) < ANSWERS {
                conn.write_all(b"GET /wait HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                assert!(read_response(&mut conn).ends_with("waited"));
                if total.fetch_add(1, Ordering::SeqCst) < ANSWERS {
                    answers[index % SHARDS].fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    for client in clients {
        client.join().unwrap();
    }
    let answers: Vec<usize> = answers.iter().map(|count| count.load(Ordering::SeqCst)).collect();
    // A third each, where the workers of every shard once went to the first stuck one for up to 64 events, and the last
    // shard had next to nothing (#235).
    assert!(answers.iter().all(|&count| count >= ANSWERS / 5), "answers of each shard: {:?}", answers);
    server.stop();
}

#[test]
fn a_shard_that_is_never_without_requests_helps_a_held_one() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    // Two shards of four workers. The first's are held, and the second has forty connections that ask again at once for
    // what takes a millisecond, so its set is never empty (#235).
    if kera_cgroup::available_parallelism().map_or(1, |cores| cores.get()) < 2 {
        return;
    }
    let running = Arc::new(AtomicUsize::new(0));
    let is_open = Arc::new(AtomicBool::new(false));
    let mut app = hello_app();
    let (held_running, held_open) = (running.clone(), is_open.clone());
    app.get("/held", move |_: &Request| {
        held_running.fetch_add(1, Ordering::SeqCst);
        let started = Instant::now();
        while !held_open.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Response::text("held"))
    });
    app.get("/short", |_: &Request| {
        std::thread::sleep(Duration::from_millis(1));
        Ok(Response::text("short"))
    });
    app.config(ServerConfig { workers: 8, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let (mut firsts, mut seconds) = (Vec::new(), Vec::new());
    for index in 0..80 {
        let conn = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        if index % 2 == 0 { firsts.push(conn) } else { seconds.push(conn) }
    }
    for conn in &mut firsts[..4] {
        conn.write_all(b"GET /held HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    }
    let waited = Instant::now();
    while running.load(Ordering::SeqCst) < 4 && waited.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(running.load(Ordering::SeqCst), 4);
    let is_over = Arc::new(AtomicBool::new(false));
    let mut clients = Vec::new();
    for mut conn in seconds {
        let is_over = is_over.clone();
        clients.push(std::thread::spawn(move || {
            while !is_over.load(Ordering::SeqCst) {
                conn.write_all(b"GET /short HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                assert!(read_response(&mut conn).ends_with("short"));
            }
        }));
    }
    std::thread::sleep(Duration::from_millis(200));
    // While the four are held, for 10 seconds if nothing lets them go, the others of their shard are answered.
    let started = Instant::now();
    for conn in &mut firsts[4..] {
        conn.write_all(b"GET /hello/late HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    }
    for conn in &mut firsts[4..] {
        assert!(read_response(conn).ends_with("Hello, late"));
    }
    let took = started.elapsed();
    is_open.store(true, Ordering::SeqCst);
    is_over.store(true, Ordering::SeqCst);
    for client in clients {
        client.join().unwrap();
    }
    for conn in &mut firsts[..4] {
        assert!(read_response(conn).ends_with("held"));
    }
    assert!(took < Duration::from_secs(5), "took {:?}", took);
    server.stop();
}

/// The body of `/large`: more than the socket's buffers on both sides hold, so a client that reads none of it stops it.
fn large_body() -> Vec<u8> {
    (0..32 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect()
}

/// `hello_app` with `/large`, on `config`.
fn large_app(config: ServerConfig) -> Server {
    let mut app = hello_app();
    app.get("/large", |_: &Request| Ok(Response::bytes("application/octet-stream", large_body())));
    app.config(config);
    app.start_at("127.0.0.1:0").unwrap()
}

/// Connects, asks for `/large` with `after` sent behind it, and reads only the answer's first byte.
fn begin_large(port: u16, after: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    stream.write_all(format!("GET /large HTTP/1.1\r\nHost: x\r\n\r\n{}", after).as_bytes()).unwrap();
    let mut first = [0u8; 1];
    stream.read_exact(&mut first).unwrap();
    assert_eq!(first[0], b'H');
    stream
}

/// Reads a connection to its end and gives the first response's body and what came after it.
fn large_and_rest(stream: &mut TcpStream) -> (Vec<u8>, String) {
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    let head = out.windows(4).position(|window| window == b"\r\n\r\n").unwrap() + 4;
    let mut body = out.split_off(head);
    let rest = body.split_off(body.len().min(32 * 1024 * 1024));
    (body, String::from_utf8_lossy(&rest).to_string())
}

#[test]
fn clients_that_read_a_large_response_slowly_hold_no_worker() {
    let server = large_app(ServerConfig { workers: 2, ..ServerConfig::default() });
    let port = server.port();
    // More slow readers than workers, each with a request sent ahead (#101).
    let ahead = "GET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let mut slow: Vec<TcpStream> = (0..3).map(|_| begin_large(port, ahead)).collect();
    std::thread::sleep(Duration::from_millis(100));
    for index in 0..5 {
        let started = Instant::now();
        let mut other = TcpStream::connect(("127.0.0.1", port)).unwrap();
        other.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        other.write_all(format!("GET /hello/{} HTTP/1.1\r\nHost: x\r\n\r\n", index).as_bytes()).unwrap();
        let reply = read_response(&mut other);
        assert!(reply.ends_with(&format!("Hello, {}", index)), "after {:?}: {}", started.elapsed(), reply);
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
        // The slow ones go on meanwhile, a piece at a time.
        for stream in &mut slow {
            let mut piece = vec![0u8; 100_000];
            stream.read_exact(&mut piece).unwrap();
        }
    }
    // Each gets every byte in the end, and only then the answer to the request behind it.
    let whole = large_body();
    for stream in &mut slow {
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        let end = out.windows(9).rposition(|window| window == b"HTTP/1.1 ").unwrap();
        assert!(out.ends_with(b"Hello, next"));
        assert!(whole.ends_with(&out[..end]) && end > 30 * 1024 * 1024, "{} bytes", end);
    }
    server.stop();
}

#[test]
fn a_response_is_cut_once_its_client_takes_nothing_and_not_while_it_reads() {
    let write_timeout = Duration::from_millis(400);
    let server = large_app(ServerConfig { workers: 2, write_timeout, ..ServerConfig::default() });
    let port = server.port();
    let shared = server.shared();
    // One reads nothing more, and one 256 KiB each 20 ms, which takes several times write_timeout for all of it.
    let mut stopped = begin_large(port, "");
    let stopped_at = Instant::now();
    let mut steady = begin_large(port, "GET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    let started = Instant::now();
    let mut out = vec![b'H'];
    let mut piece = vec![0u8; 256 * 1024];
    let mut cut_after = None;
    loop {
        let count = steady.read(&mut piece).unwrap();
        if count == 0 {
            break;
        }
        out.extend_from_slice(&piece[..count]);
        if cut_after.is_none() && shared.connections() == 1 {
            cut_after = Some(stopped_at.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started.elapsed() > write_timeout * 3, "took {:?}", started.elapsed());
    assert!(out.ends_with(b"Hello, next") && out.len() > 32 * 1024 * 1024, "{} bytes", out.len());
    // The one that read nothing was let go meanwhile, with its response short.
    let cut_after = cut_after.expect("the client that stopped reading wasn't cut");
    assert!(cut_after >= write_timeout / 2 && cut_after < Duration::from_secs(2), "after {:?}", cut_after);
    let mut short = Vec::new();
    let _ = stopped.read_to_end(&mut short);
    assert!(short.len() < 32 * 1024 * 1024, "{} bytes", short.len());
    server.stop();
}

/// Waits up to 5 seconds for `is_so`.
pub(crate) fn wait_until(is_so: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_secs(5), "it didn't come to be so in 5 seconds");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Reads `bytes` more of a response into `out`.
fn read_more(stream: &mut TcpStream, out: &mut Vec<u8>, bytes: usize) {
    let mut piece = vec![0u8; bytes];
    stream.read_exact(&mut piece).unwrap();
    out.extend_from_slice(&piece);
}

/// Holds what the kernel receives ahead of the client to 128 KiB, which it would otherwise raise as the client reads,
/// up to the 32 MiB that `net.ipv4.tcp_rmem` may allow.
pub(crate) fn hold_receive_buffer(stream: &TcpStream) {
    const SOL_SOCKET: u32 = 1;
    const SO_RCVBUF: u32 = 8;
    let bytes = 65536u32.to_le_bytes();
    assert_eq!(std::os::linux::setsockopt_rcvbuf(stream.as_raw_fd() as u32, SOL_SOCKET, SO_RCVBUF, Some(&bytes), 4), 0);
}

#[test]
fn responses_that_slow_clients_leave_are_held_to_the_limit_and_a_steady_download_ends_whole() {
    const LARGE: usize = 32 * 1024 * 1024;
    let limit = 3 * LARGE + LARGE / 2;
    let server = large_app(ServerConfig { workers: 2, max_unsent_bytes: limit, ..ServerConfig::default() });
    let port = server.port();
    let shared = server.shared();
    shared.window.is_say_cut_off.store(true, std::sync::atomic::Ordering::SeqCst);
    let ahead = "GET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    // One reads half of its response once it waits, and 512 KiB more as each of the others comes. The sockets hold a
    // few MiB, so it still waits in the server when the last has come, however long they took (#143).
    let mut steady = begin_large(port, ahead);
    hold_receive_buffer(&steady);
    wait_until(|| shared.unsent.held() >= LARGE);
    let mut out = vec![b'H'];
    read_more(&mut steady, &mut out, LARGE / 2);
    // Eight ask for as much and take a little of it: three stay beside the steady one, which is one more than fits, as
    // the largest doesn't count (#122). Each is waited for until it is counted, or until one has been cut for it.
    let mut slow = Vec::new();
    for index in 0..8 {
        slow.push(begin_large(port, ahead));
        let waiting = (index + 2).min(4);
        wait_until(|| shared.connections() == waiting && (waiting * LARGE..waiting * (LARGE + 1024)).contains(&shared.unsent.held()));
        read_more(&mut steady, &mut out, 512 * 1024);
    }
    steady.read_to_end(&mut out).unwrap();
    assert!(out.ends_with(b"Hello, next") && out.len() > LARGE, "{} bytes", out.len());
    // Those that were cut end short, and the rest go on: each gets all of it once it reads, and the answer behind it.
    let (mut whole, mut short) = (0, 0);
    for stream in &mut slow {
        let mut out = Vec::new();
        if let Err(error) = stream.read_to_end(&mut out) {
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset, "after {} bytes", out.len());
        }
        if out.len() > LARGE && out.ends_with(b"Hello, next") {
            whole += 1;
        } else {
            assert!(out.len() < LARGE, "{} bytes", out.len());
            short += 1;
        }
    }
    assert_eq!((whole, short), (3, 5));
    wait_until(|| shared.unsent.held() == 0);
    server.stop();
    // Each connection that was cut counts once (#147).
    assert_eq!(shared.unsent.take_cut(), 5);
}

#[test]
fn a_response_larger_than_the_limit_goes_alone_and_beside_small_ones() {
    let server = large_app(ServerConfig { workers: 2, max_unsent_bytes: 1024 * 1024, ..ServerConfig::default() });
    let port = server.port();
    let mut lone = begin_large(port, "GET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.shared().unsent.held() > 1024 * 1024);
    assert!(exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").ends_with("Hello, a"));
    let (body, rest) = large_and_rest(&mut lone);
    assert!(body.len() >= 32 * 1024 * 1024 - 1 && rest.ends_with("Hello, next"), "{} bytes, then {}", body.len(), rest);
    server.stop();
}

/// `hello_app` on `config`, in cleartext and then through a secure layer that protects nothing, with
/// `large_body` as the program's own bytes in `/static/large`, and a part of it in `/{kind}/{length}`, as those or a copy.
fn static_app(config: ServerConfig) -> Server {
    let large: &'static [u8] = large_body().leak();
    let mut app = hello_app();
    app.get("/static/large", move |_: &Request| Ok(Response::bytes("application/octet-stream", large)));
    app.get("/{kind}/{length}", move |req: &Request| {
        let part = &large[..req.path_param_i64("length")? as usize];
        let body = if req.path_param("kind")? == "static" { Body::from(part) } else { Body::from(part.to_vec()) };
        Ok(Response::empty(Status::OK).with_body(body))
    });
    app.config(config);
    app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", Through)]).unwrap()
}

/// Asks for `path`, with `/hello/next` behind it, and reads only the answer's first byte. What the client's socket takes
/// is held, so that a client that stops reading shows no rate as the kernel takes more for it.
fn begin(port: u16, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    hold_receive_buffer(&stream);
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    stream.write_all(format!("GET {} HTTP/1.1\r\nHost: x\r\n\r\nGET /hello/next HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", path).as_bytes()).unwrap();
    stream.read_exact(&mut [0u8; 1]).unwrap();
    stream
}

#[test]
fn a_body_goes_whole_at_every_size_around_what_is_copied_behind_the_head() {
    let server = static_app(ServerConfig { workers: 2, ..ServerConfig::default() });
    let large = large_body();
    for port in [server.port(), server.addresses()[1].port()] {
        for kind in ["static", "owned"] {
            let mut head = 0;
            // The head and 64 KiB less it are copied together (#159), and what is past that goes from where it is.
            for (about, less) in [(0, 0), (1, 0), (10_000, 0), (65_536, 1), (65_537, 1), (65_535, 1), (65_536, 0), (300_000, 0)] {
                let length = about - less * head;
                let mut stream = begin(port, &format!("/{}/{}", kind, length));
                let mut out = Vec::new();
                stream.read_to_end(&mut out).unwrap();
                head = out.windows(4).position(|window| window == b"\r\n\r\n").unwrap() + 5;
                assert!(out[head - 1..].starts_with(&large[..length]), "{} bytes, {}", length, kind);
                let next = String::from_utf8_lossy(&out[head - 1 + length..]).to_string();
                assert!(next.starts_with("HTTP/1.1 200 OK") && next.ends_with("Hello, next"), "{} bytes, {}, then {}", length, kind, next);
            }
        }
    }
    let head = exchange(server.port(), "HEAD /static/300000 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(head.contains("\r\nContent-Length: 300000\r\n") && head.ends_with("\r\n\r\n"), "{}", head);
    server.stop();
}

#[test]
fn a_response_holds_what_was_copied_of_it_and_not_the_program_s_own_bytes() {
    use crate::secure::{Link, Outgoing};
    let large: &'static [u8] = large_body().leak();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for (is_secure, is_static) in [(false, true), (true, true), (false, false), (true, false)] {
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = listener.accept().unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut link = Link::new(socket, if is_secure { Some(Through.open().unwrap()) } else { None });
        let body = if is_static { Body::from(large) } else { Body::from(large.to_vec()) };
        let mut out = Outgoing::new(b"head".to_vec(), body);
        let own = if is_static { 0 } else { large.len() };
        assert_eq!((out.held(), out.left()), (65_536 + own, large.len() + 4));
        let pushed = link.push(&mut out, usize::MAX).unwrap();
        // The socket is full, and the copy behind the head has gone from it and from memory; under a secure layer, the
        // piece that was protected last hasn't.
        assert!(!pushed.is_done && pushed.moved > 65_536);
        assert_eq!(out.left(), large.len() + 4 - pushed.moved);
        assert_eq!(out.held(), own + if is_secure { 65_536 } else { 0 });
    }
}

#[test]
fn slow_clients_of_the_program_s_own_bytes_hold_nothing_and_are_not_cut() {
    // Room for one byte, and eight that leave 32 MiB each, which take no memory (#159).
    let server = static_app(ServerConfig { workers: 2, max_unsent_bytes: 1, ..ServerConfig::default() });
    let shared = server.shared();
    shared.window.is_say_cut_off.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut slow: Vec<TcpStream> = (0..8).map(|_| begin(server.port(), "/static/large")).collect();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!((shared.unsent.held(), shared.unsent.take_cut(), shared.connections()), (0, 0, 8));
    let whole = large_body();
    for stream in &mut slow {
        let (body, rest) = large_and_rest(stream);
        assert!(body == whole && rest.ends_with("Hello, next"), "{} bytes, then {}", body.len(), rest);
    }
    server.stop();
    assert_eq!(shared.unsent.take_cut(), 0);
}

#[test]
fn a_response_that_holds_little_is_not_cut_before_those_that_hold_much() {
    const HALF: usize = 16 * 1024 * 1024;
    let server = static_app(ServerConfig { workers: 2, max_unsent_bytes: HALF + HALF / 2, ..ServerConfig::default() });
    let shared = server.shared();
    shared.window.is_say_cut_off.store(true, std::sync::atomic::Ordering::SeqCst);
    let port = server.addresses()[1].port();
    // Under a secure layer the program's own bytes hold the piece that was protected last. This one has twice as much to go
    // as the rest and has waited longer than they have.
    let mut little = begin(port, "/static/large");
    wait_until(|| shared.unsent.held() > 0);
    assert!(shared.unsent.held() <= 65_536, "{} held", shared.unsent.held());
    // It counts as a response of the size that it holds, whatever its client took while the sockets' buffers grew.
    let pace = shared.unsent.pace(0).unwrap();
    assert!(pace.left <= 65_536, "{} left", pace.left);
    std::thread::sleep(Duration::from_millis(300));
    // Three that hold theirs whole are one more than fits beside the largest.
    let mut much: Vec<TcpStream> = Vec::new();
    for count in 1..=3 {
        much.push(begin(port, &format!("/owned/{}", HALF)));
        let waiting = count.min(2);
        wait_until(|| shared.connections() == 1 + waiting && shared.unsent.held() > waiting * HALF);
    }
    let (body, rest) = large_and_rest(&mut little);
    assert!(body == large_body() && rest.ends_with("Hello, next"), "{} bytes, then {}", body.len(), rest);
    drop(much);
    server.stop();
    assert_eq!(shared.unsent.take_cut(), 1);
}

#[test]
fn the_response_that_would_wait_longest_is_the_one_cut() {
    use crate::server::unsent_note;
    use crate::unsent::{Pace, Place, Unsent, Wait, Waiter};
    const MB: usize = 1_000_000;
    let start = Instant::now();
    let now = start + Duration::from_secs(60);
    let pace = |left: usize, moved: usize, seconds: u64| Pace { left, moved, since: now - Duration::from_secs(seconds) };
    // 10 MB: a download at 100 KB/s for 30 seconds, one that has just begun, and one that takes 1 KB/s.
    let steady = pace(7 * MB, 3 * MB, 30).remaining(now);
    let new = pace(10 * MB, 0, 0).remaining(now);
    let trickle = pace(10 * MB, 30_000, 30).remaining(now);
    assert!(steady < new && new < trickle, "{} {} {}", steady, new, trickle);

    let unsent = Arc::new(Unsent::new(25 * MB));
    let mut waiters: Vec<Waiter> = (0..4).map(|_| Waiter::new(&unsent)).collect();
    let paces = [pace(7 * MB, 3 * MB, 30), pace(10 * MB, 30_000, 30), pace(10 * MB, 0, 0), pace(1, 0, 0)];
    for (waiter, pace) in waiters.iter_mut().zip(paces) {
        waiter.note(Wait { held: 10 * MB, largest: 10 * MB, pace, place: Place::Http2 });
    }
    // 40 MB, of which the largest doesn't count: one goes, the slowest, and the rest are within the limit.
    assert_eq!(unsent.past_limit(now).map(|(id, _)| id), Some(waiters[1].id()));
    assert!(unsent.past_limit(now).is_none());
    // The choice counts as no cut until one is made (#147).
    assert_eq!((unsent.held(), unsent.take_cut()), (30 * MB, 0));
    unsent.count_cut();
    assert_eq!((unsent.take_cut(), unsent.take_cut()), (1, 0));
    // The one chosen is out of the sum, whatever it notes, until its cut has been made, even if a worker has all of it in
    // hand in between; what is left is counted then (#148).
    waiters[1].note(Wait { held: 10 * MB, largest: 10 * MB, pace: paces[1], place: Place::Http2 });
    waiters[1].clear();
    waiters[1].note(Wait { held: 10 * MB, largest: 10 * MB, pace: paces[1], place: Place::Http2 });
    assert!(unsent.held() == 30 * MB && unsent.past_limit(now).is_none(), "{} held", unsent.held());
    waiters[1].end();
    waiters[1].note(Wait { held: 4 * MB, largest: 4 * MB, pace: paces[1], place: Place::Http2 });
    assert_eq!(unsent.held(), 34 * MB);
    waiters[1].clear();
    assert_eq!(unsent.held(), 30 * MB);
    // Noted again, it takes the place of what it said before; dropped, it gives it back.
    waiters[0].note(Wait { held: 5 * MB, largest: 5 * MB, pace: paces[0], place: Place::Http2 });
    assert_eq!(unsent.held(), 25 * MB);
    waiters[2].clear();
    waiters.truncate(1);
    assert_eq!(unsent.held(), 5 * MB);
    drop(waiters);
    assert_eq!(unsent.held(), 0);
    assert_eq!(unsent_note(128 << 20), "keratine: responses that wait for slow clients held to 134217728 bytes (128 MiB) at once");
}

#[test]
fn a_connection_cut_while_a_worker_has_it_in_hand_is_not_counted_again() {
    use crate::unsent::{Pace, Place, Unsent, Wait, Waiter};
    const MB: usize = 1_000_000;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = Arc::new(TcpStream::connect(listener.local_addr().unwrap()).unwrap());
    let now = Instant::now();
    let unsent = Arc::new(Unsent::new(25 * MB));
    let mut waiters: Vec<Waiter> = (0..4).map(|_| Waiter::new(&unsent)).collect();
    let wait = |left: usize| {
        let pace = Pace { left: left * MB, moved: 0, since: now };
        Wait { held: 10 * MB, largest: 10 * MB, pace, place: Place::Http1(0, socket.clone()) }
    };
    for (left, waiter) in (7..).zip(&mut waiters) {
        waiter.note(wait(left));
    }
    assert_eq!(unsent.past_limit(now).map(|(id, _)| id), Some(waiters[3].id()));
    // Its worker, which sent some more meanwhile, parks it again before it sees that the socket is shut: that has no
    // other cut in its place (#143).
    waiters[3].note(wait(9));
    assert!(unsent.past_limit(now).is_none() && unsent.held() == 30 * MB, "{} held", unsent.held());
    waiters[3].clear();
    // One that wasn't cut is noted again as before, and a new one is counted.
    waiters[0].note(wait(3));
    let mut new = Waiter::new(&unsent);
    new.note(wait(20));
    assert_eq!((unsent.held(), unsent.past_limit(now).map(|(id, _)| id)), (40 * MB, Some(new.id())));
    drop(waiters);
    drop(new);
    assert_eq!(unsent.held(), 0);
}

#[test]
fn pieces_go_in_order_and_are_let_go_as_they_have_gone() {
    use crate::pieces::Pieces;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    socket.set_nonblocking(true).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    // Two small ones that join, one of 16 MiB that no socket takes at once, and small ones after it.
    let large = large_body()[..16 * 1024 * 1024].to_vec();
    let mut pieces = Pieces::default();
    for piece in [&b"one"[..], b"", b"two", &large, b"three"] {
        pieces.push(piece.to_vec());
    }
    assert_eq!((pieces.held(), pieces.left()), (large.len() + 11, large.len() + 11));
    let (sent, is_broken) = pieces.write_to(&socket);
    assert!(sent > 6 && sent < large.len() && !is_broken && !pieces.is_empty());
    // The first piece has gone and the large one is held whole.
    assert_eq!((pieces.held(), pieces.left()), (large.len() + 5, large.len() + 11 - sent));
    // What came meanwhile goes behind what a writer brings back.
    let mut later = Pieces::default();
    later.push(b"four".to_vec());
    pieces.append(&mut later);
    assert!(later.is_empty() && later.held() == 0);
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        peer.read_to_end(&mut out).unwrap();
        out
    });
    while !pieces.is_empty() {
        let (_, is_broken) = pieces.write_to(&socket);
        assert!(!is_broken);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!((pieces.held(), pieces.left()), (0, 0));
    drop(socket);
    let out = reader.join().unwrap();
    assert!(out.starts_with(b"onetwo") && out.ends_with(b"threefour") && out[6..6 + large.len()] == large[..], "{} bytes", out.len());
}

/// What `LongFlight` says to a client's first byte: more than the socket's buffers on both sides hold.
const FLIGHT: usize = 16 * 1024 * 1024;

/// A secure layer that protects nothing: its handshake is a byte from the client, `FLIGHT` bytes from the server, and
/// another byte from the client.
struct LongFlight;

struct LongFlightConnection {
    steps: usize,
    output: Vec<u8>,
    came: Vec<u8>,
}

impl Secure for LongFlight {
    fn start(&mut self, _: &[&[u8]]) -> std::io::Result<()> {
        Ok(())
    }

    fn open(&self) -> std::io::Result<Box<dyn SecureConnection>> {
        Ok(Box::new(LongFlightConnection { steps: 0, output: Vec::new(), came: Vec::new() }))
    }
}

/// A secure layer that protects nothing and has no handshake.
struct Through;

impl Secure for Through {
    fn start(&mut self, _: &[&[u8]]) -> std::io::Result<()> {
        Ok(())
    }

    fn open(&self) -> std::io::Result<Box<dyn SecureConnection>> {
        Ok(Box::new(LongFlightConnection { steps: 2, output: Vec::new(), came: Vec::new() }))
    }
}

impl SecureConnection for LongFlightConnection {
    fn received(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        for &byte in bytes {
            match self.steps {
                0 => self.output.extend((0..FLIGHT).map(|i| (i % 251) as u8)),
                1 => {}
                _ => self.came.push(byte),
            }
            self.steps = (self.steps + 1).min(2);
        }
        Ok(())
    }

    fn is_handshaking(&self) -> bool {
        self.steps < 2
    }

    fn read(&mut self, buffer: &mut [u8]) -> usize {
        let count = buffer.len().min(self.came.len());
        for (to, from) in buffer.iter_mut().zip(self.came.drain(..count)) {
            *to = from;
        }
        count
    }

    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.output.extend_from_slice(data);
        Ok(())
    }

    fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    fn close(&mut self) {}

    fn has_peer_closed(&self) -> bool {
        false
    }

    fn protocol(&self) -> Option<&[u8]> {
        None
    }
}

#[test]
fn a_handshake_ends_when_its_flight_waits_for_the_client_and_holds_no_worker() {
    let mut app = hello_app();
    app.config(ServerConfig { workers: 1, head_timeout: Duration::from_secs(5), ..ServerConfig::default() });
    let server = app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", LongFlight)]).unwrap();
    let mut shaking = TcpStream::connect(("127.0.0.1", server.addresses()[1].port())).unwrap();
    shaking.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    shaking.write_all(b"a").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // The one worker answers another client while the flight waits (#123).
    let started = Instant::now();
    let other = exchange(server.port(), "GET /hello/b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(other.ends_with("Hello, b") && started.elapsed() < Duration::from_secs(1), "{} after {:?}", other, started.elapsed());
    // Once the client reads, the whole flight comes, the handshake ends, and a request is served.
    let mut flight = vec![0u8; FLIGHT];
    shaking.read_exact(&mut flight).unwrap();
    assert!(flight.iter().enumerate().all(|(i, &byte)| byte == (i % 251) as u8));
    shaking.write_all(b"bGET /hello/a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    shaking.read_to_end(&mut answer).unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n") && answer.ends_with(b"Hello, a"));

    // One that never reads is closed at `head_timeout`, as one that stalls elsewhere in its handshake is.
    let mut stalled = TcpStream::connect(("127.0.0.1", server.addresses()[1].port())).unwrap();
    stalled.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let started = Instant::now();
    stalled.write_all(b"a").unwrap();
    std::thread::sleep(Duration::from_millis(5600));
    let mut rest = Vec::new();
    let _ = stalled.read_to_end(&mut rest);
    assert!(rest.len() < FLIGHT && started.elapsed() < Duration::from_secs(7), "{} after {:?}", rest.len(), started.elapsed());
    server.stop();
}

#[test]
fn stop_lets_a_parked_response_finish() {
    let server = large_app(ServerConfig { workers: 2, stop_timeout: Duration::from_secs(5), ..ServerConfig::default() });
    let mut slow = begin_large(server.port(), "");
    std::thread::sleep(Duration::from_millis(100));
    let reading = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        large_and_rest(&mut slow)
    });
    let stopped = server.stop();
    let (body, rest) = reading.join().unwrap();
    assert!(body == large_body() && rest.is_empty(), "{} bytes, then {}", body.len(), rest);
    assert_eq!(stopped.cut, 0);
    assert!(stopped.took >= Duration::from_millis(400) && stopped.took < Duration::from_secs(4), "took {:?}", stopped.took);
}

#[test]
fn every_shard_times_out_and_stops_its_connections() {
    // Sixteen workers wait in up to four shards, and eight connections go to them in turn (#59).
    let mut app = hello_app();
    app.config(ServerConfig { workers: 16, head_timeout: Duration::from_millis(300), ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    let mut halves = Vec::new();
    for _ in 0..8 {
        let mut half = TcpStream::connect(("127.0.0.1", port)).unwrap();
        half.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        half.write_all(b"GET /hello/h HTTP/1.1\r\nHost: x\r\n").unwrap();
        halves.push(half);
    }
    for half in &mut halves {
        let mut out = Vec::new();
        let _ = half.read_to_end(&mut out);
        assert!(out.starts_with(b"HTTP/1.1 408 "), "{}", String::from_utf8_lossy(&out));
    }
    let mut kept = Vec::new();
    for index in 0..8 {
        let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        conn.write_all(format!("GET /hello/{} HTTP/1.1\r\nHost: x\r\n\r\n", index).as_bytes()).unwrap();
        assert!(read_response(&mut conn).ends_with(&format!("Hello, {}", index)));
        kept.push(conn);
    }
    // Stopping closes every shard's idle connections at once.
    let stopped = server.stop();
    assert!(stopped.took < Duration::from_secs(1), "took {:?}", stopped.took);
    for conn in &mut kept {
        let mut byte = [0u8; 1];
        assert_eq!(conn.read(&mut byte).unwrap_or(1), 0);
    }
}

#[test]
fn the_poller_takes_no_table_lock_on_a_wake_where_no_deadline_has_come() {
    // A connection waits in each shard with its deadline 10 seconds off, so the poller sleeps 250 ms at a time (#91).
    let mut app = hello_app();
    app.config(ServerConfig { workers: 8, head_timeout: Duration::from_secs(10), ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let shared = server.shared();
    let (shards, _) = shared.shards_with_deadlines();
    let conns: Vec<TcpStream> = (0..shards).map(|_| TcpStream::connect(("127.0.0.1", server.port())).unwrap()).collect();
    let started = Instant::now();
    while shared.shards_with_deadlines().1 < shards && started.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shared.shards_with_deadlines(), (shards, shards));
    // While every shard's table is locked, the poller goes on waking, about four times a second: a wake that took a
    // table's lock would wait for it, and stop the count.
    let woke = shared.with_tables_held(|| {
        let before = shared.wakes();
        std::thread::sleep(Duration::from_secs(1));
        shared.wakes() - before
    });
    assert!(woke >= 2, "woke {} times", woke);
    drop(conns);
    server.stop();
}

#[test]
fn observers_see_what_the_server_refuses() {
    let watcher = Watcher { seen: Arc::new(Mutex::new(Vec::new())) };
    let mut app = hello_app();
    let quick = Duration::from_millis(300);
    app.config(ServerConfig {
        workers: 2,
        max_head_bytes: 512,
        max_body_bytes: 16,
        head_timeout: quick,
        body_timeout: quick,
        idle_timeout: quick,
        ..ServerConfig::default()
    });
    app.observe(watcher.clone());
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();

    assert!(exchange(port, "nonsense\r\n\r\n").starts_with("HTTP/1.1 400 "));
    // A head past the limit that hasn't ended yet, and one that came whole in one write.
    let long = format!("GET /hello/a HTTP/1.1\r\nHost: x\r\nX-Long: {}", "a".repeat(1000));
    let answer = exchange(port, &long);
    assert!(answer.starts_with("HTTP/1.1 431 "), "{}", answer);
    let whole = format!("{}\r\n\r\n", long);
    let answer = exchange(port, &whole);
    assert!(answer.starts_with("HTTP/1.1 431 "), "{}", answer);
    let large = "POST /todos?draft=1 HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\n";
    assert!(exchange(port, large).starts_with("HTTP/1.1 413 "));
    assert!(exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\n").starts_with("HTTP/1.1 408 "));
    // A kept-alive connection that goes quiet after a request is no refusal.
    let served = exchange(port, "GET /hello/a HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(served.starts_with("HTTP/1.1 200 "));
    server.stop();

    let seen = watcher.seen.lock().unwrap().clone();
    let expected: Vec<String> = [
        "refused 400 - - true",
        "refused 431 - - true",
        "refused 431 - - true",
        "refused 413 POST /todos?draft=1 true",
        "refused 408 - - true",
        "started GET /hello/a",
        "finished 200 /hello/{name} -",
    ]
    .iter()
    .map(|line: &&str| line.to_string())
    .collect();
    assert_eq!(seen, expected);
}

// ---- Logging

/// Keeps each record as `%level %logger - %msg`, or as its pattern says.
#[derive(Clone)]
pub(crate) struct Captured {
    pattern: kera_log::Pattern,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Captured {
    pub(crate) fn new(pattern: &str) -> Captured {
        Captured { pattern: kera_log::Pattern::parse(pattern).unwrap(), lines: Arc::new(Mutex::new(Vec::new())) }
    }

    /// Adds a line of a test's own.
    pub(crate) fn note(&self, line: String) {
        self.lines.lock().unwrap().push(line);
    }

    pub(crate) fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl kera_log::Appender for Captured {
    fn name(&self) -> String {
        "captured".to_string()
    }

    fn append(&self, record: &kera_log::Record<'_>) -> Result<(), String> {
        self.lines.lock().unwrap().push(self.pattern.to_line(record));
        Ok(())
    }
}

#[test]
fn keratine_logs_through_the_application_logger() {
    use kera_log::Logger;
    let memory = Captured::new("%-5level %logger %msg");
    let mut app = hello_app();
    app.logger(Logger::builder().appender(memory.clone()).build());
    app.log_requests();
    get(&app, "/boom");
    let lines = memory.lines();
    assert_eq!(lines.len(), 2, "{:?}", lines);
    assert_eq!(lines[0], "ERROR keratine.app keratine: GET /boom failed with 500: secret detail");
    assert!(lines[1].starts_with("INFO  keratine.requests GET /boom 500 "), "{}", lines[1]);
}

/// Keeps the message of each record, and what `log_with` added to it.
#[derive(Clone)]
struct Attributes {
    seen: Arc<Mutex<Vec<String>>>,
}

impl kera_log::Appender for Attributes {
    fn name(&self) -> String {
        "attributes".to_string()
    }

    fn append(&self, record: &kera_log::Record<'_>) -> Result<(), String> {
        let mut line = String::from(record.message);
        for (key, value) in record.attributes {
            line.push_str(&format!(" | {}={}", key, value));
        }
        self.seen.lock().unwrap().push(line);
        Ok(())
    }
}

/// An error of the application's own.
#[derive(Debug)]
struct Broken;

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("broken")
    }
}

impl std::error::Error for Broken {}

#[test]
fn a_5xx_is_logged_with_the_type_that_was_converted() {
    let kept = Attributes { seen: Arc::new(Mutex::new(Vec::new())) };
    let mut app = App::new();
    app.get("/json", |_: &Request| Ok(Response::json_value(&Json::parse("{oops")?)));
    app.get("/io", |_: &Request| Err(std::io::Error::new(std::io::ErrorKind::Other, "no disk").into()));
    app.get("/own", |_: &Request| Err(Broken.into()));
    app.get("/made", |_: &Request| Err(HttpError::internal("made")));
    app.get("/kept", |_: &Request| {
        let error = HttpError::from(Broken).with_code("broken").with_header("Retry-After", "5");
        Err(error.clone())
    });
    app.logger(kera_log::Logger::builder().appender(kept.clone()).build());
    for target in ["/json", "/io", "/own", "/made", "/kept"] {
        let response = get_json(&app, target);
        assert_eq!(response.status(), Status::INTERNAL_SERVER_ERROR);
        // The type is for the log, not for the client.
        assert!(!response.body_text().contains("::"), "{}", response.body_text());
    }
    let seen = kept.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 5, "{:?}", seen);
    assert!(seen[0].contains(" | exception.type=kera_json::error::JsonError | exception.message="), "{}", seen[0]);
    assert_eq!(seen[1], "keratine: GET /io failed with 500: no disk | exception.type=std::io::error::Error | exception.message=no disk");
    assert_eq!(seen[2], "keratine: GET /own failed with 500: broken | exception.type=keratine::tests::Broken | exception.message=broken");
    assert_eq!(seen[3], "keratine: GET /made failed with 500: made | exception.type=HttpError | exception.message=made");
    assert_eq!(seen[4], "keratine: GET /kept failed with 500: broken | exception.type=keratine::tests::Broken | exception.message=broken");
}

#[test]
fn a_request_cannot_add_a_line_or_an_escape_to_the_log() {
    use kera_log::Logger;
    let memory = Captured::new("%-5level %logger %msg");
    let mut app = App::new();
    app.get("/x/{name}", |_: &Request| Err(HttpError::internal("no disk\n  caused by: \u{1b}[2Jfull")));
    app.logger(Logger::builder().appender(memory.clone()).build());
    app.log_requests();
    // A 404, whose path starts a line of its own and colours a terminal once it is decoded (#102).
    assert_eq!(get(&app, "/x%0Aforged%1B[31m").status(), Status::NOT_FOUND);
    // The same through a route that fails, with DEL, C1's NEL and U+2028 as well, and with the bytes as they are.
    assert_eq!(get(&app, "/x/a%0D%0Aforged%1B[31m%7F%C2%85%E2%80%A8\u{1b}").status(), Status::INTERNAL_SERVER_ERROR);
    let lines = memory.lines();
    assert_eq!(lines.len(), 3, "{:?}", lines);
    assert!(lines[0].starts_with("INFO  keratine.requests GET /x%0Aforged%1B[31m 404 "), "{:?}", lines[0]);
    // The message is the handler's own text, whose lines stay, as a cause's do, but not its escape.
    assert_eq!(
        lines[1],
        "ERROR keratine.app keratine: GET /x/a%0D%0Aforged%1B[31m%7F%C2%85%E2%80%A8%1B failed with 500: no disk\n  caused by: %1B[2Jfull"
    );
    assert!(lines[2].starts_with("INFO  keratine.requests GET /x/a%0D%0Aforged%1B[31m%7F%C2%85%E2%80%A8%1B 500 "), "{:?}", lines[2]);
    // Any other text is as it was, decoded.
    get(&app, "/caf%C3%A9%20%25");
    assert!(memory.lines()[3].starts_with("INFO  keratine.requests GET /caf\u{e9} % 404 "), "{:?}", memory.lines()[3]);
}

#[test]
fn levels_quiet_keratine_by_name() {
    use kera_log::Logger;
    let memory = Captured::new("%level %logger - %msg");
    let mut app = hello_app();
    app.logger(Logger::builder().spec("info,keratine.requests=warn").unwrap().appender(memory.clone()).build());
    app.log_requests();
    get(&app, "/hello/x");
    get(&app, "/boom");
    assert_eq!(memory.lines(), vec!["ERROR keratine.app - keratine: GET /boom failed with 500: secret detail"]);
}

#[test]
fn the_server_names_its_threads() {
    use kera_log::{info, Logger};
    let memory = Captured::new("%thread");
    let log = Logger::builder().appender(memory.clone()).build();
    let mut app = App::new();
    app.get("/", move |_: &Request| {
        info!(log, "handled");
        Ok(Response::text("ok"))
    });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    stream.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    server.stop();
    let lines = memory.lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("keratine-worker-"), "{}", lines[0]);
}
