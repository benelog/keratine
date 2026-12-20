//! The client of `kera-h2` against Keratine's own server, which serves HTTP/2 with prior knowledge.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use keratine::{App, ServerConfig};

use crate::*;

fn server() -> keratine::Server {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &keratine::Request| {
        Ok(keratine::Response::text(format!("Hello, {}", req.path_param("name")?)))
    });
    app.post("/echo", |req: &keratine::Request| Ok(keratine::Response::bytes("application/octet-stream", req.body().to_vec())));
    app.get("/slow", |_: &keratine::Request| {
        thread::sleep(Duration::from_millis(200));
        Ok(keratine::Response::text("slow"))
    });
    app.config(ServerConfig { http2: true, workers: 8, ..ServerConfig::default() });
    app.start_at("127.0.0.1:0").unwrap()
}

#[test]
fn the_client_and_the_server_speak_http2_to_each_other() {
    let server = server();
    let base = format!("http://127.0.0.1:{}", server.port());
    let config = ClientConfig { head_timeout: Duration::from_secs(5), body_timeout: Duration::from_secs(5), ..ClientConfig::default() };
    let client = Arc::new(Client::new().with_config(config).with_prior_knowledge());

    let response = client.get(&format!("{}/hello/h2", base)).unwrap();
    assert!(response.is_http2());
    assert_eq!((response.status(), response.text().unwrap()), (200, "Hello, h2"));
    assert_eq!(response.header("Content-Type"), Some("text/plain; charset=utf-8"));

    // Four at once from four threads, a body larger than a stream's first window among them, share one connection.
    let large: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let client = client.clone();
            let base = base.clone();
            let large = large.clone();
            thread::spawn(move || {
                if i == 3 {
                    client.send(&Request::post(&format!("{}/echo", base)).unwrap().body(large))
                } else {
                    client.get(&format!("{}/slow", base))
                }
            })
        })
        .collect();
    for (i, thread) in threads.into_iter().enumerate() {
        let response = thread.join().unwrap().unwrap();
        assert!(response.is_http2());
        assert_eq!(response.status(), 200);
        if i == 3 {
            assert_eq!(response.body(), large.as_slice());
        } else {
            assert_eq!(response.text().unwrap(), "slow");
        }
    }
    assert_eq!(client.http2_connections(), 1);

    // A 404 and a HEAD come back as over HTTP/1.1.
    assert_eq!(client.get(&format!("{}/nothing", base)).unwrap().status(), 404);
    let head = client.send(&Request::head(&format!("{}/hello/x", base)).unwrap()).unwrap();
    assert_eq!((head.status(), head.body().len(), head.header("content-length")), (200, 0, Some("8")));
    client.close_idle();
    server.stop();
}
