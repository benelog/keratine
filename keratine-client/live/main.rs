//! Fetches each URL with `keratine_client`, trusting the system's CA bundle, and prints the status, the framing of
//! the body and its length: `live_check [URL...]`, by default `http://example.com/` and `https://www.google.com/`.
//! Each URL is fetched twice, and the second fetch says whether it used the first one's connection again; then each
//! `https` URL is fetched by four threads at once, which share one connection if the server chose HTTP/2 by ALPN; and
//! then by four threads at once on a client of their own, which has no connection yet, so one thread opens it and the
//! others wait for it. Each URL is then read as it comes, by `send_streaming`, to its end, and once more dropped after
//! its first 1,000 bytes, before one more fetch.
//! All of it is then done again by futures, on one thread: each URL is fetched and streamed over the connections that the
//! plain calls left, and four futures at once fetch each `https` URL, on that client and on one of their own.
//! It exits with 1 if any fetch fails or doesn't answer 2xx.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use kera_async::{block_on, Reactor};
use keratine_client::{Client, Request, Response, StreamingResponse};

fn fetch(client: &Client, url: &str) -> Result<(), String> {
    let request = Request::get(url).map_err(|e| format!("{}", e))?;
    let started = Instant::now();
    let response = client.send(&request).map_err(|e| format!("{}", e))?;
    show("", url, started, &response)
}

async fn fetch_async(reactor: &Reactor, client: &Client, url: &str) -> Result<(), String> {
    let started = Instant::now();
    let response = client.get_async(reactor, url).await.map_err(|e| format!("{}", e))?;
    show("by a future, ", url, started, &response)
}

/// Prints what came, and fails if it isn't a 2xx.
fn show(how: &str, url: &str, started: Instant, response: &Response) -> Result<(), String> {
    let version = if response.is_http2() {
        "2"
    } else if response.is_http10() {
        "1.0"
    } else {
        "1.1"
    };
    // HTTP/2 has no reason phrase.
    let status = format!("{} {}", response.status(), response.reason());
    println!(
        "{}: {}HTTP/{} {}, {:?} body of {} bytes, in {} ms over a {} connection",
        url,
        how,
        version,
        status.trim_end(),
        response.framing(),
        response.body().len(),
        started.elapsed().as_millis(),
        if response.reused_connection() { "kept" } else { "new" }
    );
    if let Some(kind) = response.header("content-type") {
        println!("  content-type: {}", kind);
    }
    let text = String::from_utf8_lossy(response.body()).to_string();
    let start: String = text.chars().take(80).filter(|c| !c.is_control()).collect();
    println!("  body starts: {}", start);
    if !response.is_success() {
        return Err(format!("the status is {}", response.status()));
    }
    Ok(())
}

/// Reads the body of `url` as it comes, in pieces of 8 KiB; with `stop_after`, drops it once that many bytes have come.
fn stream(client: &Client, url: &str, stop_after: Option<usize>) -> Result<(), String> {
    let request = Request::get(url).map_err(|e| format!("{}", e))?;
    let started = Instant::now();
    let mut response = client.send_streaming(&request).map_err(|e| format!("{}", e))?;
    let head_ms = started.elapsed().as_millis();
    let mut buffer = [0u8; 8192];
    let mut total = 0;
    let mut pieces = 0;
    loop {
        if stop_after.map_or(false, |limit| total >= limit) {
            break;
        }
        let count = response.read_body(&mut buffer).map_err(|e| format!("{}", e))?;
        if count == 0 {
            break;
        }
        total += count;
        pieces += 1;
    }
    show_streamed("", url, started, head_ms, &response, total, pieces)
}

/// `stream`, by futures.
async fn stream_async(reactor: &Reactor, client: &Client, url: &str, stop_after: Option<usize>) -> Result<(), String> {
    let request = Request::get(url).map_err(|e| format!("{}", e))?;
    let started = Instant::now();
    let mut response = client.send_streaming_async(reactor, &request).await.map_err(|e| format!("{}", e))?;
    let head_ms = started.elapsed().as_millis();
    let mut buffer = vec![0u8; 8192];
    let (mut total, mut pieces) = (0, 0);
    while stop_after.is_none_or(|limit| total < limit) {
        let count = response.read_body_async(reactor, &mut buffer).await.map_err(|e| format!("{}", e))?;
        if count == 0 {
            break;
        }
        total += count;
        pieces += 1;
    }
    show_streamed("by futures, ", url, started, head_ms, &response, total, pieces)
}

fn show_streamed(how: &str, url: &str, started: Instant, head_ms: u128, response: &StreamingResponse, total: usize, pieces: usize) -> Result<(), String> {
    println!(
        "{}: {}streamed HTTP/{} {}, {:?} body, {} {} bytes in {} reads, the head in {} ms and the rest in {} ms, over a {} connection, {} trailers",
        url,
        how,
        if response.is_http2() { "2" } else { "1.1" },
        response.status(),
        response.framing(),
        if response.is_ended() { "all of its" } else { "dropped after" },
        total,
        pieces,
        head_ms,
        started.elapsed().as_millis() - head_ms,
        if response.reused_connection() { "kept" } else { "new" },
        response.trailers().len()
    );
    if !response.is_success() {
        return Err(format!("the status is {}", response.status()));
    }
    Ok(())
}

/// Fetches `url` from four threads at once; true if any failed.
fn at_once(client: &std::sync::Arc<Client>, url: &str) -> bool {
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let client = client.clone();
            let url = url.to_string();
            std::thread::spawn(move || fetch(&client, &url))
        })
        .collect();
    let mut failed = false;
    for thread in threads {
        match thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                println!("{}: failed: {}", url, error);
                failed = true;
            }
            Err(_) => failed = true,
        }
    }
    failed
}

/// Fetches `url` by four futures at once, on this thread; true if any failed.
fn at_once_async(reactor: &Reactor, client: &Client, url: &str) -> bool {
    let mut running: Vec<Pin<Box<dyn Future<Output = Result<(), String>> + '_>>> = Vec::new();
    for _ in 0..4 {
        running.push(Box::pin(fetch_async(reactor, client, url)));
    }
    let mut failed = false;
    block_on(poll_fn(|context: &mut Context<'_>| {
        let mut at = 0;
        while at < running.len() {
            match running[at].as_mut().poll(context) {
                Poll::Pending => at += 1,
                Poll::Ready(result) => {
                    failed |= report(url, result);
                    drop(running.swap_remove(at));
                }
            }
        }
        if running.is_empty() { Poll::Ready(()) } else { Poll::Pending }
    }));
    failed
}

/// Prints a failure; true if there is one.
fn report(url: &str, result: Result<(), String>) -> bool {
    if let Err(error) = &result {
        println!("{}: failed: {}", url, error);
    }
    result.is_err()
}

fn main() {
    let mut urls: Vec<String> = std::env::args().skip(1).collect();
    if urls.is_empty() {
        urls.push("http://example.com/".to_string());
        urls.push("https://www.google.com/".to_string());
    }
    let client = match Client::with_system_anchors() {
        Ok(client) => client,
        Err(error) => {
            println!("live check failed: {}", error);
            std::process::exit(1);
        }
    };
    let mut failed = false;
    for url in &urls {
        for _ in 0..2 {
            if let Err(error) = fetch(&client, url) {
                println!("{}: failed: {}", url, error);
                failed = true;
            }
        }
    }
    for url in &urls {
        for stop_after in [None, Some(1000)] {
            if let Err(error) = stream(&client, url, stop_after) {
                println!("{}: failed: {}", url, error);
                failed = true;
            }
        }
        // Over HTTP/2 the dropped body reset its stream and this goes over the same connection; over HTTP/1.1 it
        // closed its connection, unless it had all come by then.
        if let Err(error) = fetch(&client, url) {
            println!("{}: failed: {}", url, error);
            failed = true;
        }
    }
    let client = std::sync::Arc::new(client);
    for url in urls.iter().filter(|url| url.starts_with("https://")) {
        let before = client.http2_connections();
        failed |= at_once(&client, url);
        println!("{}: four fetches at once, with {} HTTP/2 connections before and {} after", url, before, client.http2_connections());
    }
    for url in urls.iter().filter(|url| url.starts_with("https://")) {
        let fresh = match Client::with_system_anchors() {
            Ok(fresh) => std::sync::Arc::new(fresh),
            Err(error) => {
                println!("{}: failed: {}", url, error);
                failed = true;
                continue;
            }
        };
        failed |= at_once(&fresh, url);
        println!("{}: four fetches at once on a new client, which then held {} HTTP/2 connections", url, fresh.http2_connections());
    }
    let reactor = match Reactor::start() {
        Ok(reactor) => reactor,
        Err(error) => {
            println!("live check failed: {}", error);
            std::process::exit(1);
        }
    };
    for url in &urls {
        // Over what the plain calls left, if that is still open.
        for _ in 0..2 {
            failed |= report(url, block_on(fetch_async(&reactor, &client, url)));
        }
        for stop_after in [None, Some(1000)] {
            failed |= report(url, block_on(stream_async(&reactor, &client, url, stop_after)));
        }
        failed |= report(url, block_on(fetch_async(&reactor, &client, url)));
    }
    for url in urls.iter().filter(|url| url.starts_with("https://")) {
        let before = client.http2_connections();
        failed |= at_once_async(&reactor, &client, url);
        println!("{}: four futures at once, with {} HTTP/2 connections before and {} after", url, before, client.http2_connections());
        match Client::with_system_anchors() {
            Ok(fresh) => {
                failed |= at_once_async(&reactor, &fresh, url);
                println!("{}: four futures at once on a new client, which then held {} HTTP/2 connections", url, fresh.http2_connections());
            }
            Err(error) => failed |= report(url, Err(format!("{}", error))),
        }
    }
    let left = reactor.waits();
    if left.sockets + left.timers + left.names > 0 {
        println!("the futures left something waiting: {:?}", left);
        failed = true;
    }
    if failed {
        println!("live check failed");
        std::process::exit(1);
    }
    println!("live check passed");
}
