//! Fetches each URL with `keratine_client`, trusting the system's CA bundle, and prints the status, the framing of
//! the body and its length: `live_check [URL...]`, by default `http://example.com/` and `https://www.google.com/`.
//! Each URL is fetched twice, and the second fetch says whether it used the first one's connection again.
//! It exits with 1 if any fetch fails or doesn't answer 2xx.

use std::time::Instant;

use keratine_client::{Client, Request};

fn fetch(client: &Client, url: &str) -> Result<(), String> {
    let request = Request::get(url).map_err(|e| format!("{}", e))?;
    let started = Instant::now();
    let response = client.send(&request).map_err(|e| format!("{}", e))?;
    println!(
        "{}: HTTP/{} {} {}, {:?} body of {} bytes, in {} ms over a {} connection",
        url,
        if response.is_http10() { "1.0" } else { "1.1" },
        response.status(),
        response.reason(),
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
    if failed {
        println!("live check failed");
        std::process::exit(1);
    }
    println!("live check passed");
}
