# Decisions: the HTTP client

One part of the decisions; `notes/decisions.md` lists the others.

## An HTTP client: `keratine-client`

`keratine-client` sends HTTP/1.1 requests over TCP, and over `kera-tls` for `https`, and reads whole responses, or gives a body as a reader as it comes ("A body as a reader").
A request's body may be made as it is sent too ("A request's body as it is made (#221)").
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
`continue_timeout` (1 second) is no such limit, and only says how long a body is held back for a 100 ("A body that waits until it is wanted (#226)").
`write_timeout` (30 seconds) is how long the server may take nothing of a request ("A server that stops taking a request (#230)" below), and name lookup has no timeout of its own, since std's `to_socket_addrs` takes none, but for `send_async` and its like, which give up on a lookup at `connect_timeout`.
A body read as it comes is the exception: its `body_timeout` bounds each wait for more of it ("A body as a reader").

A request's method has to be a token, its header names tokens and its values free of CR, LF and NUL, or it is refused before anything is sent; `Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.
A URL with user information is refused rather than sent in the clear, and so is one with a byte that isn't visible ASCII, which the caller percent-encodes.
Interim 1xx responses are read and skipped, but for a 100 that a request asked for, and 101 is refused, since the client never asks to switch protocols.

Rejected, for the first version: redirects, cookies, compression and proxies, each of which a caller can add above `send`; and reading `Transfer-Encoding` codings other than `chunked`, which the client doesn't ask for.

The tests run each against a server on an ephemeral port of the loopback, in the test's own process: a body by `Content-Length` arriving in two writes, a chunked body split inside a size line and inside its data, with an extension and a trailer, a body until the end of an HTTP/1.0 response, no body after 204 or for HEAD, interim 100 and 103 heads, a length body and a chunked body cut short, a connection closed before or inside a head, the head and the body timing out, a closed port, and the bytes of a POST request.
A scripted source stands in for a TLS stream that ends without close_notify: a body that only the end frames is then `BodyCut`, while a body framed by its length or its chunks is whole and no error, as `www.google.com` needs.
Thirteen heads are refused, among them `Content-Length` with `Transfer-Encoding`, two lengths, a folded line, a NUL in the reason, statuses 099, 600 and 2000, HTTP/2 and a bare LF.

`bazel run //keratine-client:live_check` fetched `http://example.com/` (200, a chunked body of 577 bytes) and `https://www.google.com/` (200, a chunked body of 91,064 bytes) on 20 December 2026, and `http://www.google.com/robots.txt`, `https://www.google.com/robots.txt`, `http://neverssl.com/` and `https://www.google.com/favicon.ico`, each framed by `Content-Length`.
Once `kera-ecc` had P-384, it fetched `https://github.com/` and `https://example.com/` too, both chunked.

### A server that stops taking a request (#230)

`write_timeout` is for a server that takes no more of a request, and calls that block held to it only in part: a request of 40 MiB to a server that read nothing was given up after 6.3 s with a limit of 2 s, where a future gave it up after 2.2.
Linux gives a write that ran out of time after a part of it had gone into the socket's buffer as a short one and no error, the client took that for progress, and the next write waited as long again.

**It waits in slices of the limit, and tries again after each**, by `kera_async::Stall`: `stalls.md` ("A write under a limit: `Stall` (#233)") has the rule, what it costs and what was rejected.
#230 found it for the calls that block, and #233 took it to the futures, which waited for Linux's wake alone.

- *A thread* waits in `Tcp::write_waiting` in `connection.rs`, for a request over HTTP/1.1, for the outbox of an HTTP/2 connection and for what TLS sends by itself.
  The socket's own timeout is a tenth of `write_timeout`, a second at most.
- *A future over HTTP/1.1* waits in `send_waking` for a body in memory, and in `Upload::send_async` for one that is made.
- *A future over HTTP/2* looks at its connection after each slice while the outbox waits for the server, and tries for all who share it.
- *Each gives up late by a slice or two*, at 2.4 s for a limit of 2, or 32 for 30.
- *A server that takes a little at a time is not given up*, however long its request takes.
- *A write that comes back at once needs no rule of its own.*
  A future that begins to watch a connection's socket has it not block for a moment, in which a thread's write gets nothing at once; it is one more write that got nothing before the time was over.

*A deadline for the whole request* was rejected, which would cut a large body on a slow network.

A body that is made as it is sent (#221) over HTTP/1.1 has a thread wait in slices of 50 ms, and did from the start, since it listens for an answer meanwhile.

**What the tests say** (`stall_tests.rs`), each by a thread and by a future, over HTTP/1.1 and HTTP/2, in cleartext and over TLS, with a limit of 4 s and a server whose receive buffer is small and fixed.
One that takes nothing is given up with `TimedOut(Phase::Write)` within 7 s of the socket's being full, for a body in memory and for one made as it is sent.
Three slow ones get all of 14 MiB, byte for byte, once they take the rest as it comes: one takes 32 KiB each 400 ms for 6.8 s, for both kinds of body, one 2 MiB each 2.4 s, and one 4 KiB each 333 ms for 10 s.
#230 planted these bugs, one at a time with the crate unproved, and `stalls.md` has those of #233:

| Bug | Refused by |
|---|---|
| A thread's write waits for the whole limit, as before | The server that takes nothing: over all four, for a body in memory; over HTTP/2, for one that is made |
| Parts of 64 KiB, of which a short one that took the limit is the timeout, as the drivers had it (#163) | The server that takes a little, over HTTP/1.1, and the one that takes nothing, over HTTP/2 |
| The limit is for a whole write of the outbox | Both slow servers, over HTTP/2, where the outbox has all of the body |
| The first slice that gets nothing is the end | All of them, and `a_write_that_came_back_at_once_goes_on` |

On 27 December 2026 `bazel run //keratine-client:live_check` and that of `keratine-libsql` against `sqld` 0.24.33 passed with it, first with the threads' part and then with the futures'.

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

### Which certificates it trusts (#229)

A client of `with_system_anchors` or `with_ca_file` asks its file at each new connection, so a CA that is added or taken out while the program runs counts from the next one on, and kept connections stay.
"A file of certificates to trust, followed by whoever connects (#229)" in `certificates.md` has the reasons, and why a file that can't be read is a variant of `ClientError` of its own.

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

### How long its tests wait (#236)

Until 28 December 2026 about twenty tests of `tests.rs` gave an answer 300 ms to come, though only a few were about a timeout, and two failed so while other sessions built.
With 48 tests at once and 150 busy loops, all on one processor by `taskset`, `a_response_that_closes_is_not_kept` failed 16 runs of 40 and `requests_to_one_origin_share_a_connection` 3 of 40, with `TimedOut(Head)`; with 60 loops neither failed.
Six more of `tests.rs` failed in 6 runs of each under that load, and so did `futures_have_the_plain_calls_time_limits_and_errors` and `a_request_goes_again_when_its_connection_ends_while_it_waits` in other files, which also expected something within 200 ms.

- **A test that expects an answer waits 30 seconds for it,** `patience`, for each limit of the client and in the test's server.
  That is half of the 60 seconds after which the harness ends a test, so a test that waits in vain says for what.
- **A test of a timeout has that one limit short, and the others at 30 seconds.**
  With the head's and the body's limits both at 300 ms, a client that took one for the other passed.
- **"At once" is less than 15 seconds,** `is_brief`, where what it is told from takes 30.
  So a client that kept to a limit of 300 ms only after 10 seconds would pass, which a tighter limit can't refuse without failing on a loaded machine.
- **A test whose exchange takes longer than its limit as a whole, and in no single wait, runs at a limit that holds.**
  A body that drips past `body_timeout` needs a limit that is longer than any delay of the machine and shorter than the test, so no one number is right.
  `at_a_limit_that_holds` starts at 300 ms and, when the exchange times out, runs it again with four times the limit and the server's pauses, up to 4.8 seconds; a client that counts the whole times out at each.
  It costs nothing on a quiet machine, and hides a client that times out wrongly only now and then.
- **Four tests waited for a time where they could wait for the thing itself:** the server's end in `/proc/net/tcp`, two requests at a `Barrier`, a window that is spent, and a write that ends because the server goes and not at its limit.

All 67 tests of `tests.rs` then passed 50 runs each under that load, and the five changed in other files 15 each.
On a quiet machine the crate's 152 tests took 74 seconds in all, where they had taken 79.
Bugs were planted, with the crate unproved, and each was refused:

| Bug | Refused by |
|---|---|
| The head has `body_timeout` | `the_head_times_out`, `futures_have_the_plain_calls_time_limits_and_errors` |
| A whole body has `head_timeout` | `the_body_times_out`, `futures_have_the_plain_calls_time_limits_and_errors`, `a_streamed_body_times_out_for_each_wait_rather_than_the_whole` |
| A whole body has its limit for each wait, or a streamed one for the whole (two bugs) | `a_streamed_body_times_out_for_each_wait_rather_than_the_whole` |
| The answer to a `HEAD` is waited for as if it had a body | `no_body_after_204_or_for_head` |
| `body_timeout` counts from an early head, while the request's body goes | `a_body_that_takes_longer_than_body_timeout_to_send_isnt_cut_by_an_early_head` |
| What comes of a response puts `write_timeout` off | `a_body_whose_windows_stay_shut_times_out_though_the_response_drips`, `an_http2_exchange_has_the_plain_ones_limits` |
| `head_timeout` counts while the request's body goes | `the_heads_time_begins_once_the_request_has_gone` |
| The source's time counts as the server's | `a_source_that_has_nothing_yet_is_waited_for` |
| A request that held its body back doesn't go again | `a_request_goes_again_when_its_connection_ends_while_it_waits` |

Tests of other files still fail under that load, as they did before, and are left as they are, since none of them gives an answer 300 ms or less.
Some count how often a future waits or a timer rings, such as `a_future_dropped_at_any_wait_closes_its_http1_connection_over_tls`, `an_upload_dropped_at_any_wait_never_looks_whole_over_http2` and `a_future_that_waits_has_its_thread_free`.
The others are `what_a_dropped_future_left_in_the_outbox_is_sent_by_those_who_wait`, `a_future_that_nobody_polls_holds_nobody_up`, `a_dropped_future_says_goodbye_over_tls`, `a_future_that_is_dropped_as_it_opens_a_connection_passes_the_turn_on`, `a_source_that_fails_as_the_answer_is_read_fails_the_read` and `tls_records_without_data_hold_no_thread`, whose causes weren't looked for.

## A request's body as it is made (#221)

`Request` holds its body, so an upload had to fit in memory.
`Client::upload(&request, body)` sends one that is made as it goes: a `RequestBody`, from a closure (`stream`), a reader (`reader`) or a `BodySource` (`from_source`), with its length if that is known.
`upload_streaming`, `upload_async` and `upload_streaming_async` are to it what `send`'s variants are to `send`.
`body.rs` has the source and what holds it to its length, `upload.rs` sends over HTTP/1.1 and `h2.rs` over HTTP/2.

### The call and the source

**The body goes with the call, and not into the `Request`.**
A `Request` is sent by reference, any number of times, and can be cloned, and a source is used up.

- *`Request::body_from(source)`* was rejected: the source would sit in a lock, and sending the request twice, or its clone, would be an error at run time, where a body that is moved into the call doesn't compile.
- *One `send` that takes either, by a trait*, was rejected: it saves four names, and each caller reads a bound in place of a signature.
- A `Request` that holds a body too is refused before anything is sent.

**One source for threads and futures, asked with a `Context`.**
`poll_piece` gives `Poll::Pending` when it has nothing yet, and wakes the waker once it has.

- *A source for each kind* was rejected, since over HTTP/2 the source goes into the `StreamingResponse`, which a thread may read though a future asked for it, and the other way round.
- *`keratine`'s own `BodySource`* is within reach, as the client takes `keratine-core` for its framing.
  It was left: its error is an `HttpError`, a server's answer, and its `BodyWaker` is there because the server's workers poll no future, where a source of the client's often waits for one, such as the read of another response, and polls it with the `Context` that it is given.
- **It gives a piece, as the server's does, and doesn't fill a buffer**, since a `FormWriter` gives bytes of its own size, and a source would have to keep what doesn't fit.
  A piece of no bytes is no end but a turn that gave nothing, so a form's loop needn't go round for the step after a file's last read.
- **An error is any `std::error::Error`**, by `?`, and comes to the caller as the text of `ClientError::RequestBody`, since a `ClientError` can be cloned and compared.
- `reader` holds the thread for as long as a read takes, under a future too, which is right for a file and wrong for a socket.

### The length

It is the constructors' first argument, an `Option<u64>`, so that nobody leaves it out unawares: with one the request has a `Content-Length`, and without one it is chunked over HTTP/1.1 (RFC 9112, 7.1), and over HTTP/2 the end of the stream is its end.

**The bytes that complete the length are kept until the source says that they were the last.**
Over HTTP/1.1 a request is whole with its last byte, so once they had gone, a source that then failed, or had more to give, could no longer take it back.
So the piece that makes up the length waits for the source's `None`, and what the server has until then is short of it, or lacks its last chunk or the stream's end.
A length of 0 is complete with the head, so there the head waits.

- *Cutting what is too much, or filling up what is short*, was rejected as it was for `FormWriter`: the server would take another body than was meant for the right one.
- It costs one question more to the source before the last piece goes, and a source that gives its last bytes and is slow to end holds them up.

**What the server sees of a body that went wrong**, by its source, its length, a time limit or a future that was dropped: over HTTP/1.1 the connection's end before the body's, and the connection is closed and never in the pool; over HTTP/2 `RST_STREAM` with `CANCEL`, and the connection goes on, since its streams are framed apart and no other can be read as the rest of this one.
Over TLS a close_notify goes first, which says that nobody on the way cut it, and the body lacks its end all the same.

### When it goes again

As a whole request does ("Kept-alive connections"), but **only while the source has given nothing**.
After that the request fails, a `PUT` too, with the error of the connection, or `H2Error::Refused`, of which `is_retryable()` still says that the server didn't act on it.

- *Never* was rejected, since a server that refuses the stream at its head, or has closed a kept connection, often says so before a slow source has given anything.
- *A source that can start over* was rejected: whoever can open the file again can call again, with one line, and a trait for it would have the client decide how often a gigabyte goes.
- *Keeping the first piece*, to send it again, was rejected: it would help a body of one piece alone, which fits in memory.

**So the head goes first, and the source is asked once it has gone**, and once the client has looked whether the server said something.
A slow source's server knows what is coming meanwhile, and can refuse it.
It costs a packet, and with it Nagle's algorithm would have held the next small part until the server had acknowledged the head, so the client's sockets have `TCP_NODELAY` now, for every request: each write is a whole part already.

### An early answer

A server may answer before it has the body, as with a 413, a 401 or a redirect.
The client listens as it sends, before each question to the source and while it waits for the source or for room in the socket, and the answer reaches the caller.

- **A status of 300 or more ends the body.**
  The source isn't asked again, and the answer is read.
  RFC 9112 (9.5) has a client stop at an answer that says the server doesn't want the body; curl stops at 300, and Go's HTTP/2 client above 299.
- **After any other the body goes on**, since a server may answer from what it has read so far.
  Over HTTP/2 the answer is taken meanwhile, as for a whole body ("Streams from several threads" in `http2.md`), and an answer that has ended ends the body too.
  Over HTTP/1.1 only its head is, and the rest waits until the body has gone, so a server that sends back all that it reads runs into `write_timeout` there once the sockets are full; it does with `send` too, and such a server is met over HTTP/2.
- **The connection** of a request that didn't go whole is closed over HTTP/1.1 once the answer has been read, since the server would take the next request for the rest of the body.
  If the body had gone whole, it is kept as any other.
  Over HTTP/2 the stream is reset, and the connection goes on.

*Reading the answer to its end only after the body has gone*, as `send` does over HTTP/1.1, was rejected for a source: it may have no end, or be far slower than the refusal.
`send` is as it was.

### Time, memory and threads

- **`write_timeout` bounds each wait for the server to take more**, and nothing bounds a source, whose time is the program's own: a plain call waits for as long as its source has nothing, and a future can be dropped.
  Such a wait ends by itself if the server answers or its connection ends.
- **A source is asked once its last piece has gone to the socket, and over HTTP/2 once the windows have room**, so a body takes the memory of a piece or two and of the connection.
- **A source is called with no lock held**, and dropped with none, since that is the program's code, which may read another stream of the same connection.
- **A future whose source always has more gives its thread back** once in 256 KiB, by a `kera_async::Budget` of the body's own (`async.md`, "Bytes that are always there: a budget for reads (#215)"), whether the server takes the bytes as fast or the pieces are empty.
- **A thread that waits for a source looks at the server each 50 ms**, as those that wait on an HTTP/2 connection do, since std has no wait for a socket and a waker at once; the source's waker ends the wait at once.
  One that waits for room in an HTTP/1.1 socket does the same, by a shorter timeout for that write.

### What the tests look for

All of it is proved memory safe, with no contract, no answer by hand, no `unproved` and no `axioms`, and `upload_tests.rs` asks by a thread and by a future over both protocols, of servers that tell what they got: what was sent and how it was framed, each way in which a body goes wrong, when the source is asked, when a request goes again, early answers, and a future dropped at each of its waits.
`keratine-tls` has a body of 12 MB, and one that fails, over TLS and in cleartext, to `App::upload`'s sinks.
Bugs were planted, one at a time with the crate unproved:

| Bug | Refused by |
|---|---|
| The piece that completes the length goes at once | `a_body_whose_source_fails_never_looks_whole` and two more |
| A head that says there is no body goes at once | the same, and `a_body_of_another_length_than_was_said_never_looks_whole` |
| A shorter body, or a longer one, is taken for whole (two bugs) | `a_body_of_another_length_than_was_said_never_looks_whole` |
| A piece of no bytes is a chunk | `a_body_goes_with_the_length_that_was_said_or_without`, `keratines_server_takes_what_is_made` |
| A request goes again though its source has begun, or never does (two bugs) | `a_request_goes_again_only_while_its_source_is_untouched` |
| The connection of a request that didn't go whole is kept | `a_refusal_that_comes_early_is_returned_and_ends_the_body`, `a_refusal_is_heard_while_the_source_has_nothing` |
| Over HTTP/1.1 nobody listens until the body has gone | the same two and four more |
| A future over HTTP/1.1 waits for room, or for its source, and not for an answer (two bugs) | `a_refusal_that_comes_early_is_returned_and_ends_the_body` for the first, `a_refusal_is_heard_while_the_source_has_nothing` and three more for the second |
| Over HTTP/2 nobody listens before a question to the source, or none does once the answer's head has come (two bugs) | `a_connection_that_ends_ends_an_upload_whose_source_has_nothing`, `a_body_and_an_answer_made_of_it_go_at_once_over_http2`, and four more for the first |
| No status ends a body, or 200 does (two bugs) | `a_refusal_that_comes_early_is_returned_and_ends_the_body` and two more for the first, `an_answer_that_is_no_refusal_lets_the_body_go_on` and three more for the second |
| A source is asked at a shut window | `a_source_is_asked_only_when_the_windows_have_room` |
| A source's waker isn't the future's, over either protocol (two bugs) | `a_source_that_has_nothing_yet_is_waited_for` and four more |
| A future counts nothing that its source made, over either protocol (two bugs) | `a_source_that_never_waits_gives_a_futures_thread_back` |
| `write_timeout` begins again at each look | `a_server_that_takes_nothing_ends_the_request_at_write_timeout`, which waits for ever |
| A source outlives its body, or is dropped with the connection's lock held (two bugs) | `a_body_and_an_answer_made_of_it_go_at_once_over_http2` for the first, `a_source_that_holds_another_stream_of_the_connection_is_dropped_with_no_lock_held` for the second |
| Nagle's algorithm is on | `small_parts_dont_wait_until_the_server_has_acknowledged_the_last` |

One makes no test fail: the time that a source took counts against `write_timeout` for its next piece, which shows only if another stream takes the connection's window in between.
Two bugs of the first draft were found by reading it, and got a test each, which failed before the repair: a future that spun while another request's bytes filled the socket (`a_full_socket_that_another_request_filled_is_waited_for_with_the_thread_free`), and one that never ended once its connection had failed (`a_connection_that_ends_ends_an_upload_whose_source_has_nothing`).
`upload_tests.rs` ran ten times with 16 tests at once, and twice on two processors beside three busy loops, without a failure.

**Measured** on 27 December 2026: `bazel run //keratine-client:upload` sent a form with a file of 64 MiB to `example-stream`'s `/form-sha256` in a control group of 16 MiB, by a thread and by a future, with a length and without: over HTTP/1.1 with at most 1.4 MB resident, and over HTTP/2 and TLS with at most 4.2 MB, and each answer was the file's hash ("A form larger than the client's memory, sent as it is made (#221)" in `load.md`).
`example-stream` serves HTTPS for it, with `--cert` and `--key`, since the client speaks HTTP/2 over TLS alone.

On the same day it sent that form to nginx 1.31.11 in Docker, over HTTP/1.1 and over HTTP/2 and TLS, in the same four ways.
Where `client_max_body_size` was 1 MiB, it got nginx's 413 within 12 ms each time, by the length at the head and by the bytes that came of a body with none; where nginx answers 307 at once it got that; and where nginx passed the body on, all of its 67,109,192 bytes had come, by nginx's own count.
`bazel run //keratine-client:live_check` and those of `keratine-libsql` and `keratine-migrate` against `sqld`, which use the client, still passed.

A server that refuses by the head alone can do so before any of the body is sent, if the request asks: "A body that waits until it is wanted (#226)".

## A body that waits until it is wanted (#226)

A request with `Expect: 100-continue` sends its head alone, and its body once the server has said 100 (Continue), or once `ClientConfig::continue_timeout`, 1 second, has passed (RFC 9110, 10.1.1).
So a server that refuses at the head, as with a 401 or a 413, gets none of the body, and the source of an `upload` isn't asked and could be sent again.
Until #226 the field was sent as any other, and nothing waited.

### Who asks

**The caller, by the field on the request**, as with Go's `net/http`.
Whoever builds the request knows whether it may be refused, such as the first one with a token, and what its body costs to make; the client knows only how long the body is.

- *The client by itself, for a long body or one of unknown length*, was rejected.
  curl 8.18.0 does so, for over 1 MiB (`EXPECT_100_THRESHOLD`, `lib/http.h`) or an unknown length, and over HTTP/1.1 alone (`addexpect`, `lib/http.c`).
  Each `upload` to a server that doesn't know the field would then take a second longer, and any other a round trip, with nothing in the program to say why, and it would need a switch to turn it off.
- *A method or an option of its own beside the field* was rejected: it would say the same thing twice, and what the field alone does would still have to be settled.
- **`100-continue` in any case, and nothing else in the field**, is what counts, as Keratine's server reads it.
  Another expectation is sent as it is, and nothing waits.
- **A request with no content doesn't carry the field**, though the caller put it there: a client must not expect a 100 for one (RFC 9110, 10.1.1), and Keratine's server says none, so the wait would be for nothing.
  That is a request with no body, and an `upload` whose length is said to be 0.

**`send` takes part**, though nothing of a body in memory is used up: the field would otherwise mean one thing in `upload` and another in `send`, and the bytes are saved.
Nothing but the field has a request wait, so those that `keratine-libsql` and `kera-otlp` send are as they were.
From the field on, `send` treats the body as `upload` does, so an answer of 300 or more ends it later, too; without the field `send` is as it was.
Over HTTP/1.1 it hands its body to the code that sends a made one, as a copy, since a source owns what it gives: such a request holds its body twice while it is sent.

### How long

**1 second, from when the head has gone to the socket.**
Both clients that servers meet most wait that long, and count from there: curl by `CURLOPT_EXPECT_100_TIMEOUT_MS`, 1000 by default, and Go by `DefaultTransport`'s `ExpectContinueTimeout` (`net/http/transport.go`, Go 1.27.5).
It is several round trips to the far side of the world, so a server that knows the field answers in time unless it is slow to decide, and one that doesn't costs its caller a second.

- *Waiting for as long as `head_timeout`* was rejected: RFC 9110 has a client not wait indefinitely, since an HTTP/1.0 server on the way can't pass a 100 on, and half a minute for each upload to such a server is as good as that.
- *Remembering which origins said nothing* was rejected for now, as state that one slow answer would set wrong, for a caller that can leave the field out.
- 0 sends the field and doesn't wait, as in Go.
- None of the other limits counts meanwhile: `write_timeout` begins when the body may go.

### What ends the wait

| What comes | What happens |
|---|---|
| 100 | The body goes |
| Another interim answer, such as 103 | The wait goes on, as it says nothing of the body |
| 300 or more | The body is over, with nothing taken from its source ("An early answer") |
| 417 | The request goes again without the field, once |
| 200 to 299 | The body goes, at once |
| The connection's end, or HTTP/2's refusal of the stream | The request goes again where `send`'s would, since its source is untouched ("When it goes again") |
| Nothing | The body goes at the limit |

- **A 417 is no answer to the request**, but says that a server on the way doesn't do what the field asks for (RFC 9110, 10.1.1 and 15.5.18), so the request goes again whatever its method, as curl has it.
  Go gives the 417 to the caller.
  One that comes once something was taken from the source is the caller's, and so is one to the request without the field.
- **A 2xx in place of the 100 lets the body go.**
  By the RFC it says that the head was enough.
  But a server that answers and then reads the body sends no 100 after its answer, as Go's over HTTP/2 doesn't (`internal/http2/server.go`: "Don't send a 100-continue response if we've already sent headers"), and to end the body there would give the caller a 200 for an upload that was cut.
  A body that wasn't wanted costs its bytes alone, and it is what #221 does with such an answer at any other time.
- A 100 that nobody asked for, or that comes once the body has begun, changes nothing.
- **Over HTTP/1.1 the connection is closed after a refusal**, as after every request that didn't go whole: the head announced a body, and the server may take what comes next for it.
  Over HTTP/2 the stream is reset and the connection goes on.

`kera-h2` skipped every interim head, so `Progress::continues` is new there: a poll says once that a 100 has come.
The rest is `Hold` in `upload.rs`, which both protocols ask whether the body may go; a thread and a future wait for the socket as they do for anything else, and a waiting future leaves its thread free.
No error is new: a wait that ran out isn't one, so `ClientError` and `Phase` are as they were.

### What the tests look for

`continue_tests.rs` asks by a thread and by a future over both protocols, with a body that is made and one in memory, and all of it is proved memory safe with no contract and no answer by hand.
A client that would wait for 40 seconds shows what ended a wait, and one that waits for 300 ms that the wait's own end does.
Bugs were planted, one at a time with the crate unproved:

| Bug | Refused by |
|---|---|
| The body isn't held back, over HTTP/1.1 or HTTP/2 (two bugs) | `a_source_is_not_asked_when_the_server_refuses_at_the_head` and nine more, or ten |
| Over HTTP/1.1 a body in memory isn't | `a_body_in_memory_is_not_sent_when_the_server_refuses_at_the_head` and three more |
| The 100 ends no wait, over either (two bugs) | `a_source_is_asked_once_the_server_says_100_and_not_before` and three more |
| A 103 ends it, over either (two bugs) | the same, and `a_wait_of_nothing_asks_and_a_wait_without_end_ends_by_the_100` |
| Its limit ends no wait, over either (two bugs) | `a_source_is_asked_after_the_limit_when_the_server_says_nothing` and four more |
| A 200 ends no wait, over either (two bugs) | `an_answer_that_is_no_refusal_lets_the_body_go_without_a_100` |
| A thread, or a future, waits for the time alone over HTTP/1.1 (two bugs) | `a_source_is_not_asked_when_the_server_refuses_at_the_head` |
| `kera-h2` doesn't count a 100 as something new | `a_source_is_asked_once_the_server_says_100_and_not_before` and three more |
| A future over HTTP/2 waits for a window that is open already | `a_future_that_waits_has_its_thread_free` and nine more |
| A 417 is the answer, over either (two bugs) | `a_417_has_the_request_go_again_without_the_field` and one more |
| The request goes again after a 417 though its source has begun | `a_417_that_comes_after_the_source_was_asked_is_the_answer` |
| It goes again with the field | `a_417_has_the_request_go_again_without_the_field` and one more |
| A request with no content has the field | `a_request_with_no_content_or_no_such_field_waits_for_nothing` |
| Over HTTP/2 a refusal ends no body that is in memory | `a_body_in_memory_is_not_sent_when_the_server_refuses_at_the_head` |

The last of them passed at first, since the test's server took no note of what came after its refusal.
`continue_tests.rs` and `upload_tests.rs` ran six times with 24 tests at once on two processors beside eight busy loops, without a failure.

Over Keratine's own server, a handler's 403 and a route's 413 leave the source unasked.
So do its 404 for a path that no route has and its 405, whatever the body's length, since #232 (`requests.md`, "A body that no route takes"); until then the server said 100 there and answered once the body had come, or with a 413 for one past `max_body_bytes`, as in the table below.

**Against real servers**, on 27 December 2026, `//keratine-client:upload` with `--expect` sent a form with a file of 64 MiB, by a thread and by a future:

| Server | What came |
|---|---|
| nginx 1.31.11 with `client_max_body_size` at 1 MiB, over HTTP/1.1, and over HTTP/2 and TLS | Its 413 with 0 bytes read of the file, where 64 KiB to 2.6 MiB had been read without the field |
| Go 1.27.5's `net/http` with a handler that answers 401, over both | The 401 with 0 bytes read, where 64 to 192 KiB had been |
| nginx passing the body on, and Go reading it, over both | All 67,109,190 bytes, after their 100 |
| Go answering 200 before it reads, over HTTP/2 | All of it, with no 100 |
| The same over HTTP/1.1 | Go's 200, and its connection's end: once it has answered without a 100, it reads no body there |
| A server that says nothing, over HTTP/1.1 | All of it, the first byte 1,001 and 1,045 ms after the head; curl's came after 1,001 |
| `example-stream`, over both | The file's hash; and on a path with no route its 413 for a body past `max_body_bytes`, with 0 bytes read |

`bazel run //keratine-client:live_check` passed, and so did those of `keratine-libsql` and `keratine-migrate` against `sqld` 0.24.33, which use the client.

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
