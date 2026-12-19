use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::client::{read_response, ReadFailure, Source};
use crate::*;

// ---- Servers for the tests, each on an ephemeral port of its own

/// Takes one connection, reads one request, writes `parts` with a short pause after each, waits `hold`, and closes;
/// the handle gives back the request that it read.
fn serve(parts: &[&'static [u8]], hold: Duration) -> (u16, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let parts = parts.to_vec();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        for part in parts {
            if stream.write_all(part).is_err() {
                break;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(hold);
        request
    });
    (port, handle)
}

fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    if bytes.len() < needle.len() {
        return None;
    }
    (0..=bytes.len() - needle.len()).find(|&i| &bytes[i..i + needle.len()] == needle)
}

/// A request's head, and as much body as its `Content-Length` says.
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(end) = find(&request, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let mut length = 0;
            for line in head.split("\r\n") {
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap_or(0);
                }
            }
            if request.len() >= end + 4 + length {
                return request;
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return request,
            Ok(count) => request.extend_from_slice(&buffer[..count]),
        }
    }
}

fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{}{}", port, path)
}

fn quick() -> Client {
    Client::new().with_config(ClientConfig {
        head_timeout: Duration::from_millis(300),
        body_timeout: Duration::from_millis(300),
        ..ClientConfig::default()
    })
}

fn fetch(parts: &[&'static [u8]]) -> Result<Response, ClientError> {
    let (port, _server) = serve(parts, Duration::from_millis(0));
    quick().get(&url(port, "/"))
}

/// A source that gives its parts, one a read, and then ends as `end` says: `Ok` at a clean end, `Err(Cut)` as a TLS
/// stream does when the server closes without close_notify.
struct Script {
    parts: Vec<&'static [u8]>,
    end: Result<(), ReadFailure>,
}

impl Source for Script {
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, ReadFailure> {
        if self.parts.is_empty() {
            return match &self.end {
                Ok(()) => Ok(0),
                Err(failure) => Err(failure.clone()),
            };
        }
        let part = self.parts.remove(0);
        buffer[..part.len()].copy_from_slice(part);
        Ok(part.len())
    }

    fn set_deadline(&mut self, _: Instant) {}
}

fn read_script(parts: &[&'static [u8]], end: Result<(), ReadFailure>) -> Result<Response, ClientError> {
    read_response(&mut Script { parts: parts.to_vec(), end }, false, &ClientConfig::default())
}

// ---- Each kind of body framing

#[test]
fn a_body_by_content_length() {
    let response = fetch(&[b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nContent-Type: text/plain\r\n\r\nhello", b" world"]).unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.reason(), "OK");
    assert_eq!(response.framing(), Framing::Length(11));
    assert_eq!(response.header("content-type"), Some("text/plain"));
    assert_eq!(response.text().unwrap(), "hello world");
}

#[test]
fn a_chunked_body_split_anywhere() {
    let response = fetch(&[
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhel",
        b"lo\r\n6\r\n world\r",
        b"\n0\r\nTrailer-Field: x\r\n\r\n",
    ])
    .unwrap();
    assert_eq!(response.framing(), Framing::Chunked);
    assert_eq!(response.text().unwrap(), "hello world");
}

#[test]
fn a_body_until_the_connection_closes() {
    let response = fetch(&[b"HTTP/1.0 200 OK\r\nServer: old\r\n\r\nall of", b" this"]).unwrap();
    assert!(response.is_http10());
    assert_eq!(response.framing(), Framing::UntilClose);
    assert_eq!(response.text().unwrap(), "all of this");
}

#[test]
fn no_body_after_204_or_for_head() {
    let response = fetch(&[b"HTTP/1.1 204 No Content\r\nContent-Length: 5\r\n\r\n"]).unwrap();
    assert_eq!(response.framing(), Framing::Empty);
    assert!(response.body().is_empty());

    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n"], Duration::from_secs(2));
    let started = Instant::now();
    let response = quick().send(&Request::head(&url(port, "/")).unwrap()).unwrap();
    assert_eq!(response.framing(), Framing::Empty);
    assert!(response.body().is_empty());
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn interim_heads_are_skipped() {
    let response = fetch(&[b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n", b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok"]).unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(response.text().unwrap(), "ok");
}

// ---- Bodies cut short

#[test]
fn a_length_body_cut_short() {
    let error = fetch(&[b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabcd"]).unwrap_err();
    assert_eq!(error, ClientError::BodyCut { received: 4, expected: Some(10) });
}

#[test]
fn a_chunked_body_cut_short() {
    let error = fetch(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n wo"]).unwrap_err();
    assert_eq!(error, ClientError::BodyCut { received: 5, expected: None });

    let error = fetch(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n"]).unwrap_err();
    assert_eq!(error, ClientError::BodyCut { received: 5, expected: None });
}

#[test]
fn an_end_without_close_notify_cuts_a_body_that_only_the_end_frames() {
    let error = read_script(&[b"HTTP/1.1 200 OK\r\n\r\npart of it"], Err(ReadFailure::Cut)).unwrap_err();
    assert_eq!(error, ClientError::BodyCut { received: 10, expected: None });

    let response = read_script(&[b"HTTP/1.1 200 OK\r\n\r\npart of it"], Ok(())).unwrap();
    assert_eq!(response.text().unwrap(), "part of it");
}

#[test]
fn an_end_without_close_notify_after_a_whole_body_is_no_error() {
    // www.google.com closes this way after `Connection: close`: the length frames the body, so the end isn't read.
    let response = read_script(&[b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc"], Err(ReadFailure::Cut)).unwrap();
    assert_eq!(response.text().unwrap(), "abc");
    let response = read_script(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n"], Err(ReadFailure::Cut)).unwrap();
    assert_eq!(response.text().unwrap(), "abc");

    let error = read_script(&[b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc"], Err(ReadFailure::Cut)).unwrap_err();
    assert_eq!(error, ClientError::BodyCut { received: 3, expected: Some(4) });
}

#[test]
fn a_connection_closed_before_a_head() {
    assert!(matches!(fetch(&[]), Err(ClientError::Io(_))));
    assert!(matches!(fetch(&[b"HTTP/1.1 200 OK\r\nContent-Le"]), Err(ClientError::Io(_))));
}

// ---- Timeouts

#[test]
fn the_head_times_out() {
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\n"], Duration::from_secs(5));
    let started = Instant::now();
    assert_eq!(quick().get(&url(port, "/")).unwrap_err(), ClientError::TimedOut(Phase::Head));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn the_body_times_out() {
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc"], Duration::from_secs(5));
    let started = Instant::now();
    assert_eq!(quick().get(&url(port, "/")).unwrap_err(), ClientError::TimedOut(Phase::Body));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn connecting_to_a_closed_port_fails() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    assert!(matches!(quick().get(&url(port, "/")), Err(ClientError::Connect(_))));
}

// ---- Requests

#[test]
fn a_request_has_its_method_headers_and_body() {
    let (port, server) = serve(&[b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n"], Duration::from_millis(0));
    let request = Request::post(&url(port, "/todos?x=1#frag")).unwrap().header("Content-Type", "application/json").text("{\"a\":1}");
    let response = quick().send(&request).unwrap();
    assert_eq!(response.status(), 201);
    let sent = String::from_utf8(server.join().unwrap()).unwrap();
    assert_eq!(
        sent,
        format!(
            "POST /todos?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: keratine-client\r\nContent-Type: application/json\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{{\"a\":1}}",
            port
        )
    );
}

#[test]
fn a_request_that_could_inject_a_header_is_refused() {
    let client = quick();
    let request = Request::get("http://127.0.0.1:1/").unwrap().header("X-A", "1\r\nX-B: 2");
    assert!(matches!(client.send(&request), Err(ClientError::Request(_))));
    let request = Request::get("http://127.0.0.1:1/").unwrap().header("X A", "1");
    assert!(matches!(client.send(&request), Err(ClientError::Request(_))));
    let request = Request::get("http://127.0.0.1:1/").unwrap().header("Content-Length", "1");
    assert!(matches!(client.send(&request), Err(ClientError::Request(_))));
    let request = Request::new("GE T", "http://127.0.0.1:1/").unwrap();
    assert!(matches!(client.send(&request), Err(ClientError::Request(_))));
}

#[test]
fn https_needs_trust_anchors() {
    assert_eq!(Client::new().get("https://127.0.0.1:1/").unwrap_err(), ClientError::NoTrustAnchors);
}

// ---- Responses that are refused

#[test]
fn ambiguous_or_malformed_responses_are_refused() {
    let refused: [&'static [u8]; 13] = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-A: 1\r\n folded\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX A: 1\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
        b"HTTP/1.1 600 Odd\r\n\r\n",
        b"HTTP/1.1 099 Low\r\n\r\n",
        b"HTTP/1.1 2000 OK\r\n\r\n",
        b"HTTP/2 200 OK\r\n\r\n",
        b"HTTP/1.1 200 O\x00K\r\n\r\n",
        b"HTTP/1.1 200 OK\nContent-Length: 0\r\n\r\n",
        b"ICY 200 OK\r\n\r\n",
    ];
    for bytes in refused {
        let result = read_script(&[bytes], Ok(()));
        assert!(matches!(result, Err(ClientError::BadResponse(_))), "{:?} gave {:?}", String::from_utf8_lossy(bytes), result);
    }
}

#[test]
fn a_bad_chunk_is_refused() {
    let result = read_script(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"], Ok(()));
    assert!(matches!(result, Err(ClientError::BadResponse(_))));
}

#[test]
fn bodies_over_the_limit_are_refused() {
    let config = ClientConfig { max_body_bytes: 4, ..ClientConfig::default() };
    let bodies: [&'static [u8]; 3] = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabcde",
        b"HTTP/1.1 200 OK\r\n\r\nabcde",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n0\r\n\r\n",
    ];
    for bytes in bodies {
        let result = read_response(&mut Script { parts: vec![bytes], end: Ok(()) }, false, &config);
        assert_eq!(result.unwrap_err(), ClientError::TooLarge("body"));
    }
}

// ---- The parser alone

#[test]
fn parse_a_head() {
    let head = parse_response_head(b"HTTP/1.1 404 Not Found\r\nContent-Length:  12 \r\nX-Empty:\r\n\r\n").unwrap();
    assert_eq!(head.status, 404);
    assert_eq!(head.reason, b"Not Found".to_vec());
    assert_eq!(head.content_length, Some(12));
    assert!(!head.is_chunked);
    assert_eq!(head.fields.len(), 2);
    assert_eq!(head.fields[1].value, Vec::<u8>::new());
    assert_eq!(framing(&head, false), Framing::Length(12));
    assert_eq!(framing(&head, true), Framing::Empty);

    let head = parse_response_head(b"HTTP/1.1 304\r\nTransfer-Encoding: Chunked\r\n\r\n").unwrap();
    assert_eq!(head.reason, Vec::<u8>::new());
    assert!(head.is_chunked);
    assert_eq!(framing(&head, false), Framing::Empty);

    assert_eq!(parse_response_head(b"HTTP/1.2 200 OK\r\n\r\n").err(), Some(HeadError::Version));
    assert_eq!(parse_response_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: br\r\n\r\n").err(), Some(HeadError::Coding));
    assert_eq!(parse_response_head(b"HTTP/1.1 200 OK\r\n\r\n").map(|head| framing(&head, false)).ok(), Some(Framing::UntilClose));
}

// ---- URLs

#[test]
fn urls() {
    let url = Url::parse("HTTPS://Example.com").unwrap();
    assert!(url.is_https);
    assert_eq!((url.host.as_str(), url.port, url.target.as_str()), ("Example.com", 443, "/"));
    assert_eq!(url.authority(), "Example.com");

    let url = Url::parse("http://127.0.0.1:8081/a/b?c=d#e").unwrap();
    assert_eq!((url.host.as_str(), url.port, url.target.as_str()), ("127.0.0.1", 8081, "/a/b?c=d"));
    assert_eq!(url.authority(), "127.0.0.1:8081");

    let url = Url::parse("http://[::1]:9000?q").unwrap();
    assert_eq!((url.host_name(), url.port, url.target.as_str()), ("::1", 9000, "/?q"));
    assert_eq!(url.authority(), "[::1]:9000");

    for bad in ["ftp://a/", "http://", "http://user:pw@host/", "http://a b/", "http://host:99999/", "http://host:x/", "http://[::1/", "http://h/é"] {
        assert!(matches!(Url::parse(bad), Err(ClientError::Url(_))), "{}", bad);
    }
}
