use std::sync::Arc;

use kera_tls::TrustAnchors;
use keratine::{App, Json, Listen, ServerConfig};
use keratine_client::Client;
use keratine_db::params;
use keratine_sqlite::SqliteOptions;
use keratine_test::TestClient;
use keratine_tls::Tls;

use crate::repository::TodoRepository;
use crate::routes;
use crate::todo::now_millis;

fn app() -> App {
    let repository = TodoRepository::create(SqliteOptions::memory().pool(1)).unwrap();
    routes::build(repository)
}

#[test]
fn creates_lists_updates_and_deletes() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/api/todos").assert_status(200).assert_contains("[]").assert_header("Cache-Control", "no-store");

    let before = now_millis();
    let created = client.post_json("/api/todos", &Json::object().with("title", "  write the manual  "));
    let after = now_millis();
    created.assert_status(201).assert_header("Location", "/api/todos/1");
    let created_at = created.json().i64_field("createdAt").unwrap();
    assert!(before <= created_at && created_at <= after);
    assert_eq!(created.json().str_field("title").unwrap(), "write the manual");
    assert_eq!(created.json().bool_field("done").unwrap(), false);

    client.post_json("/api/todos", &Json::object().with("title", "ship it"));
    let changed = client.patch_json("/api/todos/1", &Json::object().with("done", true));
    changed.assert_status(200);
    assert_eq!(changed.json().bool_field("done").unwrap(), true);

    let done = client.get("/api/todos?done=true").json();
    assert_eq!(done.as_array().unwrap().len(), 1);
    assert_eq!(client.get("/api/todos").json().as_array().unwrap().len(), 2);

    client.delete("/api/todos/1").assert_status(204);
    client.get("/api/todos/1").assert_status(404);
    client.delete("/api/todos/1").assert_status(404);
}

#[test]
fn refuses_bad_input() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.post_json("/api/todos", &Json::object().with("title", "   ")).assert_status(422);
    client.post_json("/api/todos", &Json::object()).assert_status(422);
    client.post_json("/api/todos", &Json::object().with("title", 3)).assert_status(400);
    client.post_json("/api/todos", &Json::array()).assert_status(400);
    client.get("/api/todos/abc").assert_status(404);
    client.get("/api/todos?done=maybe").assert_status(400);
    client.patch_json("/api/todos/99", &Json::object().with("done", true)).assert_status(404);
}

#[test]
fn ready_answers_503_while_the_server_drains_and_health_stays_200() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    fn get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(format!("GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", path).as_bytes()).unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).to_string()
    }

    let mut app = app();
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let server = app.start_at("127.0.0.1:0").unwrap();
    let port = server.port();
    assert!(get(port, "/ready").starts_with("HTTP/1.1 200 OK\r\n"));
    let stopping = std::thread::spawn(move || server.stop_after(Duration::from_millis(400)));
    std::thread::sleep(Duration::from_millis(100));
    let ready = get(port, "/ready");
    assert!(ready.starts_with("HTTP/1.1 503 Service Unavailable\r\n") && ready.ends_with("draining"), "{}", ready);
    assert!(get(port, "/health").starts_with("HTTP/1.1 200 OK\r\n"));
    stopping.join().unwrap();
}

#[test]
fn serves_the_page_with_safe_headers() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/").assert_status(200).assert_contains("<title>Todo").assert_header("X-Content-Type-Options", "nosniff");
}

#[test]
fn serves_the_stylesheet_from_static_with_its_tag() {
    let app = app();
    let mut client = TestClient::new(&app);
    let page = client.get("/");
    page.assert_contains(r#"<link rel="stylesheet" href="/static/style.css">"#);
    let style = client.get("/static/style.css");
    style.assert_status(200).assert_header("Content-Type", "text/css; charset=utf-8").assert_contains("--accent");
    let tag = style.header("ETag").unwrap().to_string();
    client.with_header("If-None-Match", &tag).get("/static/style.css").assert_status(304);
    // As gzip, it is the copy that the build made, with the copy's own tag.
    let file = *todo_static::files().find("style.css").unwrap();
    let packed = TestClient::new(&app).with_header("Accept-Encoding", "gzip").get("/static/style.css");
    packed.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("Vary", "Accept-Encoding");
    packed.assert_header("ETag", &keratine_static::gzip_etag(&file).unwrap());
    assert_eq!(packed.response().body().unwrap(), file.gzip().unwrap().bytes());
    TestClient::new(&app).get("/static/../templates/index.html").assert_status(404);
    TestClient::new(&app).get("/static/missing.css").assert_status(404);
}

#[test]
fn renders_the_list_on_the_server_with_titles_escaped() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.get("/").assert_contains(r#"<li class="empty">Nothing to do.</li>"#);

    client.post_json("/api/todos", &Json::object().with("title", "<script>alert(1)</script>"));
    client.patch_json("/api/todos/1", &Json::object().with("done", true));
    let page = client.get("/");
    page.assert_contains(r#"<li class="done"><input type="checkbox" aria-label="Done" checked><span>&lt;script&gt;alert(1)&lt;/script&gt;</span>"#);
    assert!(!page.text().contains("Nothing to do.</li>"));
}

// The test CA, and a chain and key for localhost and 127.0.0.1 that it signed, as `keratine-tls`'s tests made them
// with OpenSSL 3.5.5 on 20 December 2026, valid for ten years.
const CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBpjCCAU2gAwIBAgIUc6BpCaZ0dnXn6st1dZdCvgAF9vkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMCExHzAdBgNVBAMMFktlcmF0aW5lIEhUVFBTIFRl
c3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASQt3Ml7iCL9Btt2a2/Y3/V
8S5KQwdmCMTXFe4mlJ7Cfc8bIO+LFqmNdLzni+fsVbcs7/PCInGttwJvdsABMb1k
o2MwYTAdBgNVHQ4EFgQUb/4npC2qB/XyiUlDaJXYO+TEXAswHwYDVR0jBBgwFoAU
b/4npC2qB/XyiUlDaJXYO+TEXAswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAQYwCgYIKoZIzj0EAwIDRwAwRAIgfUtCRx9Gly45DMJPCZ4I/dpMdI6exrYP
M4hhqIZyjRkCIAFFlJ3PJ4TKQiEzm41+Ot1gY7gtmt11x1+Ibum1AORu
-----END CERTIFICATE-----
";

/// For localhost and 127.0.0.1, signed by the CA above, then the CA: `chain.pem`.
const CHAIN_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIByTCCAXCgAwIBAgIUMXM9C0JnvuUxV9hXHciu7ecljUkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqG
SM49AgEGCCqGSM49AwEHA0IABEP3zU9l3TrOPzYrb8LbsVuiB6yWOpcvHGDB2Hqs
1LUjvyqEV4BCU6XTnTHHEnhosxMHH4Jfyjen6vOD6EALswyjgZIwgY8wDAYDVR0T
AQH/BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYD
VR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMB0GA1UdDgQWBBQkDVU4gM8SDs3f3UxK
bgt+yMYf0TAfBgNVHSMEGDAWgBRv/iekLaoH9fKJSUNoldg75MRcCzAKBggqhkjO
PQQDAgNHADBEAiA/q+iwb+UnL/Syv31jxRh0nEketf9Kt4YZVuaOSBhH9wIgOwk6
I2dw5QvVa8bFWrTADSaRW0Y936slE14tp9zA/bQ=
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBpjCCAU2gAwIBAgIUc6BpCaZ0dnXn6st1dZdCvgAF9vkwCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWS2VyYXRpbmUgSFRUUFMgVGVzdCBDQTAeFw0yNjEyMjAwNzU4
MTRaFw0zNjEyMTcwNzU4MTRaMCExHzAdBgNVBAMMFktlcmF0aW5lIEhUVFBTIFRl
c3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASQt3Ml7iCL9Btt2a2/Y3/V
8S5KQwdmCMTXFe4mlJ7Cfc8bIO+LFqmNdLzni+fsVbcs7/PCInGttwJvdsABMb1k
o2MwYTAdBgNVHQ4EFgQUb/4npC2qB/XyiUlDaJXYO+TEXAswHwYDVR0jBBgwFoAU
b/4npC2qB/XyiUlDaJXYO+TEXAswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAQYwCgYIKoZIzj0EAwIDRwAwRAIgfUtCRx9Gly45DMJPCZ4I/dpMdI6exrYP
M4hhqIZyjRkCIAFFlJ3PJ4TKQiEzm41+Ot1gY7gtmt11x1+Ibum1AORu
-----END CERTIFICATE-----
";

/// The leaf's key, in SEC 1, as `openssl ecparam -genkey` writes it.
const KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEIAqGmPX8IJKunhQKKfcbUrIdmQiOWxXmJ5R832UYmD5RoAoGCCqGSM49
AwEHoUQDQgAEQ/fNT2XdOs4/NitvwtuxW6IHrJY6ly8cYMHYeqzUtSO/KoRXgEJT
pdOdMccSeGizEwcfgl/KN6fq84PoQAuzDA==
-----END EC PRIVATE KEY-----
";

#[test]
fn serves_the_api_over_https_to_keratine_client() {
    let mut app = app();
    // No setting: the TLS port offers h2 by ALPN on its own.
    app.config(ServerConfig { workers: 2, ..ServerConfig::default() });
    let tls = Tls::from_pem(CHAIN_PEM.as_bytes(), KEY_PEM.as_bytes()).unwrap();
    let server = app.serve(vec![Listen::plain("127.0.0.1:0"), Listen::tls("127.0.0.1:0", tls)]).unwrap();
    let base = format!("https://localhost:{}/api/todos", server.addresses()[1].port());
    let client = Client::with_anchors(Arc::new(TrustAnchors::from_pem(CA_PEM).unwrap()));

    let empty = client.get(&base).unwrap();
    assert!(empty.is_http2());
    assert_eq!((empty.status(), empty.text().unwrap()), (200, "[]"));
    let body = Json::object().with("title", "serve it over TLS").to_string().into_bytes();
    let request = keratine_client::Request::post(&base).unwrap().header("Content-Type", "application/json").body(body);
    let created = client.send(&request).unwrap();
    assert_eq!(created.status(), 201);
    let listed = client.get(&base).unwrap();
    assert!(listed.text().unwrap().contains("serve it over TLS"));
    // The same todos in cleartext, from the same server.
    let plain = Client::new().get(&format!("http://127.0.0.1:{}/api/todos", server.port())).unwrap();
    assert!(plain.text().unwrap().contains("serve it over TLS"));
    server.stop();
}

#[test]
fn a_database_of_the_version_before_keeps_its_todos_and_is_written_down() {
    let db = SqliteOptions::memory().pool(1);
    // As the version before `keratine-migrate` made it, at each start.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS todo (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             title TEXT NOT NULL,
             done INTEGER NOT NULL DEFAULT 0,
             created_at INTEGER NOT NULL
         )",
    )
    .unwrap();
    db.execute("INSERT INTO todo (title, created_at) VALUES (?, ?)", params!["from before", 1]).unwrap();
    for _ in 0..2 {
        let app = routes::build(TodoRepository::create(db.clone()).unwrap());
        TestClient::new(&app).get("/api/todos").assert_status(200).assert_contains("from before");
        let ran = db.query("SELECT version FROM keratine_migration WHERE finished_at IS NOT NULL", params![]).unwrap();
        assert_eq!(ran.len(), 1);
    }
}
