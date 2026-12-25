# Decisions: the HTTP client

One part of the decisions; `notes/decisions.md` lists the others.

## An HTTP client: `keratine-client`

`keratine-client` sends HTTP/1.1 requests over TCP, and over `kera-tls` for `https`, and reads whole responses, or gives a body as a reader as it comes ("A body as a reader").
It is a crate of its own beside `keratine-core`, so that `keratine-core` doesn't take TLS, which the server gets only through `keratine-tls` (#39), and it depends on `keratine-core` for the framing and the field parsing that are already proved there.
A connection whose response leaves it open waits in a pool for the next request to the same origin ("Kept-alive connections").
Over TLS, the client offers `h2` and then `http/1.1` by ALPN, and speaks HTTP/2 to a server that chooses it, as "HTTP/2 in the client" in `decisions/http2.md` says; "HTTP/2, in steps" below says why it came last.

### Sharing the proved framing

The response's bytes come from the network, so they get the same treatment as a request's.
`keratine-core`'s `wire` and `head` modules became public, and the functions that `head.rt` used privately to read header fields (`parse_fields`, `find_length`, `find_coding`, `line_end`, `is_unfolded`, `is_token` and a few more) became `pub`, with their contracts unchanged.
The client frames a response's head with `Inbox::take_head`, a `Content-Length` body with `Inbox::take`, and a chunked one with `Inbox::take_chunk_keeping`, and it writes its request's head with `head_bytes`, so every claim of "What is proved about HTTP" in `proofs.md` about those functions holds for the client too.
Moving `wire.rt` and the field functions into a crate of their own, which both `keratine-core` and the client would take, was rejected for now: `server.rs` uses them, and a move while the server is being rewritten for readiness I/O would collide with that work.
The cost is that the client takes `keratine-core` and `kera-json` with it; once the server settles, the bytes-only modules can move into a `kera-http1` crate with no change to their contracts.

### What is proved about a response

`keratine-client/src/response_head.rt` is plain Rattle, `#[total]`, and the build proves its contracts against `keratine-core/specs/` and `keratine-client/specs/`.
If `parse_response_head` accepts a head:

- no LF in it is followed by a space or a tab (`unfolded`);
- the status is from 100 to 599, and the reason phrase has no CR, LF or NUL;
- every field's name is a token and its value has no CR, LF or NUL (`AllFields`);
- every `Content-Length` field gives the same decimal length, and that is the head's length; there is none unless there is such a field (`OneLength`);
- it doesn't have both `Content-Length` and `Transfer-Encoding` (`lengths_and_codings`), a chunked head has no length, and it is chunked exactly when it has `Transfer-Encoding`, since any coding but `chunked` is refused.

`framing` then gives the body's framing, by RFC 9112 (6.3): none for a response to HEAD or with a status of 1xx, 204 or 304 (`bodiless`); a length only when that is the head's `Content-Length`; chunked only for a chunked head; and until the connection closes only for a head with neither.
RFC 9112 lets a client take `Transfer-Encoding` over `Content-Length` when both come; the client refuses such a response instead, as the server refuses such a request, since the two framings disagree on where the next message starts.
The same assumptions apply as for the request parser: the claims are about the bytes that the functions are given, and that `client.rs` passes them what the socket delivered is dialect code that its tests check.
Like `parse_head`'s, these contracts proved from their callees' contracts, with no answer in `proofs/`.
Planting four bugs at once made the build refuse the clauses they guard, and no others: dropping the reason's check (`parse_status_line`'s), the refusal of a length with a coding (`one_framing` and `chunked`), widening the status range to 699 (`status_code`'s), and leaving 304 out of `framing`'s test (`bodiless`).

### Ends, timeouts and cut bodies

A body is framed by its length, by chunks, or by the end of the connection.
A TLS stream that ends without close_notify is an `UnexpectedEof` error in `kera-tls`, and `www.google.com` closes that way after `Connection: close`, so the client never reads past a body that its length or its last chunk frames; it is done with the connection once the body is whole.
A body that ends before its length or its last chunk is `ClientError::BodyCut`, with the bytes that came and the length that was expected, and so is a body that only the end frames when the end over TLS had no close_notify, since anyone on the path can end a TCP stream.
A close_notify in the clear is no such end either: `kera-tls` refuses it, and the body fails with `ClientError::Io` (#103), which a test shows for `send` and `send_streaming` against `kera-tls`'s own server on the loopback, beside a close_notify under the keys, after which the same body is whole.
Over plain TCP the end of the stream is the end of such a body, as RFC 9112 says.

A timeout and an end without close_notify are told apart by a `Socket` around the TCP stream, which remembers which happened and is asked when a read fails.
The timeouts are those of the server: `connect_timeout` (10 seconds) for connecting, to the host's addresses in turn, and for the TLS handshake, `head_timeout` (30 seconds) for the whole head after the request is sent, and `body_timeout` (60 seconds) for the whole body, each a deadline that every read's timeout is cut to, not a timeout per read.
`write_timeout` (30 seconds) bounds each write, and name lookup has no timeout of its own, since std's `to_socket_addrs` takes none, but for `send_async` and its like, which give up on a lookup at `connect_timeout`.
A body read as it comes is the exception: its `body_timeout` bounds each wait for more of it ("A body as a reader").

A request's method has to be a token, its header names tokens and its values free of CR, LF and NUL, or it is refused before anything is sent; `Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.
A URL with user information is refused rather than sent in the clear, and so is one with a byte that isn't visible ASCII, which the caller percent-encodes.
Interim 1xx responses are read and skipped, and 101 is refused, since the client never asks to switch protocols.

Rejected, for the first version: redirects, cookies, compression and proxies, each of which a caller can add above `send`; and reading `Transfer-Encoding` codings other than `chunked`, which the client doesn't ask for.

The tests run each against a server on an ephemeral port of the loopback, in the test's own process: a body by `Content-Length` arriving in two writes, a chunked body split inside a size line and inside its data, with an extension and a trailer, a body until the end of an HTTP/1.0 response, no body after 204 or for HEAD, interim 100 and 103 heads, a length body and a chunked body cut short, a connection closed before or inside a head, the head and the body timing out, a closed port, and the bytes of a POST request.
A scripted source stands in for a TLS stream that ends without close_notify: a body that only the end frames is then `BodyCut`, while a body framed by its length or its chunks is whole and no error, as `www.google.com` needs.
Thirteen heads are refused, among them `Content-Length` with `Transfer-Encoding`, two lengths, a folded line, a NUL in the reason, statuses 099, 600 and 2000, HTTP/2 and a bare LF.

`bazel run //keratine-client:live_check` fetched `http://example.com/` (200, a chunked body of 577 bytes) and `https://www.google.com/` (200, a chunked body of 91,064 bytes) on 20 December 2026, and `http://www.google.com/robots.txt`, `https://www.google.com/robots.txt`, `http://neverssl.com/` and `https://www.google.com/favicon.ico`, each framed by `Content-Length`.
Once `kera-ecc` had P-384, it fetched `https://github.com/` and `https://example.com/` too, both chunked.

### `ClientError` as a `std::error::Error` (#170)

`ClientError` implements `std::error::Error`, as `DbError`, `JsonError` and `TlsError` do, so `?` takes it into a `Box<dyn Error>` and, in a handler, into an `HttpError`, whose `cause_type` is `keratine_client::error::ClientError`.
It lacked the impl until #170 for no reason that these notes gave, and the plugin's guide told each caller to write `map_err` for it.
In a handler that makes it a 500, since the blanket `From` of `HttpError` knows no error by its type; the guide goes on advising a 502 where an upstream failed, which only the handler can tell from its own mistake, such as a URL that it built wrong.
The impl leaves `source` out, as `DbError`'s does: `Tls` and `Http2` print the error that they hold as their own message, so a report that walks the sources would print it twice.

`example-todo` passes its errors on the same way, as `Box<dyn Error>`, and `main` alone reports them.
Its two exit statuses are two functions: an error from `prepare`, which takes the signals and reads the settings, exits 2, and one from `serve`, which starts the server, exits 1.
The line between them is also where the logger comes to be, so the first kind goes to standard error alone and the second to the log, which is flushed before the exit.
An error type of the program's own, with a variant for each status, was rejected: both functions meet a `String`, so `?` would need a `From` that chose one variant for it, and every step would name its own.
Each step still puts what it was doing before the error, as `cannot open the database: `, with a `map_err` to a `String`, since `?` adds no context.

### Trailers (#43)

`Response::trailers()` gives the fields that come after the body, as pairs of strings like `headers()`, and `trailer(name)` the first of a name; gRPC sends its status there (`grpc-status`, `grpc-message`).
Over HTTP/2 they are the last field block, which `kera-h2` checks as RFC 9113 (8.1) says and gives with the end of the stream.
Over HTTP/1.1 they are the trailer section of a chunked body (RFC 9112, 7.1.2), which `wire.rt`'s `Inbox::take_chunk_keeping` keeps where `take_chunk` drops it; its contract says that the section it adds to the caller's buffer is the one it took, lines with no CR, LF or NUL and then an empty line, and that its field lines are at most the limit it was given.
`response_head.rt`'s `parse_trailers` then reads the section with the head's own `is_unfolded` and `parse_fields`, so a trailer's name is a token and its value has no CR, LF or NUL, which its contract states as it does for the head (`AllFields`).
The trailers count against `max_head_bytes` together with the final head: over HTTP/1.1 the field lines may take what the head's bytes leave, and past that the response fails with `ClientError::TooLarge("trailers")` as soon as the section passes it, without waiting for its end; over HTTP/2 the two field lists, counted as `SETTINGS_MAX_HEADER_LIST_SIZE` counts them (6.5.2), are held to it, on top of HPACK's limit on each block.
One limit for both keeps what a response can make the client hold to one number that a caller already sets; a limit of its own was rejected as a knob that no caller would tune apart.

A field that RFC 9110 (6.5.1) says can't be a trailer, since a recipient needs it before the content, is dropped rather than merged into the head or given: the framing fields, `Host`, authentication and cookies, request modifiers, response controls such as `Cache-Control`, `Date` and `Location`, the content's format, and the fields of HTTP/1.1's connections, the list that RFC 7230 (4.1.2) gave by category and Go's `net/http` keeps.
The same list applies over both protocols, since the rule is about what the fields mean.
Trailers are never merged into `headers()`: a caller that wants one asks for it by name, so a server can't change what the head said by sending a field again at the end.

The server's `take_chunk` is now `take_chunk_keeping` with its trailers thrown away and its limit of 16 KiB, which is exact now: a section whose lines pass 16 KiB is refused even when it arrives whole, where before only one that hadn't ended was.
`Chunk::TrailersTooLarge` is new, and the server answers it with 400, as it answered such a section before.

The tests read trailers over both protocols: a chunked body whose trailer section comes in two reads, one with fields that can't be trailers, responses of every framing with none, four malformed sections and a bare LF and a NUL in one, and limits met exactly, passed by one byte, passed by a section that hasn't ended, and 40,000 and 70,000 bytes of one value under the default; over HTTP/2, gRPC's head, message and status, a response without trailers, a status in the only field block, a head and trailers that pass the limit together but not alone, after which the connection serves the next request, and a trailer block past the limit alone, which HPACK refuses with `COMPRESSION_ERROR`.
On 20 December 2026, with trailers kept, `bazel run //keratine-client:live_check` still fetched `http://example.com/` over HTTP/1.1 (a chunked body of 577 bytes, whose empty trailer section now goes through `take_chunk_keeping`) and `https://www.google.com/` over HTTP/2, twice and then four times at once over one connection.

### A body as a reader (#44)

`Client::send_streaming` sends a request as `send` does and returns once the final head has come, with a `StreamingResponse` whose body the caller reads as an `io::Read`, or by `read_body`, which gives a failure as the `ClientError` itself rather than an `io::Error` of its text.
`max_body_bytes` doesn't bound such a body, which is what it is for: a download larger than memory, the first bytes of a long response, and a stream that never ends, such as server-sent events or a gRPC server stream.
Java's `BodyHandlers.ofInputStream()` and reqwest's `Response::chunk` do the same.
`send` is unchanged, and the two share how a connection is found, opened and given the request through a trait, `Answer`, that `Response` and `StreamingResponse` implement, so a retry of an unanswered request, a refused stream sent again and one opening per origin (#45) hold for both.

Over HTTP/1.1, the body is read by `Unframer`, with the framing and the refusals of `read_body`: by `Content-Length`, never past it, by chunks with `Inbox::take_chunk_keeping`, or until the end, with `BodyCut` for a body cut short.
What came with the head is given first, and then a body framed by its length or by the end is read straight into the caller's buffer.
A chunk is held whole until its CRLF, since `take_chunk_keeping` takes whole chunks and its contract is about them, so one chunk is held to `max_body_bytes`, which no server's chunks come near; giving a chunk's data as it comes would need a function of its own in `wire.rt`, with a contract, and is left for when a server needs it.
The connection goes back to the pool only once the body has been read to its end, after the same checks as after `send`, and a body that fails or is dropped before its end closes it, since the rest would be read as the next response.
Reading the rest to throw it away on a drop, as Go's client does for a short rest, was rejected: a body that never ends would never let the drop return.
The body reaches the pool through a `Weak`, for which the client's pool is now in an `Arc`, so a `StreamingResponse` borrows nothing and can go to another thread, and outlive the client, whose going closes the connection instead; a borrow of the client was rejected, since a server-sent events stream is read on a thread of its own.

Over HTTP/2, the body reads its stream as it comes, and what the caller hasn't read holds the server at the stream's window; `decisions/http2.md` ("Streams from several threads") says how, without holding the connection's lock between reads.

`body_timeout` bounds each wait for more of a streamed body, not the whole of it, as reqwest's `read_timeout` does.
A deadline for the whole would end every stream that never ends, such as server-sent events, after 60 seconds, while a deadline per wait still ends one whose server stopped sending; a caller that wants a deadline for the whole looks at the time between reads and drops the response.
`send` keeps one deadline for the whole body, which it holds in memory at the end anyway.

The trailers come with the end: over HTTP/1.1 once the last chunk's trailer section has been read, and over HTTP/2 once the stream's end has been taken, which may be before the caller has read the last of the data.
They are held to the same limit, with the head, and the same fields are dropped.

The tests read a body of 1 MiB, past a `max_body_bytes` of 64 KiB, by its length and in 8,000-byte chunks with trailers, over one kept connection, which `send` still refuses for the same body; drop a body of 1 MiB after 10,000 bytes, after which the pool is empty, the next request opens a new connection, and the server saw the first one closed after one request; read six bytes that come 100 ms apart under a `body_timeout` of 300 ms, which `send` times out on, and time out on one wait of 600 ms, with `TimedOut` from `Read` too; and frame bodies from a scripted source, cut short by their length and inside a chunk, a bad chunk, a chunk past the limit, and a body until the end that ends cleanly and without close_notify.
Over HTTP/2, a server that sends a body of 4 MiB as the client's windows allow had sent exactly the stream's window of 256 KiB 500 ms after the caller read one byte, then sent the rest as the caller read it, with its trailers at the end, and served the next request on the same connection; another got `RST_STREAM` with `CANCEL` when the caller dropped the body after 20,000 bytes, and served the next request on the same connection.
Planting two bugs, giving the window back as data is taken rather than as it is read, and putting a half-read HTTP/1.1 connection back in the pool, failed those two tests at the assertion on the window and on the empty pool.
On 20 December 2026, `bazel run //keratine-client:live_check -- http://www.google.com/ https://github.com/` read each page as it came to its end, 91,009 bytes over HTTP/1.1 and 533,193 bytes over HTTP/2, past a stream's window, and dropped each after 8 KiB: the next fetch of `www.google.com` opened a new connection and the next of `github.com` took a stream of the same one; the default run passed too, and `http://example.com/`'s 577 bytes came with the head, so its connection was kept.

### Calls that hold no thread (#210)

`send_async`, `get_async` and `send_streaming_async` are the plain calls as futures, over the same `Client`: its configuration, its pool and its HTTP/2 connections.
They live in `decisions/async.md`, "The HTTP client's futures (#210)"; what changed under the plain calls for them is here.

- **What a response's bytes mean is apart from reading them.**
  `take_message_head`, `BodyReader` and `Unframer` take what has come and say when more is needed, and a thread and a future each bring it in their own way, so the refusals, the limits and the framing are written once.
- **TLS is `kera_tls::ClientConnection` for both**, in `connection.rs`, in place of `TlsStream`, so a connection from the pool serves whichever comes next.
  A read takes up to 16 KiB from the socket and not only the next record, so what follows a response may have been taken with it: a connection goes back to the pool only if TLS holds no data, no part of a record and no close_notify, which the peek at the socket can't see any more.
- **The socket always blocks**, and what must not wait says so at each call.
- **Closing never waits.**
  close_notify and HTTP/2's GOAWAY and `RST_STREAM` go if the socket has room, where they waited up to `write_timeout` before, since a future may be dropped on a worker.
  A connection closes when it is dropped, whoever held it.

### Kept-alive connections

A `Client` holds a pool of idle connections behind a `Mutex`, so that one client can serve several threads, each request taking a connection of its own from the pool or opening one.
A connection is kept by origin, the scheme, the host in lower case and the port, and is kept after a response only if all of these hold:

- the response is HTTP/1.1, and its `Connection` field doesn't list `close` (RFC 9112, 9.3), read by `keratine::head::lists_token`, which the server's parser uses for requests and which became `pub`;
- its body isn't framed by the connection's end;
- the request was sent whole, so a server that answered early and stopped reading, as with 413, doesn't get a connection whose next bytes it would misread;
- nothing came after the response, in the `Inbox` or in TLS's decrypted records, since such bytes would be read as the next response.

`max_idle_per_origin` (4) bounds the idle connections of an origin, and the oldest is closed for a newer one; `idle_timeout` (30 seconds) closes one that waited too long, checked when the pool is used, since there is no thread to sweep it.
`max_idle_per_origin = 0` turns the pool off, and then every request sends `Connection: close`, as every request did before.
Closing the client, or `close_idle`, sends close_notify on each idle TLS connection.

A kept connection may have been closed by the server while it idled, and HTTP/1.1 gives no way to know but to look.
Before a connection is used again, the client peeks at its socket without blocking: an end, an error, or any byte means it is not used, since a server that closes may first send a 408 or close_notify, and neither belongs to the next request.
That finds a close that came before the request, and not one that crosses it on the way.
For that, a request over a kept connection that fails with nothing of a response read, by an end or an error and not by a timeout, is sent again over a new connection if its method is idempotent by RFC 9110 (9.2.2): GET, HEAD, OPTIONS, TRACE, PUT and DELETE.
Any other request fails instead, since the server may have acted on it before it closed (RFC 9112, 9.3.1).
Go's client leaves PUT and DELETE out of this; we follow the RFC, since a PUT or a DELETE that isn't idempotent breaks its method's meaning anyway.

Rejected: a thread that sweeps expired connections, which every client would carry for little gain; pipelining, which few servers handle and which HTTP/2 replaces; and a limit on the connections open at once, which belongs to the caller as long as each request has its own.

The tests run against servers on the loopback that serve a plan per connection: three requests over one connection, with lengths, chunks and no body; responses that close it (`Connection: keep-alive, Close`, HTTP/1.0, a body until the end) and one with bytes after its body, none of which is kept; a connection that the server closed while idle, which is passed over before a POST goes out; a GET sent again after a kept connection closed without answering, and a POST that isn't; expiry; two threads at once over a pool of one; and `Connection: close` when the pool is off.
On 20 December 2026, `live_check` fetched each URL twice: the second fetch went over the kept connection, in 120 ms against 468 ms for `https://www.google.com/`, 30 ms against 141 ms for `https://github.com/` and 154 ms against 293 ms for `http://example.com/`.

### HTTP/2, in steps

HTTP/2 (RFC 9113) is what a client is asked about first, and it came last, in #29, for these reasons:

- Every public server that this client has met answers HTTP/1.1, and so do the APIs that a web application calls; HTTP/2 is needed for gRPC and APNs, and gains most for many requests at once to one host.
- The cost of a new connection per request, a TCP and a TLS handshake each, was the larger loss, and kept-alive connections removed most of it first.
- HTTP/2 brings HPACK, whose dynamic table is state that a peer drives, frames, flow control on the connection and each stream, and a state machine per stream; each is a place where implementations have been attacked, by Rapid Reset (CVE-2023-44487), CONTINUATION floods and HPACK bombs.
  The HTTP/1.1 framing is proved, and a large unproved layer in front of it would undo what that is for.

So it went in steps: kept-alive connections and ALPN; HPACK as `kera-hpack`, a crate of its own whose decoder is proved, in #28; then frames, streams and flow control as `kera-h2`, whose frame parser is proved, in #29.
Streams from several threads share a connection through one lock and a reader's turn that the waiting threads pass among them, with no `Arc<dyn T>` (`decisions/http2.md`, "Streams from several threads").
HTTP/3 needs QUIC, a transport of its own over UDP, and is not planned.

## Names on Cloud Run's first generation (#49)

A Keratine program that looks up a host by name fails under gVisor, which runs the containers of Cloud Run's first-generation execution environment, and so it needs the second generation (`gcloud run deploy --execution-environment gen2`), a Linux kernel in a micro-VM.
[til](https://github.com/benelog/til) met it on 20 December 2026, 0.3 seconds after its instance started, with `cannot connect: cannot resolve HOST: failed to lookup address information: no name server answered`, and the same image served on the second generation.

### What fails

The call is `recvfrom`, made by `UdpSocket::recv` in Rattle's std, which its stub resolver (`library/std/src/net/dns/exchange.rt`, `receive`) uses for every answer.
`UdpSocket::recv` calls `linux::recvfrom_no_address(fd, buffer, flags, 0)`, whose system call takes six arguments, and the wrapper sets five: `objdump -d` of any program that resolves a name shows `_recvfrom_no_address` setting `rdi`, `rsi`, `rdx`, `r10` and `r8`, then `syscall`, so `r9`, the sixth argument `addrlen`, holds whatever the caller left there.
Linux reads `addrlen` only when the fifth argument, the sender's buffer, isn't null, so on Linux the stray value does nothing.
gVisor tests the sixth instead: `recvFrom` in its `pkg/sentry/syscalls/linux/sys_socket.go` calls `writeAddress` whenever `nameLenPtr` isn't 0, which reads 4 bytes at that address and writes the sender's length there.
Where `r9` holds no mapped address, the call fails with `EFAULT` (os error 14), after the datagram has been taken off the socket's queue.
The resolver's `receive` takes any error but `EINTR` as no answer, so each server counts as silent at once, without waiting for its timeout, and the lookup ends as "no name server answered".

Where `r9` happens to hold the address of writable memory, gVisor writes 4 bytes into the program there and the call succeeds.
Rattle's proof of memory safety models the call as Linux does, so nothing covers such a write; it wasn't seen, but it can't be ruled out for any call of `recvfrom_no_address` that takes data under gVisor.

### The reproduction

On 20 December 2026, with Docker 29.10.1 and gVisor's `runsc` release-20261214.0 as a Docker runtime, which keeps gVisor's own network stack as Cloud Run's first generation does, and Rattle at 3237c1496:

```sh
bazel build //example-todo:todo
cp -L bazel-bin/example-todo/todo /tmp/todo
docker run --rm --runtime=runsc -v /tmp/todo:/todo:ro -w /tmp ubuntu:24.04 \
    /todo --db postgres://kera:kerapw@example.com:5432/keratine --log /tmp/todo.log
# cannot open the database: cannot resolve example.com: failed to lookup address information: no name server answered
objdump -d --no-show-raw-insn /tmp/todo | grep -A5 '<_recvfrom_no_address>:'
```

With `--runtime=runc` in place of `runsc`, the same command resolves `example.com` and waits on its port 5432.
A program built for the purpose went through the resolver's steps one at a time, with `std::net::dns::Resolver::of_system` and `std::net::dns::message`'s `Name` and `answer_to`, under `runsc` with the name servers that Docker gave: `bind`, `connect`, `send` and `set_read_timeout` succeeded, and `recv` failed with `EFAULT` 3 ms after the question went out, which is when the answer came.
A `recv_from` on the same socket then found nothing queued, and after the question was sent again, `recv_from`, which passes a buffer for the sender and its length, so that both arguments are set, got 61 bytes that `answer_to` read as `example.com`'s two addresses.
Under `runc` the same program's `recv` got the answer.
A shorter program, whose `recv` the compiler inlined into `main` just after a `send` that had set `r9` to 0 for `sendto`, got its answers under `runsc` too, which is how a stray sixth argument behaves: whether a call fails depends on the code that runs before it.
With no name server in `/etc/resolv.conf`, the resolver asks `127.0.0.1`, and `recv` failed with `ECONNREFUSED` under both runtimes alike, so that path isn't where gVisor differs.

### What else it touches

Everything that resolves a name goes through that resolver: `keratine-client`, the MySQL, PostgreSQL and libSQL drivers given a host's name, `kera-otlp`'s exporter, and `kera-tls`'s live check.
An IP address in a URL, or a name listed in `/etc/hosts`, skips the resolver, but an `https` request still needs the name for the certificate.
In Keratine, `TcpStream::peek` is the other caller: `keratine-client` peeks before it takes a kept connection (`is_quiet`) and while an HTTP/2 connection waits (`wait_readable`).
A peek that finds nothing fails with `EAGAIN` before gVisor looks at the sixth argument, and one that finds data is read the same whether it gives the byte or `EFAULT`, so neither changes what the client does; under `runsc`, with `--add-host` putting `example.com` and `www.google.com` in `/etc/hosts`, `keratine-client`'s live check passed, kept connections and HTTP/2 included.
A write through a stray `r9` stays possible there too.

The server alone makes no such call: `objdump` of `example-todo` finds `_recvfrom_no_address` called only from the resolver's `receive` and from those two peeks.
Under `runsc`, `example-todo` on SQLite served `/`, created a todo through `POST /api/todos` and listed it, answered 40 requests to `/health` at once, and answered HTTP/2 with prior knowledge, so `epoll` and the worker threads work there, as til's start on the first generation had shown; an application that calls nothing by name can stay on it.

### What was done, and not

The fix belongs to std, where the wrapper should pass 0 as the sixth argument too, and Rattle doesn't take issue reports, so none was made (decided on 20 December 2026).
Until std changes, `README.md` and the keratine-web skill say that a program which resolves names needs the second generation, with the error's text, so that a search finds it.
Rejected: a resolver of Keratine's own over `recv_from`, which would duplicate std's for one environment and leave the peeks as they are; and telling applications to use IP addresses, which `https` can't, and which a managed database may change.
On 21 December 2026, for #89, til was moved to Keratine 6ace08d and deployed on Cloud Run's first generation itself, as a revision with no traffic: it exited with 1 0.17 seconds after its start with `cannot resolve HOST.aws-ap-northeast-1.turso.io: failed to lookup address information: no name server answered`, and its startup probe failed, while the same image started on the second generation, so the cause stands where std leaves it.
