use keratine::{App, Method, Request};
use keratine_test::{TestClient, TestResponse};

use crate::{byte_range, etag, gzip_etag, if_range_holds, none_match, Ranged, StaticFiles, UNKNOWN_TYPE};

/// SHA-256 of "abc", the content of testdata/abc.txt, from FIPS 180-2, Appendix B.1.
const ABC_TAG: &str = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"";

fn files() -> StaticFiles {
    StaticFiles::new(keratine_static_testdata::files())
}

fn app(files: StaticFiles) -> App {
    let mut app = App::new();
    let icon = files.clone();
    app.get("/static/*", move |req: &Request| files.serve(req));
    app.get("/abc", move |req: &Request| icon.serve_path(req, "abc.txt"));
    app
}

#[test]
fn serves_a_file_with_its_type_and_tag() {
    let app = app(files());
    let response = TestClient::new(&app).get("/static/abc.txt");
    response.assert_status(200).assert_header("Content-Type", "text/plain; charset=utf-8").assert_header("ETag", ABC_TAG);
    assert_eq!(response.text(), "abc");

    let style = TestClient::new(&app).get("/static/style.css");
    style.assert_status(200).assert_header("Content-Type", "text/css; charset=utf-8");
    assert!(style.text().starts_with("/* A stylesheet"));
    let tag = style.header("ETag").unwrap();
    assert!(tag.len() == 66 && tag.starts_with('"') && tag.ends_with('"') && tag != ABC_TAG);
}

#[test]
fn serves_a_nested_file_and_one_at_a_fixed_path() {
    let app = app(files());
    TestClient::new(&app).get("/static/nested/page.HTML").assert_status(200).assert_header("Content-Type", "text/html; charset=utf-8");
    let fixed = TestClient::new(&app).get("/abc");
    fixed.assert_status(200).assert_header("ETag", ABC_TAG);
    assert_eq!(fixed.text(), "abc");
}

#[test]
fn a_missing_file_is_not_found() {
    let app = app(files());
    for target in ["/static/missing.css", "/static/", "/static/nested", "/static/nested/", "/static/ABC.TXT", "/static/abc.txt/x"] {
        TestClient::new(&app).get(target).assert_status(404);
    }
}

#[test]
fn a_path_with_dots_finds_nothing() {
    let app = app(files());
    for target in [
        "/static/../BUILD.bazel",
        "/static/../testdata/abc.txt",
        "/static/nested/../abc.txt",
        "/static/./abc.txt",
        "/static/%2e%2e/abc.txt",
        "/static/nested%2F..%2Fabc.txt",
        "/static/..%2fsrc%2flib.rs",
        "/static//abc.txt",
    ] {
        TestClient::new(&app).get(target).assert_status(404);
    }
}

#[test]
fn an_unknown_extension_is_sent_as_bytes() {
    let app = app(files());
    let blob = TestClient::new(&app).get("/static/blob.xyz");
    blob.assert_status(200).assert_header("Content-Type", UNKNOWN_TYPE);
    assert_eq!(blob.text(), "not a known type\n");
    TestClient::new(&app).get("/static/LICENSE").assert_status(200).assert_header("Content-Type", UNKNOWN_TYPE);
}

#[test]
fn the_table_of_types_takes_an_application_s_own() {
    let files = files().with_type(".XYZ", "application/x-test").with_type("css", "text/css");
    assert_eq!(files.content_type("blob.xyz"), "application/x-test");
    assert_eq!(files.content_type("style.css"), "text/css");
    assert_eq!(files.content_type("app.webmanifest"), "application/manifest+json");
    assert_eq!(files.content_type("a.b/LICENSE"), UNKNOWN_TYPE);
    assert_eq!(files.content_type("noname."), UNKNOWN_TYPE);
    let again = files.with_type("xyz", "application/x-other");
    assert_eq!(again.content_type("blob.xyz"), "application/x-other");
    let app = app(again);
    TestClient::new(&app).get("/static/blob.xyz").assert_header("Content-Type", "application/x-other");
}

#[test]
fn the_same_tag_gets_a_304_with_no_body() {
    let app = app(files());
    for value in [
        ABC_TAG.to_string(),
        format!("W/{}", ABC_TAG),
        format!("\"other\", {}", ABC_TAG),
        format!("W/\"a,b\",{} , \"c\"", ABC_TAG),
        "*".to_string(),
    ] {
        let response = TestClient::new(&app).with_header("If-None-Match", &value).get("/static/abc.txt");
        response.assert_status(304).assert_header("ETag", ABC_TAG);
        assert!(response.response().body().unwrap().is_empty(), "{}", value);
    }
}

#[test]
fn another_tag_gets_the_file() {
    let app = app(files());
    let other = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ae\"";
    for value in [other, "", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "W/ \"x\"", "\"unclosed", "**"] {
        let response = TestClient::new(&app).with_header("If-None-Match", value).get("/static/abc.txt");
        response.assert_status(200);
        assert_eq!(response.text(), "abc", "{}", value);
    }
}

#[test]
fn reads_every_if_none_match_field() {
    let tag = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(none_match(&["\"x\"", &format!("\"{}\"", tag)], tag));
    assert!(!none_match(&["\"x\"", "\"y\""], tag));
    assert!(!none_match(&[], tag));
    // A malformed item ends its field, and the next field is read anew.
    assert!(!none_match(&[&format!("junk, \"{}\"", tag)], tag));
    assert!(none_match(&["junk", &format!("\"{}\"", tag)], tag));
}

#[test]
fn a_head_gets_the_same_fields() {
    let app = app(files());
    let response = TestClient::new(&app).send(Request::new(Method::Head, "/static/abc.txt"));
    response.assert_status(200).assert_header("ETag", ABC_TAG).assert_header("Content-Type", "text/plain; charset=utf-8");
}

#[test]
fn a_file_compressed_by_keratine_gzip_still_gets_a_304() {
    let mut app = app(files());
    app.after(keratine_gzip::filter);
    let first = TestClient::new(&app).with_header("Accept-Encoding", "gzip").get("/static/style.css");
    first.assert_status(200).assert_header("Content-Encoding", "gzip");
    let weak = first.header("ETag").unwrap().to_string();
    assert!(weak.starts_with("W/\""));
    let again = TestClient::new(&app).with_header("Accept-Encoding", "gzip").with_header("If-None-Match", &weak).get("/static/style.css");
    again.assert_status(304);
    assert!(again.response().body().unwrap().is_empty());
}

fn gzip_app() -> App {
    app(StaticFiles::new(keratine_static_testdata_gzip::files()))
}

/// The build's copy of `path` and its tag, and the file's own tag.
fn copy_of(path: &str) -> (Vec<u8>, String, String) {
    let files = keratine_static_testdata_gzip::files();
    let file = files.find(path).unwrap();
    (file.gzip().unwrap().bytes().to_vec(), gzip_etag(file).unwrap(), etag(file))
}

#[test]
fn the_build_keeps_a_gzip_copy_of_a_file_that_shrinks() {
    let files = keratine_static_testdata_gzip::files();
    let style = files.find("style.css").unwrap();
    let copy = style.gzip().unwrap();
    // The copy is kera-gzip's member of the file, which `gunzip` takes back to the file (`:gunzip_test`).
    assert_eq!(copy.bytes(), &kera_gzip::gzip(style.bytes())[..]);
    assert!(copy.bytes().len() < style.bytes().len());
    // The file itself is what it is without gzip = True.
    assert_eq!(style.sha256(), keratine_static_testdata::files().find("style.css").unwrap().sha256());
    // Three bytes grow as gzip, so abc.txt has no copy.
    assert!(files.find("abc.txt").unwrap().gzip().is_none());
}

#[test]
fn a_response_points_to_the_program_s_bytes() {
    let served = StaticFiles::new(keratine_static_testdata_gzip::files());
    let files = served.files().clone();
    let file = files.find("style.css").unwrap();
    let app = app(served);
    let of = |field: (&str, &str)| TestClient::new(&app).with_header(field.0, field.1).get("/static/style.css");
    // The file, its gzip copy and a range are where the build put them, not copies of them (#159).
    let place = |response: &TestResponse| response.response().body().unwrap().as_ptr() as usize;
    assert_eq!(place(&of(("Accept", "*/*"))), file.bytes().as_ptr() as usize);
    assert_eq!(place(&of(("Accept-Encoding", "gzip"))), file.gzip().unwrap().bytes().as_ptr() as usize);
    assert_eq!(place(&of(("Range", "bytes=100-199"))), file.bytes()[100..].as_ptr() as usize);
}

#[test]
fn a_client_that_takes_gzip_gets_the_build_s_copy() {
    let app = gzip_app();
    let (copy, gzip_tag, _) = copy_of("style.css");
    for accept in ["gzip", "br, gzip;q=0.8", "x-gzip", "*", "deflate, GZIP"] {
        let response = TestClient::new(&app).with_header("Accept-Encoding", accept).get("/static/style.css");
        response
            .assert_status(200)
            .assert_header("Content-Encoding", "gzip")
            .assert_header("Content-Type", "text/css; charset=utf-8")
            .assert_header("ETag", &gzip_tag)
            .assert_header("Vary", "Accept-Encoding");
        assert_eq!(response.response().body().unwrap(), &copy[..], "{}", accept);
    }
}

#[test]
fn a_client_that_doesn_t_take_gzip_gets_the_file() {
    let app = gzip_app();
    let (_, _, tag) = copy_of("style.css");
    let plain = keratine_static_testdata::files().find("style.css").unwrap().bytes();
    for accept in [None, Some("gzip;q=0"), Some("identity"), Some("br, *;q=0"), Some("")] {
        let mut client = TestClient::new(&app);
        if let Some(accept) = accept {
            client = client.with_header("Accept-Encoding", accept);
        }
        let response = client.get("/static/style.css");
        response.assert_status(200).assert_header("ETag", &tag).assert_header("Vary", "Accept-Encoding");
        assert!(response.header("Content-Encoding").is_none(), "{:?}", accept);
        assert_eq!(response.response().body().unwrap(), plain, "{:?}", accept);
    }
}

#[test]
fn a_file_with_no_copy_says_nothing_of_encoding() {
    let app = gzip_app();
    let response = TestClient::new(&app).with_header("Accept-Encoding", "gzip").get("/static/abc.txt");
    response.assert_status(200).assert_header("ETag", ABC_TAG);
    assert!(response.header("Content-Encoding").is_none());
    assert!(response.header("Vary").is_none());
    assert_eq!(response.text(), "abc");
}

#[test]
fn each_copy_is_revalidated_by_its_own_tag() {
    let app = gzip_app();
    let (_, gzip_tag, tag) = copy_of("style.css");
    for (accept, named, status) in [
        ("gzip", gzip_tag.clone(), 304),
        ("gzip", format!("W/{}", gzip_tag), 304),
        ("gzip", "*".to_string(), 304),
        ("gzip", tag.clone(), 200),
        ("identity", tag.clone(), 304),
        ("identity", gzip_tag.clone(), 200),
    ] {
        let response =
            TestClient::new(&app).with_header("Accept-Encoding", accept).with_header("If-None-Match", &named).get("/static/style.css");
        response.assert_status(status).assert_header("Vary", "Accept-Encoding");
        let expected = if accept == "gzip" { &gzip_tag } else { &tag };
        response.assert_header("ETag", expected);
        if status == 304 {
            assert!(response.response().body().unwrap().is_empty());
            assert!(response.header("Content-Encoding").is_none());
        }
    }
}

#[test]
fn a_head_gets_the_copy_s_fields() {
    let app = gzip_app();
    let (copy, gzip_tag, _) = copy_of("style.css");
    let request = Request::new(Method::Head, "/static/style.css").with_header("Accept-Encoding", "gzip");
    let response = TestClient::new(&app).send(request);
    response.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("ETag", &gzip_tag);
    assert_eq!(response.response().body().unwrap().len(), copy.len());
}

#[test]
fn keratine_gzip_passes_the_copy_on_as_it_is() {
    let mut app = gzip_app();
    app.after(keratine_gzip::filter);
    let (copy, gzip_tag, tag) = copy_of("style.css");
    let response = TestClient::new(&app).with_header("Accept-Encoding", "gzip").get("/static/style.css");
    // The filter compressed nothing: the body is the build's copy, and its tag is still strong.
    response.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("ETag", &gzip_tag);
    assert_eq!(response.response().body().unwrap(), &copy[..]);
    assert_eq!(response.response().headers().get_all("Vary"), vec!["Accept-Encoding"]);
    let plain = TestClient::new(&app).get("/static/style.css");
    plain.assert_status(200).assert_header("ETag", &tag);
    assert!(plain.header("Content-Encoding").is_none());
    assert_eq!(plain.response().headers().get_all("Vary"), vec!["Accept-Encoding"]);
}

/// A GET of `target` with `fields`, each added as one more field, so that a name may come twice.
fn get_with(app: &App, target: &str, fields: &[(&str, &str)]) -> TestResponse {
    let mut request = Request::new(Method::Get, target);
    for (name, value) in fields {
        request = request.with_header(name, value);
    }
    TestClient::new(app).send(request)
}

#[test]
fn one_range_gets_a_206_with_its_bytes() {
    let app = app(files());
    for (range, content_range, body) in [
        ("bytes=0-1", "bytes 0-1/3", "ab"),
        ("bytes=1-1", "bytes 1-1/3", "b"),
        ("bytes=0-2", "bytes 0-2/3", "abc"),
        // A last position past the end stops at the end (RFC 9110, 14.1.2).
        ("bytes=1-99", "bytes 1-2/3", "bc"),
        // The unit is matched without regard to case (14.1).
        ("BYTES=2-2", "bytes 2-2/3", "c"),
    ] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        response
            .assert_status(206)
            .assert_header("Content-Range", content_range)
            .assert_header("Content-Type", "text/plain; charset=utf-8")
            .assert_header("ETag", ABC_TAG)
            .assert_header("Accept-Ranges", "bytes");
        assert_eq!(response.text(), body, "{}", range);
    }
    // The whole file says that ranges are taken.
    TestClient::new(&app).get("/static/abc.txt").assert_status(200).assert_header("Accept-Ranges", "bytes");
}

#[test]
fn an_open_ended_range_runs_to_the_end() {
    let app = app(files());
    for (range, content_range, body) in [("bytes=1-", "bytes 1-2/3", "bc"), ("bytes=0-", "bytes 0-2/3", "abc"), ("bytes=2-", "bytes 2-2/3", "c")] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        response.assert_status(206).assert_header("Content-Range", content_range);
        assert_eq!(response.text(), body, "{}", range);
    }
}

#[test]
fn a_suffix_range_takes_the_last_bytes() {
    let app = app(files());
    // A suffix longer than the file is the whole file, as a range (RFC 9110, 14.1.2).
    for (range, content_range, body) in
        [("bytes=-1", "bytes 2-2/3", "c"), ("bytes=-2", "bytes 1-2/3", "bc"), ("bytes=-3", "bytes 0-2/3", "abc"), ("bytes=-50", "bytes 0-2/3", "abc")]
    {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        response.assert_status(206).assert_header("Content-Range", content_range);
        assert_eq!(response.text(), body, "{}", range);
    }
}

#[test]
fn a_range_past_the_end_gets_a_416() {
    let app = app(files());
    for range in ["bytes=3-", "bytes=3-3", "bytes=5-9", "bytes=-0", "bytes=3-5, 7-", "bytes=99999999999999999999999-"] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        // A 416 says the representation's length (RFC 9110, 14.4).
        response.assert_status(416).assert_header("Content-Range", "bytes */3").assert_header("ETag", ABC_TAG);
        assert!(response.response().body().unwrap().is_empty(), "{}", range);
        assert!(response.header("Accept-Ranges").is_none());
    }
}

#[test]
fn several_ranges_get_the_whole_file() {
    let app = app(files());
    for range in ["bytes=0-0,-1", "bytes=0-0, 2-2", "bytes=0-1,1-2", "bytes=0-, 0-"] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        response.assert_status(200).assert_header("ETag", ABC_TAG);
        assert!(response.header("Content-Range").is_none());
        assert_eq!(response.text(), "abc", "{}", range);
    }
    // Of several, the one that has bytes is answered alone, since the others name none.
    let one = get_with(&app, "/static/abc.txt", &[("Range", "bytes=0-0, 9-, -0")]);
    one.assert_status(206).assert_header("Content-Range", "bytes 0-0/3");
    assert_eq!(one.text(), "a");
}

#[test]
fn a_range_that_isn_t_valid_gets_the_whole_file() {
    let app = app(files());
    for range in [
        "bytes=2-1",
        "items=0-1",
        "bytes=a-b",
        "bytes=",
        "bytes=,",
        "bytes=0-1-2",
        "bytes 0-1",
        "bytes = 0-1",
        "bytes=--1",
        "bytes=1",
        "bytes=0-0, x",
        "=0-1",
        "",
    ] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", range)]);
        response.assert_status(200);
        assert_eq!(response.text(), "abc", "{}", range);
    }
    // Range is no list, so two fields are ignored together.
    let two = get_with(&app, "/static/abc.txt", &[("Range", "bytes=0-0"), ("Range", "bytes=1-1")]);
    two.assert_status(200);
    assert_eq!(two.text(), "abc");
}

#[test]
fn if_range_with_the_tag_gets_the_range() {
    let app = app(files());
    for value in [ABC_TAG.to_string(), format!(" {} ", ABC_TAG)] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", "bytes=1-"), ("If-Range", &value)]);
        response.assert_status(206).assert_header("Content-Range", "bytes 1-2/3");
        assert_eq!(response.text(), "bc");
    }
}

#[test]
fn if_range_with_another_validator_gets_the_whole_file() {
    let app = app(files());
    let other = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ae\"".to_string();
    for value in [
        other,
        // If-Range compares strongly (RFC 9110, 13.1.5), so the weak form of the same tag doesn't hold.
        format!("W/{}", ABC_TAG),
        // A date can't hold, since no file here has a Last-Modified.
        "Sat, 19 Dec 2026 00:00:00 GMT".to_string(),
        "\"".to_string(),
        "".to_string(),
        "*".to_string(),
    ] {
        let response = get_with(&app, "/static/abc.txt", &[("Range", "bytes=1-"), ("If-Range", &value)]);
        response.assert_status(200).assert_header("ETag", ABC_TAG);
        assert_eq!(response.text(), "abc", "{}", value);
    }
    // Two fields don't hold, even if each is the tag.
    get_with(&app, "/static/abc.txt", &[("Range", "bytes=1-"), ("If-Range", ABC_TAG), ("If-Range", ABC_TAG)]).assert_status(200);
    // An If-Range that doesn't hold, over a range past the end, still gets the whole file and not a 416.
    get_with(&app, "/static/abc.txt", &[("Range", "bytes=9-"), ("If-Range", "\"x\"")]).assert_status(200);
}

#[test]
fn if_none_match_is_read_before_range() {
    let app = app(files());
    let response = get_with(&app, "/static/abc.txt", &[("Range", "bytes=1-"), ("If-None-Match", ABC_TAG)]);
    response.assert_status(304);
    assert!(response.response().body().unwrap().is_empty());
    assert!(response.header("Content-Range").is_none());
}

#[test]
fn a_head_s_range_is_ignored() {
    let app = app(files());
    let request = Request::new(Method::Head, "/static/abc.txt").with_header("Range", "bytes=1-");
    let response = TestClient::new(&app).send(request);
    response.assert_status(200).assert_header("Accept-Ranges", "bytes");
    assert!(response.header("Content-Range").is_none());
}

#[test]
fn a_range_is_of_the_gzip_copy_when_the_copy_is_sent() {
    let app = gzip_app();
    let (copy, gzip_tag, tag) = copy_of("style.css");
    let plain = keratine_static_testdata::files().find("style.css").unwrap().bytes();

    // The gzip member's header of ten bytes, then its trailer of CRC-32 and length (RFC 1952, 2.2 and 2.3).
    let head = get_with(&app, "/static/style.css", &[("Accept-Encoding", "gzip"), ("Range", "bytes=0-9")]);
    head.assert_status(206)
        .assert_header("Content-Encoding", "gzip")
        .assert_header("Content-Range", &format!("bytes 0-9/{}", copy.len()))
        .assert_header("ETag", &gzip_tag)
        .assert_header("Vary", "Accept-Encoding");
    assert_eq!(head.response().body().unwrap(), &copy[..10]);
    assert_eq!(&head.response().body().unwrap()[..2], &[0x1f_u8, 0x8b_u8][..]);
    let tail = get_with(&app, "/static/style.css", &[("Accept-Encoding", "gzip"), ("Range", "bytes=-8"), ("If-Range", &gzip_tag)]);
    tail.assert_status(206).assert_header("Content-Range", &format!("bytes {}-{}/{}", copy.len() - 8, copy.len() - 1, copy.len()));
    assert_eq!(tail.response().body().unwrap(), &copy[copy.len() - 8..]);
    // ISIZE, the trailer's last four bytes, is the file's length, least significant byte first.
    assert_eq!(&tail.response().body().unwrap()[4..], &(plain.len() as u32).to_le_bytes()[..]);

    // The file's own tag names the other representation, so a client that takes gzip gets the whole copy.
    let other = get_with(&app, "/static/style.css", &[("Accept-Encoding", "gzip"), ("Range", "bytes=0-9"), ("If-Range", &tag)]);
    other.assert_status(200).assert_header("Content-Encoding", "gzip").assert_header("ETag", &gzip_tag);
    assert_eq!(other.response().body().unwrap(), &copy[..]);

    // A range past the copy's end is a 416 with the copy's length, and no Content-Encoding, since it has no body.
    let past = get_with(&app, "/static/style.css", &[("Accept-Encoding", "gzip"), ("Range", &format!("bytes={}-", copy.len()))]);
    past.assert_status(416).assert_header("Content-Range", &format!("bytes */{}", copy.len())).assert_header("Vary", "Accept-Encoding");
    assert!(past.header("Content-Encoding").is_none());

    // A client that doesn't take gzip gets a range of the file, under the file's tag.
    let file = get_with(&app, "/static/style.css", &[("Range", "bytes=0-9"), ("If-Range", &tag)]);
    file.assert_status(206)
        .assert_header("Content-Range", &format!("bytes 0-9/{}", plain.len()))
        .assert_header("ETag", &tag)
        .assert_header("Vary", "Accept-Encoding");
    assert!(file.header("Content-Encoding").is_none());
    assert_eq!(file.response().body().unwrap(), &plain[..10]);
}

#[test]
fn keratine_gzip_passes_a_206_on_as_it_is() {
    let mut app = app(files());
    app.after(keratine_gzip::filter);
    let plain = keratine_static_testdata::files().find("style.css").unwrap().bytes();
    assert!(plain.len() > 600);
    let response = get_with(&app, "/static/style.css", &[("Accept-Encoding", "gzip"), ("Range", "bytes=0-599")]);
    response.assert_status(206).assert_header("Content-Range", &format!("bytes 0-599/{}", plain.len()));
    assert!(response.header("Content-Encoding").is_none());
    assert_eq!(response.response().body().unwrap(), &plain[..600]);
}

/// The examples of RFC 9110, 14.1.2, over its representation of 10000 bytes.
#[test]
fn reads_the_rfc_s_byte_ranges() {
    assert_eq!(byte_range("bytes=0-499", 10000), Ranged::Part { start: 0, end: 500 });
    assert_eq!(byte_range("bytes=500-999", 10000), Ranged::Part { start: 500, end: 1000 });
    assert_eq!(byte_range("bytes=-500", 10000), Ranged::Part { start: 9500, end: 10000 });
    assert_eq!(byte_range("bytes=9500-", 10000), Ranged::Part { start: 9500, end: 10000 });
    // The first and last bytes are two ranges, which get the whole representation here.
    assert_eq!(byte_range("bytes=0-0,-1", 10000), Ranged::Whole);
    // The RFC's other ways of naming the second 500 bytes are two ranges each too.
    assert_eq!(byte_range("bytes=500-600,601-999", 10000), Ranged::Whole);
    assert_eq!(byte_range("bytes=500-700,601-999", 10000), Ranged::Whole);
}

#[test]
fn reads_byte_ranges_at_the_edges() {
    // In an empty representation no int-range is satisfiable, and a suffix range is, but has no byte to send.
    assert_eq!(byte_range("bytes=0-", 0), Ranged::Unsatisfiable);
    assert_eq!(byte_range("bytes=-1", 0), Ranged::Whole);
    assert_eq!(byte_range("bytes=-0", 0), Ranged::Unsatisfiable);
    // Positions too large for a u64.
    assert_eq!(byte_range("bytes=99999999999999999999999-", 10), Ranged::Unsatisfiable);
    assert_eq!(byte_range("bytes=0-99999999999999999999999", 10), Ranged::Part { start: 0, end: 10 });
    assert_eq!(byte_range("bytes=-99999999999999999999999", 10), Ranged::Part { start: 0, end: 10 });
    assert_eq!(byte_range("bytes=99999999999999999999999-1", 10), Ranged::Whole);
    assert_eq!(byte_range("bytes=18446744073709551615-18446744073709551615", usize::MAX), Ranged::Unsatisfiable);
    assert_eq!(byte_range("bytes=18446744073709551614-", usize::MAX), Ranged::Part { start: usize::MAX - 1, end: usize::MAX });
    // Empty list elements are skipped, and whitespace around commas is allowed (RFC 9110, 5.6.1).
    assert_eq!(byte_range("bytes=,\t1-2 ,", 10), Ranged::Part { start: 1, end: 3 });
    assert_eq!(byte_range("bytes=+1-2", 10), Ranged::Whole);
    assert_eq!(byte_range("bytes=1-+2", 10), Ranged::Whole);
}

#[test]
fn reads_if_range() {
    let tag = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(if_range_holds(&[ABC_TAG], tag));
    assert!(!if_range_holds(&[], tag));
    assert!(!if_range_holds(&["\"\""], tag));
    assert!(!if_range_holds(&["\"ba7816bf\""], tag));
    assert!(!if_range_holds(&[&format!("\"{}\"x", tag)], tag));
    assert!(!if_range_holds(&[&format!("\"{}\", \"x\"", tag)], tag));
}
