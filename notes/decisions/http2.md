# Decisions: HTTP/2, `kera-h2` and the client

One part of the decisions; `notes/decisions.md` lists the others.
HPACK, which `kera-h2` takes, is in `hpack.md`, and the server's side of HTTP/2 in `http2-server.md`.

## HTTP/2 in the client: `kera-h2` (#29)

`keratine-client` speaks HTTP/2 (RFC 9113) to a server that chooses `h2` by ALPN, and HTTP/1.1 to one that chooses `http/1.1` or nothing.
What it brings: every request to an origin goes over one connection, as streams, so many requests at once to one host pay for one TCP and TLS handshake and don't wait for each other, and services that require HTTP/2, such as gRPC and APNs, can be called.
`ClientConfig::http2` (on by default) offers `h2` before `http/1.1`; turned off, the client offers `http/1.1` alone, as before.
There is no h2c over plain TCP, neither by Upgrade nor with prior knowledge, since a server that wants HTTP/2 almost always has TLS; the tests speak to their servers with prior knowledge through a setting that only tests can reach.

The protocol is a crate of its own, `kera-h2`, beside `kera-hpack`, and it depends on std and `kera-hpack` alone.
It does no I/O: `Connection::receive` takes the bytes that came, `take_output` gives the bytes to send, and `open_stream`, `send_data`, `poll` and `release` are a stream's life.
That keeps the protocol free of sockets, threads and timeouts, which are the client's, and lets the tests drive it frame by frame; a server could take the same frames later.

- **The frame layer is plain Rattle with contracts** (`frame.rt`), since every byte a peer sends passes through it first: the header, the split of a buffer into frames no longer than `SETTINGS_MAX_FRAME_SIZE`, padding and priority, and the payloads of SETTINGS, WINDOW_UPDATE, RST_STREAM, PING, GOAWAY and PRIORITY.
  "What is proved about HTTP/2 frames" in `decisions/proofs.md` lists the claims.
- **The stream states and the windows are plain Rattle with contracts too** (`streams.rt`, #46), since every frame on a stream reaches them, and they are where HTTP/2 implementations have been attacked.
  A stream is the client's own, odd and rising; it is half-closed when either side has sent END_STREAM and closed when both have or either has reset it, and a frame that its state doesn't allow is the stream error or the connection error that 5.1 names.
  "What is proved about HTTP/2 frames" in `decisions/proofs.md` lists the claims.
- **The rest is dialect code, checked by tests:** the connection that acts on the states' verdicts and keeps the streams, the response's fields, and the limits below.
  A stream that the client has released or reset may still get frames that were on the way; their field blocks are still decoded, so that HPACK's table stays in step, and their DATA gives the connection's window back.
- **Flow control runs both ways.**
  A request's body goes out as the peer's windows on the connection and the stream allow, in frames that fit its frame size, and waits for WINDOW_UPDATE.
  What the server sends holds the windows until the caller takes it by `poll`, and only then does WINDOW_UPDATE give it back, once half a window has been taken, so a caller that reads slowly stops the server instead of filling memory: a stream holds at most its window, 256 KiB by default, and the connection 1 MiB.
  `poll_held` takes the data without giving it back, and `consume` gives back what the caller has since used, so that data a caller holds unread still holds the window (#44); `poll` is the two at once.
- **A response is read as the HTTP/1.1 parser reads one** (8.1 to 8.3): `:status` first and once, three digits from 100 to 599 but 101; names that are tokens in lower case; values with no CR, LF or NUL and no space at either end; none of `connection`, `keep-alive`, `proxy-connection`, `transfer-encoding` and `upgrade`, and `te` only as `trailers`; every `content-length` the same decimal number, and the DATA exactly that long, unless the response answers HEAD or is 204 or 304, which may have no DATA.
  Interim 1xx heads are skipped, but that a 100 came is told once, by `Progress::continues`, for a request that waits for one (#226), and trailers are checked by the head's rules, with no pseudo-field at all, not even `:status`; `poll` gives them in `Progress::trailers` in the poll that first gives `ended`, and empty in every other (#43).
  They come with the end because a trailer block has to end the stream, so a caller that reads the body as it comes gets them when it ends.
  A response that breaks any of these is malformed, and its stream is reset with `PROTOCOL_ERROR` while the connection goes on; the request fails with `ClientError::BadResponse`, as an HTTP/1.1 one does.
- **Push is off.**
  The first SETTINGS sends `SETTINGS_ENABLE_PUSH` = 0, and a PUSH_PROMISE ends the connection with `PROTOCOL_ERROR`, since its field block could not be skipped without decoding it.
- **Priority is not used.**
  RFC 9113 deprecates the scheme of RFC 7540 (5.3.2), so PRIORITY frames and HEADERS' priority fields are read past.

Limits against the attacks that HTTP/2 implementations have met:

- **A field block of at most 64 KiB** in HEADERS and its CONTINUATION frames before HPACK reads it, and at most `max_head_bytes` (64 KiB) once decoded, which is also sent as `SETTINGS_MAX_HEADER_LIST_SIZE`; a block past either ends the connection, with `ENHANCE_YOUR_CALM` or `COMPRESSION_ERROR`, since HPACK's table would be lost by skipping it.
  This answers the CONTINUATION flood (CVE-2024-27316 and its kin) and HPACK bombs.
- **At most 1000 frames in a row that carry nothing of a response:** SETTINGS, PING, RST_STREAM, PRIORITY, empty DATA and CONTINUATION, interim heads and frames of unknown types; a head, trailers or DATA with bytes start the count again, and so does DATA with bytes that the client sends (#139).
  Without the last, a long upload was cut once its server had sent 1,000 PINGs in all, as a long download was at the server ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md` says why the flood stays bounded); an upload that waits for a window, and the empty DATA that ends one, start nothing again.
  A flood of SETTINGS or PING, whose acknowledgements would fill the output, of RST_STREAM, or of empty frames, ends the connection with `ENHANCE_YOUR_CALM`.
- **No window passes 2^31 - 1** (6.9.1): a WINDOW_UPDATE that would take the connection's window past it ends the connection, one that would take a stream's resets the stream, and so does a `SETTINGS_INITIAL_WINDOW_SIZE` above it or that would take an open stream's window past it; a WINDOW_UPDATE of 0 is an error too.
- **DATA beyond a window** is `FLOW_CONTROL_ERROR`, for the connection or the stream.
- **The server's limits are kept:** no more streams open at once than its `SETTINGS_MAX_CONCURRENT_STREAMS`, nor than 100 of the client's own, and no header list above its `SETTINGS_MAX_HEADER_LIST_SIZE`.
  Rapid Reset (CVE-2023-44487) is a client's attack on a server, and this client resets a stream only when its caller gives up on it.

### Streams from several threads

A `Client` keeps one HTTP/2 connection per origin, beside its pool of idle HTTP/1.1 connections, and every request to the origin takes a stream of it.
The connection's protocol state and its outbox sit together behind one `Mutex`, so each thread that sends puts its frames there under the lock, in the order that HPACK encoded them, which the peer's decoder needs.
Nobody waits for the server with the lock held, since futures share the connection too and take the lock where a worker polls them (#210; `decisions/async.md`, "The HTTP client's futures (#210)", has what they do).
Reading needs no thread of its own.
A thread that waits for its stream takes the reader's turn if no other thread has it; it waits for bytes with `peek` and without the lock, so that others can send meanwhile, and then reads what came under the lock and hands it to `Connection::receive`, which files each frame under its stream.
That read never waits (#45): it takes what has come, at most 16 reads of 16 KiB, and stops at `WouldBlock`.
Over TLS, part of a record that has come stays in `kera-tls`, which goes on from it at the next read, so the rest of a slow record is waited for with `peek` like any other bytes, and a NewSessionTicket that gives the streams nothing ends the read instead of making it wait under the lock for the record after it.
Part of a record that waits longer than `head_timeout` for the rest fails the connection, as a read that stopped halfway did before.
Writing is the same: what is sent goes to the socket as far as that has room, without waiting, and a thread that leaves something in the outbox takes the writer's turn, and writes it without the lock, until the server has taken nothing for `write_timeout` ("A server that stops taking a request (#230)" in `decisions/client.md`).
Until #210 it wrote with the lock held, and every other request on the connection waited for it.
After each read every waiting thread is woken, looks at its own stream, and takes the reader's turn if it is free; the reader gives it up once its own response is whole.
A thread that waits without the turn looks again every 50 ms at most, for what changes without a read, such as a stream that another thread released.
The socket itself always blocks, and what must not wait says so at each call, by `MSG_DONTWAIT`; before #210 it was made non-blocking around each read and blocking again, two system calls more, and a write by another at that moment would have failed.
The shared value is one concrete type, `Arc<H2Connection>`, so the dialect's lack of `Arc<dyn T>` didn't matter.

A stream that the server refused, by `REFUSED_STREAM` or a GOAWAY below its identifier, is sent again on a new connection whatever its method, since the server didn't act on it (8.7).
One whose connection ended or failed before any of its response came is sent again only if its method is idempotent, as over HTTP/1.1.
Once a stream has ended, its response is the request's answer, whatever has become of the connection (#99).
One turn of reading may take a response's last frame and the connection's end together, as from a server that says GOAWAY, finishes its streams and closes, so the connection's stored failure is looked at only after the stream has been polled and hasn't ended.
Before, the flush after the poll gave that failure in place of the whole response, and a POST that had succeeded was reported as failed.
A failure while the body is being sent looks at the stream first too, and reads once more what has come, as `exchange_head` does over HTTP/1.1, since a server may answer 413 and close while the client writes.
Before, that failure counted as unanswered, so an idempotent request on a kept connection went again although it had been answered.
Over TLS too since #210, whose TLS is `kera_tls::ClientConnection`, which knows nothing of the socket; before, a failed write failed `TlsStream` for reading as well.
Before a request takes an idle HTTP/2 connection, the client reads whatever came while it idled, so a GOAWAY that came then sends the request to a new connection.
That check takes the connection's lock and reads, so the pool's lock is not held meanwhile (#45): under it the client only picks the origin's connections, and drops those of other origins that have failed, gone away or idled too long, which it sees with `try_lock` and no read, skipping any whose lock is held; the origin's own are then checked outside it.
Before, a request to one origin waited on the pool's lock while another origin's connection was being written or read.
When no connection to the origin can take the request and the new one may speak HTTP/2, which means `https` with `http2` on, only one thread opens it (#45): the others wait, within `connect_timeout`, until it is in the pool, and take streams of it.
Before, threads that started at once each opened a connection, which spent a handshake each and split the streams; it was what failed `several_requests_share_one_http2_connection` 4 runs of 5, since its server takes only one connection and the other threads timed out waiting for their heads.
The opener puts its connection in the pool before it ends its turn, and a thread that finds no turn taken looks in the pool again, under the lock that holds the turns, before it takes one; without that second look, a thread that missed the connection in the pool and then found the turn ended opened a second one, and the main test still failed 1 run of 20.
A request that a connection refused, or that failed there before any answer, opens a new connection at once, as before, rather than waiting for another thread's.
If the server chooses HTTP/1.1 instead, the waiting threads open their own, since HTTP/1.1 needs a connection each, and the client remembers the origin, among the latest 64, so that its next requests don't wait for one another's handshakes until a connection to it speaks HTTP/2 again.
The timeouts are those of HTTP/1.1: `head_timeout` for a free stream and then for the head after the request is sent, `write_timeout` for each wait for a window while sending, and `body_timeout` for the body, from its head or from the end of the request if that is later; a stream whose time runs out is reset with `CANCEL`, and the connection goes on.
`max_body_bytes` resets a stream whose body grows past it.

A response may start before the request's body has gone, as from a server that transforms or proxies what it reads (RFC 9113, 8.1), so one loop sends the body and takes the response (#106).
Each turn takes what came, sends what the windows allow, and waits for either; it ends when the response has ended, which leaves the rest of the body unsent and resets the stream with `CANCEL`, or when the stream or the connection has failed.
Before, the head's coming ended the sending for good if the window was empty at that moment, and the request timed out.
The response's data is taken, and its windows given back, while the body is still being sent: a server that echoes as it reads stops reading once its answer has spent the client's 256 KiB, and both sides would wait.
`max_body_bytes` bounds what is held meanwhile, as it does after the request.
In time, a wait while the body is being sent lasts `write_timeout`, and only sending more of the body starts it again, so a server that drips its response and never opens the window can't hold the request longer.

`send_streaming` returns at the head whether or not the body has gone, and the rest of the body, copied into `H2Body`, is sent by the reads of the response, each of which sends what the windows allow when it has to wait or takes more.
A caller that reads to the end therefore sends all that the server takes, with one stream's window of memory for the response, however long both are, and `body_timeout` bounds each wait for either.
A caller that drops the response, or doesn't read it, leaves the body unsent; the stream is reset with `CANCEL`, as a dropped body's is anyway.
Sending the body whole before returning was rejected: the response's data would have to be held meanwhile without a bound, since `max_body_bytes` doesn't bound a streamed body, or be left to hold the window, which is the wait of both sides again.
A thread that sends the rest was rejected as a reader thread was, below.
A body that is made as it is sent (#221) goes the same way, with its source in the `H2Body` in place of the rest; "A request's body as it is made (#221)" in `client.md` says when that is asked.

A body read as it comes, by `send_streaming` (#44), keeps its stream after the call returns, in an `H2Body` that holds the `Arc<H2Connection>` and the stream's identifier.
Each read that finds nothing left of what came takes the lock, gives back what the caller has read, waits as any thread does, taking the reader's turn if it is free, takes what came with `poll_held`, and lets the lock go; the lock is never held between reads, so a caller that reads slowly holds nothing of the connection but its stream's window, and the other streams go on.
What the caller reads goes back to the windows each 32 KiB rather than at each read, which would take the lock each time, and `kera_h2` sends WINDOW_UPDATE once half a window has come back, so a caller that keeps up keeps the server sending.
Giving the window back when the data is taken from the stream, as `send` does, was rejected for a streamed body: the server could then send a second window while the caller still held the first, so a slow reader would hold two windows, not one.
Data held unread holds the connection's window as well, so four readers that stop at once fill its 1 MiB and the connection's other streams wait for them; giving the connection's window back as data comes, and holding only the streams', was left out, since the connection's window is what bounds the streams together, to 1 MiB rather than 256 KiB for each of up to 100.
A body dropped before its end resets its stream with `CANCEL`, and gives back what it held, and the connection goes on; once the stream ends, it is released at once, with what is left of the data the caller's.
The stream frames the body, so `framing()` is `Length` of a `content-length` that `kera_h2` holds the DATA to, `UntilClose` without one, or `Empty`.

What a caller gets of a stream that the server reset (#186) is what came before the reset, and then the error, `H2Error::Reset` with the server's code, at every read after that.
Before, `on_rst_stream` dropped what the caller hadn't taken and `poll` gave the failure first, so a server that sent a piece and then failed gave its client the piece or not by whether a read fell between the two frames.
Now the stream keeps its head and data beside its failure, and `poll` and `poll_held` give them first, with `ended` false even if the server had ended its response, since the reset says that something went wrong with it.
A connection that fails, by the server's GOAWAY with an error or by a frame that breaks the protocol, fails its streams the same way: what each had comes first.
Where the socket ends or fails, no stream has a failure of its own, and `H2Body::fetch` already took what the stream had before it looked at the connection's failure.
`send_streaming` that finds the head, data and the reset in one read returns the head, then the piece, and then the error, and with no data the head and then the error: it is what a caller gets when the frames come apart, and what HTTP/1.1 gives before `BodyCut`.
The error at once was rejected there, since the status is worth having and the same response would again end in one of two ways by chance.
Two kinds of failure are still given at once, and drop what came:

- `Refused` says that the server didn't act on the request, which goes again on another connection, so nothing of this stream is an answer.
- `Malformed` and `ResetHere` are this side's resets of a response that broke the protocol, which a client must not accept (8.1.1); of such a body the caller has what it read before the fault was found, as before.

`send` gives the error and no body, as before.
One thing changed for it: a head that came in one read with the reset now counts as an answer, as one that came earlier did, so an idempotent request on a kept connection isn't sent again after it.
What the caller hasn't taken of a stream that was reset still holds the connection's window, and is given back once: when `poll` takes it, by `consume` after `poll_held`, or when the stream is released with it untaken.
A frame that comes on the stream after the reset is answered with `STREAM_CLOSED` as before, and takes nothing from the caller.
A `failure` that dropped the head and the data as it was set, beside a second one that waited for them, was rejected for one function, `Stream::failure_now`, that says which failures wait.

A connection that no pool holds, because the client keeps no connections or has gone, is closed by the body when its stream ends, which it knows by being the connection's last `Arc`.

For the pool, a connection is idle while it holds no stream (#55).
A stream is held from `open_stream` until the client releases it, whatever its state, and `kera_h2::Connection::held_streams` counts those; `is_usable`, `has_ended` and `is_idle` read that count, and `idle_since` marks when the last held stream was released.
Opening a stream doesn't touch `idle_since`, since a held stream keeps the connection from being idle whatever the time says.
`active_streams`, which counts the streams that are open or half-closed in RFC 9113's sense (5.1), stays for the server's `SETTINGS_MAX_CONCURRENT_STREAMS`, which counts the same.
Before, the pool read `active_streams`, so a stream that had closed in the protocol while its caller still held it didn't count: a response that came whole before `send_streaming`'s body read it, or one that the server reset.
Once another request had read that stream's end in, and `idle_timeout` had passed since a release, the sweep for another origin dropped the connection and closed it, and a request to its own origin turned it down and closed it, while the caller still held the body.
The issue's account held with two corrections.
A connection idle past `idle_timeout` takes no new stream, since `is_usable` turns it down first, so the time that counted ran from the last release before the stream was opened, at most `idle_timeout` before, or from the release of another stream after it.
And the stream's end has to be read in by another thread, or by `is_usable` for a request to the same origin, since the sweep reads nothing and the holder's own read releases the stream as it takes the end.
Data already taken in was still delivered after the close, as #44 and #46 had seen, so what was lost was the connection, and the next request paid a new one.
Setting `idle_since` in `open_stream` and keeping `active_streams` was rejected: a stream held longer than `idle_timeout` after its end would still have looked idle.

The tests run in `kera-h2` against frames written by hand: a response in pieces, padded frames, interim heads and trailers, trailers given once and with the end, a trailer block past the list limit, SETTINGS and PING answered, and each refusal above, from a first frame other than SETTINGS to a window that would pass 2^31 - 1; and in `keratine-client` against a server on the loopback that speaks HTTP/2 with kera-hpack and kera-h2's writers.
Its main test sends four requests from four threads, a POST among them, to a server that answers none until all four have come on its one connection, then sends the heads, and then each body in two halves with the streams' frames interleaved; each thread gets its own body, the server saw streams 1, 3, 5 and 7 and no second connection, and the client holds one HTTP/2 connection.
Two tests are about the sharing (#45): one sends a 32 MiB body to a server that grants the window and then reads nothing, so the write blocks under its connection's lock for `write_timeout`, and a request to another origin meanwhile has to finish in under a second, which it didn't before; and one walks the bookkeeping of who opens an origin's connection.
`kera-tls` has a test of its own for the read that stops, which replays RFC 8448's trace with `WouldBlock` in the middle of the NewSessionTicket, after it, and in the middle of the data record, and reads the data whole; before #45 the first `WouldBlock` failed the stream.
No test in `keratine-client` shows the TLS read leaving the lock, since its servers speak h2c and there is no TLS server to test against, over which a plain read never waited; the live check runs it over TLS.
Two tests hold a stream of `send_streaming` past an `idle_timeout` of 200 ms after a request to the same origin has read in its end, in one, or the server's reset, in the other, and then send a request to another origin, whose sweep would drop the connection, and one to the stream's own; before #55 both failed with the pool down to the other origin's connection, and now the body reads whole, or gives the reset, and the stream's origin keeps its one connection.
Five tests are about the end that comes with the answer (#99): a server writes a whole response and a GOAWAY and ends the connection, for `send` and for `send_streaming`, 20 times each, since the two have to be read in one turn; and a server answers a PUT of 32 MiB on a kept connection with 413 and closes, with the windows spent, with the windows opened in the same write, and with the body unread while the client writes, and the client gets the 413 and opens no second connection.
All five failed before the change, the last two PUTs by going again.
Five more are about a head that comes before the body has gone (#106), four of them against a server that sends `200` at once, echoes the body as it reads it, and opens the client's window only for what it has echoed.
`send` and `send_streaming` each get 200,000 bytes and 2 MiB back whole, the second past the 256 KiB that the response may hold, a streamed response dropped with most of its request unsent leaves the connection to the next request, a `max_body_bytes` of 64 KiB refuses the echo while it is being sent, and a body that takes 650 ms to send isn't cut by a `body_timeout` of 300 ms.
The fifth server never opens the window and drips its response, a byte each 50 ms, and the request times out at `write_timeout`.
All five failed before the change.
Tests in both crates put a head, data and the reset, or a GOAWAY with an error, in one read (#186), and get the data and then the error; one in `kera-h2` lets go of such data in each of four ways and sees the connection's window given back once, with another stream's data held so that a second time would show.
Others send a second request over the first one's connection with a body of 100,000 bytes, more than a stream's first window, which waits for the server's WINDOW_UPDATEs; fail one request with a body shorter than its `content-length` and another with `transfer-encoding` while a third goes on over the same connection; and send a POST again on a new connection after `REFUSED_STREAM` and GOAWAY.

On 20 December 2026, `bazel run //keratine-client:live_check -- http://example.com/ https://www.google.com/ https://github.com/ https://example.com/ https://www.google.com/robots.txt` fetched every `https` URL over HTTP/2, each twice and then four times at once, and the four shared the origin's one connection: `www.google.com` (91,144 bytes in 441 ms on a new connection, then 155 ms on the kept one), `github.com` (532,987 bytes, past a stream's 256 KiB window, in 158 ms and then 83 ms), `example.com`, and Google's `robots.txt`; `http://example.com/` came over HTTP/1.1, as before.
On 20 December 2026, after #45, the same run fetched each `https` URL four times at once on a new client as well, which had no connection yet: each origin got one HTTP/2 connection, which one fetch opened and the other three took, at 430 to 489 ms for `www.google.com` and 180 ms for `github.com`.
On 22 December 2026, after #99, #106 and #103, both runs passed again, each `https` fetch over HTTP/2; they send no request bodies, so #106 is checked by the tests on the loopback alone.
On 25 December 2026, after #186, `bazel run //keratine-client:live_check` passed again, with `www.google.com` over HTTP/2; no live server resets a stream for it, so #186 is checked by the tests on the loopback alone.

Left out, for now:

- h2c, by Upgrade or by prior knowledge, outside the tests.
- Server push, and the priority scheme of RFC 9218.
- Contracts on the connection that acts on the states' verdicts; it keeps HPACK's decoder, the streams' bodies and the field checks, and is dialect code with tests over proved frames, states and windows.
- CONNECT, and the extended CONNECT of RFC 8441.
- A server side, which came with #36 ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`).
- HTTP/3, which needs QUIC over UDP, a transport of its own.

Rejected:

- A reader thread per connection, which every client would carry, and which could not read while a writer holds the same TLS stream: `kera-tls`'s stream has one record layer for both ways, and splitting it would change the code that the constant-time listing reads.
- A lock for reading apart from the lock for writing, with each thread blocked in a read: HPACK and the windows are shared by both ways, so the reader needs the protocol state under the same lock, and a reader blocked in the socket would hold it.
- Reading with a short timeout to let writers in: until #45 a timeout in the middle of a TLS record left `kera-tls` failed, and it is still a wait under the lock; the read is non-blocking now, which waits for nothing, and `kera-tls` keeps part of a record across it.
- Gathering whole TLS records off the socket outside the lock and handing them in: `kera-tls` would still go on to read the record after a NewSessionTicket, so it had to learn to stop at `WouldBlock` anyway, and with that the gathering bought nothing.
- Deduplicating after the fact, as Go's client does, by closing a second HTTP/2 connection to an origin once it is open: it still spends the handshake, and a server that takes one connection at a time, as the tests' does, leaves the second waiting.
- Opening a second connection when the first has as many streams as the server allows; the request waits for a free stream instead, within its `head_timeout`.

### The states and the windows in plain Rattle (#46)

`streams.rt` holds the states as an enum of seven, with 5.1's closed split three ways by how the stream closed, since that decides what may still come on it: `Ended` takes the WINDOW_UPDATE and RST_STREAM that 5.1 lets come late and refuses DATA, `Cancelled` ignores everything, as 5.1 says of a stream after this side's RST_STREAM, and `ResetByPeer` refuses all but RST_STREAM with `STREAM_CLOSED`.
`receive` is a table from a state and a frame to a verdict, and `connection.rs` asks it about every DATA, HEADERS, RST_STREAM and WINDOW_UPDATE on a stream before it looks at the frame's content.
The windows are two types, `SendWindow` and `ReceiveWindow`, whose fields only `streams.rt` changes, so their invariants hold of every window the connection has.
A sending window is an `i64` that a smaller `SETTINGS_INITIAL_WINDOW_SIZE` may take below zero (6.9.2); it keeps its initial size beside it, since its bound from below is that size less 2^31 - 1, which is what keeps the sum in `resize` from overflowing.
A receiving window keeps what waits to be announced beside it and the window this side gave, so `give_back` can give back no more than came, whatever count the caller passes.

Three things behave differently from before, each as RFC 9113 says:

- A `consume` of more than `poll_held` took gave the excess to the windows: before, a WINDOW_UPDATE could announce up to 2^32 - 1 bytes, more than a window may hold, which the peer has to treat as `FLOW_CONTROL_ERROR`; now the windows take back only what came.
  `keratine-client` gives back what it took, so its requests saw no difference.
- A frame other than RST_STREAM on a stream that the peer reset was ignored; now it is answered with RST_STREAM `STREAM_CLOSED`, as 5.1 says, and what comes after that is ignored.
- A RST_STREAM with an error code on a stream that both sides had ended failed the stream, and the caller lost a response that had come whole; now it is ignored, as 5.1 lets it come late.

On 20 December 2026, after #46, `bazel run //keratine-client:live_check` and the same with `-- https://github.com/ https://example.com/` passed: every `https` fetch came over HTTP/2, `github.com`'s 533,100 bytes, past a stream's 256 KiB window, each time, alone and four at once over one connection.

Rejected:

- The whole connection in plain Rattle: it holds HPACK's decoder, the streams' bodies in a `Vec`, and the response's field checks, whose contracts would mostly restate the code; the states and windows are the part whose claims a reader can't see at a glance.
- The table as one function in `specs/` with a contract that `receive` equals it: a spec written as a copy of the code would agree with a bug copied into both; named clauses, one rule of 5.1 each, say which rule a bug breaks.
- Refusing a `consume` of more than was taken with an error, or a panic: the count is the caller's bookkeeping, not the peer's input, and giving back no more than came is safe whatever the count.
