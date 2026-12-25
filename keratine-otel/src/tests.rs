use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kera_otlp::{ExporterConfig, Sink};
use keratine::{with_async, App, BodyWaker, HttpError, Json, Method, Piece, Refused, Request, RequestObserver, Response, ServerConfig, Status, Upload};
use kera_async::Reactor;
use keratine_db::{params, AsyncConnect, AsyncConnection, AsyncDatabase, Connect, Connection, Database, DbError, DbTarget, ErrorKind, PoolConfig, Row, Value, Waiting};

use crate::sql::summarize;
use crate::Otel;

#[derive(Clone)]
struct Keeper {
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Sink for Keeper {
    fn send(&mut self, body: &str) -> Result<(), String> {
        self.bodies.lock().unwrap().push(body.to_string());
        Ok(())
    }

    fn describe(&self) -> String {
        "memory".to_string()
    }
}

/// A database that answers every query with one row and refuses statements that mention `duplicate`.
struct Fake;

impl Connection for Fake {
    fn execute(&mut self, sql: &str, _params: &[Value]) -> Result<u64, DbError> {
        if sql.contains("duplicate") {
            return Err(DbError::from_database(ErrorKind::UniqueViolation, 2067, None, "UNIQUE constraint failed"));
        }
        Ok(1)
    }

    fn insert(&mut self, sql: &str, params: &[Value], _key: &str) -> Result<i64, DbError> {
        self.execute(sql, params)?;
        Ok(1)
    }

    fn query(&mut self, _sql: &str, _params: &[Value]) -> Result<Vec<Row>, DbError> {
        Ok(vec![Row::new(Arc::new(vec!["id".to_string()]), vec![Value::Int(1)])])
    }

    fn execute_batch(&mut self, _sql: &str) -> Result<(), DbError> {
        Ok(())
    }
}

impl Connect for Fake {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(Fake))
    }

    fn target(&self) -> DbTarget {
        DbTarget { namespace: Some("shop".to_string()), host: Some("db.local".to_string()), port: Some(3306), ..DbTarget::new("mysql") }
    }
}

fn setup() -> (App, Otel, Keeper) {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: Duration::from_secs(60) };
    let otel = Otel::with_sink("shop", keeper.clone(), config);
    let db = Database::new(Fake, PoolConfig::default()).observed(otel.clone());
    let mut app = App::new();
    let items = db.clone();
    app.get("/items/{id}", move |req: &Request| {
        let id = req.path_param_i64("id")?;
        for _ in 0..3 {
            items.query("SELECT id FROM item WHERE id = ?", params![id])?;
        }
        Ok(Response::text("ok"))
    });
    let orders = db.clone();
    app.post("/orders", move |_: &Request| {
        orders.execute("INSERT INTO orders (id) VALUES (duplicate)", params![])?;
        Ok(Response::text("made"))
    });
    app.get("/parent", |_: &Request| Ok(Response::text(Otel::traceparent().unwrap_or_default())));
    app.get("/boom", |_: &Request| Err(HttpError::internal("the disk is full")));
    app.observe(otel.clone());
    (app, otel, keeper)
}

/// Every span sent, in order, as JSON.
fn spans(otel: &Otel, keeper: &Keeper) -> Vec<Json> {
    assert!(otel.flush(Duration::from_secs(10)));
    let mut out = Vec::new();
    for body in keeper.bodies.lock().unwrap().iter() {
        let json = Json::parse(body).unwrap();
        let scope = json.get("resourceSpans").unwrap().at(0).unwrap().get("scopeSpans").unwrap().at(0).unwrap().clone();
        for span in scope.get("spans").unwrap().as_array().unwrap() {
            out.push(span.clone());
        }
    }
    out
}

fn attribute(span: &Json, key: &str) -> Option<Json> {
    for entry in span.get("attributes")?.as_array()? {
        if entry.str_field("key").ok()? == key {
            let value = entry.get("value")?;
            return value.as_object()?.first().map(|field: &(String, Json)| field.1.clone());
        }
    }
    None
}

fn text(span: &Json, key: &str) -> String {
    attribute(span, key).and_then(|value: Json| value.as_str().map(|s: &str| s.to_string())).unwrap_or_default()
}

#[test]
fn a_request_and_its_statements_share_a_trace() {
    let (app, otel, keeper) = setup();
    let response = app.handle(Request::new(Method::Get, "/items/7?full=1").with_header("Host", "shop.local:8080"));
    assert_eq!(response.status().code(), 200);
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 4);
    let server = &spans[3];
    assert_eq!(server.str_field("name").unwrap(), "GET /items/{id}");
    assert_eq!(server.i64_field("kind").unwrap(), 2);
    assert!(server.get("parentSpanId").is_none());
    assert_eq!(text(server, "http.route"), "/items/{id}");
    assert_eq!(text(server, "url.path"), "/items/7");
    assert_eq!(text(server, "url.query"), "full=1");
    assert_eq!(text(server, "http.response.status_code"), "200");
    assert_eq!(text(server, "server.address"), "shop.local");
    assert_eq!(text(server, "server.port"), "8080");
    for query in &spans[..3] {
        assert_eq!(query.str_field("name").unwrap(), "SELECT item");
        assert_eq!(query.i64_field("kind").unwrap(), 3);
        assert_eq!(query.str_field("traceId").unwrap(), server.str_field("traceId").unwrap());
        assert_eq!(query.str_field("parentSpanId").unwrap(), server.str_field("spanId").unwrap());
        assert_eq!(text(query, "db.system.name"), "mysql");
        assert_eq!(text(query, "db.namespace"), "shop");
        assert_eq!(text(query, "db.query.text"), "SELECT id FROM item WHERE id = ?");
        assert_eq!(text(query, "db.collection.name"), "item");
        assert_eq!(text(query, "server.address"), "db.local");
        assert_eq!(text(query, "db.response.returned_rows"), "1");
        let start: u64 = query.str_field("startTimeUnixNano").unwrap().parse().unwrap();
        let server_start: u64 = server.str_field("startTimeUnixNano").unwrap().parse().unwrap();
        assert!(start >= server_start);
    }
}

#[test]
fn a_body_made_as_it_is_sent_comes_after_its_request_s_span() {
    let (mut app, otel, keeper) = setup();
    let db = Database::new(Fake, PoolConfig::default()).observed(otel.clone());
    app.get("/export", move |_: &Request| {
        db.query("SELECT id FROM item", params![])?;
        let (db, mut pages) = (db.clone(), 0);
        Ok(Response::stream("text/csv", move || {
            pages += 1;
            if pages > 2 {
                return Ok(None);
            }
            Ok(Some(format!("{}\n", db.query("SELECT id FROM page", params![])?.len()).into_bytes()))
        }))
    });
    let mut response = app.handle(Request::new(Method::Get, "/export"));
    let mut source = response.take_source().unwrap();
    let waker = BodyWaker::new(|| {});
    while source.next(&waker).unwrap() != Piece::End {}
    let spans = spans(&otel, &keeper);
    let names: Vec<String> = spans.iter().map(|span| span.str_field("name").unwrap()).collect();
    assert_eq!(names, vec!["SELECT item", "GET /export", "SELECT page", "SELECT page"]);
    // The span is the request's until its head, with the handler's statement in it; the body's have traces of their own.
    let trace = |at: usize| spans[at].str_field("traceId").unwrap();
    assert_eq!(trace(0), trace(1));
    assert!(trace(2) != trace(1) && trace(3) != trace(2));
    assert!(spans[2].get("parentSpanId").is_none());
}

#[test]
fn a_body_taken_as_it_comes_is_in_its_request_s_span() {
    let (mut app, otel, keeper) = setup();
    let db = Database::new(Fake, PoolConfig::default()).observed(otel.clone());
    app.upload(Method::Put, "/import/{name}", 1000, move |_: &Request| {
        let end = db.clone();
        let piece = |db: &mut Database, _: &[u8]| {
            db.execute("INSERT INTO line (id) VALUES (1)", params![])?;
            Ok(())
        };
        Ok(Upload::fold(db.clone(), piece, move |_| {
            end.query("SELECT id FROM line", params![])?;
            Ok(Response::no_content())
        }))
    });
    app.config(ServerConfig { workers: 4, ..ServerConfig::default() });
    let server = app.start(0).unwrap();
    // Two at once, whose pieces go to whichever worker is free.
    let mut streams: Vec<TcpStream> = Vec::new();
    for name in ["a", "b"] {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        stream.write_all(format!("PUT /import/{} HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nConnection: close\r\n\r\n", name).as_bytes()).unwrap();
        streams.push(stream);
    }
    for _ in 0..3 {
        for stream in &mut streams {
            stream.write_all(b"x").unwrap();
        }
        thread::sleep(Duration::from_millis(100));
    }
    for stream in &mut streams {
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 204 "), "{}", answer);
    }
    server.stop();
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 10);
    let requests: Vec<&Json> = spans.iter().filter(|span| span.str_field("name").unwrap() == "PUT /import/{name}").collect();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let id = request.str_field("spanId").unwrap();
        let mut names = Vec::new();
        for span in &spans {
            if span.get("parentSpanId").and_then(|parent| parent.as_str()) == Some(id.as_str()) {
                assert_eq!(span.str_field("traceId").unwrap(), request.str_field("traceId").unwrap());
                names.push(span.str_field("name").unwrap());
            }
        }
        assert_eq!(names, ["INSERT line", "INSERT line", "INSERT line", "SELECT line"]);
    }
}

/// A statement before a wait and one after it, and what the trace was at each.
async fn waits(db: &Database, reactor: &kera_async::Reactor, req: &Request) -> Result<Response, HttpError> {
    let before = Otel::traceparent();
    db.execute("INSERT INTO line (id) VALUES (1)", params![])?;
    for _ in 0..3 {
        reactor.sleep(Duration::from_millis(20)).await;
    }
    db.query("SELECT id FROM line", params![])?;
    assert!(before.is_some() && before == Otel::traceparent());
    Ok(Response::text(req.path()))
}

#[test]
fn an_async_handler_s_statements_are_in_its_request_s_span() {
    let (mut app, otel, keeper) = setup();
    let db = Database::new(Fake, PoolConfig::default()).observed(otel.clone());
    let reactor = kera_async::Reactor::start().unwrap();
    app.get_async("/waits/{name}", with_async(&(db, reactor), |state, req| Box::pin(waits(&state.0, &state.1, req))));
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start(0).unwrap();
    // More at once than workers, so that each worker has others' requests between two polls of one.
    let mut streams: Vec<TcpStream> = Vec::new();
    for name in 0..10 {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        stream.write_all(format!("GET /waits/{} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", name).as_bytes()).unwrap();
        streams.push(stream);
    }
    for (name, stream) in streams.iter_mut().enumerate() {
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with(&format!("/waits/{}", name)), "{}", answer);
    }
    server.stop();
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 30);
    let requests: Vec<&Json> = spans.iter().filter(|span| span.str_field("name").unwrap() == "GET /waits/{name}").collect();
    assert_eq!(requests.len(), 10);
    for request in requests {
        let id = request.str_field("spanId").unwrap();
        let mut names = Vec::new();
        for span in &spans {
            if span.get("parentSpanId").and_then(|parent| parent.as_str()) == Some(id.as_str()) {
                assert_eq!(span.str_field("traceId").unwrap(), request.str_field("traceId").unwrap());
                names.push(span.str_field("name").unwrap());
            }
        }
        assert_eq!(names, ["INSERT line", "SELECT line"]);
    }
}

/// `Fake` for an `AsyncDatabase`, whose every call waits on the reactor.
struct AsyncFake {
    reactor: Reactor,
}

impl AsyncConnection for AsyncFake {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        Box::pin(async move {
            self.reactor.sleep(Duration::from_millis(3)).await;
            Fake.execute(sql, params)
        })
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        Box::pin(async move {
            self.reactor.sleep(Duration::from_millis(3)).await;
            Fake.query(sql, params)
        })
    }

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move { self.execute(sql, &[]).await.map(|_| ()) })
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], _key: &'a str) -> Waiting<'a, i64> {
        Box::pin(async move { self.execute(sql, params).await.map(|_| 1) })
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(false)
    }
}

impl AsyncConnect for Fake {
    fn connect_async<'a>(&'a self, reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        let opened: Box<dyn AsyncConnection> = Box::new(AsyncFake { reactor: reactor.clone() });
        Box::pin(std::future::ready(Ok(opened)))
    }
}

/// Two statements that wait, one of them for a connection too, and one that is given up while it waits.
async fn asks(db: &AsyncDatabase, reactor: &Reactor, req: &Request) -> Result<Response, HttpError> {
    let name = req.path_param("name")?;
    db.insert("INSERT INTO line (note) VALUES (?)", params![name], "id").await?;
    db.query("SELECT id FROM line", params![]).await?;
    let patience = kera_async::Limit::new("patience", Duration::ZERO);
    let mut connection = db.connection().await?;
    assert!(reactor.timeout(patience, connection.execute("UPDATE line SET note = 1", params![])).await.is_err());
    Ok(Response::text(req.path()))
}

#[test]
fn an_async_database_s_statements_are_in_their_requests_spans() {
    let (mut app, otel, keeper) = setup();
    let reactor = Reactor::start().unwrap();
    // Fewer connections than requests, so that a request goes on where another gave its connection back.
    let config = PoolConfig { max_connections: 3, ..PoolConfig::default() };
    let db = AsyncDatabase::new(Fake, &reactor, config).observed(otel.clone());
    app.get_async("/asks/{name}", with_async(&(db, reactor), |state, req| Box::pin(asks(&state.0, &state.1, req))));
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start(0).unwrap();
    let mut streams: Vec<TcpStream> = Vec::new();
    for name in 0..10 {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        stream.write_all(format!("GET /asks/{} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", name).as_bytes()).unwrap();
        streams.push(stream);
    }
    for (name, stream) in streams.iter_mut().enumerate() {
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with(&format!("/asks/{}", name)), "{}", answer);
    }
    server.stop();
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 40);
    let requests: Vec<&Json> = spans.iter().filter(|span| span.str_field("name").unwrap() == "GET /asks/{name}").collect();
    assert_eq!(requests.len(), 10);
    for request in requests {
        let id = request.str_field("spanId").unwrap();
        let mut seen = Vec::new();
        for span in &spans {
            if span.get("parentSpanId").and_then(|parent| parent.as_str()) == Some(id.as_str()) {
                let failed = if span.get("status").is_some() { text(span, "error.type") } else { String::new() };
                seen.push(format!("{} {}", span.str_field("name").unwrap(), failed));
            }
        }
        assert_eq!(seen, ["INSERT line ", "SELECT line ", "UPDATE line Connection"]);
    }
}

#[test]
fn each_request_starts_a_new_trace() {
    let (app, otel, keeper) = setup();
    app.handle(Request::new(Method::Get, "/boom"));
    app.handle(Request::new(Method::Get, "/boom"));
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 2);
    assert!(spans[0].str_field("traceId").unwrap() != spans[1].str_field("traceId").unwrap());
}

#[test]
fn failures_mark_the_spans() {
    let (app, otel, keeper) = setup();
    assert_eq!(app.handle(Request::new(Method::Post, "/orders")).status().code(), 500);
    assert_eq!(app.handle(Request::new(Method::Get, "/boom")).status().code(), 500);
    assert_eq!(app.handle(Request::new(Method::Get, "/nowhere")).status().code(), 404);
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 4);
    let insert = &spans[0];
    assert_eq!(insert.str_field("name").unwrap(), "INSERT orders");
    assert_eq!(insert.get("status").unwrap().i64_field("code").unwrap(), 2);
    assert_eq!(text(insert, "error.type"), "2067");
    let order = &spans[1];
    assert_eq!(order.get("status").unwrap().i64_field("code").unwrap(), 2);
    assert_eq!(text(order, "error.type"), "500");
    let boom = &spans[2];
    assert_eq!(boom.get("status").unwrap().str_field("message").unwrap(), "the disk is full");
    let event = boom.get("events").unwrap().at(0).unwrap();
    assert_eq!(event.str_field("name").unwrap(), "exception");
    let missing = &spans[3];
    assert_eq!(missing.str_field("name").unwrap(), "GET");
    assert!(missing.get("status").is_none());
    assert_eq!(text(missing, "http.route"), "");
}

#[test]
fn a_span_names_the_type_of_the_error_that_was_converted() {
    let (mut app, otel, keeper) = setup();
    app.get("/parse", |_: &Request| Ok(Response::json_value(&Json::parse("{oops")?)));
    app.handle(Request::new(Method::Post, "/orders"));
    app.handle(Request::new(Method::Get, "/parse"));
    app.handle(Request::new(Method::Get, "/boom"));
    let spans = spans(&otel, &keeper);
    // The first is the statement's, which fails with the database's code.
    let kinds: Vec<String> = spans.iter().skip(1).map(|span| text(span.get("events").unwrap().at(0).unwrap(), "exception.type")).collect();
    // An error that the handler made itself has no other type.
    assert_eq!(kinds, vec!["keratine_db::error::DbError", "kera_json::error::JsonError", "HttpError"]);
    // The status is still what tells failures apart, as the conventions have it.
    assert_eq!(text(&spans[1], "error.type"), "500");
}

#[test]
fn joins_the_callers_trace() {
    let (app, otel, keeper) = setup();
    let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let response = app.handle(Request::new(Method::Get, "/parent").with_header("traceparent", parent));
    let handed_on = response.body_text().to_string();
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].str_field("traceId").unwrap(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(spans[0].str_field("parentSpanId").unwrap(), "00f067aa0ba902b7");
    let span_id = spans[0].str_field("spanId").unwrap();
    assert_eq!(handed_on, format!("00-4bf92f3577b34da6a3ce929d0e0e4736-{}-01", span_id));
    assert_eq!(Otel::traceparent(), None);
}

#[test]
fn an_unsampled_caller_sends_nothing() {
    let (app, otel, keeper) = setup();
    let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
    app.handle(Request::new(Method::Get, "/items/1").with_header("traceparent", parent));
    assert!(spans(&otel, &keeper).is_empty());
}

#[test]
fn a_statement_outside_a_request_is_its_own_trace() {
    let keeper = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let otel = Otel::with_sink("shop", keeper.clone(), ExporterConfig::default());
    let db = Database::new(Fake, PoolConfig::default()).observed(otel.clone());
    db.execute_batch("CREATE TABLE item (id INTEGER)").unwrap();
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].str_field("name").unwrap(), "CREATE");
    assert!(spans[0].get("parentSpanId").is_none());
}

#[test]
fn summarizes_statements() {
    let cases: [(&str, Option<&str>, Option<&str>); 8] = [
        ("SELECT id, title FROM todo WHERE done = ?", Some("SELECT"), Some("todo")),
        ("select * from `todo`", Some("SELECT"), Some("todo")),
        ("INSERT INTO todo (title) VALUES (?)", Some("INSERT"), Some("todo")),
        ("UPDATE todo SET done = ? WHERE id = ?", Some("UPDATE"), Some("todo")),
        ("DELETE FROM todo WHERE id = ?", Some("DELETE"), Some("todo")),
        ("SELECT 1", Some("SELECT"), None),
        ("BEGIN; COMMIT", Some("BEGIN"), None),
        ("  ", None, None),
    ];
    for (sql, operation, table) in cases {
        let (got_operation, got_table) = summarize(sql);
        assert_eq!(got_operation.as_deref(), operation, "{}", sql);
        assert_eq!(got_table.as_deref(), table, "{}", sql);
    }
    assert_eq!(summarize("SELECT * FROM (SELECT 1)").1, None);
}

#[test]
fn a_refused_request_is_a_span_of_its_own() {
    let (_app, otel, keeper) = setup();
    let elapsed = Duration::from_millis(3);
    otel.refused(&Refused { status: Status::PAYLOAD_TOO_LARGE, method: Some(Method::Post), target: Some("/orders?draft=1"), peer: "127.0.0.1:5000", is_secure: true, elapsed });
    otel.refused(&Refused { status: Status::NOT_IMPLEMENTED, method: None, target: None, peer: "[::1]:5000", is_secure: false, elapsed });
    let spans = spans(&otel, &keeper);
    assert_eq!(spans.len(), 2);
    let large = &spans[0];
    assert_eq!(large.str_field("name").unwrap(), "POST");
    assert_eq!(large.i64_field("kind").unwrap(), 2);
    assert_eq!(text(large, "http.request.method"), "POST");
    assert_eq!(text(large, "url.scheme"), "https");
    assert_eq!(text(large, "url.path"), "/orders");
    assert_eq!(text(large, "url.query"), "draft=1");
    assert_eq!(text(large, "http.response.status_code"), "413");
    assert_eq!(text(large, "client.address"), "127.0.0.1");
    assert!(large.get("status").is_none());
    let start: u64 = large.str_field("startTimeUnixNano").unwrap().parse().unwrap();
    let end: u64 = large.str_field("endTimeUnixNano").unwrap().parse().unwrap();
    assert_eq!(end - start, 3_000_000);
    let unknown = &spans[1];
    assert_eq!(unknown.str_field("name").unwrap(), "HTTP");
    assert_eq!(text(unknown, "http.request.method"), "_OTHER");
    assert_eq!(text(unknown, "url.scheme"), "http");
    assert_eq!(text(unknown, "client.address"), "::1");
    assert_eq!(text(unknown, "error.type"), "501");
    assert_eq!(unknown.get("status").unwrap().i64_field("code").unwrap(), 2);
}

/// The metrics in the last body a metrics sink kept, by name.
fn metrics_named(keeper: &Keeper, name: &str) -> Json {
    let bodies = keeper.bodies.lock().unwrap();
    let json = Json::parse(bodies.last().unwrap()).unwrap();
    let list = json.get("resourceMetrics").unwrap().at(0).unwrap().get("scopeMetrics").unwrap().at(0).unwrap().get("metrics").unwrap().clone();
    for metric in list.as_array().unwrap() {
        if metric.str_field("name").unwrap() == name {
            return metric.clone();
        }
    }
    panic!("no metric {}", name);
}

fn point_with<'a>(points: &'a Json, key: &str, value: &str) -> &'a Json {
    for point in points.as_array().unwrap() {
        if text(point, key) == value {
            return point;
        }
    }
    panic!("no point with {} = {}", key, value);
}

#[test]
fn sends_durations_and_pool_state_as_metrics() {
    let spans = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let metrics = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: Duration::from_secs(60) };
    let otel = Otel::with_sinks("shop", spans, metrics.clone(), Duration::from_secs(60), config);
    let db = Database::new(Fake, PoolConfig { max_connections: 4, ..PoolConfig::default() }).observed(otel.clone());
    let held = db.connection().unwrap();
    let mut app = App::new();
    let items = db.clone();
    app.get("/items/{id}", move |_: &Request| {
        items.query("SELECT id FROM item", params![])?;
        Ok(Response::text("ok"))
    });
    app.get("/boom", |_: &Request| Err(HttpError::internal("no")));
    app.observe(otel.clone());
    app.handle(Request::new(Method::Get, "/items/1"));
    app.handle(Request::new(Method::Get, "/items/2"));
    app.handle(Request::new(Method::Get, "/boom"));
    assert!(otel.flush(Duration::from_secs(10)));

    let requests = metrics_named(&metrics, "http.server.request.duration");
    assert_eq!(requests.str_field("unit").unwrap(), "s");
    let points = requests.get("histogram").unwrap().get("dataPoints").unwrap().clone();
    assert_eq!(points.as_array().unwrap().len(), 2);
    assert_eq!(point_with(&points, "http.route", "/items/{id}").str_field("count").unwrap(), "2");
    assert_eq!(text(point_with(&points, "http.route", "/boom"), "error.type"), "500");

    let statements = metrics_named(&metrics, "db.client.operation.duration");
    let point = statements.get("histogram").unwrap().get("dataPoints").unwrap().at(0).unwrap().clone();
    assert_eq!(point.str_field("count").unwrap(), "2");
    assert_eq!(text(&point, "db.operation.name"), "SELECT");
    assert_eq!(text(&point, "db.collection.name"), "item");

    let counts = metrics_named(&metrics, "db.client.connection.count").get("sum").unwrap().get("dataPoints").unwrap().clone();
    let used = point_with(&counts, "db.client.connection.state", "used");
    assert_eq!(used.str_field("asInt").unwrap(), "1");
    assert_eq!(text(used, "db.client.connection.pool.name"), "mysql://db.local:3306/shop");
    assert_eq!(point_with(&counts, "db.client.connection.state", "idle").str_field("asInt").unwrap(), "1");
    let max = metrics_named(&metrics, "db.client.connection.max").get("sum").unwrap().get("dataPoints").unwrap().at(0).unwrap().clone();
    assert_eq!(max.str_field("asInt").unwrap(), "4");
    let pending = metrics_named(&metrics, "db.client.connection.pending_requests");
    assert_eq!(pending.get("sum").unwrap().get("dataPoints").unwrap().at(0).unwrap().str_field("asInt").unwrap(), "0");
    drop(held);
}

#[test]
fn the_scheme_is_the_connections_in_spans_and_metrics() {
    let (spans_kept, metrics) = (Keeper { bodies: Arc::new(Mutex::new(Vec::new())) }, Keeper { bodies: Arc::new(Mutex::new(Vec::new())) });
    let config = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: Duration::from_secs(60) };
    let otel = Otel::with_sinks("shop", spans_kept.clone(), metrics.clone(), Duration::from_secs(60), config);
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.observe(otel.clone());
    app.handle(Request::new(Method::Get, "/health").with_secure(true));
    app.handle(Request::new(Method::Get, "/health"));
    let elapsed = Duration::from_millis(3);
    for is_secure in [true, false] {
        otel.refused(&Refused { status: Status::PAYLOAD_TOO_LARGE, method: None, target: None, peer: "127.0.0.1:5000", is_secure, elapsed });
    }

    let schemes: Vec<String> = spans(&otel, &spans_kept).iter().map(|span: &Json| text(span, "url.scheme")).collect();
    assert_eq!(schemes, vec!["https", "http", "https", "http"]);
    let requests = metrics_named(&metrics, "http.server.request.duration");
    let points = requests.get("histogram").unwrap().get("dataPoints").unwrap().clone();
    let mut seen: Vec<String> = points
        .as_array()
        .unwrap()
        .iter()
        .map(|point: &Json| format!("{} {} {}", text(point, "url.scheme"), text(point, "http.response.status_code"), point.str_field("count").unwrap()))
        .collect();
    seen.sort();
    assert_eq!(seen, vec!["http 200 1", "http 413 1", "https 200 1", "https 413 1"]);
}

#[test]
fn names_pools_after_what_they_connect_to() {
    use crate::metrics::pool_name;
    assert_eq!(pool_name(&DbTarget { namespace: Some("todo.db".to_string()), ..DbTarget::new("sqlite") }), "sqlite:todo.db");
    assert_eq!(pool_name(&DbTarget::new("other_sql")), "other_sql");
}

/// Keeps each record's line, as a pattern prints it.
#[derive(Clone)]
struct Lines {
    pattern: kera_log::Pattern,
    lines: Arc<Mutex<Vec<String>>>,
}

impl kera_log::Appender for Lines {
    fn name(&self) -> String {
        "lines".to_string()
    }

    fn append(&self, record: &kera_log::Record<'_>) -> Result<(), String> {
        self.lines.lock().unwrap().push(self.pattern.to_line(record));
        Ok(())
    }
}

/// Every log record sent, with its scope's name, in order.
fn log_records(otel: &Otel, keeper: &Keeper) -> Vec<(String, Json)> {
    assert!(otel.flush(Duration::from_secs(10)));
    let mut out = Vec::new();
    for body in keeper.bodies.lock().unwrap().iter() {
        let json = Json::parse(body).unwrap();
        let resource = json.get("resourceLogs").unwrap().at(0).unwrap().clone();
        for scope in resource.get("scopeLogs").unwrap().as_array().unwrap() {
            let name = scope.get("scope").unwrap().str_field("name").unwrap().to_string();
            for record in scope.get("logRecords").unwrap().as_array().unwrap() {
                out.push((name.clone(), record.clone()));
            }
        }
    }
    out
}

#[test]
fn a_5xx_is_logged_with_its_trace() {
    let spans_kept = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let logs_kept = Keeper { bodies: Arc::new(Mutex::new(Vec::new())) };
    let config = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: Duration::from_secs(60) };
    let otel = Otel::with_log_sink("shop", spans_kept.clone(), logs_kept.clone(), config);
    let lines = Lines {
        pattern: kera_log::Pattern::parse("%level %logger trace=%X{trace_id} - %msg").unwrap(),
        lines: Arc::new(Mutex::new(Vec::new())),
    };
    let log = kera_log::Logger::builder().appender(lines.clone()).appender(otel.clone()).context(otel.clone()).build();
    let mut app = App::new();
    app.get("/boom", |_: &Request| Err(HttpError::internal("the disk is full")));
    app.logger(log.clone());
    app.log_requests();
    app.observe(otel.clone());
    assert_eq!(app.handle(Request::new(Method::Get, "/boom")).status().code(), 500);
    kera_log::info!(log.named("shop"), "outside a request");

    let spans = spans(&otel, &spans_kept);
    assert_eq!(spans.len(), 1);
    let trace_id = spans[0].str_field("traceId").unwrap().to_string();
    let span_id = spans[0].str_field("spanId").unwrap().to_string();
    let records = log_records(&otel, &logs_kept);
    assert_eq!(records.len(), 3);
    let (scope, failed) = &records[0];
    assert_eq!(scope, "keratine.app");
    assert_eq!(failed.i64_field("severityNumber").unwrap(), 17);
    assert_eq!(failed.str_field("severityText").unwrap(), "ERROR");
    assert_eq!(failed.get("body").unwrap().str_field("stringValue").unwrap(), "keratine: GET /boom failed with 500: the disk is full");
    assert_eq!(failed.str_field("traceId").unwrap(), trace_id);
    assert_eq!(failed.str_field("spanId").unwrap(), span_id);
    assert_eq!(text(failed, "exception.type"), "HttpError");
    assert_eq!(text(failed, "exception.message"), "the disk is full");
    // The context's ids travel as the record's ids, not again as attributes.
    assert_eq!(attribute(failed, "trace_id"), None);
    // The request's own line is in its trace too.
    let (scope, request_line) = &records[1];
    assert_eq!(scope, "keratine.requests");
    assert_eq!(request_line.str_field("traceId").unwrap(), trace_id);
    let (scope, plain) = &records[2];
    assert_eq!(scope, "shop");
    assert!(plain.get("traceId").is_none());
    // The same records still reach the other appenders, and a pattern prints the trace.
    let printed = lines.lines.lock().unwrap().clone();
    assert_eq!(printed.len(), 3);
    assert_eq!(printed[0], format!("ERROR keratine.app trace={} - keratine: GET /boom failed with 500: the disk is full", trace_id));
    assert!(printed[1].starts_with(&format!("INFO keratine.requests trace={} - GET /boom 500 ", trace_id)), "{}", printed[1]);
    assert_eq!(printed[2], "INFO shop trace= - outside a request");
}

#[test]
fn without_a_logs_endpoint_records_go_nowhere_else() {
    let (app, otel, keeper) = setup();
    let log = kera_log::Logger::builder().appender(otel.clone()).build();
    kera_log::error!(log, "dropped quietly");
    app.handle(Request::new(Method::Get, "/boom"));
    // Only the span reached the sink.
    assert_eq!(spans(&otel, &keeper).len(), 1);
}

#[test]
fn sends_logs_beside_the_traces() {
    let config = crate::OtelConfig::new("shop", kera_otlp::Endpoint::base("http://localhost:4318").unwrap());
    assert_eq!(config.logs.unwrap().path, "/v1/logs");
    let exact = crate::OtelConfig::new("shop", kera_otlp::Endpoint::traces("http://localhost:4318/traces").unwrap());
    assert!(exact.logs.is_none());
}

/// An OTLP/HTTP collector on the loopback, run by the test: it keeps each request's path and body, in the order they
/// came, and answers each with 200, as `HttpSink` expects of its one request a connection.
fn collector() -> (u16, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let kept = received.clone();
    // The handle is dropped, which detaches the thread; it ends with the test's process.
    let _ = thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(stream) => stream,
                Err(_) => continue,
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            // Kept before the answer, so a sink that has read the answer finds its body here.
            if let Some(request) = read_request(&mut stream) {
                kept.lock().unwrap().push(request);
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    (port, received)
}

/// The path and the body of one request, read as far as its `Content-Length`.
fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let count = stream.read(&mut buffer).ok()?;
        if count == 0 {
            return None;
        }
        request.extend_from_slice(&buffer[..count]);
        let text = String::from_utf8_lossy(&request).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
            let length: usize = text[..end].lines().find_map(|line: &str| line.strip_prefix("Content-Length: "))?.parse().ok()?;
            if request.len() >= end + 4 + length {
                let path = text.split(' ').nth(1)?.to_string();
                return Some((path, text[end + 4..end + 4 + length].to_string()));
            }
        }
    }
}

/// The paths that the collector has had requests at, in order.
fn paths(received: &Arc<Mutex<Vec<(String, String)>>>) -> Vec<String> {
    received.lock().unwrap().iter().map(|(path, _): &(String, String)| path.clone()).collect()
}

#[test]
fn logger_flush_reaches_the_collector() {
    let (port, received) = collector();
    let mut config = crate::OtelConfig::new("shop", kera_otlp::Endpoint::base(&format!("http://127.0.0.1:{}", port)).unwrap());
    config.metrics = None;
    // A record or a span waits a minute for others, so within the test only a flush sends it.
    config.exporter = ExporterConfig { max_queue: 1000, max_batch: 1000, interval: Duration::from_secs(60) };
    let otel = Otel::start(config);
    let root = kera_log::Logger::builder().appender(otel.clone()).context(otel.clone()).build();
    let log = root.named("shop");
    let mut app = App::new();
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.observe(otel.clone());
    assert_eq!(app.handle(Request::new(Method::Get, "/health")).status().code(), 200);
    for i in 0..5 {
        kera_log::info!(log, "record {}", i);
    }
    kera_log::error!(log, "the last one");

    // The logger's flush alone, with no `otel.flush`, sends every record.
    assert!(root.flush(Duration::from_secs(10)));
    let mut messages = Vec::new();
    for (path, body) in received.lock().unwrap().iter() {
        assert_eq!(path, "/v1/logs");
        let json = Json::parse(body).unwrap();
        let resource = json.get("resourceLogs").unwrap().at(0).unwrap().clone();
        for scope in resource.get("scopeLogs").unwrap().as_array().unwrap() {
            assert_eq!(scope.get("scope").unwrap().str_field("name").unwrap(), "shop");
            for record in scope.get("logRecords").unwrap().as_array().unwrap() {
                messages.push(record.get("body").unwrap().str_field("stringValue").unwrap());
            }
        }
    }
    assert_eq!(messages, vec!["record 0", "record 1", "record 2", "record 3", "record 4", "the last one"]);
    // A second flush, with nothing queued, sends nothing.
    assert!(root.flush(Duration::from_secs(10)));
    assert_eq!(paths(&received), vec!["/v1/logs"]);
    // The request's span is no logger's: it waits for `otel.flush`, which a program still calls.
    assert!(otel.flush(Duration::from_secs(10)));
    assert_eq!(paths(&received), vec!["/v1/logs", "/v1/traces"]);
}
