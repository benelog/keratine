// The tests of til's `compress.rs` (benelog/til, commit 64c580b, src/tests.rs), moved, with those for what was
// settled here: HEAD, ranges, ETags, `Vary`, `*` and a body that doesn't shrink.

use keratine::{App, HttpError, Method, Request, Response, Status};
use keratine_test::TestClient;

use crate::{accepts_gzip, compressible, filter};

/// A page of about 4 KB, as `example-todo`'s is.
fn page() -> String {
    let mut text = String::from("<!doctype html>\n<html><body><ul>\n");
    for i in 0..60 {
        text.push_str(&format!("  <li class=\"todo\"><input type=\"checkbox\"> todo number {}</li>\n", i));
    }
    text.push_str("</ul></body></html>\n");
    text
}

fn style() -> Vec<u8> {
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!(".item-{} {{ margin: 0 auto; padding: 4px 8px; color: #333; }}\n", i));
    }
    text.into_bytes()
}

/// Bytes that don't shrink, from xorshift.
fn noise(len: usize) -> Vec<u8> {
    let mut state: u32 = 2463534242;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        bytes.push((state >> 24) as u8);
    }
    bytes
}

fn app() -> App {
    let mut app = App::new();
    app.get("/", |_: &Request| Ok(Response::html(page()).add_header("Vary", "Cookie")));
    app.get("/style.css", |_: &Request| Ok(Response::bytes("text/css; charset=utf-8", style())));
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    // A PNG's signature, then bytes that would shrink if the filter looked at them and not at the type.
    app.get("/icon.png", |_: &Request| {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
        bytes.resize(2048, 0);
        Ok(Response::bytes("image/png", bytes))
    });
    app.get("/packed", |_: &Request| {
        Ok(Response::bytes("text/css; charset=utf-8", kera_gzip::gzip(&style())).with_header("Content-Encoding", "gzip"))
    });
    app.get("/part", |_: &Request| {
        let part = style()[..1000].to_vec();
        Ok(Response::bytes("text/css; charset=utf-8", part).with_status(Status(206)).with_header("Content-Range", "bytes 0-999/2400"))
    });
    app.get("/tagged", |_: &Request| Ok(Response::html(page()).with_header("ETag", "\"v1\"")));
    app.get("/weak", |_: &Request| Ok(Response::html(page()).with_header("ETag", "W/\"v1\"")));
    app.get("/small-tagged", |_: &Request| Ok(Response::text("ok").with_header("ETag", "\"v1\"")));
    app.get("/noise", |_: &Request| Ok(Response::bytes("text/plain", noise(2000))));
    app.get("/varied", |_: &Request| Ok(Response::html(page()).with_header("Vary", "accept-encoding")));
    app.get("/teapot", |_: &Request| -> Result<Response, HttpError> { Err(HttpError::new(Status(418), "short and stout")) });
    app.on_error(|_: &Request, error: &HttpError| Response::html(page()).with_status(error.status()));
    app.after(filter);
    app
}

fn gzip_request(method: Method, target: &str) -> Request {
    Request::new(method, target).with_header("Accept-Encoding", "gzip, deflate, br")
}

fn varies(response: &Response) -> Vec<String> {
    response.headers().get_all("Vary").iter().map(|value| value.to_string()).collect()
}

#[test]
fn a_large_text_response_is_compressed() {
    let app = app();
    let mut client = TestClient::new(&app);
    let plain = client.get("/style.css");
    plain.assert_header("Vary", "Accept-Encoding");
    assert!(plain.header("Content-Encoding").is_none());
    assert_eq!(plain.response().body().unwrap(), &style()[..]);

    let packed = client.send(gzip_request(Method::Get, "/style.css"));
    packed.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("Content-Type", "text/css; charset=utf-8");
    let body = packed.response().body().unwrap();
    assert!(body.len() < plain.response().body().unwrap().len() / 2, "{} bytes", body.len());
    assert_eq!(&body[..3], &[0x1f, 0x8b, 8]);
    // kera-gzip gives the same bytes for the same input, and its own tests unpack what it writes, against zlib's
    // streams too, so a body equal to its gzip of the original unpacks to the original.
    assert_eq!(body, &kera_gzip::gzip(&style())[..]);

    // The page is over 512 bytes too, and varies by cookie as well.
    let page = client.send(gzip_request(Method::Get, "/"));
    page.assert_header("Content-Encoding", "gzip");
    let varies = varies(page.response());
    assert!(varies.contains(&"Cookie".to_string()) && varies.contains(&"Accept-Encoding".to_string()), "{:?}", varies);
}

#[test]
fn small_and_packed_responses_are_left_alone() {
    let app = app();
    let mut client = TestClient::new(&app);
    assert!(client.send(gzip_request(Method::Get, "/health")).header("Content-Encoding").is_none());
    assert!(client.send(gzip_request(Method::Get, "/icon.png")).header("Content-Encoding").is_none());
    let refused = client.send(Request::new(Method::Get, "/style.css").with_header("Accept-Encoding", "br, gzip;q=0"));
    assert!(refused.header("Content-Encoding").is_none());
    assert_eq!(refused.response().body().unwrap(), &style()[..]);
}

#[test]
fn an_encoded_response_is_not_encoded_again() {
    let app = app();
    let mut client = TestClient::new(&app);
    let packed = client.send(gzip_request(Method::Get, "/packed"));
    packed.assert_header("Content-Encoding", "gzip").assert_header("Vary", "Accept-Encoding");
    assert_eq!(packed.response().body().unwrap(), &kera_gzip::gzip(&style())[..]);
}

#[test]
fn the_status_is_kept() {
    let app = app();
    let mut client = TestClient::new(&app);
    // An error page goes through the filter too, and keeps its status.
    let missing = client.send(gzip_request(Method::Get, "/nowhere"));
    missing.assert_status(404).assert_header("Content-Encoding", "gzip");
    assert_eq!(missing.response().body().unwrap(), &kera_gzip::gzip(page().as_bytes())[..]);
    client.send(gzip_request(Method::Get, "/teapot")).assert_status(418).assert_header("Content-Encoding", "gzip");
}

#[test]
fn accept_encoding_is_read_as_a_list() {
    let accepts = |value: &str| accepts_gzip(&Request::new(Method::Get, "/").with_header("Accept-Encoding", value));
    assert!(accepts("gzip"));
    assert!(accepts("br, GZIP ; q=0.5"));
    assert!(!accepts("gzip;q=0"));
    assert!(!accepts("gzip; q=0.0"));
    assert!(!accepts("br, deflate"));
    assert!(!accepts_gzip(&Request::new(Method::Get, "/")));
    assert!(compressible("text/html; charset=utf-8"));
    assert!(compressible("Application/JSON"));
    assert!(!compressible("image/png"));
    assert!(!compressible(""));

    // What RFC 9110, 12.5.3 and 8.4.1.3, add to til's: a weight of three places, x-gzip, and `*` for what isn't named.
    assert!(!accepts("gzip;q=0.000"));
    assert!(accepts("gzip;q=0.001"));
    assert!(accepts("gzip;Q=1"));
    assert!(accepts("x-gzip"));
    assert!(accepts("*"));
    assert!(accepts("br;q=1.0, *;q=0.1"));
    assert!(!accepts("*;q=0"));
    assert!(!accepts("gzip;q=0, *"));
    assert!(!accepts("identity"));
    // Two fields of the name are one list.
    let two = Request::new(Method::Get, "/").with_header("Accept-Encoding", "br").with_header("Accept-Encoding", "gzip");
    assert!(accepts_gzip(&two));
}

// RFC 9110, 9.3.2: a HEAD's header fields are those that a GET's would be, Content-Length and Content-Encoding
// included, and the server leaves out the body that this one still carries.
#[test]
fn a_head_gets_the_header_fields_of_its_get() {
    let app = app();
    let mut client = TestClient::new(&app);
    let get = client.send(gzip_request(Method::Get, "/style.css"));
    let head = client.send(gzip_request(Method::Head, "/style.css"));
    head.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("Vary", "Accept-Encoding");
    assert_eq!(head.response().body().unwrap(), get.response().body().unwrap());
}

#[test]
fn a_partial_response_is_left_alone() {
    let app = app();
    let mut client = TestClient::new(&app);
    let part = client.send(gzip_request(Method::Get, "/part"));
    part.assert_status(206).assert_header("Content-Range", "bytes 0-999/2400");
    assert!(part.header("Content-Encoding").is_none());
    assert_eq!(part.response().body().unwrap().len(), 1000);
}

#[test]
fn a_strong_etag_becomes_weak_when_compressed() {
    let app = app();
    let mut client = TestClient::new(&app);
    client.send(gzip_request(Method::Get, "/tagged")).assert_header("Content-Encoding", "gzip").assert_header("ETag", "W/\"v1\"");
    client.get("/tagged").assert_header("ETag", "\"v1\"");
    client.send(gzip_request(Method::Get, "/weak")).assert_header("Content-Encoding", "gzip").assert_header("ETag", "W/\"v1\"");
    client.send(gzip_request(Method::Get, "/small-tagged")).assert_header("ETag", "\"v1\"");
}

#[test]
fn a_body_that_does_not_shrink_is_sent_as_it_is() {
    let app = app();
    let mut client = TestClient::new(&app);
    let noise = client.send(gzip_request(Method::Get, "/noise"));
    assert!(noise.header("Content-Encoding").is_none());
    assert_eq!(noise.response().body().unwrap().len(), 2000);
    noise.assert_header("Vary", "Accept-Encoding");
}

#[test]
fn vary_is_said_once() {
    let app = app();
    let mut client = TestClient::new(&app);
    let varied = client.send(gzip_request(Method::Get, "/varied"));
    varied.assert_header("Content-Encoding", "gzip");
    assert_eq!(varies(varied.response()), vec!["accept-encoding".to_string()]);
}

#[test]
fn a_body_that_is_made_as_it_is_sent_goes_as_it_is() {
    let mut app = App::new();
    app.get("/export", |_: &Request| {
        let mut rows = 0;
        Ok(Response::stream("text/csv", move || {
            rows += 1;
            Ok(if rows <= 200 { Some(b"a row like every other\n".to_vec()) } else { None })
        }))
    });
    app.after(filter);
    let mut client = TestClient::new(&app).with_header("Accept-Encoding", "gzip");
    let export = client.get("/export");
    // Not compressed, and not made to look; a later version may compress it, so caches are told what it varies by.
    assert!(export.response().body().is_none());
    assert_eq!((export.header("Content-Encoding"), export.header("Vary")), (None, Some("Accept-Encoding")));
    assert_eq!(export.next_piece().unwrap(), b"a row like every other\n");
    assert_eq!(export.text(), "a row like every other\n".repeat(200));
}
