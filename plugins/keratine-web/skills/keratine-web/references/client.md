# Calling another service: `keratine_client`

`keratine_client` (`@keratine//keratine-client:keratine_client`) is an HTTP/1.1 client over TCP, and over TLS 1.3 for `https`, which speaks HTTP/2 to a server that chooses it by ALPN.
It reads a response whole, or gives its body as an `io::Read` as it comes, with the same proved framing that the server reads requests with, or with `kera_h2`'s proved frame parser over HTTP/2.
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

## A body as it comes

`client.send_streaming(&request)?` returns once the head has come, with a `StreamingResponse` whose body is read as an `io::Read`.
`max_body_bytes` does not bound it, so it serves a download larger than memory, the first bytes of a long response, and a stream that never ends, such as server-sent events or a gRPC server stream.

```rust
use std::io::Write;
use keratine_client::{Client, ClientError, Request, StreamingResponse};

fn download(client: &Client, url: &str, file: &mut std::fs::File) -> Result<u64, ClientError> {
    let mut response: StreamingResponse = client.send_streaming(&Request::get(url)?)?;
    if !response.is_success() {
        return Err(ClientError::Io(format!("the status is {}", response.status())));
    }
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0;
    loop {
        let count = response.read_body(&mut buffer)?;     // 0 once the body has ended
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).map_err(|e| ClientError::Io(e.to_string()))?;
        total += count as u64;
    }
    Ok(total)                                               // response.trailers() has come by now
}
```

| `StreamingResponse` | |
|---|---|
| `read_body(&mut buffer) -> Result<usize, ClientError>` | What has come, or waits for more; 0 once the body has ended |
| `Read::read`, and so `read_to_end`, `read_exact`, `io::copy` | The same, with the failure as an `io::Error` of the same text: `UnexpectedEof` for `BodyCut`, `TimedOut`, `InvalidData` for a refused body |
| `is_ended()` | Whether the body has been read to its end |
| `trailer(name)`, `trailers()` | Empty until the body has ended |
| `status()`, `header(name)`, `headers()`, `reason()`, `framing()`, `reused_connection()`, `is_http10()`, `is_http2()` | As on `Response`. Over HTTP/2, `framing()` is `Length` of `content-length`, or `UntilClose` without one |

- **Read it to its end, or drop it.** Over HTTP/1.1 the connection goes back to the pool only once the body has been read to its end; dropped before then, the connection is closed, since the rest would be read as the next response. Over HTTP/2 a response dropped before its end resets its stream with `CANCEL`, and the connection goes on.
- **A slow reader holds the server.** Over HTTP/2 what the caller hasn't read holds the stream's window, 256 KiB, so the server stops there rather than filling memory; four such readers at once fill the connection's window of 1 MiB, and the connection's other streams wait for them. Over HTTP/1.1, TCP holds the server the same way.
- **`body_timeout` bounds each wait for more of the body**, not the whole of it, since such a body may never end. A caller that wants a deadline for the whole checks the time between reads and drops the response.
- **Over HTTP/2, a head may come before the request's body has gone**, and the reads of the response then send the rest of it. A caller that needs the request to arrive whole reads the response to its end; one that drops it resets the stream.
- **A chunk of a chunked HTTP/1.1 body is held whole until it ends**, so one chunk is held to `max_body_bytes`; servers send chunks of a few KiB.
- **A body that the server cuts gives what came of it first, and then the failure**: `BodyCut` over HTTP/1.1, and `Http2` over HTTP/2, where the server resets the stream. So a caller that acts on each piece as it comes has to be able to undo it, or wait for the end.
- After a failure, every later read gives it again.

JSON goes out as text and comes back through `Json::parse`:

```rust
use keratine::Json;

let rates = Json::parse(response.text().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
let eur = rates.f64_field("EUR").map_err(|e| e.to_string())?;
```

## In a handler

One `Client` serves every thread, so the application builds one in `main` and shares it in an `Arc`.
`?` alone turns a `ClientError` into an `HttpError` that is a 500, as it does any `std::error::Error`.
Where an upstream failed, say so to this service's own client instead, which is usually a 502:

```rust
use std::sync::Arc;
use keratine::{with, App, HttpError, Request, Response, Status};
use keratine_client::Client;

fn upstream(error: keratine_client::ClientError) -> HttpError {
    HttpError::new(Status::BAD_GATEWAY, &format!("the rates service failed: {}", error))
}

pub fn build(client: Arc<Client>) -> App {
    let mut app = App::new();
    app.get("/rates", with(&client, |client: &Arc<Client>, _: &Request| {
        let response = client.get("https://api.example.com/rates").map_err(upstream)?;
        if !response.is_success() {
            return Err(HttpError::new(Status::BAD_GATEWAY, "the rates service refused"));
        }
        Ok(Response::raw_json(response.text().map_err(upstream)?))
    }));
    app
}
```

A 5xx's message goes to the log and not to the caller, so the upstream's error text is safe there.
The call blocks the worker that runs the handler until the response is whole or a timeout runs out, so set the timeouts to what the handler can afford, or make it a future, below.
With tracing on, `keratine_otel::Otel::traceparent()` gives the `traceparent` header for the call, so the other service's spans join this request's trace:

```rust
let mut request = keratine_client::Request::get(url).map_err(upstream)?;
if let Some(traceparent) = keratine_otel::Otel::traceparent() {
    request = request.header("traceparent", &traceparent);
}
```

## In an async handler

`get_async`, `send_async` and `send_streaming_async` are the same calls as futures, which hold no thread while they wait.
They take a `kera_async::Reactor` first, which `main` starts after `Shutdown::subscribe`, and share the client's configuration and its connections with the plain calls:

```rust
// BUILD.bazel: deps = [..., "@keratine//keratine-client:keratine_client", "@keratine//kera-async:kera_async"]
use std::sync::Arc;
use kera_async::Reactor;
use keratine::{with_async, App, HandlerResult, Request, Response};
use keratine_client::Client;

#[derive(Clone)]
struct Upstream {
    reactor: Reactor,
    client: Arc<Client>,
}

async fn rates(upstream: &Upstream, _: &Request) -> HandlerResult {
    // `failed` makes a 502 of a `ClientError`, as `upstream` does above.
    let response = upstream.client.get_async(&upstream.reactor, "https://api.example.com/rates").await.map_err(failed)?;
    Ok(Response::raw_json(response.text().map_err(failed)?))
}

pub fn build(upstream: Upstream) -> App {
    let mut app = App::new();
    app.get_async("/rates", with_async(&upstream, |upstream, req| Box::pin(rates(upstream, req))));
    app
}
```

| Future | Of |
|---|---|
| `client.get_async(&reactor, url).await` | `Result<Response, ClientError>` |
| `client.send_async(&reactor, &request).await` | The same |
| `client.send_streaming_async(&reactor, &request).await` | `Result<StreamingResponse, ClientError>`, once the head has come |
| `response.read_body_async(&reactor, &mut buffer).await` | `Result<usize, ClientError>`, on a `StreamingResponse` from either call; `read_body` works on both too, and waits with its thread |

- **The limits, the errors and what is sent again are those of the plain calls**, and `connect_timeout` bounds the lookup of the host's name too.
- **A request that is dropped is given up**, as when the handler's client leaves or `reactor.timeout(limit, future)` runs out: over HTTP/1.1 its connection is closed, and over HTTP/2 its stream is reset with `CANCEL` and the others on the connection go on. The server may have acted on it.
- **A body that comes faster than it is read holds no worker**: `read_body_async` gives it back once in 256 KiB, though the next bytes are there.
- **A `read_body_async` that is dropped has read nothing**, and the response can be read on; dropping the response gives it up.
- Several at once on one thread need a future that polls them all, such as one by `poll_fn`; `kera_async` has no `join`.
- The client keeps connections that its reactor watches, so the reactor's thread ends once the client has gone too.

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
| `connect_timeout` | 10 s | Connecting and the TLS handshake. Looking up the host's name has no timeout, but in the `async` calls, where this bounds it |
| `write_timeout` | 30 s | Each write of the request; over HTTP/2, each wait for the server to take more of its body |
| `head_timeout` | 30 s | The whole response head, from the end of the request |
| `body_timeout` | 60 s | The whole body, from the end of its head, or of the request if that is later; for `send_streaming`, each wait for more of it |
| `max_head_bytes` | 64 KiB | The response's head and its trailers together |
| `max_body_bytes` | 16 MiB | The response's body; for `send_streaming`, each chunk of a chunked HTTP/1.1 body |
| `user_agent` | `keratine-client` | Sent unless the request has its own; empty sends none |
| `max_idle_per_origin` | 4 | Idle connections kept for each scheme, host and port; 0 keeps none |
| `idle_timeout` | 30 s | How long an idle connection is kept |
| `http2` | `true` | Offers `h2` before `http/1.1` by ALPN over TLS; `false` offers `http/1.1` alone |

Each timeout bounds the whole of its part, not each read, but for a body read by `send_streaming`.
A connection whose response leaves it open goes back to a pool, and the next request to the same origin takes it.
If the server closed a kept connection before it answered, an idempotent request (GET, HEAD, PUT, DELETE, OPTIONS, TRACE) is sent again over a new connection; a POST fails, since the server may have acted on it.
`client.close_idle()` closes the pool's connections, and `client.idle_connections()` counts them.

A server that chooses HTTP/2 gets one connection for its origin, and every request to it, from any thread or future, takes a stream of that connection; `client.http2_connections()` counts them.
Threads that start at once on an origin with no connection wait, within `connect_timeout`, for the one that opens it, rather than each opening their own; if the server chooses HTTP/1.1, they open their own, and later requests to that origin don't wait.
A stream that the server refused, by `REFUSED_STREAM` or a GOAWAY below it, is sent again on a new connection whatever its method, since the server did not act on it.
A request waits within `head_timeout` for a free stream if the server's `SETTINGS_MAX_CONCURRENT_STREAMS` are all in use.
An HTTP/2 connection is idle, for `idle_timeout`, `idle_connections()` and `close_idle()`, only while no request holds a stream of it, so a body from `send_streaming` that has fully come but not been read keeps its connection.
Over HTTP/2, the request's `Host` becomes `:authority`, names go in lower case, and `Keep-Alive`, `Proxy-Connection`, `Upgrade`, and `TE` other than `trailers` are left out, since they belong to HTTP/1.1's connections.

## Errors

`ClientError` is an enum and a `std::error::Error`, and it prints a message with `{}`.

| Variant | Meaning |
|---|---|
| `Url(String)` | Not an absolute `http` or `https` URL that the client can use |
| `Request(String)` | A method, header or body that cannot be sent as it is |
| `Connect(String)` | The name did not resolve, or no address took the connection. `failed to lookup address information: no name server answered` on Cloud Run's first generation means the program needs the second (see [setup.md](setup.md#building-and-running)) |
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
- **No streamed request body.** A request's body is a `Vec<u8>`; only a response's body can be read as it comes, by `send_streaming`.
- **`Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.** A request that sets one is refused when it is sent, as is a header name that is not a token or a value with a CR, an LF or a NUL.
- **A URL with `user:password@` is refused**, since sending it leaks it, and so is a byte that is not visible ASCII: percent-encode the path and the query with `keratine::percent_encode`.
- **TLS is 1.3 only**, with the server's chain and host name always checked. There is no switch to turn the check off; a private CA goes in through `with_anchors`.
- **The system bundle's path is Debian's.** On another distribution, or in a container without `ca-certificates`, `with_system_anchors` fails or trusts nothing: use `with_anchors` with the bundle's path.

`bazel run @keratine//keratine-client:live_check -- URL...` fetches each URL twice and prints the version, the status, the framing and whether the second fetch reused the connection, then fetches each `https` URL four times at once, which is a quick check of a server the client is to call.
