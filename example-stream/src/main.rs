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

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kera_sha::{to_hex, Sha256};
use keratine::{
    event_stream, with, App, BodySource, BodyWaker, Event, EventSender, FormPiece, HandlerResult, HttpError, Method, Piece, Request, Response,
    Listen, ServerConfig, Shutdown, Upload,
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

/// With as many workers as `ServerConfig` has by default if `workers` says nothing.
fn app(listeners: &Listeners, workers: Option<usize>) -> App {
    let mut app = App::new();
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

/// Where to listen, and with how many workers, as the command line says.
fn settings(args: Vec<String>) -> Result<(Vec<Listen>, Option<usize>), String> {
    let (mut port, mut workers) = (None, None);
    let (mut cert, mut key, mut https_port) = (None, None, String::from("8443"));
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cert" => cert = Some(args.next().ok_or("--cert needs a file")?),
            "--key" => key = Some(args.next().ok_or("--key needs a file")?),
            "--https-port" => https_port = args.next().ok_or("--https-port needs a port")?,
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
    Ok((listens, workers))
}

fn run() -> std::io::Result<()> {
    let shutdown = Shutdown::subscribe()?;
    let (listens, workers) = settings(std::env::args().skip(1).collect()).map_err(std::io::Error::other)?;
    let listeners = Listeners::new(unix_seconds());
    let server = app(&listeners, workers).serve(listens)?;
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

    #[test]
    fn listens_where_the_command_line_says() {
        let args = |line: &str| line.split_whitespace().map(String::from).collect::<Vec<String>>();
        for (line, workers) in [("", None), ("0.0.0.0:80", None), ("80 4", Some(4))] {
            let (listens, given) = settings(args(line)).unwrap();
            assert_eq!((listens.len(), given), (1, workers));
        }
        for line in ["80 four", "80 4 5", "--cert chain.pem", "--key", "--verbose", "--cert missing.pem --key missing.key"] {
            assert!(settings(args(line)).is_err(), "{}", line);
        }
    }

    #[test]
    fn exports_every_row() {
        let app = app(&Listeners::new(0), None);
        let mut client = TestClient::new(&app);
        let export = client.get("/export?rows=3&delay=0");
        export.assert_status(200).assert_header("Content-Type", "text/csv; charset=utf-8");
        assert_eq!(export.text(), "id,square\r\n1,1\r\n2,4\r\n3,9\r\n");
    }

    #[test]
    fn says_a_line_and_is_quiet() {
        let app = app(&Listeners::new(0), None);
        assert_eq!(next(&TestClient::new(&app).get("/quiet")), "nothing yet\n");
    }

    #[test]
    fn hashes_what_is_sent() {
        let app = app(&Listeners::new(0), None);
        // FIPS 180-4's examples: https://csrc.nist.gov/projects/cryptographic-standards-and-guidelines/example-values
        for target in ["/sha256", "/whole-sha256"] {
            let hash = app.handle(Request::new(Method::Put, target).with_body("abc")).body_text();
            assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n");
        }
    }

    #[test]
    fn hashes_the_files_of_a_form() {
        let app = app(&Listeners::new(0), None);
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
        let app = app(&listeners, None);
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
        let app = app(&listeners, None);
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
