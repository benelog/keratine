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
| `Client::with_system_anchors()?` | Trusts `/etc/ssl/certs/ca-certificates.crt`, where Debian and Ubuntu keep the bundle, [as it is at each new connection](#which-certificates-it-trusts). One that can't be read or is empty is an error at once |
| `Client::with_ca_file(CaFile)` | Trusts a private CA: `kera_tls::CaFile::named("/etc/app/ca.pem")`, with `@keratine//kera-tls:kera_tls` in `deps`, also as it is at each new connection |
| `Client::with_anchors(Arc<TrustAnchors>)` | Trusts certificates that the program has read itself, and the same for as long as the client is there |
| `.with_config(ClientConfig { .. })` | Timeouts and limits, below |

| `Request` | |
|---|---|
| `Request::get(url)?`, `head`, `post`, `put`, `delete` | Each parses the URL, so each is a `Result` |
| `Request::new("PATCH", url)?` | Any method that is a token |
| `.header(name, value)` | Adds a field |
| `.body(Vec<u8>)`, `.text(&str)` | The body, held in memory; the client writes `Content-Length`. One that is made as it is sent goes by [`client.upload`](#a-body-as-it-is-made) |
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

## A body as it is made

`client.upload(&request, body)?` sends a `RequestBody` in place of the request's own, and reads the whole response as `send` does.
The body is made as the server takes it, a piece at a time, so a file of any size goes in the memory of a piece or two.

```rust
use std::fs::File;
use keratine_client::{Client, Request, RequestBody};

fn back_up(client: &Client, path: &str, url: &str) -> Result<u16, Box<dyn std::error::Error>> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let body = RequestBody::reader(Some(length), file);     // file.take(length) for one that may grow meanwhile
    Ok(client.upload(&Request::put(url)?, body)?.status())
}
```

A form with a large file is `kera_multipart`'s `FormOutline` and its `FormWriter`, as a closure (`@keratine//kera-multipart:kera_multipart` in `deps`):

```rust
use std::io::Read;
use kera_multipart::{FormOutline, FormStep};

let mut file = File::open("backup.tar")?;
let form = FormOutline::new()?
    .with_text("title", "a backup")
    .with_file("file", "backup.tar", "application/x-tar", Some(file.metadata()?.len()));
let request = Request::post("https://files.example.com/")?.header("Content-Type", &form.content_type());
let length: Option<u64> = form.length();
let mut writer = form.into_writer();
let body = RequestBody::stream(length, move || {
    Ok(match writer.next()? {
        None => None,                                       // the body is whole
        Some(FormStep::Bytes(bytes)) => Some(bytes.to_vec()),
        Some(FormStep::File(_)) => {
            let mut piece = vec![0; 64 * 1024];
            let count = file.read(&mut piece)?;
            if count == 0 { writer.end_file()? } else { writer.content(count)? }
            piece.truncate(count);                          // no bytes at the file's end, which is no end of the body
            Some(piece)
        }
    })
});
let response = client.upload(&request, body)?;
```

| `RequestBody` | |
|---|---|
| `RequestBody::stream(length, \|\| ...)` | The next bytes at each call, as `Result<Option<Vec<u8>>, SourceError>`: `None` once the body is whole. `?` takes any `std::error::Error`, and `Err("...".into())` a text |
| `RequestBody::reader(length, reader)` | What an `io::Read` gives until its end |
| `RequestBody::from_source(length, source)` | A `BodySource`, whose `poll_piece(&mut self, context) -> Poll<Result<Option<Vec<u8>>, SourceError>>` can say `Poll::Pending` and wake `context`'s waker later: for what waits for a queue, or for another response |

| Call | |
|---|---|
| `client.upload(&request, body)?` | `Response` |
| `client.upload_streaming(&request, body)?` | `StreamingResponse`, once the head has come |
| `client.upload_async(&reactor, &request, body).await?`, `upload_streaming_async` | The same as futures |

- **The length is an `Option<u64>`**: `Some` sends `Content-Length`, and `None` sends chunks over HTTP/1.1. A server may answer 411 to a body with none.
- **A body that goes wrong never looks whole to the server.** If the source fails, or gives more or fewer bytes than were said, the call fails with `ClientError::RequestBody`, and the server sees the connection close, or over HTTP/2 the stream reset, before the body's end.
- **It is sent again only while the source has given nothing**, where `send` would send it again. After that make a new body and call again, if the request may go twice.
- **An early answer is returned.** One with a status of 300 or more, such as a 413 or a redirect, ends the body there; after any other the body goes on. Over HTTP/1.1 the body has gone before the rest of the answer is read, so a server that sends its answer as it reads, such as a transformer, needs HTTP/2.
- **`.header("Expect", "100-continue")` has the body wait until the server wants it**, below, so that a refusal by the head leaves the source untouched.
- **With `upload_streaming` over HTTP/2, reading the response sends the rest of the body**, so read it to its end.
- **No timeout counts while the source has nothing.** A plain call waits for it; a future can be dropped, which cuts the body.
- The source is dropped when the call is over, or with the `StreamingResponse` that has it.

### Asking before the body goes

A request with `Expect: 100-continue` sends its head alone, and its body once the server answers 100 (Continue).
A server that refuses it by the head, as with a 401, a 403 or a 413, then gets none of the body, and the source isn't asked:

```rust
let request = Request::put(url)?.header("Authorization", &token).header("Expect", "100-continue");
let response = client.upload(&request, RequestBody::reader(Some(length), file))?;
```

- **The caller asks, for each request**; the client never does so by itself. Ask where a refusal is likely, or the body is large or can't be made twice. It costs a round trip.
- **A server that doesn't know the field says nothing**, and the body goes after `continue_timeout`, 1 second by default. For such a server leave the field out.
- A 417 has the request go again without the field, once and whatever its method. A redirect is a refusal as any other, whose `Location` the caller can send the same request to with a new body.
- `send` and its like take the field too, and then hold back and end a body in memory as `upload` does. Over HTTP/1.1 they keep a second copy of it meanwhile.
- A request with no body goes without the field.
- Keratine's server says 100 once the request's head is accepted, over both protocols, and answers without one where an `App::upload` handler or its limit refuses, where a `before_body` filter refuses, whatever the route, and where no route takes the request: with the 404, the 405, or what a `before` filter answers. On a route that takes its body whole, the refusal of a `before` filter, and of a guard, comes once the body has.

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

Use these where many requests wait at once for a slow service, or where it mustn't hold up other routes; up to about 1,000 waits, plain calls on more workers answer as many ([When to use one](web.md#when-to-use-one)).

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
| `client.upload_async(&reactor, &request, body).await`, `upload_streaming_async` | As above, with [a body that is made as it is sent](#a-body-as-it-is-made) |
| `response.read_body_async(&reactor, &mut buffer).await` | `Result<usize, ClientError>`, on a `StreamingResponse` from either call; `read_body` works on both too, and waits with its thread |

- **The limits, the errors and what is sent again are those of the plain calls**, and `connect_timeout` bounds the lookup of the host's name too.
- **A request that is dropped is given up**, as when the handler's client leaves or `reactor.timeout(limit, future)` runs out: over HTTP/1.1 its connection is closed, and over HTTP/2 its stream is reset with `CANCEL` and the others on the connection go on. The server may have acted on it.
- **A body that comes faster than it is read holds no worker**: `read_body_async` gives it back once in 256 KiB, though the next bytes are there.
- **A body that is made faster than it is waited for holds no worker either**, but a source that blocks does for as long as it blocks: a file's read is short, and what waits longer is a `BodySource` that says `Poll::Pending`.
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
| `write_timeout` | 30 s | How long the server may take nothing of the request; it starts again each time the server takes some, so a large body on a slow network goes on. A call may fail up to a fifth later, 2 s at most, or some 0.4 s later under one of a second or two |
| `head_timeout` | 30 s | The whole response head, from the end of the request |
| `continue_timeout` | 1 s | How long a body waits for the 100 that `Expect: 100-continue` asks for, before it goes all the same; 0 doesn't wait |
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

## Which certificates it trusts

```rust
use kera_tls::CaFile;

let ca = CaFile::named("/etc/app/ca.pem");
ca.anchors()?;                                   // finds a wrong path at startup; without it, the first https request does
let client = Client::with_ca_file(ca);
```

A client of `with_system_anchors` or `with_ca_file` looks at its file each time that it opens a connection for `https`, and reads it again if it has changed.
So a CA that is added is trusted from the next new connection on, and one that is taken out no longer is, with no restart.

- **Connections that are open stay in use**, kept ones and a shared HTTP/2 connection too, since their server was checked when they were made.
  `client.close_idle()` closes those that no request holds; to be rid of all of them, make a new client.
- **A file that has gone, isn't PEM or has no certificate fails each new `https` connection** with `ClientError::CaFile`, before anything is sent, until there is a good one again. `http` requests go on.
- Put a new file in its place by a rename, as `mv` in one directory and Debian's `update-ca-certificates` do, so that no connection meets one that is half written.
- The reading holds the thread that connects, also in the `async` calls.

## Errors

`ClientError` is an enum and a `std::error::Error`, and it prints a message with `{}`.

| Variant | Meaning |
|---|---|
| `Url(String)` | Not an absolute `http` or `https` URL that the client can use |
| `Request(String)` | A method, header or body that cannot be sent as it is |
| `RequestBody(String)` | The source of an `upload`'s body failed, or gave more or fewer bytes than were said. The server didn't get it whole |
| `Connect(String)` | The name did not resolve, or no address took the connection. `failed to lookup address information: no name server answered` on Cloud Run's first generation means the program needs the second (see [setup.md](setup.md#building-and-running)) |
| `NoTrustAnchors` | An `https` request from a client built with `Client::new()` |
| `CaFile(AnchorsError)` | The file of the certificates to trust, or the system's bundle, can't be read or has none as it is now. Nothing was sent. `with_system_anchors` gives it too |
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
- **`Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.** A request that sets one is refused when it is sent, as is a header name that is not a token or a value with a CR, an LF or a NUL.
- **A URL with `user:password@` is refused**, since sending it leaks it, and so is a byte that is not visible ASCII: percent-encode the path and the query with `keratine::percent_encode`.
- **TLS is 1.3 only**, with the server's chain and host name always checked. There is no switch to turn the check off; a private CA goes in through `with_ca_file`.
- **The system bundle's path is Debian's.** On another distribution, or in a container without `ca-certificates`, `with_system_anchors` fails: use `with_ca_file` with the bundle's path.

`bazel run @keratine//keratine-client:live_check -- URL...` fetches each URL twice and prints the version, the status, the framing and whether the second fetch reused the connection, then fetches each `https` URL four times at once, which is a quick check of a server the client is to call.
