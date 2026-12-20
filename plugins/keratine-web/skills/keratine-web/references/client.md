# Calling another service: `keratine_client`

`keratine_client` (`@keratine//keratine-client:keratine_client`) is an HTTP/1.1 client over TCP, and over TLS 1.3 for `https`, which speaks HTTP/2 to a server that chooses it by ALPN.
It reads a response whole, with the same proved framing that the server reads requests with, or with `kera_h2`'s proved frame parser over HTTP/2.
It is a crate of its own, so a server that calls nobody does not take TLS with it.

Its `Request` and `Response` are other types than `keratine`'s, with other methods.
A file that uses both imports the client's by path, `keratine_client::Request`, or under another name.

## A request

```rust
use keratine_client::{Client, ClientError, Request};

fn place(order: &Order, token: &str) -> Result<u16, ClientError> {
    let client = Client::with_system_anchors()?;     // trusts the system's CA bundle, for https
    let rates = client.get("https://api.example.com/rates")?;
    let text: &str = rates.text()?;                  // an error if the body is not UTF-8

    let created = client.send(
        &Request::post("https://api.example.com/orders")?
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {}", token))
            .text(&order.to_json().to_string()),
    )?;
    Ok(created.status())                             // 201, or a 4xx or 5xx: any status is Ok
}
```

| Build | |
|---|---|
| `Client::new()` | For `http` alone. An `https` request fails with `ClientError::NoTrustAnchors` |
| `Client::with_system_anchors()?` | Trusts `/etc/ssl/certs/ca-certificates.crt`, where Debian and Ubuntu keep the bundle |
| `Client::with_anchors(Arc<TrustAnchors>)` | Trusts a private CA: `Arc::new(kera_tls::TrustAnchors::from_pem_file(path)?)`, with `@keratine//kera-tls:kera_tls` in `deps` |
| `.with_config(ClientConfig { .. })` | Timeouts and limits, below |

| `Request` | |
|---|---|
| `Request::get(url)?`, `head`, `post`, `put`, `delete` | Each parses the URL, so each is a `Result` |
| `Request::new("PATCH", url)?` | Any method that is a token |
| `.header(name, value)` | Adds a field |
| `.body(Vec<u8>)`, `.text(&str)` | The body; the client writes `Content-Length` |
| `method()`, `url()`, `headers()` | What it holds |

| `Response` | |
|---|---|
| `status() -> u16`, `is_success()`, `reason()` | |
| `header(name) -> Option<&str>`, `headers() -> &[(String, String)]` | Names in any case |
| `body() -> &[u8]`, `into_body() -> Vec<u8>`, `text() -> Result<&str, ClientError>` | The whole body |
| `trailer(name) -> Option<&str>`, `trailers() -> &[(String, String)]` | The fields after the body: HTTP/2's last field block, or a chunked HTTP/1.1 body's trailer section. Empty when there are none |
| `reused_connection()`, `framing()`, `is_http10()`, `is_http2()` | How it came. Over HTTP/2, `reason()` is empty, names are in lower case, and `framing()` is `Length` of the body, or `Empty` |

A response with a 4xx or 5xx status is `Ok`: only a failure of the exchange is an `Err`.
Check `is_success()` or `status()`.

Trailers are where gRPC puts its status, so a call reads them after the body:

```rust
let reply = client.send(&Request::post("https://api.example.com/pkg.Service/Get")?
    .header("Content-Type", "application/grpc")
    .header("TE", "trailers")
    .body(frame))?;
let ok = reply.trailer("grpc-status") == Some("0");  // reply.body() holds the message
let why: Option<&str> = reply.trailer("grpc-message");
```

A gRPC reply with no message sends its status in its only field block, which is the head, so read `header("grpc-status")` when the trailer is missing.
A trailer is never merged into `headers()`, and one that RFC 9110 (6.5.1) says cannot be a trailer, since a reader needs it before the body, is dropped: `Content-Length`, `Transfer-Encoding`, `Content-Type`, `Content-Encoding`, `Host`, `Set-Cookie`, `Cache-Control` and the like.

JSON goes out as text and comes back through `Json::parse`:

```rust
use keratine::Json;

let rates = Json::parse(response.text().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
let eur = rates.f64_field("EUR").map_err(|e| e.to_string())?;
```

## In a handler

One `Client` serves every thread, so the application builds one in `main` and shares it in an `Arc`.
`ClientError` is not a `std::error::Error`, so `?` does not turn it into an `HttpError`: say what the failure means to this service's own client, which is usually a 502.

```rust
use std::sync::Arc;
use keratine::{App, HttpError, Request, Response, Status};
use keratine_client::Client;

fn upstream(error: keratine_client::ClientError) -> HttpError {
    HttpError::new(Status::BAD_GATEWAY, &format!("the rates service failed: {}", error))
}

pub fn build(client: Arc<Client>) -> App {
    let mut app = App::new();
    let rates = client.clone();
    app.get("/rates", move |_: &Request| {
        let response = rates.get("https://api.example.com/rates").map_err(upstream)?;
        if !response.is_success() {
            return Err(HttpError::new(Status::BAD_GATEWAY, "the rates service refused"));
        }
        Ok(Response::raw_json(response.text().map_err(upstream)?))
    });
    app
}
```

A 5xx's message goes to the log and not to the caller, so the upstream's error text is safe there.
The call blocks the worker that runs the handler until the response is whole or a timeout runs out, so set the timeouts to what the handler can afford.
With tracing on, `keratine_otel::Otel::traceparent()` gives the `traceparent` header for the call, so the other service's spans join this request's trace:

```rust
let mut request = keratine_client::Request::get(url).map_err(upstream)?;
if let Some(traceparent) = keratine_otel::Otel::traceparent() {
    request = request.header("traceparent", &traceparent);
}
```

## Timeouts, limits and kept connections

```rust
use std::time::Duration;
use keratine_client::ClientConfig;

let client = Client::with_system_anchors()?.with_config(ClientConfig {
    head_timeout: Duration::from_secs(3),
    body_timeout: Duration::from_secs(5),
    ..ClientConfig::default()
});
```

| Field | Default | Bounds |
|---|---|---|
| `connect_timeout` | 10 s | Connecting and the TLS handshake. Looking up the host's name has no timeout |
| `write_timeout` | 30 s | Each write of the request |
| `head_timeout` | 30 s | The whole response head, from the end of the request |
| `body_timeout` | 60 s | The whole body, from the end of its head |
| `max_head_bytes` | 64 KiB | The response's head and its trailers together |
| `max_body_bytes` | 16 MiB | The response's body |
| `user_agent` | `keratine-client` | Sent unless the request has its own; empty sends none |
| `max_idle_per_origin` | 4 | Idle connections kept for each scheme, host and port; 0 keeps none |
| `idle_timeout` | 30 s | How long an idle connection is kept |
| `http2` | `true` | Offers `h2` before `http/1.1` by ALPN over TLS; `false` offers `http/1.1` alone |

Each timeout bounds the whole of its part, not each read.
A connection whose response leaves it open goes back to a pool, and the next request to the same origin takes it.
If the server closed a kept connection before it answered, an idempotent request (GET, HEAD, PUT, DELETE, OPTIONS, TRACE) is sent again over a new connection; a POST fails, since the server may have acted on it.
`client.close_idle()` closes the pool's connections, and `client.idle_connections()` counts them.

A server that chooses HTTP/2 gets one connection for its origin, and every request to it, from any thread, takes a stream of that connection; `client.http2_connections()` counts them.
Threads that start at once on an origin with no connection wait, within `connect_timeout`, for the one that opens it, rather than each opening their own; if the server chooses HTTP/1.1, they open their own, and later requests to that origin don't wait.
A stream that the server refused, by `REFUSED_STREAM` or a GOAWAY below it, is sent again on a new connection whatever its method, since the server did not act on it.
A request waits within `head_timeout` for a free stream if the server's `SETTINGS_MAX_CONCURRENT_STREAMS` are all in use.
Over HTTP/2, the request's `Host` becomes `:authority`, names go in lower case, and `Keep-Alive`, `Proxy-Connection`, `Upgrade`, and `TE` other than `trailers` are left out, since they belong to HTTP/1.1's connections.

## Errors

`ClientError` is an enum, and it prints a message with `{}`.

| Variant | Meaning |
|---|---|
| `Url(String)` | Not an absolute `http` or `https` URL that the client can use |
| `Request(String)` | A method, header or body that cannot be sent as it is |
| `Connect(String)` | The name did not resolve, or no address took the connection |
| `NoTrustAnchors` | An `https` request from a client built with `Client::new()` |
| `Tls(TlsError)` | The handshake failed, as for a certificate that does not name the host |
| `TimedOut(Phase)` | `Phase::Connect`, `Write`, `Head` or `Body` ran out of time |
| `Io(String)` | Reading or writing failed, or the connection ended before the head was whole |
| `BadResponse(&'static str)` | The head or the trailers break HTTP/1.1's grammar, could be read two ways, or use what the client does not read |
| `BodyCut { received, expected }` | The connection ended before the body its framing gives |
| `TooLarge(&'static str)` | The head, the body or the trailers are over the limit: `"head"`, `"body"` or `"trailers"` |
| `Http2(H2Error)` | The HTTP/2 connection or the stream failed: the server broke the protocol, reset the stream, or went away. A malformed HTTP/2 response is `BadResponse` |

## What it does not do

Do not write calls for these from memory of reqwest or `HttpClient`; each is the caller's code above `send`.

- **Redirects are not followed.** A 301 or 302 is a response; read `Location` and send again if the application wants to.
- **No cookie jar, no compression, no proxy.** It sends no `Accept-Encoding`, so servers answer uncompressed.
- **No h2c, no server push, no HTTP/3.** HTTP/2 is over TLS only, by ALPN.
- **No gRPC framing.** `trailers()` gives gRPC's status, but the length-prefixed messages in the body and their protobuf are the caller's.
- **No JSON helper.** Set `Content-Type` and pass text, and parse the body with `Json::parse`.
- **No streaming.** A response is read whole, up to `max_body_bytes`.
- **`Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.** A request that sets one is refused when it is sent, as is a header name that is not a token or a value with a CR, an LF or a NUL.
- **A URL with `user:password@` is refused**, since sending it leaks it, and so is a byte that is not visible ASCII: percent-encode the path and the query with `keratine::percent_encode`.
- **TLS is 1.3 only**, with the server's chain and host name always checked. There is no switch to turn the check off; a private CA goes in through `with_anchors`.
- **The system bundle's path is Debian's.** On another distribution, or in a container without `ca-certificates`, `with_system_anchors` fails or trusts nothing: use `with_anchors` with the bundle's path.

`bazel run @keratine//keratine-client:live_check -- URL...` fetches each URL twice and prints the version, the status, the framing and whether the second fetch reused the connection, then fetches each `https` URL four times at once, which is a quick check of a server the client is to call.
