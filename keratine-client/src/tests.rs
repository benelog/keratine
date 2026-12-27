use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Barrier};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::client::{read_response, ReadFailure, Source};
use crate::tests_async::until;
use crate::*;

// ---- How long a test waits (#236)

/// How long a test waits for what is on its way: longer than a loaded machine takes, and less than the 60 seconds after which
/// the harness ends a test, so that one that waits in vain says for what.
pub(crate) fn patience() -> Duration {
    Duration::from_secs(30)
}

/// Whether it took less than `patience`, by a margin that a loaded machine keeps too: what a test calls "at once".
pub(crate) fn is_brief(started: Instant) -> bool {
    started.elapsed() < patience() / 2
}

/// The limits of a test that expects an answer. One of a timeout shortens the limit that it is about, and no other.
pub(crate) fn patient_limits() -> ClientConfig {
    ClientConfig { connect_timeout: patience(), write_timeout: patience(), head_timeout: patience(), body_timeout: patience(), ..ClientConfig::default() }
}

/// The limit of a test that waits until it has run out.
fn short() -> Duration {
    Duration::from_millis(300)
}

/// Runs an exchange that takes longer than its limit as a whole, though none of what the limit is for does. A loaded machine
/// may be late for the limit all the same, so an exchange that timed out runs again with four times the limit, until that is
/// over 4 seconds; it takes its server's pauses from the limit, so a client that counts the whole times out at each.
pub(crate) fn at_a_limit_that_holds<T, F: Fn(Duration) -> Result<T, ClientError>>(first: Duration, exchange: F) -> T {
    let mut limit = first;
    loop {
        match exchange(limit) {
            Ok(value) => return value,
            Err(ClientError::TimedOut(_)) if limit < Duration::from_secs(4) => limit = limit * 4,
            Err(error) => panic!("with a limit of {:?}: {:?}", limit, error),
        }
    }
}

// ---- Servers for the tests, each on an ephemeral port of its own

/// Takes one connection, reads one request, writes `parts` with a short pause after each, waits `hold`, and closes;
/// the handle gives back the request that it read.
pub(crate) fn serve(parts: &[&'static [u8]], hold: Duration) -> (u16, JoinHandle<Vec<u8>>) {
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

pub(crate) fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    if bytes.len() < needle.len() {
        return None;
    }
    (0..=bytes.len() - needle.len()).find(|&i| &bytes[i..i + needle.len()] == needle)
}

/// A request's head, and as much body as its `Content-Length` says.
pub(crate) fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let _ = stream.set_read_timeout(Some(patience()));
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

pub(crate) fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{}{}", port, path)
}

fn patient() -> Client {
    Client::new().with_config(patient_limits())
}

fn fetch(parts: &[&'static [u8]]) -> Result<Response, ClientError> {
    let (port, _server) = serve(parts, Duration::from_millis(0));
    patient().get(&url(port, "/"))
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
    assert_eq!(response.trailers(), pairs(&[("Trailer-Field", "x")]).as_slice());
    assert_eq!(response.header("trailer-field"), None);
}

// ---- Trailers over HTTP/1.1

fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
    fields.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

fn read_with(parts: &[&'static [u8]], config: &ClientConfig) -> Result<Response, ClientError> {
    read_response(&mut Script { parts: parts.to_vec(), end: Ok(()) }, false, config)
}

/// A source that gives `bytes` in reads as large as the reader's buffer, and then ends cleanly.
struct Pieces {
    bytes: Vec<u8>,
    at: usize,
}

impl Source for Pieces {
    fn read_some(&mut self, buffer: &mut [u8]) -> Result<usize, ReadFailure> {
        let count = (self.bytes.len() - self.at).min(buffer.len());
        buffer[..count].copy_from_slice(&self.bytes[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }

    fn set_deadline(&mut self, _: Instant) {}
}

/// A chunked response with no data, whose trailer section is one field of `length` bytes of value.
fn long_trailer(length: usize) -> Result<Response, ClientError> {
    let mut bytes = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Long: ".to_vec();
    bytes.extend_from_slice(&vec![b'a'; length]);
    bytes.extend_from_slice(b"\r\n\r\n");
    read_response(&mut Pieces { bytes, at: 0 }, false, &ClientConfig::default())
}

#[test]
fn a_chunked_body_keeps_its_trailers() {
    let response = read_script(
        &[
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: grpc-status, grpc-message\r\n\r\n2\r\nok\r\n0\r\n",
            b"grpc-status: 0\r\nGrpc-Message:  all  well \r\n",
            b"\r\n",
        ],
        Ok(()),
    )
    .unwrap();
    assert_eq!(response.text().unwrap(), "ok");
    assert_eq!(response.trailers(), pairs(&[("grpc-status", "0"), ("Grpc-Message", "all  well")]).as_slice());
    assert_eq!(response.trailer("GRPC-STATUS"), Some("0"));
    assert_eq!(response.headers().len(), 2);
}

#[test]
fn responses_without_trailers_have_none() {
    let bodies: [&'static [u8]; 4] = [
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        b"HTTP/1.1 204 No Content\r\n\r\n",
        b"HTTP/1.0 200 OK\r\n\r\nok",
    ];
    for bytes in bodies {
        let response = read_script(&[bytes], Ok(())).unwrap();
        assert!(response.trailers().is_empty(), "{:?}", String::from_utf8_lossy(bytes));
    }
}

#[test]
fn fields_that_cannot_be_trailers_are_dropped_not_merged() {
    let response = read_script(
        &[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\nContent-Length: 9\r\nX-Sum: 1\r\nSet-Cookie: a=b\r\nTransfer-Encoding: gzip\r\nHost: evil\r\nContent-Type: text/html\r\n\r\n"],
        Ok(()),
    )
    .unwrap();
    assert_eq!(response.trailers(), pairs(&[("X-Sum", "1")]).as_slice());
    assert_eq!(response.header("content-length"), None);
    assert_eq!(response.header("content-type"), None);
    assert_eq!(response.framing(), Framing::Chunked);
    assert_eq!(response.text().unwrap(), "ok");
}

#[test]
fn malformed_trailers_are_refused() {
    let bodies: [&'static [u8]; 4] = [
        // a line that isn't a field
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nno colon\r\n\r\n",
        // a folded line
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nA: b\r\n c\r\n\r\n",
        // a space before the colon
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nA : b\r\n\r\n",
        // a name that starts with a space
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n A: b\r\n\r\n",
    ];
    for bytes in bodies {
        let result = read_script(&[bytes], Ok(()));
        assert_eq!(result.unwrap_err(), ClientError::BadResponse("the trailers are malformed"), "{:?}", String::from_utf8_lossy(bytes));
    }
    // A bare LF or a NUL is refused as the chunked framing's own error, before the fields are read.
    for bytes in [
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nA: b\nC: d\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nA: \0\r\n\r\n"[..],
    ] {
        let result = read_response(&mut Script { parts: vec![bytes], end: Ok(()) }, false, &ClientConfig::default());
        assert!(matches!(result, Err(ClientError::BadResponse(_))), "{:?}", result);
    }
}

#[test]
fn trailers_count_against_the_head_limit() {
    // The head is 47 bytes, and the trailer's line 9 with its CR LF; the empty line after it doesn't count.
    let head: &'static [u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    assert_eq!(head.len(), 47);
    let whole: &'static [u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-A: bc\r\n\r\n";
    let fits = ClientConfig { max_head_bytes: 56, ..ClientConfig::default() };
    assert_eq!(read_with(&[whole], &fits).unwrap().trailers(), pairs(&[("X-A", "bc")]).as_slice());
    let over = ClientConfig { max_head_bytes: 55, ..ClientConfig::default() };
    assert_eq!(read_with(&[whole], &over).unwrap_err(), ClientError::TooLarge("trailers"));
    // A section that never ends is refused once it passes the limit, without waiting for the rest.
    let endless: &'static [u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-A: b";
    let result = read_response(&mut Script { parts: vec![endless, b"cdefgh"], end: Err(ReadFailure::TimedOut) }, false, &over);
    assert_eq!(result.unwrap_err(), ClientError::TooLarge("trailers"));
    // With the default limit of 64 KiB, the trailers may take what the head leaves, and no more.
    let response = long_trailer(40_000).unwrap();
    assert_eq!(response.trailer("x-long").map(|value| value.len()), Some(40_000));
    assert_eq!(long_trailer(70_000).unwrap_err(), ClientError::TooLarge("trailers"));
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

    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n"], patience());
    let started = Instant::now();
    let response = patient().send(&Request::head(&url(port, "/")).unwrap()).unwrap();
    assert_eq!(response.framing(), Framing::Empty);
    assert!(response.body().is_empty());
    assert!(is_brief(started));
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
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\n"], patience());
    let client = Client::new().with_config(ClientConfig { head_timeout: short(), ..patient_limits() });
    let started = Instant::now();
    assert_eq!(client.get(&url(port, "/")).unwrap_err(), ClientError::TimedOut(Phase::Head));
    assert!(started.elapsed() >= short() && is_brief(started));
}

#[test]
fn the_body_times_out() {
    let (port, _server) = serve(&[b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc"], patience());
    let client = Client::new().with_config(ClientConfig { body_timeout: short(), ..patient_limits() });
    let started = Instant::now();
    assert_eq!(client.get(&url(port, "/")).unwrap_err(), ClientError::TimedOut(Phase::Body));
    assert!(started.elapsed() >= short() && is_brief(started));
}

#[test]
fn connecting_to_a_closed_port_fails() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    assert!(matches!(patient().get(&url(port, "/")), Err(ClientError::Connect(_))));
}

#[test]
fn a_question_mark_makes_a_client_error_a_500_that_names_it() {
    fn handler() -> Result<Vec<u8>, keratine::HttpError> {
        Ok(Client::new().get("https://127.0.0.1/")?.into_body())
    }
    let error = handler().unwrap_err();
    assert_eq!(error.status(), keratine::Status::INTERNAL_SERVER_ERROR);
    assert_eq!(error.message(), ClientError::NoTrustAnchors.to_string());
    assert_eq!(error.cause_type(), Some("keratine_client::error::ClientError"));
}

#[test]
fn a_question_mark_puts_a_client_error_in_a_box() {
    fn fetch() -> Result<(), Box<dyn std::error::Error>> {
        Client::new().get("ftp://127.0.0.1/")?;
        Ok(())
    }
    assert!(fetch().unwrap_err().to_string().starts_with("bad URL: "));
}

// ---- Requests

#[test]
fn a_request_has_its_method_headers_and_body() {
    let (port, server) = serve(&[b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n"], Duration::from_millis(0));
    let request = Request::post(&url(port, "/todos?x=1#frag")).unwrap().header("Content-Type", "application/json").text("{\"a\":1}");
    let response = patient().send(&request).unwrap();
    assert_eq!(response.status(), 201);
    let sent = String::from_utf8(server.join().unwrap()).unwrap();
    assert_eq!(
        sent,
        format!(
            "POST /todos?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: keratine-client\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n{{\"a\":1}}",
            port
        )
    );
}

#[test]
fn a_request_that_could_inject_a_header_is_refused() {
    let client = patient();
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

// ---- Kept-alive connections

/// What a test server does on one connection: for each step, it reads a request and writes the answer, once as many
/// connections as `together` is for have a request to answer, or with `None` closes without answering; after the last step
/// it reads until the client closes, or `close` says to close.
pub(crate) struct Plan {
    answers: Vec<Option<&'static [u8]>>,
    close: bool,
    together: Option<Arc<Barrier>>,
}

pub(crate) fn keep(answers: &[&'static [u8]]) -> Plan {
    Plan { answers: answers.iter().map(|answer| Some(*answer)).collect(), close: false, together: None }
}

pub(crate) fn closing(answers: &[Option<&'static [u8]>]) -> Plan {
    Plan { answers: answers.to_vec(), close: true, together: None }
}

/// Takes one connection for each plan, in turn, and serves it on a thread of its own; the handle gives back the
/// requests that each connection read.
pub(crate) fn serve_plans(plans: Vec<Plan>) -> (u16, JoinHandle<Vec<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut served = Vec::new();
        for plan in plans {
            let (mut stream, _) = listener.accept().unwrap();
            served.push(thread::spawn(move || {
                let mut requests = Vec::new();
                for answer in plan.answers {
                    let request = read_request(&mut stream);
                    if request.is_empty() {
                        return requests;
                    }
                    requests.push(request);
                    match answer {
                        Some(bytes) => {
                            if let Some(together) = &plan.together {
                                together.wait();
                            }
                            let _ = stream.write_all(bytes);
                            let _ = stream.flush();
                        }
                        None => return requests,
                    }
                }
                if !plan.close {
                    let request = read_request(&mut stream);
                    if !request.is_empty() {
                        requests.push(request);
                    }
                }
                requests
            }));
        }
        served.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    (port, handle)
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
const CHUNKED_OK: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";

#[test]
fn requests_to_one_origin_share_a_connection() {
    let (port, server) = serve_plans(vec![keep(&[OK, CHUNKED_OK, b"HTTP/1.1 204 No Content\r\n\r\n"])]);
    let client = patient();
    let first = client.get(&url(port, "/a")).unwrap();
    assert!(!first.reused_connection());
    assert_eq!(client.idle_connections(), 1);
    let second = client.get(&url(port, "/b")).unwrap();
    assert!(second.reused_connection());
    assert_eq!(second.text().unwrap(), "ok");
    let third = client.send(&Request::delete(&url(port, "/c")).unwrap()).unwrap();
    assert_eq!(third.status(), 204);
    assert!(third.reused_connection());
    drop(client);
    let connections = server.join().unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].len(), 3);
    let first_request = String::from_utf8_lossy(&connections[0][0]).to_string();
    assert!(first_request.starts_with("GET /a HTTP/1.1\r\n"));
    assert!(!first_request.to_ascii_lowercase().contains("connection:"));
}

#[test]
fn a_response_that_closes_is_not_kept() {
    let (port, server) = serve_plans(vec![
        closing(&[Some(b"HTTP/1.1 200 OK\r\nConnection: keep-alive, Close\r\nContent-Length: 0\r\n\r\n")]),
        closing(&[Some(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n")]),
        closing(&[Some(b"HTTP/1.1 200 OK\r\n\r\nuntil the end")]),
        keep(&[b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nokEXTRA"]),
        keep(&[OK]),
    ]);
    let client = patient();
    for _ in 0..4 {
        let response = client.get(&url(port, "/")).unwrap();
        assert!(!response.reused_connection());
        assert_eq!(client.idle_connections(), 0);
    }
    assert_eq!(client.get(&url(port, "/")).unwrap().text().unwrap(), "ok");
    drop(client);
    let connections = server.join().unwrap();
    assert_eq!(connections.iter().map(|requests| requests.len()).collect::<Vec<_>>(), vec![1, 1, 1, 1, 1]);
}

/// Whether a client's socket has the end of what the server at `port` sends, which Linux calls `CLOSE_WAIT`.
fn has_ended(port: u16) -> bool {
    let peer = format!("0100007F:{:04X}", port);
    let sockets = std::fs::read_to_string("/proc/net/tcp").unwrap();
    sockets.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(2) == Some(&peer.as_str()) && fields.get(3) == Some(&"08")
    })
}

#[test]
fn a_connection_that_the_server_closed_while_idle_is_not_used() {
    let (port, server) = serve_plans(vec![closing(&[Some(OK)]), keep(&[OK])]);
    let client = patient();
    client.get(&url(port, "/")).unwrap();
    // Once the server's end has come, the pool finds it before it sends anything.
    until("the server's end has come", || has_ended(port));
    let response = client.send(&Request::post(&url(port, "/")).unwrap()).unwrap();
    assert!(!response.reused_connection());
    drop(client);
    assert_eq!(server.join().unwrap().iter().map(|requests| requests.len()).collect::<Vec<_>>(), vec![1, 1]);
}

#[test]
fn an_idempotent_request_is_sent_again_when_a_kept_connection_fails_unanswered() {
    let (port, server) = serve_plans(vec![closing(&[Some(OK), None]), keep(&[OK])]);
    let client = patient();
    client.get(&url(port, "/first")).unwrap();
    let response = client.get(&url(port, "/again")).unwrap();
    assert!(!response.reused_connection());
    drop(client);
    let connections = server.join().unwrap();
    assert_eq!(connections[0].len(), 2);
    assert!(connections[1][0].starts_with(b"GET /again "));
}

#[test]
fn a_post_is_not_sent_again() {
    // Only the first connection is served: a second one would mean the POST was sent twice.
    let (port, _server) = serve_plans(vec![closing(&[Some(OK), None])]);
    let client = patient();
    client.get(&url(port, "/")).unwrap();
    let error = client.send(&Request::post(&url(port, "/")).unwrap().text("once")).unwrap_err();
    assert!(matches!(error, ClientError::Io(_)), "{:?}", error);
}

#[test]
fn connections_expire_and_the_pool_is_bounded() {
    let config = ClientConfig { idle_timeout: Duration::from_millis(50), ..patient_limits() };
    let (port, server) = serve_plans(vec![keep(&[OK]), keep(&[OK])]);
    let client = Client::new().with_config(config);
    client.get(&url(port, "/")).unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(!client.get(&url(port, "/")).unwrap().reused_connection());
    drop(client);
    assert_eq!(server.join().unwrap().len(), 2);

    // Two requests at once from two threads open two connections, since neither is answered before both have come; a pool of
    // one keeps one.
    let config = ClientConfig { max_idle_per_origin: 1, ..patient_limits() };
    let both = Arc::new(Barrier::new(2));
    let held = || Plan { together: Some(both.clone()), ..keep(&[OK]) };
    let (port, server) = serve_plans(vec![held(), held()]);
    let client = Arc::new(Client::new().with_config(config));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let client = client.clone();
            let target = url(port, "/");
            thread::spawn(move || client.get(&target).unwrap().status())
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap(), 200);
    }
    assert!(client.idle_connections() <= 1);
    client.close_idle();
    assert_eq!(client.idle_connections(), 0);
    drop(client);
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn no_pool_sends_connection_close() {
    let config = ClientConfig { max_idle_per_origin: 0, ..patient_limits() };
    let (port, server) = serve_plans(vec![keep(&[OK]), keep(&[OK])]);
    let client = Client::new().with_config(config);
    client.get(&url(port, "/")).unwrap();
    assert_eq!(client.idle_connections(), 0);
    assert!(!client.get(&url(port, "/")).unwrap().reused_connection());
    let connections = server.join().unwrap();
    assert!(String::from_utf8_lossy(&connections[0][0]).contains("\r\nConnection: close\r\n"));
}

#[test]
fn which_methods_are_idempotent() {
    for method in ["GET", "HEAD", "OPTIONS", "TRACE", "PUT", "DELETE"] {
        assert!(Request::new(method, "http://a/").unwrap().is_idempotent(), "{}", method);
    }
    for method in ["POST", "PATCH", "CONNECT", "get"] {
        assert!(!Request::new(method, "http://a/").unwrap().is_idempotent(), "{}", method);
    }
}

// ---- HTTP/2, against a server on the loopback that the client speaks to with prior knowledge

/// One HTTP/2 connection of a test server, which reads requests and writes responses frame by frame.
pub(crate) struct H2Peer {
    pub(crate) stream: TcpStream,
    pub(crate) buffer: Vec<u8>,
    pub(crate) decoder: kera_hpack::Decoder,
    encoder: kera_hpack::Encoder,
}

/// A request as the test server saw it: its stream, its fields and its body.
pub(crate) struct H2Request {
    pub(crate) id: u32,
    fields: Vec<kera_h2::Field>,
    body: Vec<u8>,
}

impl H2Request {
    pub(crate) fn field(&self, name: &str) -> String {
        match self.fields.iter().find(|field| field.name == name.as_bytes()) {
            Some(field) => String::from_utf8_lossy(&field.value).to_string(),
            None => String::new(),
        }
    }
}

impl H2Peer {
    /// Takes a connection, reads the client's preface, and sends this server's SETTINGS.
    pub(crate) fn accept(listener: &TcpListener) -> H2Peer {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(patience())).unwrap();
        let mut peer = H2Peer { stream, buffer: Vec::new(), decoder: kera_hpack::Decoder::new(), encoder: kera_hpack::Encoder::new() };
        while peer.buffer.len() < kera_h2::PREFACE.len() {
            assert!(peer.fill(), "the client closed before its preface");
        }
        assert_eq!(&peer.buffer[..kera_h2::PREFACE.len()], kera_h2::PREFACE);
        peer.buffer.drain(..kera_h2::PREFACE.len());
        let mut out = Vec::new();
        kera_h2::write::settings(&mut out, false, &[(kera_h2::SETTINGS_MAX_CONCURRENT_STREAMS, 100)]);
        peer.write(&out);
        peer
    }

    fn fill(&mut self) -> bool {
        let mut chunk = [0u8; 16384];
        match self.stream.read(&mut chunk) {
            Ok(0) | Err(_) => false,
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                true
            }
        }
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        let _ = self.stream.write_all(bytes);
        let _ = self.stream.flush();
    }

    /// The next frame, or `None` once the client has closed.
    pub(crate) fn frame(&mut self) -> Option<(kera_h2::frame::FrameHeader, Vec<u8>)> {
        loop {
            if let Ok(Some(frame)) = kera_h2::frame::split_frame(&self.buffer, 1 << 24) {
                let found = (frame.header, frame.payload.to_vec());
                self.buffer.drain(..9 + found.0.length as usize);
                return Some(found);
            }
            if !self.fill() {
                return None;
            }
        }
    }

    /// Reads frames until `count` requests have ended, acknowledging the client's SETTINGS and giving back the window
    /// of each body as it comes.
    pub(crate) fn requests(&mut self, count: usize) -> Vec<H2Request> {
        let mut open: Vec<H2Request> = Vec::new();
        let mut done = Vec::new();
        while done.len() < count {
            let Some((header, payload)) = self.frame() else { break };
            let ends = header.flags & kera_h2::frame::END_STREAM != 0;
            match header.kind {
                kera_h2::frame::SETTINGS if header.flags & kera_h2::frame::ACK == 0 => {
                    let mut out = Vec::new();
                    kera_h2::write::settings(&mut out, true, &[]);
                    self.write(&out);
                }
                kera_h2::frame::HEADERS => {
                    assert!(header.flags & kera_h2::frame::END_HEADERS != 0, "the test server reads no CONTINUATION");
                    let fields = self.decoder.decode(&payload).unwrap();
                    open.push(H2Request { id: header.stream, fields, body: Vec::new() });
                }
                kera_h2::frame::DATA => {
                    if let Some(request) = open.iter_mut().find(|request| request.id == header.stream) {
                        request.body.extend_from_slice(&payload);
                    }
                    if !payload.is_empty() {
                        let mut out = Vec::new();
                        kera_h2::write::window_update(&mut out, 0, payload.len() as u32);
                        kera_h2::write::window_update(&mut out, header.stream, payload.len() as u32);
                        self.write(&out);
                    }
                }
                _ => {}
            }
            if ends && (header.kind == kera_h2::frame::HEADERS || header.kind == kera_h2::frame::DATA) {
                if let Some(at) = open.iter().position(|request| request.id == header.stream) {
                    done.push(open.remove(at));
                }
            }
        }
        done
    }

    pub(crate) fn head(&mut self, id: u32, fields: &[(&str, &str)], end_stream: bool) {
        let out = self.head_frame(id, fields, end_stream);
        self.write(&out);
    }

    /// The HEADERS that `head` writes, for a test that writes it together with other frames.
    fn head_frame(&mut self, id: u32, fields: &[(&str, &str)], end_stream: bool) -> Vec<u8> {
        let fields: Vec<kera_h2::Field> = fields.iter().map(|(name, value)| kera_h2::Field::new(name, value)).collect();
        let mut block = Vec::new();
        self.encoder.encode(&fields, &mut block);
        let mut out = Vec::new();
        kera_h2::write::headers(&mut out, id, &block, end_stream, 16384);
        out
    }

    pub(crate) fn data(&mut self, id: u32, bytes: &[u8], end_stream: bool) {
        let mut out = Vec::new();
        kera_h2::write::data(&mut out, id, bytes, end_stream);
        self.write(&out);
    }

    pub(crate) fn reset(&mut self, id: u32, code: kera_h2::ErrorCode) {
        let mut out = Vec::new();
        kera_h2::write::rst_stream(&mut out, id, code.0);
        self.write(&out);
    }

    /// Reads until the client closes, so that its GOAWAY and its end are seen, not a reset.
    pub(crate) fn drain(&mut self) {
        while self.frame().is_some() {}
    }
}

/// What a request's response says back: its method, its path and how long its body was.
pub(crate) fn echo(request: &H2Request) -> String {
    format!("{} {} {}", request.field(":method"), request.field(":path"), request.body.len())
}

pub(crate) fn h2_client() -> Client {
    patient().with_prior_knowledge()
}

/// A server that takes one connection, waits until `count` requests have come on it, and only then answers them, the
/// heads first and then each body in two halves, the streams' frames interleaved. Gives back the requests, and how
/// many more connections came.
pub(crate) fn serve_h2_at_once(count: usize) -> (u16, JoinHandle<(Vec<H2Request>, usize)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let requests = peer.requests(count);
        let bodies: Vec<String> = requests.iter().map(echo).collect();
        for (request, body) in requests.iter().zip(&bodies) {
            let length = body.len().to_string();
            peer.head(request.id, &[(":status", "200"), ("content-length", &length), ("content-type", "text/plain")], false);
        }
        for (request, body) in requests.iter().zip(&bodies) {
            peer.data(request.id, &body.as_bytes()[..body.len() / 2], false);
        }
        for (request, body) in requests.iter().zip(&bodies) {
            peer.data(request.id, &body.as_bytes()[body.len() / 2..], true);
        }
        peer.drain();
        listener.set_nonblocking(true).unwrap();
        let mut more = 0;
        while listener.accept().is_ok() {
            more += 1;
        }
        (requests, more)
    });
    (port, handle)
}

#[test]
fn several_requests_share_one_http2_connection() {
    let (port, server) = serve_h2_at_once(4);
    let client = Arc::new(h2_client());
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let client = client.clone();
            let target = url(port, &format!("/{}", i));
            thread::spawn(move || {
                let request = if i == 3 { Request::post(&target).unwrap().text("four") } else { Request::get(&target).unwrap() };
                client.send(&request)
            })
        })
        .collect();
    for (i, thread) in threads.into_iter().enumerate() {
        let response = thread.join().unwrap().unwrap();
        assert!(response.is_http2());
        assert_eq!(response.status(), 200);
        assert_eq!(response.header("Content-Type"), Some("text/plain"));
        let expected = if i == 3 { "POST /3 4".to_string() } else { format!("GET /{} 0", i) };
        assert_eq!(response.text().unwrap(), expected);
        assert_eq!(response.framing(), Framing::Length(expected.len()));
    }
    // The server answered none until all four had come, so they were open on its one connection at once.
    assert_eq!(client.http2_connections(), 1);
    assert_eq!(client.idle_connections(), 1);
    client.close_idle();
    let (requests, more) = server.join().unwrap();
    assert_eq!(more, 0);
    let mut ids: Vec<u32> = requests.iter().map(|request| request.id).collect();
    ids.sort();
    assert_eq!(ids, vec![1, 3, 5, 7]);
    for request in &requests {
        assert_eq!(request.field(":scheme"), "http");
        assert_eq!(request.field(":authority"), format!("127.0.0.1:{}", port));
        assert_eq!(request.field("user-agent"), "keratine-client");
    }
}

#[test]
fn a_later_request_takes_a_stream_of_the_same_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let mut seen = Vec::new();
        for _ in 0..2 {
            let request = peer.requests(1).remove(0);
            let body = echo(&request);
            peer.head(request.id, &[(":status", "201")], false);
            peer.data(request.id, body.as_bytes(), true);
            seen.push(request);
        }
        peer.drain();
        seen
    });
    let client = h2_client();
    let first = client.get(&url(port, "/a")).unwrap();
    assert!(!first.reused_connection());
    // A body larger than the window that a stream starts with, which waits for the server's WINDOW_UPDATEs.
    let body = vec![b'z'; 100_000];
    let second = client.send(&Request::put(&url(port, "/b")).unwrap().header("Connection-Id", "x").body(body)).unwrap();
    assert!(second.reused_connection());
    assert_eq!((second.status(), second.text().unwrap()), (201, "PUT /b 100000"));
    drop(client);
    let seen = server.join().unwrap();
    assert_eq!((seen[0].id, seen[1].id), (1, 3));
    assert_eq!(seen[1].field("connection-id"), "x");
    assert_eq!(seen[1].field("content-length"), "100000");
}

#[test]
fn a_malformed_http2_response_fails_its_request_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("content-length", "10")], false);
        peer.data(request.id, b"short", true);
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("transfer-encoding", "chunked")], true);
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "204")], true);
        peer.drain();
    });
    let client = h2_client();
    assert_eq!(client.get(&url(port, "/")).unwrap_err(), ClientError::BadResponse("the DATA is shorter than content-length"));
    assert_eq!(client.get(&url(port, "/")).unwrap_err(), ClientError::BadResponse("a field is specific to HTTP/1.1's connections"));
    let response = client.get(&url(port, "/")).unwrap();
    assert_eq!((response.status(), response.framing()), (204, Framing::Empty));
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    server.join().unwrap();
}

#[test]
fn http2_responses_give_their_trailers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        // gRPC's answer: a head, the message, and the status in trailers.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("content-type", "application/grpc")], false);
        peer.data(request.id, b"message", false);
        peer.head(request.id, &[("grpc-status", "5"), ("grpc-message", "not found"), ("content-length", "9")], true);
        // A response without trailers.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200")], false);
        peer.data(request.id, b"plain", true);
        // gRPC's answer when it has no message: one field block, which is the head, so there are no trailers.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("grpc-status", "12")], true);
        peer.drain();
    });
    let client = h2_client();
    let response = client.send(&Request::post(&url(port, "/pkg.Service/Get")).unwrap().text("q")).unwrap();
    assert_eq!(response.text().unwrap(), "message");
    // `content-length` can't be a trailer, so it is dropped.
    assert_eq!(response.trailers(), pairs(&[("grpc-status", "5"), ("grpc-message", "not found")]).as_slice());
    assert_eq!(response.trailer("Grpc-Status"), Some("5"));
    assert_eq!(response.header("grpc-status"), None);
    let response = client.get(&url(port, "/")).unwrap();
    assert_eq!(response.text().unwrap(), "plain");
    assert!(response.trailers().is_empty());
    let response = client.get(&url(port, "/")).unwrap();
    assert!(response.trailers().is_empty());
    assert_eq!(response.header("grpc-status"), Some("12"));
    drop(client);
    server.join().unwrap();
}

#[test]
fn http2_trailers_count_against_the_head_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let half = "h".repeat(150);
        // Each list fits 300 bytes alone, as RFC 9113 counts them, but not both together.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("x-head", &half)], false);
        peer.head(request.id, &[("x-tail", &half)], true);
        // The connection goes on, and a response whose trailers fit is read.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200"), ("x-head", &half)], false);
        peer.head(request.id, &[("x-tail", "t")], true);
        // A trailer block past the limit alone is refused by HPACK, which ends the connection.
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200")], false);
        peer.head(request.id, &[("x-tail", &"t".repeat(400))], true);
        peer.drain();
    });
    let config = ClientConfig { max_head_bytes: 300, ..patient_limits() };
    let client = Client::new().with_config(config).with_prior_knowledge();
    assert_eq!(client.get(&url(port, "/")).unwrap_err(), ClientError::TooLarge("trailers"));
    let response = client.get(&url(port, "/")).unwrap();
    assert!(response.reused_connection());
    assert_eq!(response.trailer("x-tail"), Some("t"));
    // A POST, which isn't sent again if the head and the trailers came in one read and the stream failed unanswered.
    let error = client.send(&Request::post(&url(port, "/")).unwrap().text("x")).unwrap_err();
    assert!(matches!(error, ClientError::Http2(kera_h2::H2Error::Connection(kera_h2::ErrorCode::COMPRESSION_ERROR, _))), "{:?}", error);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_refused_stream_goes_again_on_a_new_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut first = H2Peer::accept(&listener);
        let request = first.requests(1).remove(0);
        first.head(request.id, &[(":status", "200")], true);
        // The next request is refused, which tells the client that the server didn't act on it.
        let refused = first.requests(1).remove(0);
        first.reset(refused.id, kera_h2::ErrorCode::REFUSED_STREAM);
        let mut out = Vec::new();
        kera_h2::write::goaway(&mut out, refused.id, 0, b"");
        first.write(&out);
        let mut second = H2Peer::accept(&listener);
        let again = second.requests(1).remove(0);
        second.head(again.id, &[(":status", "200")], false);
        second.data(again.id, echo(&again).as_bytes(), true);
        second.drain();
        (refused.id, echo(&again))
    });
    let client = h2_client();
    client.get(&url(port, "/")).unwrap();
    // A POST isn't idempotent, but a refused stream wasn't acted on, so it may go again (RFC 9113, 8.7).
    let response = client.send(&Request::post(&url(port, "/p")).unwrap().text("once")).unwrap();
    assert_eq!(response.text().unwrap(), "POST /p 4");
    assert!(!response.reused_connection());
    drop(client);
    assert_eq!(server.join().unwrap(), (3, "POST /p 4".to_string()));
}

#[test]
fn a_request_to_another_origin_doesnt_wait_on_a_busy_connection() {
    // The first server lets the client send as much as it likes, and then reads nothing, so the client's write of a
    // large body blocks, under its connection's lock, until the server goes.
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let stalled_port = stalled.local_addr().unwrap().port();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let first = thread::spawn(move || {
        let mut peer = H2Peer::accept(&stalled);
        let mut out = Vec::new();
        kera_h2::write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
        kera_h2::write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
        peer.write(&out);
        let _ = finished.recv_timeout(patience());
    });
    let (port, second) = serve_h2_at_once(1);
    let client = Arc::new(h2_client());
    let writer = {
        let client = client.clone();
        let target = url(stalled_port, "/large");
        thread::spawn(move || client.send(&Request::put(&target).unwrap().body(vec![b'x'; 32 << 20])))
    };
    // Long enough for the writer to fill the socket's buffers and block.
    thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    let response = client.get(&url(port, "/other")).unwrap();
    assert!(is_brief(started), "the request to another origin took {:?}", started.elapsed());
    assert_eq!(response.text().unwrap(), "GET /other 0");
    let _ = done.send(());
    assert!(writer.join().unwrap().is_err());
    first.join().unwrap();
    drop(client);
    second.join().unwrap();
}

#[test]
fn one_thread_opens_an_origins_connection_and_the_others_wait() {
    use crate::client::{Begin, Openings, Origin};
    let a = Origin::of(&Url::parse("https://a.example/").unwrap());
    let b = Origin::of(&Url::parse("https://b.example/").unwrap());
    let mut openings = Openings::default();
    assert!(matches!(openings.begin(&a), Some(Begin::Open)));
    // A second request to the origin waits, and one to another origin opens its own.
    assert!(openings.begin(&a).is_none());
    assert!(matches!(openings.begin(&b), Some(Begin::Open)));
    // A failed connect ends the opening and teaches nothing.
    openings.end(&b, None);
    assert!(!openings.is_opening(&b));
    assert!(matches!(openings.begin(&b), Some(Begin::Open)));
    // An origin that chose HTTP/1.1 opens a connection for each request without waiting, until it speaks HTTP/2.
    openings.end(&a, Some(false));
    assert!(matches!(openings.begin(&a), Some(Begin::Alone)));
    assert!(matches!(openings.begin(&a), Some(Begin::Alone)));
    openings.forget_http1(&a);
    assert!(matches!(openings.begin(&a), Some(Begin::Open)));
    openings.end(&a, Some(true));
    assert!(matches!(openings.begin(&a), Some(Begin::Open)));
}

#[test]
fn http2_fields_follow_the_request() {
    let request = Request::get("https://example.com:8443/a?b=c")
        .unwrap()
        .header("Host", "other.example")
        .header("Keep-Alive", "timeout=5")
        .header("TE", "gzip")
        .header("Accept", " text/html ")
        .header("User-Agent", "mine");
    let fields = request.h2_fields("keratine-client", request.body_length(), false).unwrap();
    let pairs: Vec<(String, String)> = fields
        .iter()
        .map(|field| (String::from_utf8_lossy(&field.name).to_string(), String::from_utf8_lossy(&field.value).to_string()))
        .collect();
    let expected: Vec<(String, String)> = [
        (":method", "GET"),
        (":scheme", "https"),
        (":authority", "other.example"),
        (":path", "/a?b=c"),
        ("accept", "text/html"),
        ("user-agent", "mine"),
    ]
    .iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    assert_eq!(pairs, expected);
    assert!(Request::get("https://a/").unwrap().header("Connection", "close").h2_fields("x", crate::body::BodyLength::Nothing, false).is_err());
}

// ---- Bodies read as they come (#44)

/// `length` bytes that a misplaced or lost piece would show in.
pub(crate) fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|i| (i % 251) as u8).collect()
}

/// Takes one connection for each list of answers, and serves each on a thread of its own: it reads a request and
/// writes the next answer, then reads until the client closes. The handle gives back how many requests each
/// connection read.
fn serve_answers(connections: Vec<Vec<Vec<u8>>>) -> (u16, JoinHandle<Vec<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut served = Vec::new();
        for answers in connections {
            let (mut stream, _) = listener.accept().unwrap();
            served.push(thread::spawn(move || {
                let mut count = 0;
                for answer in answers {
                    if read_request(&mut stream).is_empty() {
                        return count;
                    }
                    count += 1;
                    let _ = stream.write_all(&answer);
                    let _ = stream.flush();
                }
                if !read_request(&mut stream).is_empty() {
                    count += 1;
                }
                count
            }));
        }
        served.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    (port, handle)
}

/// Reads a streamed body to its end in pieces of `piece` bytes.
fn read_all(response: &mut StreamingResponse, piece: usize) -> Result<Vec<u8>, ClientError> {
    let mut body = Vec::new();
    let mut buffer = vec![0u8; piece];
    loop {
        let count = response.read_body(&mut buffer)?;
        if count == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..count]);
    }
}

#[test]
fn a_body_past_the_limit_is_read_as_it_comes_over_http1() {
    let body = pattern(1 << 20);
    let mut by_length = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    by_length.extend_from_slice(&body);
    let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for piece in body.chunks(8000) {
        chunked.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
        chunked.extend_from_slice(piece);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\nX-Checksum: done\r\nContent-Length: 5\r\n\r\n");
    let (port, server) = serve_answers(vec![vec![by_length.clone(), chunked, by_length]]);
    let config = ClientConfig { max_body_bytes: 64 * 1024, ..patient_limits() };
    let client = Client::new().with_config(config);

    let mut response = client.send_streaming(&Request::get(&url(port, "/length")).unwrap()).unwrap();
    assert_eq!((response.status(), response.framing()), (200, Framing::Length(body.len())));
    assert!(!response.is_ended());
    assert_eq!(read_all(&mut response, 7000).unwrap(), body);
    assert!(response.is_ended());
    // Read to its end, the body gave its connection back.
    assert_eq!(client.idle_connections(), 1);
    drop(response);

    let mut response = client.send_streaming(&Request::get(&url(port, "/chunked")).unwrap()).unwrap();
    assert!(response.reused_connection());
    assert_eq!(response.framing(), Framing::Chunked);
    let mut start = [0u8; 100];
    assert_eq!(response.read_body(&mut start).unwrap(), 100);
    assert!(response.trailers().is_empty());
    let mut rest = Vec::new();
    response.read_to_end(&mut rest).unwrap();
    assert_eq!([&start[..], &rest[..]].concat(), body);
    // `Content-Length` can't be a trailer, so it is dropped.
    assert_eq!(response.trailers(), pairs(&[("X-Checksum", "done")]).as_slice());
    assert_eq!(client.idle_connections(), 1);
    drop(response);

    // `send` still holds a body to the limit.
    assert_eq!(client.get(&url(port, "/length")).unwrap_err(), ClientError::TooLarge("body"));
    drop(client);
    assert_eq!(server.join().unwrap(), vec![3]);
}

#[test]
fn a_body_dropped_halfway_closes_its_http1_connection() {
    let mut large = b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n".to_vec();
    large.extend_from_slice(&pattern(1 << 20));
    let (port, server) = serve_answers(vec![vec![large], vec![OK.to_vec()]]);
    let client = patient();
    let mut response = client.send_streaming(&Request::get(&url(port, "/")).unwrap()).unwrap();
    let mut start = vec![0u8; 10_000];
    response.read_exact(&mut start).unwrap();
    assert_eq!(start, pattern(10_000));
    drop(response);
    // The rest of the body would be read as the next response, so the connection was closed and not kept.
    assert_eq!(client.idle_connections(), 0);
    let next = client.get(&url(port, "/")).unwrap();
    assert!(!next.reused_connection());
    assert_eq!(next.text().unwrap(), "ok");
    drop(client);
    assert_eq!(server.join().unwrap(), vec![1, 1]);
}

/// Takes `connections` connections, and on each, on a thread of its own, reads a request and writes the head and then
/// each byte of the body after a pause of `pause`, and closes.
fn serve_slowly(connections: usize, head: &'static [u8], body: Vec<u8>, pause: Duration) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut served = Vec::new();
        for _ in 0..connections {
            let (mut stream, _) = listener.accept().unwrap();
            let body = body.clone();
            served.push(thread::spawn(move || {
                read_request(&mut stream);
                let _ = stream.write_all(head);
                for byte in body {
                    thread::sleep(pause);
                    if stream.write_all(&[byte]).is_err() {
                        break;
                    }
                }
            }));
        }
        for thread in served {
            thread.join().unwrap();
        }
    });
    (port, handle)
}

#[test]
fn a_streamed_body_times_out_for_each_wait_rather_than_the_whole() {
    let limited = |limit: Duration| Client::new().with_config(ClientConfig { body_timeout: limit, ..patient_limits() });
    // Six bytes, one every third of `body_timeout`: the whole takes longer than that, and no wait does.
    let head: &'static [u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n";
    let read = at_a_limit_that_holds(short(), |limit| {
        let (port, server) = serve_slowly(1, head, b"slowly".to_vec(), limit / 3);
        let started = Instant::now();
        let read = read_all(&mut limited(limit).send_streaming(&Request::get(&url(port, "/")).unwrap())?, 64)?;
        assert!(started.elapsed() > limit);
        server.join().unwrap();
        Ok(read)
    });
    assert_eq!(read, b"slowly");

    // `get` holds the whole to it. The body would go on for `patience`, and the server ends once the client has closed.
    let head: &'static [u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 400\r\nConnection: close\r\n\r\n";
    let (port, server) = serve_slowly(1, head, vec![b's'; 400], short() / 3);
    let started = Instant::now();
    assert_eq!(limited(short()).get(&url(port, "/")).unwrap_err(), ClientError::TimedOut(Phase::Body));
    assert!(is_brief(started));
    server.join().unwrap();

    // One wait that is longer is a timeout, which every later read gives again.
    let (port, _server) = serve(&[head], patience());
    let client = limited(short());
    let mut response = client.send_streaming(&Request::get(&url(port, "/")).unwrap()).unwrap();
    let mut buffer = [0u8; 16];
    assert_eq!(response.read_body(&mut buffer).unwrap_err(), ClientError::TimedOut(Phase::Body));
    let error = response.read(&mut buffer).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(format!("{}", error), "timed out reading the response's body");
}

#[test]
fn a_streamed_body_cut_short_is_refused_as_read_body_refuses_it() {
    use crate::streaming::Unframer;
    let unframe = |framing: Framing, parts: &[&'static [u8]], end: Result<(), ReadFailure>| -> Result<Vec<u8>, ClientError> {
        let mut source = Script { parts: parts.to_vec(), end };
        let mut inbox = keratine::wire::Inbox::new();
        let mut unframer = Unframer::new(framing, 1 << 20, 1024, Duration::from_secs(1));
        let mut body = Vec::new();
        // The script's parts fit the buffer.
        let mut buffer = [0u8; 64];
        loop {
            let count = unframer.read(&mut source, &mut inbox, &mut buffer)?;
            if count == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&buffer[..count]);
        }
    };
    assert_eq!(unframe(Framing::Length(10), &[b"hello"], Ok(())), Err(ClientError::BodyCut { received: 5, expected: Some(10) }));
    assert_eq!(unframe(Framing::Chunked, &[b"5\r\nhello\r\n", b"5\r\nwor"], Ok(())), Err(ClientError::BodyCut { received: 5, expected: None }));
    assert_eq!(unframe(Framing::Chunked, &[b"5\r\nhello\r\n0\r\n\r\n"], Ok(())), Ok(b"hello".to_vec()));
    assert_eq!(unframe(Framing::Chunked, &[b"5\r\nhello\r\nZ\r\n"], Ok(())), Err(ClientError::BadResponse("a chunk of the body is malformed")));
    // A chunk is held whole until it ends, so one past the limit is refused.
    assert_eq!(unframe(Framing::Chunked, &[b"200001\r\n"], Ok(())), Err(ClientError::TooLarge("body")));
    assert_eq!(unframe(Framing::UntilClose, &[b"all", b" of it"], Ok(())), Ok(b"all of it".to_vec()));
    assert_eq!(unframe(Framing::UntilClose, &[b"all"], Err(ReadFailure::Cut)), Err(ClientError::BodyCut { received: 3, expected: None }));
    assert_eq!(unframe(Framing::Length(0), &[b"after"], Ok(())), Ok(Vec::new()));
}

/// Sends `body` on stream `id` as the client's windows allow, 256 KiB for the stream and 1 MiB for the connection by
/// `kera_h2::Config`'s defaults, storing in `sent` how much has gone; reads WINDOW_UPDATEs while the windows are
/// spent. Gives the code of the client's RST_STREAM if one comes.
fn send_windowed(peer: &mut H2Peer, id: u32, body: &[u8], sent: &std::sync::atomic::AtomicUsize) -> Result<(), u32> {
    let mut stream_window: i64 = 256 * 1024;
    let mut connection_window: i64 = 1024 * 1024;
    let mut at = 0;
    while at < body.len() {
        let room = stream_window.min(connection_window).min(16384);
        if room > 0 {
            let count = (body.len() - at).min(room as usize);
            peer.data(id, &body[at..at + count], false);
            at += count;
            stream_window -= count as i64;
            connection_window -= count as i64;
            sent.store(at, std::sync::atomic::Ordering::SeqCst);
            continue;
        }
        let Some((header, payload)) = peer.frame() else { return Err(0) };
        match header.kind {
            kera_h2::frame::WINDOW_UPDATE => {
                let increment = kera_h2::frame::window_update(&payload).unwrap() as i64;
                if header.stream == 0 {
                    connection_window += increment;
                } else if header.stream == id {
                    stream_window += increment;
                }
            }
            kera_h2::frame::RST_STREAM if header.stream == id => return Err(kera_h2::frame::rst_stream(&payload).unwrap()),
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn a_slow_reader_holds_the_http2_server_at_the_streams_window() {
    let body = pattern(4 << 20);
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = {
        let body = body.clone();
        let sent = sent.clone();
        thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            let request = peer.requests(1).remove(0);
            peer.head(request.id, &[(":status", "200"), ("content-length", &body.len().to_string())], false);
            send_windowed(&mut peer, request.id, &body, &sent).unwrap();
            peer.head(request.id, &[("x-checksum", "done")], true);
            let request = peer.requests(1).remove(0);
            peer.head(request.id, &[(":status", "200")], false);
            peer.data(request.id, echo(&request).as_bytes(), true);
            peer.drain();
        })
    };
    let config = ClientConfig { max_body_bytes: 1 << 20, ..h2_client().config().clone() };
    let client = h2_client().with_config(config);
    let mut response = client.send_streaming(&Request::get(&url(port, "/large")).unwrap()).unwrap();
    assert!(response.is_http2());
    assert_eq!((response.status(), response.framing()), (200, Framing::Length(body.len())));
    let mut first = [0u8; 1];
    assert_eq!(response.read_body(&mut first).unwrap(), 1);
    // What the caller hasn't read holds the stream's whole window, and the server can send no more.
    until("the window is spent", || sent.load(std::sync::atomic::Ordering::SeqCst) >= 256 * 1024);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 256 * 1024);
    let rest = read_all(&mut response, 10_000).unwrap();
    assert_eq!([&first[..], &rest[..]].concat(), body);
    assert!(response.is_ended());
    assert_eq!(response.trailer("x-checksum"), Some("done"));
    drop(response);
    // The connection goes on.
    let next = client.get(&url(port, "/next")).unwrap();
    assert!(next.reused_connection());
    assert_eq!(next.text().unwrap(), "GET /next 0");
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_body_dropped_halfway_resets_its_http2_stream_and_the_connection_goes_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200")], false);
        let sent = std::sync::atomic::AtomicUsize::new(0);
        let reset = send_windowed(&mut peer, request.id, &pattern(4 << 20), &sent);
        let request = peer.requests(1).remove(0);
        peer.head(request.id, &[(":status", "200")], false);
        peer.data(request.id, echo(&request).as_bytes(), true);
        peer.drain();
        reset
    });
    let client = h2_client();
    let mut response = client.send_streaming(&Request::get(&url(port, "/large")).unwrap()).unwrap();
    assert_eq!(response.framing(), Framing::UntilClose);
    let mut start = vec![0u8; 20_000];
    response.read_exact(&mut start).unwrap();
    assert_eq!(start, pattern(20_000));
    drop(response);
    let next = client.get(&url(port, "/next")).unwrap();
    assert!(next.reused_connection());
    assert_eq!(next.text().unwrap(), "GET /next 0");
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    assert_eq!(server.join().unwrap(), Err(kera_h2::ErrorCode::CANCEL.0));
}

/// How the server ends a stream that the caller holds: the rest of its body with END_STREAM, or RST_STREAM.
#[derive(Clone, Copy, PartialEq)]
enum HeldEnd {
    Whole,
    Reset,
}

/// A server that sends the first request's head, ends that stream as `end` says once told to, and then answers each
/// later request whole until the client closes. Gives back how many more connections came.
fn serve_a_held_stream(end: HeldEnd) -> (u16, std::sync::mpsc::Sender<()>, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (go, told) = std::sync::mpsc::channel::<()>();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let held = peer.requests(1).remove(0);
        peer.head(held.id, &[(":status", "200"), ("content-length", "4")], false);
        told.recv().unwrap();
        match end {
            HeldEnd::Whole => peer.data(held.id, b"held", true),
            HeldEnd::Reset => peer.reset(held.id, kera_h2::ErrorCode::INTERNAL_ERROR),
        }
        while let Some(request) = peer.requests(1).pop() {
            peer.head(request.id, &[(":status", "200")], false);
            peer.data(request.id, echo(&request).as_bytes(), true);
        }
        listener.set_nonblocking(true).unwrap();
        let mut more = 0;
        while listener.accept().is_ok() {
            more += 1;
        }
        more
    });
    (port, go, handle)
}

/// A stream that the caller holds keeps its connection in the pool, however long it has closed in the protocol: the
/// pool's sweep for another origin doesn't close it, and a request to its own origin takes it.
fn a_held_stream_keeps_its_connection(end: HeldEnd) {
    let (port, go, server) = serve_a_held_stream(end);
    let (other_port, other) = serve_h2_at_once(1);
    let config = ClientConfig { idle_timeout: Duration::from_millis(200), ..h2_client().config().clone() };
    let client = h2_client().with_config(config);
    let mut held = client.send_streaming(&Request::get(&url(port, "/held")).unwrap()).unwrap();
    assert!(held.is_http2());
    go.send(()).unwrap();
    thread::sleep(Duration::from_millis(100));
    // This request reads what came while the connection waited, the held stream's end among it, so the held stream
    // has closed in the protocol; this request's stream is then released, while the caller still holds the other.
    let during = client.get(&url(port, "/during")).unwrap();
    assert!(during.reused_connection());
    assert_eq!(during.text().unwrap(), "GET /during 0");
    // The caller holds the stream past `idle_timeout` without reading.
    thread::sleep(Duration::from_millis(300));
    // A request to another origin sweeps the pool, and the held stream's connection stays: the pool holds both.
    assert_eq!(client.get(&url(other_port, "/other")).unwrap().text().unwrap(), "GET /other 0");
    assert_eq!(client.http2_connections(), 2);
    // A request to its own origin takes it.
    let also = client.get(&url(port, "/also")).unwrap();
    assert!(also.reused_connection());
    assert_eq!(also.text().unwrap(), "GET /also 0");
    match end {
        HeldEnd::Whole => assert_eq!(read_all(&mut held, 100).unwrap(), b"held"),
        HeldEnd::Reset => assert!(matches!(read_all(&mut held, 100), Err(ClientError::Http2(_)))),
    }
    // Once nobody holds a stream, `idle_timeout` counts again, so it is long for the last request.
    let client = client.with_config(patient_limits());
    drop(held);
    let next = client.get(&url(port, "/next")).unwrap();
    assert!(next.reused_connection());
    assert_eq!(next.text().unwrap(), "GET /next 0");
    drop(client);
    assert_eq!(server.join().unwrap(), 0);
    assert_eq!(other.join().unwrap().1, 0);
}

#[test]
fn a_held_stream_that_ended_keeps_its_connection_past_the_idle_timeout() {
    a_held_stream_keeps_its_connection(HeldEnd::Whole);
}

#[test]
fn a_held_stream_that_the_server_reset_keeps_its_connection_past_the_idle_timeout() {
    a_held_stream_keeps_its_connection(HeldEnd::Reset);
}

/// How many times a test runs whose failure needs the connection's end to come with the response's last frame.
const CLOSINGS: usize = 20;

/// A server that answers one request on each of `CLOSINGS` connections and ends the connection in the same breath: the
/// head, the body, a GOAWAY and then TCP's end, as a server that stops does.
fn serve_and_close() -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for _ in 0..CLOSINGS {
            let mut peer = H2Peer::accept(&listener);
            let request = peer.requests(1).remove(0);
            let mut out = peer.head_frame(request.id, &[(":status", "200")], false);
            kera_h2::write::data(&mut out, request.id, echo(&request).as_bytes(), true);
            kera_h2::write::goaway(&mut out, request.id, 0, b"");
            peer.write(&out);
            peer.stream.shutdown(std::net::Shutdown::Write).unwrap();
            peer.drain();
        }
    });
    (port, handle)
}

#[test]
fn a_response_whose_connection_ends_right_after_it_is_returned() {
    let (port, server) = serve_and_close();
    let client = h2_client();
    for _ in 0..CLOSINGS {
        let response = client.send(&Request::post(&url(port, "/last")).unwrap().text("once")).unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (200, "POST /last 4"));
    }
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_streamed_response_whose_connection_ends_right_after_it_is_returned() {
    let (port, server) = serve_and_close();
    let client = h2_client();
    for _ in 0..CLOSINGS {
        let mut response = client.send_streaming(&Request::post(&url(port, "/last")).unwrap().text("once")).unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(read_all(&mut response, 5).unwrap(), b"POST /last 4");
    }
    drop(client);
    server.join().unwrap();
}

/// A server that answers the one request of each of two connections with a head and, on the second, a piece of the body,
/// and in the same write what `end` gives for the stream.
fn serve_a_cut_stream(end: fn(u32) -> Vec<u8>) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for piece in [&b""[..], &b"half"[..]] {
            let mut peer = H2Peer::accept(&listener);
            let request = peer.requests(1).remove(0);
            let mut out = peer.head_frame(request.id, &[(":status", "200")], false);
            if !piece.is_empty() {
                kera_h2::write::data(&mut out, request.id, piece, false);
            }
            out.extend_from_slice(&end(request.id));
            peer.write(&out);
            peer.drain();
        }
    });
    (port, handle)
}

/// A streamed response gives its head and what came of its body, and then the error, though all came in one read; a
/// whole one is an error.
fn what_came_before_the_cut_is_read(end: fn(u32) -> Vec<u8>) {
    let (port, server) = serve_a_cut_stream(end);
    for piece in [&b""[..], &b"half"[..]] {
        let client = h2_client();
        let mut response = client.send_streaming(&Request::get(&url(port, "/cut")).unwrap()).unwrap();
        assert_eq!(response.status(), 200);
        let mut buffer = [0u8; 16];
        if !piece.is_empty() {
            assert_eq!(response.read_body(&mut buffer).unwrap(), piece.len());
            assert_eq!(&buffer[..piece.len()], piece);
        }
        for _ in 0..2 {
            let error = response.read_body(&mut buffer).unwrap_err();
            assert!(matches!(error, ClientError::Http2(_)), "{:?}", error);
        }
        assert!(!response.is_ended());
    }
    server.join().unwrap();

    let (port, server) = serve_a_cut_stream(end);
    for _ in 0..2 {
        let error = h2_client().get(&url(port, "/cut")).unwrap_err();
        assert!(matches!(error, ClientError::Http2(_)), "{:?}", error);
    }
    server.join().unwrap();
}

#[test]
fn what_came_before_a_reset_is_read_and_then_the_error() {
    what_came_before_the_cut_is_read(|id| {
        let mut out = Vec::new();
        kera_h2::write::rst_stream(&mut out, id, kera_h2::ErrorCode::INTERNAL_ERROR.0);
        out
    });
}

#[test]
fn a_request_answered_with_a_head_and_a_reset_doesnt_go_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let first = peer.requests(1).remove(0);
        peer.head(first.id, &[(":status", "200")], true);
        let second = peer.requests(1).remove(0);
        let mut out = peer.head_frame(second.id, &[(":status", "200")], false);
        kera_h2::write::data(&mut out, second.id, b"half", false);
        kera_h2::write::rst_stream(&mut out, second.id, kera_h2::ErrorCode::INTERNAL_ERROR.0);
        peer.write(&out);
        // What else the client sends, until it closes.
        let more = peer.requests(1).len();
        listener.set_nonblocking(true).unwrap();
        (more, listener.accept().is_ok())
    });
    let client = h2_client();
    assert_eq!(client.get(&url(port, "/first")).unwrap().status(), 200);
    // An idempotent request on a kept connection, which would go again if it hadn't been answered.
    let error = client.get(&url(port, "/second")).unwrap_err();
    assert!(matches!(error, ClientError::Http2(kera_h2::H2Error::Reset(kera_h2::ErrorCode::INTERNAL_ERROR))), "{:?}", error);
    drop(client);
    assert_eq!(server.join().unwrap(), (0, false));
}

#[test]
fn what_came_before_the_connection_failed_is_read_and_then_the_error() {
    what_came_before_the_cut_is_read(|id| {
        let mut out = Vec::new();
        kera_h2::write::goaway(&mut out, id, kera_h2::ErrorCode::INTERNAL_ERROR.0, b"");
        out
    });
}

/// Reads frames until `count` bytes of a request's DATA have come, without giving their window back. Gives the stream.
fn read_unanswered(peer: &mut H2Peer, count: usize) -> u32 {
    let mut read = 0;
    loop {
        let (header, payload) = peer.frame().unwrap();
        if header.kind == kera_h2::frame::DATA {
            read += payload.len();
            if read >= count {
                return header.stream;
            }
        }
    }
}

/// What a server does with a body that it refuses halfway.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Refusal {
    /// Ends the connection after a 413, with the client's windows spent.
    Closes,
    /// Opens the windows, so that the client would send on, and ends the connection after a 413, in one write.
    OpensAndCloses,
    /// Lets the client send the whole body, reads none of it, and closes after a 413 while the client is writing.
    ClosesUnread,
}

/// A PUT on a kept connection, whose body the server refuses with a 413 and the connection's end, gets the 413, and
/// doesn't go again on a new connection, though it is idempotent; `send` sends it, by a thread or a future.
pub(crate) fn an_early_refusal_is_returned(refusal: Refusal, send: fn(&Client, &Request) -> Result<Response, ClientError>) {
    for _ in 0..5 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut peer = H2Peer::accept(&listener);
            let first = peer.requests(1).remove(0);
            peer.head(first.id, &[(":status", "200")], true);
            let id = read_unanswered(&mut peer, 65535);
            let mut windows = Vec::new();
            kera_h2::write::window_update(&mut windows, 0, 64 << 20);
            kera_h2::write::window_update(&mut windows, id, 64 << 20);
            if refusal == Refusal::ClosesUnread {
                peer.write(&windows);
                windows.clear();
                thread::sleep(Duration::from_millis(20));
            }
            let mut out = if refusal == Refusal::Closes { Vec::new() } else { windows };
            out.extend_from_slice(&peer.head_frame(id, &[(":status", "413")], false));
            kera_h2::write::data(&mut out, id, b"too large", true);
            peer.write(&out);
            if refusal == Refusal::ClosesUnread {
                drop(peer);
            } else {
                peer.stream.shutdown(std::net::Shutdown::Write).unwrap();
                peer.drain();
            }
            listener.set_nonblocking(true).unwrap();
            listener.accept().is_ok()
        });
        let client = h2_client();
        client.get(&url(port, "/")).unwrap();
        let response = send(&client, &Request::put(&url(port, "/large")).unwrap().body(vec![b'z'; 32 << 20]));
        drop(client);
        assert!(!server.join().unwrap(), "the request went again");
        let response = response.unwrap();
        assert_eq!((response.status(), response.text().unwrap()), (413, "too large"));
    }
}

#[test]
fn an_early_refusal_before_the_connections_end_is_returned() {
    an_early_refusal_is_returned(Refusal::Closes, Client::send);
}

#[test]
fn an_early_refusal_that_opens_the_windows_is_returned() {
    an_early_refusal_is_returned(Refusal::OpensAndCloses, Client::send);
}

#[test]
fn an_early_refusal_that_fails_the_write_is_returned() {
    an_early_refusal_is_returned(Refusal::ClosesUnread, Client::send);
}

/// A server that takes one connection and answers each request with `200` as soon as its head has come, and then with
/// its body as it comes, pausing for `pause` at each DATA frame. It gives the client's window back only for what it has
/// echoed, so a client that takes nothing of the response while it sends is held once both windows are spent.
pub(crate) fn serve_echo(pause: Duration) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let mut connection_window: i64 = 1024 * 1024;
        let mut stream_window: i64 = 0;
        let mut id = 0;
        let mut ended = false;
        let mut waiting: Vec<u8> = Vec::new();
        while let Some((header, payload)) = peer.frame() {
            let ends = header.flags & kera_h2::frame::END_STREAM != 0;
            match header.kind {
                kera_h2::frame::HEADERS => {
                    peer.decoder.decode(&payload).unwrap();
                    (id, ended, stream_window) = (header.stream, ends, 256 * 1024);
                    waiting.clear();
                    peer.head(id, &[(":status", "200")], false);
                }
                kera_h2::frame::DATA if header.stream == id => {
                    thread::sleep(pause);
                    waiting.extend_from_slice(&payload);
                    ended = ends;
                }
                kera_h2::frame::WINDOW_UPDATE => {
                    let increment = kera_h2::frame::window_update(&payload).unwrap() as i64;
                    if header.stream == 0 {
                        connection_window += increment;
                    } else if header.stream == id {
                        stream_window += increment;
                    }
                }
                kera_h2::frame::RST_STREAM if header.stream == id => id = 0,
                _ => {}
            }
            if id == 0 {
                continue;
            }
            while !waiting.is_empty() && stream_window.min(connection_window) > 0 {
                let count = waiting.len().min(stream_window.min(connection_window) as usize).min(16384);
                let mut out = Vec::new();
                kera_h2::write::data(&mut out, id, &waiting[..count], false);
                kera_h2::write::window_update(&mut out, 0, count as u32);
                kera_h2::write::window_update(&mut out, id, count as u32);
                peer.write(&out);
                waiting.drain(..count);
                stream_window -= count as i64;
                connection_window -= count as i64;
            }
            if ended && waiting.is_empty() {
                peer.data(id, b"", true);
                id = 0;
            }
        }
    });
    (port, handle)
}

#[test]
fn a_body_goes_on_after_an_early_head() {
    let (port, server) = serve_echo(Duration::from_millis(0));
    let client = h2_client();
    // The second is past the 256 KiB that the response may hold, so its data has to be taken while the body goes.
    for length in [200_000, 2 << 20] {
        let body = pattern(length);
        let response = client.send(&Request::post(&url(port, "/echo")).unwrap().body(body.clone())).unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.body() == body.as_slice(), "{} of {} bytes came back", response.body().len(), length);
    }
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_streamed_response_sends_the_rest_of_the_body_as_it_is_read() {
    let (port, server) = serve_echo(Duration::from_millis(0));
    let client = h2_client();
    for length in [200_000, 2 << 20] {
        let body = pattern(length);
        let mut response = client.send_streaming(&Request::post(&url(port, "/echo")).unwrap().body(body.clone())).unwrap();
        assert_eq!(response.status(), 200);
        assert!(!response.is_ended());
        let echoed = read_all(&mut response, 10_000).unwrap();
        assert!(echoed == body, "{} of {} bytes came back", echoed.len(), length);
    }
    // One dropped before its body has gone resets its stream, and the connection goes on.
    let mut dropped = client.send_streaming(&Request::post(&url(port, "/echo")).unwrap().body(pattern(2 << 20))).unwrap();
    let mut start = vec![0u8; 20_000];
    dropped.read_exact(&mut start).unwrap();
    assert!(start == pattern(20_000));
    drop(dropped);
    let next = client.send(&Request::post(&url(port, "/next")).unwrap().text("next")).unwrap();
    assert_eq!(next.text().unwrap(), "next");
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_response_that_comes_while_the_body_goes_is_held_to_the_limit() {
    let (port, server) = serve_echo(Duration::from_millis(0));
    let config = ClientConfig { max_body_bytes: 64 * 1024, ..h2_client().config().clone() };
    let client = h2_client().with_config(config);
    let refused = client.send(&Request::post(&url(port, "/echo")).unwrap().body(pattern(2 << 20)));
    assert_eq!(refused.err(), Some(ClientError::TooLarge("body")));
    let next = client.send(&Request::post(&url(port, "/next")).unwrap().text("next")).unwrap();
    assert_eq!(next.text().unwrap(), "next");
    assert_eq!(client.http2_connections(), 1);
    drop(client);
    server.join().unwrap();
}

#[test]
fn a_body_that_takes_longer_than_body_timeout_to_send_isnt_cut_by_an_early_head() {
    // 13 DATA frames at a sixth of `body_timeout` each, so the body alone takes twice that, which counts from its end.
    let body = pattern(200_000);
    let response = at_a_limit_that_holds(short(), |limit| {
        let (port, server) = serve_echo(limit / 6);
        let client = h2_client().with_config(ClientConfig { body_timeout: limit, ..patient_limits() });
        let started = Instant::now();
        let response = client.send(&Request::post(&url(port, "/echo")).unwrap().body(body.clone()))?;
        assert!(started.elapsed() > limit * 2);
        drop(client);
        server.join().unwrap();
        Ok(response)
    });
    assert!(response.body() == body.as_slice());
}

/// A server that sends `200` and then a byte of its body every 50 ms until the client closes, and never opens the client's
/// windows.
pub(crate) fn serve_without_windows() -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut peer = H2Peer::accept(&listener);
        let id = read_unanswered(&mut peer, 65535);
        peer.head(id, &[(":status", "200")], false);
        let mut drop = Vec::new();
        kera_h2::write::data(&mut drop, id, b".", false);
        let started = Instant::now();
        while started.elapsed() < patience() && peer.stream.write_all(&drop).is_ok() {
            thread::sleep(Duration::from_millis(50));
        }
    });
    (port, handle)
}

#[test]
fn a_body_whose_windows_stay_shut_times_out_though_the_response_drips() {
    let (port, server) = serve_without_windows();
    let config = ClientConfig { write_timeout: Duration::from_millis(400), ..h2_client().config().clone() };
    let client = h2_client().with_config(config);
    let started = Instant::now();
    let failed = client.send(&Request::post(&url(port, "/")).unwrap().body(pattern(200_000)));
    assert_eq!(failed.err(), Some(ClientError::TimedOut(Phase::Write)));
    // The response's bytes, each 50 ms, don't put the end off.
    assert!(is_brief(started), "{:?}", started.elapsed());
    drop(client);
    server.join().unwrap();
}

// ---- HTTPS, against `kera_tls`'s server on the loopback

/// The CA, the certificate for localhost and its key of `kera-tls/src/tests_server.rs`, which says how OpenSSL made
/// them; they are valid from 20 December 2026 for ten years.
pub(crate) const CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBmzCCAUGgAwIBAgIUUZDoZEith25Q+mLuHlzT/yv2+qQwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQS2VyYXRpbmUgVGVzdCBDQTAeFw0yNjEyMjAwNTIwNDZaFw0z
NjEyMTcwNTIwNDZaMBsxGTAXBgNVBAMMEEtlcmF0aW5lIFRlc3QgQ0EwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAARv4n3Ovbj3PXmuvTkkKDlprgOsyAqp1xQhXdW+
uTgowzUZQTsKRgFhVoDXNZi4EKS4GEqV0IYDwpWP8X28Wdp3o2MwYTAdBgNVHQ4E
FgQUmPysjABA78DXGxprHckrcegcIQswHwYDVR0jBBgwFoAUmPysjABA78DXGxpr
HckrcegcIQswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZI
zj0EAwIDSAAwRQIgTQEAtUE6bJAqa7NFVNnwH2fHk7q2VOTuKVosgwjFReYCIQDL
7+3JAdYN9scQQ/pLKP3F9Md/h0lj2PjfX4/GBAEMGQ==
-----END CERTIFICATE-----
";

pub(crate) const LEAF_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBxDCCAWqgAwIBAgIUMXM9C0JnvuUxV9hXHciu7ecljUgwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQS2VyYXRpbmUgVGVzdCBDQTAeFw0yNjEyMjAwNTIwNDZaFw0z
NjEyMTcwNTIwNDZaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEG
CCqGSM49AwEHA0IABH8tnFPIp/D1hBh/AOlCy0ojl+j/Xq6suER7PwPsl7LtG3wE
dPa6PODz3/0GvOPW+x0mcv1USInCxVcIJj2ZKtOjgZIwgY8wDAYDVR0TAQH/BAIw
ADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMw
EYIJbG9jYWxob3N0hwR/AAABMB0GA1UdDgQWBBQsCHx/SZD9mkE8vI0RDzc6BFnX
qjAfBgNVHSMEGDAWgBSY/KyMAEDvwNcbGmsdyStx6BwhCzAKBggqhkjOPQQDAgNI
ADBFAiEApu+mKDrh/soRRYkoRE5EmKIYeXkCfdK8AS+36lin7ZQCIGd9xNZMjZZm
TyoDRLJOA9HvXsMxtxdmUkMfkrsLTgBw
-----END CERTIFICATE-----
";

pub(crate) const LEAF_KEY_PEM: &str = "\
-----BEGIN EC PRIVATE KEY-----
MHcCAQEEINYnv9F/H/YkZIsQ4FMwdctx3NnTB0Rt3djDy1BpvaFJoAoGCCqGSM49
AwEHoUQDQgAEfy2cU8in8PWEGH8A6ULLSiOX6P9erqy4RHs/A+yXsu0bfAR09ro8
4PPf/Qa849b7HSZy/VRIicLFVwgmPZkq0w==
-----END EC PRIVATE KEY-----
";

/// How a TLS server ends the connection after its response.
#[derive(Clone, Copy, PartialEq)]
enum TlsEnd {
    /// By close_notify under its keys.
    Closed,
    /// By a close_notify in the clear, which anyone on the path can write, before the rest of the body has come.
    Forged,
}

/// Fetches, with `fetch`, a body that only the connection's end frames, from a TLS server that ends as `end` says.
fn until_the_end_over_tls<T>(end: TlsEnd, fetch: fn(&Client, &Request) -> Result<T, ClientError>) -> Result<T, ClientError> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let config = kera_tls::ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(patience())).unwrap();
        let mut tls = kera_tls::accept(stream, &Arc::new(config)).unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        while find(&request, b"\r\n\r\n").is_none() {
            let count = tls.read(&mut buffer).unwrap();
            assert!(count > 0);
            request.extend_from_slice(&buffer[..count]);
        }
        tls.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nthe first half").unwrap();
        match end {
            TlsEnd::Closed => tls.close().unwrap(),
            TlsEnd::Forged => tls.get_mut().write_all(&[21, 0x03, 0x03, 0x00, 0x02, 1, 0]).unwrap(),
        }
        // Until the client closes, so that the end it sees is the one above.
        while matches!(tls.read(&mut buffer), Ok(count) if count > 0) {}
    });
    let anchors = kera_tls::TrustAnchors::from_pem(CA_PEM).unwrap();
    let client = Client::with_anchors(Arc::new(anchors)).with_config(patient_limits());
    let result = fetch(&client, &Request::get(&format!("https://localhost:{}/", port)).unwrap());
    drop(client);
    server.join().unwrap();
    result
}

fn whole_body(client: &Client, request: &Request) -> Result<Vec<u8>, ClientError> {
    client.send(request).map(Response::into_body)
}

fn streamed_body(client: &Client, request: &Request) -> Result<Vec<u8>, ClientError> {
    read_all(&mut client.send_streaming(request)?, 100)
}

#[test]
fn a_close_notify_in_the_clear_doesnt_end_a_body_that_only_the_end_frames() {
    for fetch in [whole_body, streamed_body] {
        assert_eq!(until_the_end_over_tls(TlsEnd::Closed, fetch), Ok(b"the first half".to_vec()));
        let cut = until_the_end_over_tls(TlsEnd::Forged, fetch);
        assert!(matches!(&cut, Err(ClientError::Io(reason)) if reason.contains("an unprotected alert")), "{:?}", cut);
    }
}
