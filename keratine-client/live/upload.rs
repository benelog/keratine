//! Uploads a file of any size in a form, as `curl -F file=@FILE URL` does, and prints the answer and how much memory that
//! took: `upload URL FILE [--ca CA_PEM] [--chunked] [--async] [--expect]`, such as to `example-stream`'s `/form-sha256`, whose answer is
//! the file's hash.
//!
//! The form goes with its length, or with `--chunked` as if that weren't known. `--async` has a future send it, on one
//! thread. `--expect` has the body wait for the server's 100, so that a server which refuses the form by its head leaves the
//! file unread; what was read of it is printed too. An `https` URL is trusted by the CA in `--ca`, or by the system's.
//! It exits with 1 if the upload fails or isn't answered 2xx.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use kera_async::{block_on, Reactor};
use kera_multipart::{FormOutline, FormStep};
use keratine_client::{Client, Request, RequestBody};

struct Settings {
    url: String,
    path: String,
    ca: Option<String>,
    is_chunked: bool,
    by_future: bool,
    expects: bool,
}

fn settings() -> Result<Settings, String> {
    let mut args = std::env::args().skip(1);
    let (Some(url), Some(path)) = (args.next(), args.next()) else {
        return Err(String::from("upload URL FILE [--ca CA_PEM] [--chunked] [--async] [--expect]"));
    };
    let mut settings = Settings { url, path, ca: None, is_chunked: false, by_future: false, expects: false };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ca" => settings.ca = Some(args.next().ok_or("--ca needs a file")?),
            "--chunked" => settings.is_chunked = true,
            "--async" => settings.by_future = true,
            "--expect" => settings.expects = true,
            other => return Err(format!("unknown option: {}", other)),
        }
    }
    Ok(settings)
}

/// The form with the file at `path`, as its `Content-Type` and its body, which counts in `taken` what it reads of the file.
fn form(path: &str, is_chunked: bool, taken: Arc<AtomicU64>) -> Result<(String, RequestBody), Box<dyn std::error::Error>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let name = path.rsplit('/').next().unwrap_or(path);
    let form = FormOutline::new()?.with_text("title", "a large file").with_file("file", name, "application/octet-stream", Some(size));
    let content_type = form.content_type();
    let length = if is_chunked { None } else { form.length() };
    let mut writer = form.into_writer();
    let body = RequestBody::stream(length, move || {
        Ok(match writer.next()? {
            None => None,
            Some(FormStep::Bytes(bytes)) => Some(bytes.to_vec()),
            Some(FormStep::File(_)) => {
                let mut piece = vec![0u8; 64 * 1024];
                let count = file.read(&mut piece)?;
                taken.fetch_add(count as u64, Ordering::Relaxed);
                if count == 0 {
                    writer.end_file()?;
                } else {
                    writer.content(count)?;
                }
                // No bytes at all once the file has ended, after which the form goes on.
                piece.truncate(count);
                Some(piece)
            }
        })
    });
    Ok((content_type, body))
}

/// The most memory that this process has had, as Linux counts it.
fn peak_memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    String::from(line.unwrap_or("unknown").trim())
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let settings = settings()?;
    let client = match &settings.ca {
        Some(path) => Client::with_anchors(Arc::new(kera_tls::TrustAnchors::from_pem_file(path)?)),
        None if settings.url.starts_with("https:") => Client::with_system_anchors()?,
        None => Client::new(),
    };
    let taken = Arc::new(AtomicU64::new(0));
    let (content_type, body) = form(&settings.path, settings.is_chunked, taken.clone())?;
    let mut request = Request::post(&settings.url)?.header("Content-Type", &content_type);
    if settings.expects {
        request = request.header("Expect", "100-continue");
    }
    let started = Instant::now();
    let response = if settings.by_future {
        let reactor = Reactor::start()?;
        block_on(client.upload_async(&reactor, &request, body))?
    } else {
        client.upload(&request, body)?
    };
    print!("{}", response.text()?);
    println!(
        "HTTP/{} {}, in {} ms, with {} bytes read of the file and a peak of {} of resident memory",
        if response.is_http2() { "2" } else { "1.1" },
        response.status(),
        started.elapsed().as_millis(),
        taken.load(Ordering::Relaxed),
        peak_memory()
    );
    Ok(response.is_success())
}

fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            println!("upload failed: {}", error);
            std::process::exit(1);
        }
    }
}
