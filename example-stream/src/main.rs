//! Bodies made as they are sent, to watch with `curl -N` or in a browser, and one taken as it comes.
//!
//! `bazel run //example-stream:stream -- [PORT] [WORKERS]` serves on the loopback, on 8080 by default, over HTTP/1.1 and over
//! HTTP/2 with prior knowledge; an address with its port, as `0.0.0.0:8080`, serves there instead. WORKERS is the server's
//! default if it isn't given. With `--cert CHAIN_PEM --key KEY_PEM` after them it serves HTTPS too, on 8443 or on
//! `--https-port`, with HTTP/2 by ALPN:
//!
//! - `/export?rows=5&delay=500` is a CSV file, one row at a time, each made once the client has taken the last, after a
//!   delay that stands for a query. The server pulls it, so it needs no thread of its own.
//! - `/events` is a stream of server-sent events, one for each second, sent by one thread to every client. A client that
//!   listens holds no worker. Its ids are the seconds since 1970, so a client that comes back, even to a server that was
//!   started again meanwhile, gets the seconds that it missed.
//! - `/quiet` says one line and then nothing for as long as its client stays, as a long poll does that nothing answers yet,
//!   for `tools/vanish/run.sh`.
//! - `/sha256` hashes what is sent to it with PUT, as `curl -T FILE` does, up to 8 GiB, of which the server holds 64 KiB at
//!   a time, or up to 4 MiB over HTTP/2 from far away, for `tools/far/run.sh`.
//! - `/whole-sha256` hashes a body that the server takes whole before the handler runs, as it does JSON, up to its
//!   `max_body_bytes` of 10 MiB, for the same script.
//! - `/form-sha256` hashes each file of a form (`multipart/form-data`), as a page or `curl -F file=@FILE` sends it, up to
//!   8 GiB in all, of which it holds no more either.
//! - `/` is a page that shows them, with the browser's `EventSource`, and sends such a form.
//!
//! **A login, off unless it is asked for.** With `--token-file FILE` every request needs `Authorization: Bearer TOKEN`,
//! where TOKEN is what FILE holds, without the whitespace around it. The check is a filter of `before_body`, so a client that
//! waits with `Expect: 100-continue`, as curl does by itself over HTTP/1.1 for a large file, hears of its 401 before it has
//! sent any of the body:
//!
//! ```sh
//! # Outside the repository, and for their owner alone. No program's arguments hold the token, which others could read.
//! (umask 077; openssl rand -hex 32 > ~/stream-token)
//! (umask 077; printf 'Authorization: Bearer %s\n' "$(cat ~/stream-token)" > ~/stream-header)   # `printf` is the shell's own
//! head -c 8M /dev/urandom > /tmp/big
//! bazel run //example-stream:stream -- 8080 --token-file ~/stream-token
//! curl -v -T /tmp/big http://127.0.0.1:8080/whole-sha256                              # 401, no 100, nothing sent
//! curl -v -T /tmp/big -H @"$HOME/stream-header" http://127.0.0.1:8080/whole-sha256    # 100 Continue, then 200
//! ```
//!
//! Over HTTP/2, `curl` doesn't ask by itself: give it `-H 'Expect: 100-continue'`, or it sends the body and then reads its
//! 401. A body longer than the server's `max_body_bytes` of 10 MiB is a 413 to `/whole-sha256` before any filter, with the
//! token or without it.
//!
//! It is the check of one token that every client shares, and no more: core has no sessions, so there is no login page, no
//! user, no expiry and no logout. A browser can't send the field on its own, so `/` and `/events` are refused to it while a
//! token is asked for.
//!
//! A token goes over a network by HTTPS alone, which the program doesn't see to: plain HTTP is served beside HTTPS and takes
//! the token too. So leave its port on the loopback and open the other one:
//! `8080 --token-file FILE --cert CHAIN_PEM --key KEY_PEM --https-port 0.0.0.0:8443`.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kera_aead::equal_in_constant_time;
use kera_sha::{to_hex, Sha256};
use keratine::{
    event_stream, with, App, BeforeResult, BodySource, BodyWaker, Event, EventSender, FormPiece, HandlerResult, HttpError, Method, Piece, Request,
    Response, Listen, Server, ServerConfig, Shutdown, Upload,
};
use keratine_tls::Tls;

/// The most seconds that a client which comes back is told of.
const MOST_MISSED: u64 = 60;

/// The longest body that `/sha256` and `/form-sha256` take.
const MOST_HASHED: u64 = 8 << 30;

const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>Events</title>
<h1>Hash files</h1>
<form method="post" action="/form-sha256" enctype="multipart/form-data">
<input type="file" name="file" multiple> <button>Send</button>
</form>
<h1>Seconds</h1>
<p id="state">connecting</p>
<ol id="events"></ol>
<script>
const events = new EventSource("/events");
const say = text => { document.getElementById("state").textContent = text; };
const add = text => {
  const item = document.createElement("li");
  item.textContent = text;
  document.getElementById("events").append(item);
};
events.onopen = () => say("listening");
// The browser tries again by itself.
events.onerror = () => say("away");
events.addEventListener("welcome", event => add("welcome: " + event.data));
events.onmessage = event => add(event.lastEventId + ": " + event.data);
</script>
"#;

/// Lets a request through if it has the token, and needs nothing of its body to tell.
fn logged_in(token: &str, req: &Request) -> BeforeResult {
    // The scheme's name is in either case (RFC 9110, 11.1).
    let given = req.header("Authorization").and_then(|field| field.split_once(' ')).filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"));
    let (refusal, challenge) = match given {
        // `==` would stop at the first byte that differs, and its time would tell a client how far it got. The time of
        // this one depends on the lengths alone, so it tells the token's length, which is no secret here.
        Some((_, given)) if equal_in_constant_time(given.trim_start_matches(' ').as_bytes(), token.as_bytes()) => return Ok(None),
        // RFC 6750, section 3.1, names the error of a token that was given.
        Some(_) => ("that is not the token", r#"Bearer realm="stream", error="invalid_token""#),
        None => ("log in first", r#"Bearer realm="stream""#),
    };
    // A 401 has to say how to log in (RFC 9110, 11.6.1).
    Err(HttpError::unauthorized(refusal).with_header("WWW-Authenticate", challenge))
}

/// The token that a file holds. A file that can't be read, or holds nothing that a header field can carry as one word,
/// stops the start, so that a login which was asked for is never left off.
fn read_token(file: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(file).map_err(|error| format!("the token file {}: {}", file, error))?;
    let token = text.trim();
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!("the token file {} has to hold one word of visible ASCII", file));
    }
    Ok(String::from(token))
}

fn export(req: &Request) -> HandlerResult {
    let rows = req.param("rows").and_then(|rows| rows.parse::<u64>().ok()).unwrap_or(5);
    let delay = req.param("delay").and_then(|delay| delay.parse::<u64>().ok()).unwrap_or(500).min(5000);
    // Zero is the line of the columns' names.
    let mut next = 0;
    let response = Response::stream("text/csv; charset=utf-8", move || {
        if next > rows {
            return Ok(None);
        }
        let line = if next == 0 { String::from("id,square\r\n") } else { format!("{},{}\r\n", next, u128::from(next) * u128::from(next)) };
        if next > 0 {
            thread::sleep(Duration::from_millis(delay));
        }
        next += 1;
        Ok(Some(line.into_bytes()))
    });
    Ok(response.attachment("squares.csv"))
}

/// A line, and then nothing: no event wakes it, and with no `longest_quiet` nobody asks it again.
struct Quiet {
    has_spoken: bool,
}

impl BodySource for Quiet {
    fn next(&mut self, _: &BodyWaker) -> Result<Piece, HttpError> {
        if self.has_spoken {
            return Ok(Piece::NotYet);
        }
        self.has_spoken = true;
        Ok(Piece::Bytes(b"nothing yet\n".to_vec()))
    }

    fn is_endless(&self) -> bool {
        true
    }
}

fn quiet(_: &Request) -> HandlerResult {
    Ok(Response::from_source("text/plain; charset=utf-8", Quiet { has_spoken: false }))
}

/// The hash of the body, as `sha256sum` prints it.
fn sha256(_: &Request) -> Result<Upload, HttpError> {
    let piece = |hash: &mut Sha256, piece: &[u8]| {
        hash.update(piece);
        Ok(())
    };
    Ok(Upload::fold(Sha256::new(), piece, |hash| Ok(Response::text(format!("{}\n", to_hex(&hash.finish()))))))
}

/// As `sha256`, of a body that has come whole.
fn whole_sha256(req: &Request) -> HandlerResult {
    let mut hash = Sha256::new();
    hash.update(req.body());
    Ok(Response::text(format!("{}\n", to_hex(&hash.finish()))))
}

/// The file of a form that is coming, and the lines of those that have come.
struct Hashing {
    hash: Sha256,
    filename: String,
    lines: String,
}

/// The hash of each file, with the name that the client gave it, which is told and never used as a path.
fn form_sha256(req: &Request) -> Result<Upload, HttpError> {
    let found = |hashing: &mut Hashing, found: FormPiece| {
        match found {
            FormPiece::File(file) => hashing.filename = file.filename().into_owned(),
            FormPiece::Content(bytes) => hashing.hash.update(bytes),
            FormPiece::End => {
                let hash = std::mem::replace(&mut hashing.hash, Sha256::new()).finish();
                hashing.lines.push_str(&format!("{}  {}\n", to_hex(&hash), hashing.filename));
            }
            FormPiece::Text(_) => {}
        }
        Ok(())
    };
    let hashing = Hashing { hash: Sha256::new(), filename: String::new(), lines: String::new() };
    Upload::form(req, hashing, found, |hashing| Ok(Response::text(hashing.lines)))
}

/// The clients of `/events`, and the last second that they were told.
#[derive(Clone)]
struct Listeners {
    told: Arc<Mutex<Told>>,
}

struct Told {
    last: u64,
    senders: Vec<EventSender>,
}

/// A second, as two lines.
fn second(at: u64) -> Result<Event, HttpError> {
    Event::new(format!("second {}\nof its minute", at % 60)).with_id(at)
}

impl Listeners {
    fn new(now: u64) -> Listeners {
        Listeners { told: Arc::new(Mutex::new(Told { last: now, senders: Vec::new() })) }
    }

    /// Under one lock, so that no second is told between what the client missed and its place in the list.
    fn add(&self, req: &Request) -> HandlerResult {
        let (sender, response) = event_stream();
        let mut told = self.told.lock().unwrap();
        // What isn't one of the ids is a client that comes for the first time.
        let seen = req.last_event_id().and_then(|id| id.parse::<u64>().ok());
        let welcome = seen.map_or(String::from("hello"), |seen| format!("back after {}", seen));
        let mut events = vec![Event::new(welcome).with_name("welcome")?];
        let first = seen.unwrap_or(told.last).saturating_add(1).max(told.last.saturating_sub(MOST_MISSED));
        for missed in first..=told.last {
            events.push(second(missed)?);
        }
        for event in &events {
            // The client that is too far behind already gets a part, and comes back for the rest.
            if sender.send(event).is_err() {
                break;
            }
        }
        told.senders.push(sender);
        Ok(response)
    }

    /// Tells everyone each second up to `now`, and forgets those that have gone or fallen behind.
    fn tell(&self, now: u64) -> Result<(), HttpError> {
        let mut told = self.told.lock().unwrap();
        for at in told.last.saturating_add(1)..=now {
            let event = second(at)?;
            told.senders.retain(|sender| sender.send(&event).is_ok());
            told.last = at;
        }
        Ok(())
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// With as many workers as `ServerConfig` has by default if `workers` says nothing, and with no login if `token` does.
fn app(listeners: &Listeners, workers: Option<usize>, token: Option<String>) -> App {
    let mut app = App::new();
    if let Some(token) = token {
        // For every path, one with no route too. `before` would refuse as well, but only once the body had come.
        app.before_body(move |req: &Request| logged_in(&token, req));
    }
    app.get("/export", export);
    app.upload(Method::Put, "/sha256", MOST_HASHED, sha256);
    app.put("/whole-sha256", whole_sha256);
    app.upload(Method::Post, "/form-sha256", MOST_HASHED, form_sha256);
    app.get("/events", with(listeners, |listeners: &Listeners, req: &Request| listeners.add(req)));
    app.get("/quiet", quiet);
    app.get("/", |_: &Request| Ok(Response::html(PAGE)));
    app.after(keratine_gzip::filter);
    app.log_requests();
    let config = ServerConfig { http2: true, ..ServerConfig::default() };
    let workers = workers.unwrap_or(config.workers);
    app.config(ServerConfig { workers, ..config });
    app
}

/// What the command line says.
struct Settings {
    listens: Vec<Listen>,
    workers: Option<usize>,
    /// What every request has to have, if a login was asked for.
    token: Option<String>,
}

fn settings(args: Vec<String>) -> Result<Settings, String> {
    let (mut port, mut workers, mut token) = (None, None, None);
    let (mut cert, mut key, mut https_port) = (None, None, String::from("8443"));
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cert" => cert = Some(args.next().ok_or("--cert needs a file")?),
            "--key" => key = Some(args.next().ok_or("--key needs a file")?),
            "--https-port" => https_port = args.next().ok_or("--https-port needs a port")?,
            "--token-file" => token = Some(read_token(&args.next().ok_or("--token-file needs a file")?)?),
            option if option.starts_with("--") => return Err(format!("unknown option: {}", option)),
            _ if port.is_none() => port = Some(arg),
            _ if workers.is_none() => workers = Some(arg.parse::<usize>().map_err(|error| format!("the workers `{}`: {}", arg, error))?),
            _ => return Err(format!("one argument too many: {}", arg)),
        }
    }
    let at = |port: &str| if port.contains(':') { String::from(port) } else { format!("127.0.0.1:{}", port) };
    let mut listens = vec![Listen::plain(&at(&port.unwrap_or_else(|| String::from("8080"))))];
    match (cert, key) {
        (Some(cert), Some(key)) => {
            let tls = Tls::from_pem_files(&cert, &key).map_err(|error| error.to_string())?;
            listens.push(Listen::tls(&at(&https_port), tls));
        }
        (None, None) => {}
        _ => return Err(String::from("--cert and --key go together")),
    }
    Ok(Settings { listens, workers, token })
}

/// Serves as the command line says, and says on standard error whether a login is asked for.
fn start(args: Vec<String>, listeners: &Listeners) -> std::io::Result<Server> {
    let Settings { listens, workers, token } = settings(args).map_err(std::io::Error::other)?;
    let login = if token.is_some() { "every request needs the token of --token-file" } else { "no --token-file, so no login is asked for" };
    let _ = writeln!(std::io::stderr(), "stream: {}", login);
    app(listeners, workers, token).serve(listens)
}

fn run() -> std::io::Result<()> {
    let shutdown = Shutdown::subscribe()?;
    let listeners = Listeners::new(unix_seconds());
    let server = start(std::env::args().skip(1).collect(), &listeners)?;
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(200));
        if let Err(error) = listeners.tell(unix_seconds()) {
            let _ = writeln!(std::io::stderr(), "stream: {}", error);
        }
    });
    server.stop_on(shutdown);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "stream: {}", error);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keratine::Form;
    use keratine_test::{TestClient, TestResponse};
    use std::io::Read;
    use std::net::TcpStream;

    #[test]
    fn listens_where_the_command_line_says() {
        let args = |line: &str| line.split_whitespace().map(String::from).collect::<Vec<String>>();
        for (line, workers) in [("", None), ("0.0.0.0:80", None), ("80 4", Some(4))] {
            let given = settings(args(line)).unwrap();
            assert_eq!((given.listens.len(), given.workers, given.token), (1, workers, None));
        }
        for line in ["80 four", "80 4 5", "--cert chain.pem", "--key", "--verbose", "--cert missing.pem --key missing.key", "--token-file", "--token-file missing"] {
            assert!(settings(args(line)).is_err(), "{}", line);
        }
    }

    #[test]
    fn reads_the_token_of_its_file() {
        let file = format!("{}/token", std::env::var("TEST_TMPDIR").unwrap());
        for (text, token) in [("s3cret\n", Some("s3cret")), ("", None), (" \n", None), ("two words", None), ("é", None)] {
            std::fs::write(&file, text).unwrap();
            let given = settings(vec![String::from("--token-file"), file.clone()]).map(|given| given.token);
            assert_eq!(given.ok(), token.map(|token| Some(String::from(token))), "{:?}", text);
        }
    }

    #[test]
    fn refuses_a_request_without_the_login_and_answers_one_with_it() {
        let app = app(&Listeners::new(0), None, Some(String::from("s3cret")));
        let put = || Request::new(Method::Put, "/whole-sha256").with_body("abc");
        let missing = app.handle(put());
        assert_eq!((missing.status().code(), missing.header("WWW-Authenticate")), (401, Some(r#"Bearer realm="stream""#)));
        for field in ["Bearer s3creT", "Bearer s3cre", "Bearer s3cret1"] {
            let wrong = app.handle(put().with_header("Authorization", field));
            let challenge = Some(r#"Bearer realm="stream", error="invalid_token""#);
            assert_eq!((wrong.status().code(), wrong.header("WWW-Authenticate")), (401, challenge), "{}", field);
        }
        // Another scheme, or the scheme alone, is no token at all.
        for field in ["Basic s3cret", "Bearer"] {
            let none = app.handle(put().with_header("Authorization", field));
            assert_eq!((none.status().code(), none.header("WWW-Authenticate")), (401, Some(r#"Bearer realm="stream""#)), "{}", field);
        }
        for field in ["Bearer s3cret", "bearer  s3cret"] {
            let hash = app.handle(put().with_header("Authorization", field)).body_text();
            assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n", "{}", field);
        }
        // The upload routes, the page and a path with no route are behind it too.
        for request in [Request::new(Method::Put, "/sha256"), Request::new(Method::Get, "/"), Request::new(Method::Get, "/nothing")] {
            assert_eq!(app.handle(request).status().code(), 401);
        }
    }

    /// Over the network, since `handle` can't tell a filter of `before_body` from one of `before`, and started from a command
    /// line, so that the option is seen to reach the filter.
    #[test]
    fn refuses_a_client_that_waits_before_it_sends_its_body() {
        let file = format!("{}/token-served", std::env::var("TEST_TMPDIR").unwrap());
        std::fs::write(&file, "s3cret\n").unwrap();
        let args = vec![String::from("127.0.0.1:0"), String::from("--token-file"), file];
        let server = start(args, &Listeners::new(0)).unwrap();
        for (login, status) in [("", "HTTP/1.1 401 "), ("Authorization: Bearer s3cret\r\n", "HTTP/1.1 100 ")] {
            let mut client = TcpStream::connect(server.address()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            let head = format!("PUT /whole-sha256 HTTP/1.1\r\nHost: test\r\n{}Content-Length: 3\r\nExpect: 100-continue\r\n\r\n", login);
            client.write_all(head.as_bytes()).unwrap();
            let mut answer = [0; 13];
            client.read_exact(&mut answer).unwrap();
            assert_eq!(String::from_utf8_lossy(&answer), status);
        }
        server.stop();
    }

    #[test]
    fn exports_every_row() {
        let app = app(&Listeners::new(0), None, None);
        let mut client = TestClient::new(&app);
        let export = client.get("/export?rows=3&delay=0");
        export.assert_status(200).assert_header("Content-Type", "text/csv; charset=utf-8");
        assert_eq!(export.text(), "id,square\r\n1,1\r\n2,4\r\n3,9\r\n");
    }

    #[test]
    fn says_a_line_and_is_quiet() {
        let app = app(&Listeners::new(0), None, None);
        assert_eq!(next(&TestClient::new(&app).get("/quiet")), "nothing yet\n");
    }

    #[test]
    fn hashes_what_is_sent() {
        let app = app(&Listeners::new(0), None, None);
        // FIPS 180-4's examples: https://csrc.nist.gov/projects/cryptographic-standards-and-guidelines/example-values
        for target in ["/sha256", "/whole-sha256"] {
            let hash = app.handle(Request::new(Method::Put, target).with_body("abc")).body_text();
            assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n");
        }
    }

    #[test]
    fn hashes_the_files_of_a_form() {
        let app = app(&Listeners::new(0), None, None);
        let form = Form::new().with_text("title", "abc").with_file("file", "abc.txt", "text/plain", "abc").with_file("file", "", "", Vec::new());
        let text = String::from(TestClient::new(&app).post_multipart("/form-sha256", &form).text());
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let nothing = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(text, format!("{}  abc.txt\n{}  \n", abc, nothing));
    }

    fn next(response: &TestResponse) -> String {
        String::from_utf8(response.next_piece().unwrap()).unwrap()
    }

    #[test]
    fn tells_those_that_listen() {
        let listeners = Listeners::new(100);
        let app = app(&listeners, None, None);
        let mut client = TestClient::new(&app).with_header("Accept-Encoding", "gzip");
        let events = client.get("/events");
        events.assert_status(200).assert_header("Content-Type", "text/event-stream").assert_header("Cache-Control", "no-cache");
        // The gzip filter leaves it, since a compressor would hold an event back.
        assert_eq!(events.header("Content-Encoding"), None);
        assert_eq!(next(&events), "event: welcome\ndata: hello\n\n");
        listeners.tell(101).unwrap();
        assert_eq!(next(&events), "id: 101\ndata: second 41\ndata: of its minute\n\n");
        drop(events);
        listeners.tell(102).unwrap();
        assert!(listeners.told.lock().unwrap().senders.is_empty());
    }

    #[test]
    fn tells_a_client_that_comes_back_what_it_missed() {
        let listeners = Listeners::new(100);
        let app = app(&listeners, None, None);
        let mut back = TestClient::new(&app).with_header("Last-Event-ID", "98");
        let events = back.get("/events");
        assert_eq!(
            next(&events),
            "event: welcome\ndata: back after 98\n\nid: 99\ndata: second 39\ndata: of its minute\n\nid: 100\ndata: second 40\ndata: of its minute\n\n"
        );
        // An id is the client's text: one from the future, one that is none, and one from long ago.
        for (id, seconds) in [("18446744073709551615", 0), ("-1; DROP", 0), ("0", 61)] {
            let events = TestClient::new(&app).with_header("Last-Event-ID", id).get("/events");
            assert_eq!(next(&events).matches("\nid: ").count(), seconds, "{}", id);
        }
    }
}
