//! Fetches each URL with `keratine_client`, trusting the system's CA bundle, and prints the status, the framing of
//! the body and its length: `live_check [URL...]`, by default `http://example.com/` and `https://www.google.com/`.
//! Each URL is fetched twice, and the second fetch says whether it used the first one's connection again; then each
//! `https` URL is fetched by four threads at once, which share one connection if the server chose HTTP/2 by ALPN; and
//! then by four threads at once on a client of their own, which has no connection yet, so one thread opens it and the
//! others wait for it. It exits with 1 if any fetch fails or doesn't answer 2xx.

use std::time::Instant;

use keratine_client::{Client, Request};

fn fetch(client: &Client, url: &str) -> Result<(), String> {
    let request = Request::get(url).map_err(|e| format!("{}", e))?;
    let started = Instant::now();
    let response = client.send(&request).map_err(|e| format!("{}", e))?;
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
        "{}: HTTP/{} {}, {:?} body of {} bytes, in {} ms over a {} connection",
        url,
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
    if failed {
        println!("live check failed");
        std::process::exit(1);
    }
    println!("live check passed");
}
