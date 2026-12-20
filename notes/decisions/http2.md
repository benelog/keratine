# Decisions: HTTP/2

One part of the decisions; `notes/decisions.md` lists the others.

## HPACK: `kera-hpack` (#28)

HTTP/2 compresses header fields with HPACK (RFC 7541), and whatever a peer sends passes through its decoder.
HPACK depends on nothing in HTTP/2's framing and is the part with the most state, so it is a crate of its own that depends on std alone, as the other `kera-*` crates do, and `keratine-client` (#29) and any later server take it from there.
What a peer sends is read by plain Rattle with contracts, as the HTTP/1.1 head parser is; "What is proved about HPACK" in `decisions/proofs.md` lists the claims.

The decoder:

- **One `Decoder` for each direction of a connection.**
  The dynamic table lasts from block to block, so the decoder keeps it, and every block of the connection passes through it in order.
- **An error ends the decoder.**
  A block that fails may have changed the table already, and HTTP/2 ends the connection with `COMPRESSION_ERROR` anyway, so every later block is refused with `HpackError::Failed` instead of being read against a table that the peer doesn't have.
- **The table's limit is the decoder's `SETTINGS_HEADER_TABLE_SIZE`.**
  `set_max_table_size` takes it once the peer has acknowledged it; a size update above it is refused (RFC 7541, 6.3).
  If it falls below the table's capacity, the table shrinks at once, and the next block has to start with a size update (4.2), or it is refused.
  A size update after a field is refused too.
  No limit is above 2^32 - 1, the largest value that SETTINGS can carry, so a table's size can't overflow.
- **The dynamic table is a ring buffer, std's `VecDeque` (#42).**
  RFC 7541, 2.3.2 describes the table as a FIFO: an entry is added at one end and evicted from the other, and an index counts from the newest.
  With a `Vec`, evicting the oldest by `remove(0)` moved every other entry, so a peer that made each field evict one, in a table that a server set large, made the decoder do work quadratic in the number of entries.
  `push_back`, `pop_front` and `get` on a `VecDeque` each take constant time, and the library's contracts see it as the list of its elements from the front, as they see a `Vec`, so `fits` and `Names` read the same and were proved again unchanged.
  A test fills a table of 64 KiB with 1771 entries of 37 bytes and adds 4000 in all, so each of the first 1771 is evicted, the oldest first.
- **A limit on the decoded list, 64 KiB until the caller sets one.**
  `set_max_header_list_size` takes `SETTINGS_MAX_HEADER_LIST_SIZE`, counted as HTTP/2 counts it, 32 bytes more than each name and value.
  HTTP/2 has no limit until that setting sets one, but an index of one byte can repeat an entry of 4 KiB, so a decoder without one could be made to hold thousands of times what it was sent.
- **Integers take at most five bytes after their prefix.**
  Five carry 35 bits, more than any `u32` that HTTP/2 can set, and the bound is part of `Integer` in the spec, so no input can overflow the sum.
- **Huffman code is decoded by a check against Appendix B.**
  The code is canonical, so for each length the tables `FIRST`, `COUNT`, `OFFSET` and `SYMBOLS` find the one symbol whose code it could be, and then `next_symbol` checks that symbol's code and length in `CODES` and `LENGTHS`, which are Appendix B as it is printed.
  The proof needs only that check, so the quick lookup needs no proof of its own: a mistake in it could refuse a string, never accept a wrong one.
  All six tables were generated from the RFC's text by a script, and checked against the hpack package for Python.

The encoder is dialect code, since only the program's own fields reach it, and it is proved memory safe only.

- **It starts with no dynamic table and no Huffman code,** which is always correct: each field is an index of the static table or a literal.
  `with_table_size` and `with_huffman` turn each on.
- **A smaller table than the decoder's needs no size update.**
  The encoder only evicts sooner than the decoder, and it only names entries that both still hold, so `with_table_size(256)` writes RFC 7541's C.5 and C.6 byte for byte with a decoder of 4096.
  `set_max_table_size` takes the peer's `SETTINGS_HEADER_TABLE_SIZE`, and the next block starts with the smallest size since the last block, if that was lower, and then the last (4.2).
- **What it writes:** an index where an entry has the name and the value, the lowest index first, so the static table's before the dynamic table's; otherwise the name's lowest index, or a literal name; with incremental indexing, unless the field is sensitive, which is never indexed and never sent as an index.
- **Huffman code where it is no longer than the bytes.**
  C.6.2 codes `307` in three bytes, as long as the literal, so "shorter" would not write the RFC's examples.

Rejected:

- A Huffman decoder by a table of states, 4 or 8 bits at a time, as nghttp2 and h2 do.
  It is faster, but the table would be generated and unproved, and proving it equal to Appendix B takes a lemma about every state.
  Strings in headers are short, and the lookup above takes at most 26 steps a symbol.
- A ring buffer of our own over a `Vec`, with a head and indices modulo its length, as most implementations keep the table.
  Its contracts would see slots and a head, so `Names` would need a lemma from a position in the ring to the k-th newest entry, which `VecDeque` already proves in the library.
- An encoder that picks the table's entries, or Huffman code, by what it saves.
  The decoder has to read every form, and an encoder that always does the same thing is easier to check against the RFC.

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
  Interim 1xx heads are skipped, and trailers are checked by the head's rules, with no pseudo-field at all, not even `:status`; `poll` gives them in `Progress::trailers` in the poll that first gives `ended`, and empty in every other (#43).
  They come with the end because a trailer block has to end the stream, so a caller that reads the body as it comes gets them when it ends.
  A response that breaks any of these is malformed, and its stream is reset with `PROTOCOL_ERROR` while the connection goes on; the request fails with `ClientError::BadResponse`, as an HTTP/1.1 one does.
- **Push is off.**
  The first SETTINGS sends `SETTINGS_ENABLE_PUSH` = 0, and a PUSH_PROMISE ends the connection with `PROTOCOL_ERROR`, since its field block could not be skipped without decoding it.
- **Priority is not used.**
  RFC 9113 deprecates the scheme of RFC 7540 (5.3.2), so PRIORITY frames and HEADERS' priority fields are read past.

Limits against the attacks that HTTP/2 implementations have met:

- **A field block of at most 64 KiB** in HEADERS and its CONTINUATION frames before HPACK reads it, and at most `max_head_bytes` (64 KiB) once decoded, which is also sent as `SETTINGS_MAX_HEADER_LIST_SIZE`; a block past either ends the connection, with `ENHANCE_YOUR_CALM` or `COMPRESSION_ERROR`, since HPACK's table would be lost by skipping it.
  This answers the CONTINUATION flood (CVE-2024-27316 and its kin) and HPACK bombs.
- **At most 1000 frames in a row that carry nothing of a response:** SETTINGS, PING, RST_STREAM, PRIORITY, empty DATA and CONTINUATION, interim heads and frames of unknown types; a head, trailers or DATA with bytes start the count again.
  A flood of SETTINGS or PING, whose acknowledgements would fill the output, of RST_STREAM, or of empty frames, ends the connection with `ENHANCE_YOUR_CALM`.
- **No window passes 2^31 - 1** (6.9.1): a WINDOW_UPDATE that would take the connection's window past it ends the connection, one that would take a stream's resets the stream, and so does a `SETTINGS_INITIAL_WINDOW_SIZE` above it or that would take an open stream's window past it; a WINDOW_UPDATE of 0 is an error too.
- **DATA beyond a window** is `FLOW_CONTROL_ERROR`, for the connection or the stream.
- **The server's limits are kept:** no more streams open at once than its `SETTINGS_MAX_CONCURRENT_STREAMS`, nor than 100 of the client's own, and no header list above its `SETTINGS_MAX_HEADER_LIST_SIZE`.
  Rapid Reset (CVE-2023-44487) is a client's attack on a server, and this client resets a stream only when its caller gives up on it.

### Streams from several threads

A `Client` keeps one HTTP/2 connection per origin, beside its pool of idle HTTP/1.1 connections, and every request to the origin takes a stream of it.
The connection's protocol state and its socket sit together behind one `Mutex`, so each thread that sends writes its frames under the lock, in the order that HPACK encoded them, which the peer's decoder needs.
Reading needs no thread of its own.
A thread that waits for its stream takes the reader's turn if no other thread has it; it waits for bytes on a second handle of the socket (`TcpStream::try_clone`), with `peek` and without the lock, so that other threads can send meanwhile, and then reads what came under the lock and hands it to `Connection::receive`, which files each frame under its stream.
That read never waits (#45): the socket is non-blocking while it runs, so it takes what has come, at most 16 reads of 16 KiB, and stops at `WouldBlock`.
Over TLS, part of a record that has come stays in `kera-tls`, which keeps it across the `WouldBlock` and goes on from it at the next read, so the rest of a slow record is waited for with `peek` like any other bytes, and a NewSessionTicket that gives the streams nothing ends the read instead of making it wait under the lock for the record after it.
Part of a record that waits longer than `head_timeout` for the rest fails the connection, as a read that stopped halfway did before.
After each read every waiting thread is woken, looks at its own stream, and takes the reader's turn if it is free; the reader gives it up once its own response is whole.
A thread that waits without the turn looks again every 50 ms at most, for what changes without a read, such as a stream that another thread released.
The shared value is one concrete type, `Arc<H2Connection>`, so the dialect's lack of `Arc<dyn T>` didn't matter.

A stream that the server refused, by `REFUSED_STREAM` or a GOAWAY below its identifier, is sent again on a new connection whatever its method, since the server didn't act on it (8.7).
One whose connection ended or failed before any of its response came is sent again only if its method is idempotent, as over HTTP/1.1.
Before a request takes an idle HTTP/2 connection, the client reads whatever came while it idled, so a GOAWAY that came then sends the request to a new connection.
That check takes the connection's lock, which a thread writing a large body holds until its write is done, so the pool's lock is not held meanwhile (#45): under it the client only picks the origin's connections, and drops those of other origins that have failed, gone away or idled too long, which it sees with `try_lock` and no read, skipping any whose lock is held; the origin's own are then checked outside it.
Before, a request to one origin waited on the pool's lock while another origin's connection was being written or read.
When no connection to the origin can take the request and the new one may speak HTTP/2, which means `https` with `http2` on, only one thread opens it (#45): the others wait, within `connect_timeout`, until it is in the pool, and take streams of it.
Before, threads that started at once each opened a connection, which spent a handshake each and split the streams; it was what failed `several_requests_share_one_http2_connection` 4 runs of 5, since its server takes only one connection and the other threads timed out waiting for their heads.
The opener puts its connection in the pool before it ends its turn, and a thread that finds no turn taken looks in the pool again, under the lock that holds the turns, before it takes one; without that second look, a thread that missed the connection in the pool and then found the turn ended opened a second one, and the main test still failed 1 run of 20.
A request that a connection refused, or that failed there before any answer, opens a new connection at once, as before, rather than waiting for another thread's.
If the server chooses HTTP/1.1 instead, the waiting threads open their own, since HTTP/1.1 needs a connection each, and the client remembers the origin, among the latest 64, so that its next requests don't wait for one another's handshakes until a connection to it speaks HTTP/2 again.
The timeouts are those of HTTP/1.1: `head_timeout` for a free stream and then for the head after the request is sent, `write_timeout` for each wait for a window while sending, and `body_timeout` for the body; a stream whose time runs out is reset with `CANCEL`, and the connection goes on.
`max_body_bytes` resets a stream whose body grows past it.

A body read as it comes, by `send_streaming` (#44), keeps its stream after the call returns, in an `H2Body` that holds the `Arc<H2Connection>` and the stream's identifier.
Each read that finds nothing left of what came takes the lock, gives back what the caller has read, waits as any thread does, taking the reader's turn if it is free, takes what came with `poll_held`, and lets the lock go; the lock is never held between reads, so a caller that reads slowly holds nothing of the connection but its stream's window, and the other streams go on.
What the caller reads goes back to the windows each 32 KiB rather than at each read, which would take the lock each time, and `kera_h2` sends WINDOW_UPDATE once half a window has come back, so a caller that keeps up keeps the server sending.
Giving the window back when the data is taken from the stream, as `send` does, was rejected for a streamed body: the server could then send a second window while the caller still held the first, so a slow reader would hold two windows, not one.
Data held unread holds the connection's window as well, so four readers that stop at once fill its 1 MiB and the connection's other streams wait for them; giving the connection's window back as data comes, and holding only the streams', was left out, since the connection's window is what bounds the streams together, to 1 MiB rather than 256 KiB for each of up to 100.
A body dropped before its end resets its stream with `CANCEL`, and gives back what it held, and the connection goes on; once the stream ends, it is released at once, with what is left of the data the caller's.
The stream frames the body, so `framing()` is `Length` of a `content-length` that `kera_h2` holds the DATA to, `UntilClose` without one, or `Empty`.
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
Others send a second request over the first one's connection with a body of 100,000 bytes, more than a stream's first window, which waits for the server's WINDOW_UPDATEs; fail one request with a body shorter than its `content-length` and another with `transfer-encoding` while a third goes on over the same connection; and send a POST again on a new connection after `REFUSED_STREAM` and GOAWAY.

On 20 December 2026, `bazel run //keratine-client:live_check -- http://example.com/ https://www.google.com/ https://github.com/ https://example.com/ https://www.google.com/robots.txt` fetched every `https` URL over HTTP/2, each twice and then four times at once, and the four shared the origin's one connection: `www.google.com` (91,144 bytes in 441 ms on a new connection, then 155 ms on the kept one), `github.com` (532,987 bytes, past a stream's 256 KiB window, in 158 ms and then 83 ms), `example.com`, and Google's `robots.txt`; `http://example.com/` came over HTTP/1.1, as before.
On 20 December 2026, after #45, the same run fetched each `https` URL four times at once on a new client as well, which had no connection yet: each origin got one HTTP/2 connection, which one fetch opened and the other three took, at 430 to 489 ms for `www.google.com` and 180 ms for `github.com`.

Left out, for now:

- h2c, by Upgrade or by prior knowledge, outside the tests.
- Server push, and the priority scheme of RFC 9218.
- Contracts on the connection that acts on the states' verdicts; it keeps HPACK's decoder, the streams' bodies and the field checks, and is dialect code with tests over proved frames, states and windows.
- CONNECT, and the extended CONNECT of RFC 8441.
- A server side, which came with #36 ("HTTP/2 in the server: prior knowledge (#36)" below).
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
## HTTP/2 in the server: prior knowledge (#36)

`keratine-core` serves HTTP/2 over cleartext TCP to a client that opens with the 24-byte preface (RFC 9113, 3.3), beside HTTP/1.1 on the same port, when `ServerConfig::http2` is on.
In cleartext it serves what a proxy speaks to the server behind it, such as Envoy, HAProxy with `proto h2` or nginx's `grpc_pass`, and what a gRPC client speaks without TLS.
A browser takes HTTP/2 only over TLS, which `keratine-tls` brought in #39: a connection whose handshake chose `h2` by ALPN comes to this code the same way, its bytes through the TLS layer ("HTTPS: TLS from a crate beside the server (#39)" in `decisions/server.md`).

Who gains: a proxy that multiplexes many clients' requests onto a few connections to the server gets them answered at once instead of one at a time on each connection, and a gRPC client without TLS can call the server.
Who doesn't: a browser, and a client that sends one request at a time, which gets the same answer over HTTP/1.1 in fewer bytes; `notes/load.md` measured the two.

**Off by default.**
HTTP/2 adds a surface that has been attacked many times (Rapid Reset, CONTINUATION floods, HPACK bombs, settings floods), and a server that browsers reach directly gains nothing from it, so an application turns it on when a proxy or a gRPC client in front speaks it.
`example-todo` turns it on, so `curl --http2-prior-knowledge` reaches it.
Over TLS the default is the other way, decided on 20 December 2026 (#39): the TLS port offers `h2` and `http/1.1` by ALPN with no setting, and `keratine_tls::Tls::http2(false)` turns `h2` off for that port.
The two differ because of who chooses: over TLS the client asks for `h2` by ALPN and the server agrees, so only a client that speaks HTTP/2 gets it, and a browser, which gains from it, gets it with nothing set; in cleartext the first bytes choose for any client, with no question asked, which suits a proxy that the operator put there and nothing else.
The limits below hold the same over both.

**The protocol is `kera-h2`'s, fed from bytes.**
`kera_h2::ServerConnection` beside the client's `Connection`, in new modules: `server.rs` takes the bytes that came and gives whole requests as events and the bytes to send, with no socket, thread or clock of its own, so the tests drive it frame by frame and TLS can hand it connections later.
It needed nothing new of `frame.rt` and `write.rs`, which the client's work had already made both sides'.
What a client sends that a server alone reads is plain Rattle with contracts: `rules.rt` (the preface, which identifiers open a stream, a stream's states as a server sees them, the windows' bounds, the settings' ranges) and `request.rt` (a request's head); "What is proved about HTTP/2 requests" in `decisions/proofs.md` lists the claims.
The rest of `server.rs` is dialect code with tests, as the client's `connection.rs` is.

**The protocol is chosen by the first bytes.**
Until a connection's first request, `advance` compares what came with the preface before the HTTP/1.1 parser sees it: while the bytes are the preface's first bytes it waits, once all 24 have come the connection is handed to `h2.rs` with every byte read, and as soon as one differs the bytes go to the HTTP/1.1 parser as before, so no byte is lost and a request of HTTP/1.1 is read as it was.
The parser would otherwise take `PRI * HTTP/2.0` for a request line and answer 505, which is still what it answers with `http2` off.
After a first request over HTTP/1.1 the preface is a request like any other.

**How streams meet the workers: at once, on as many workers as are free.**
A connection with many streams could have been served one stream at a time by the worker that holds it, which is simplest and loses what HTTP/2 is for: a proxy that puts a hundred clients' requests on one connection would get them answered one after another.
So the connection is an `Arc<H2Conn>`, its socket and its `ServerConnection` behind one `Mutex`, parked in the same table as an HTTP/1.1 connection, and armed for reading, or for writing too when it has bytes that the socket didn't take.
The worker that gets its event reads what came, parks it again, puts the whole requests in the connection's own queue of jobs, and runs the one whose turn it is, which is the first of its own when no other connection has a request waiting; an `eventfd` that stays readable is armed once for each job in the same `epoll` set (`EPOLLONESHOT`), so one idle worker wakes per job, and the others go on waiting on sockets.
The connections take turns for the workers, and one connection's requests take at most all but a quarter of them ("Turns between connections (#60)" below).
A worker that has run a handler takes the lock only to hand the response to the connection and write what the socket takes at once.
The lock is never held across a handler or a blocking write, and the connection's lock is never taken while the table's is held, nor the table's while a connection's is.
`workers` still bounds the requests handled at once in all, and `max_concurrent_streams` (100) those of one connection; a request keeps one thread from its first byte to its last, so the thread-local of a trace's span holds as it did ("Observers, and OpenTelemetry in a crate of its own" in `decisions/observers.md`).
The client's work found the same difficulty without `Arc<dyn T>`; as there, the shared value is one concrete type.

**Nothing waits on the socket.**
Bytes that the socket doesn't take wait in the connection, which is armed for writing (`EPOLLOUT`) until they have gone; past 256 KiB of them it stops reading, so a client that doesn't read can't make the server answer more.
A connection whose bytes haven't moved in `write_timeout` is closed.
Over HTTP/1.1 a worker writes a large response in blocking mode within `write_timeout`; over HTTP/2 that would hold the lock that every stream of the connection needs, so one client that stopped reading could hold as many workers as it had streams.

**The same `Request` and `Response`.**
`:method`, `:path` and `:authority` make the request that a handler gets over HTTP/1.1: `:authority` becomes `host` when the request has none, and a `host` that differs from it is refused (8.3.1); the `cookie` fields that HTTP/2 may split are joined with `; ` (8.2.3); and the fields come in the order they came, in lower case, which `Headers` reads in any case.
A response's status becomes `:status`, its names go in lower case, and `date` and `content-length` are written as over HTTP/1.1; `connection`, `keep-alive`, `proxy-connection`, `transfer-encoding`, `upgrade` and `te` are left out (8.2.2), and so is a value with a CR, an LF or a NUL, as there.
A HEAD gets the length and no DATA.

**The refusals match HTTP/1.1's.**
A head that HTTP/2 calls malformed is refused with RST_STREAM and `PROTOCOL_ERROR` (8.1.1), as h2spec expects: a name in upper case, a field of HTTP/1.1's connections, `te` other than `trailers`, a pseudo-field missing, repeated, unknown, a response's, or after a field, an empty `:path`, a value with a CR, an LF, a NUL or a space at an end, `content-length` fields that differ, and a `content-length` that disagrees with the DATA, more or less.
What the HTTP/1.1 path answers with a status is answered alike, and its observers hear of it through `RequestObserver::refused`: a method that no route can name (501), a `:path` of `*` or text that isn't UTF-8 (400), no host at all (400), a body past `max_body_bytes` (413) and a body that doesn't come in time (408).
A refusal that answers before the request's end is followed by RST_STREAM with `NO_ERROR`, which asks the client to stop sending it (8.1).

**The server's side of the connection** (3.4, 6.5): its SETTINGS first, with `SETTINGS_MAX_CONCURRENT_STREAMS` from `max_concurrent_streams`, `SETTINGS_MAX_HEADER_LIST_SIZE` from `max_head_bytes`, and an initial window of 65,535, and a WINDOW_UPDATE that raises the connection's window to 1 MiB; the client's SETTINGS acknowledged, PING answered, PRIORITY read and ignored but a stream that depends on itself (5.3.1), and PUSH_PROMISE from a client a connection error.

**A client's streams** (5.1): odd identifiers that only grow, and an identifier at or below one used is `PROTOCOL_ERROR` for the connection, or `STREAM_CLOSED` if it names a stream that closed lately; HEADERS with CONTINUATION, whose block is decoded even for a stream that is refused, so that HPACK's table stays in step; DATA; trailers, which have to end the stream and are checked and dropped; and DATA or HEADERS after the client ended a stream, which is `STREAM_CLOSED`.
The last 128 streams that closed are remembered with whether the server reset them, so that frames still on their way to a stream the server reset are dropped, as 5.1 asks.

**Flow control both ways** (5.2, 6.9).
A response's DATA goes out as the client's windows allow, in frames that fit its `SETTINGS_MAX_FRAME_SIZE`, and waits for WINDOW_UPDATE within `write_timeout`, counted from the last DATA that went, after which the stream is reset with `CANCEL`.
A request's body is bounded by `max_body_bytes` for each stream.
The connection's window is given back as bytes come, once half of it has been taken; a stream's own window is given back only while the bodies that the connection holds come to no more than `max_body_bytes`, or to the oldest stream that is still sending one.
So the streams of one connection hold at most `max_body_bytes` of bodies together, plus the oldest's own, plus a window of 65,535 for each of the others: about 26 MiB with the defaults, against the 10 MiB of one HTTP/1.1 connection, and the oldest body always finishes, so the streams can't wait on each other for ever.
A WINDOW_UPDATE that takes a window past 2^31 - 1, or a SETTINGS_INITIAL_WINDOW_SIZE that takes an open stream's past it, is `FLOW_CONTROL_ERROR`, as is DATA beyond a window.

**Timeouts and stopping.**
`head_timeout` holds for each field block, from its HEADERS to its last CONTINUATION, and ends the connection, since nothing else may come in between; `body_timeout` holds for each stream's body, from its head, and answers 408; `idle_timeout`, with `head_timeout` added as a kept-alive HTTP/1.1 connection gets it, holds for a connection with no stream open, which gets GOAWAY with `NO_ERROR`.
The poller looks at every HTTP/2 connection at most every 100 ms for these.
`stop` sends GOAWAY with `NO_ERROR` and the last stream the client opened, answers the streams it has, a response that waits for the client's windows included, until they are done or `stop_timeout` runs out, refuses the queued requests that no worker began by then with `REFUSED_STREAM`, so that a client may send them again (8.7), and then closes the connections; "Stopping on a signal, within a deadline (#56)" in `decisions/server.md` says why.
A connection that has sent its last GOAWAY shuts its side and reads and drops what still comes for a second, so that closing it doesn't reset the connection before the client has read the GOAWAY.

Limits against the attacks that HTTP/2 servers have met, each with a test in `kera-h2/src/server_tests.rs` that plants it and ends in a bounded refusal, and the first two and a flood also against the server on the loopback in `keratine-core/src/h2_tests.rs`:

- **Rapid Reset (CVE-2023-44487).**
  A stream whose request has been given to a worker counts against `max_concurrent_streams` until its handler has answered, even after the client resets it, so no more requests run at once than that; and a stream reset before its response ended, or refused for being one too many, counts against `max_resets` (100), less one for each response that ended, past which the connection ends with `ENHANCE_YOUR_CALM`.
  Against the server, 2,000 streams opened and reset at once with four allowed ran at most four handlers at a time, and the connection ended after about a hundred.
- **CONTINUATION without end (CVE-2024-27316 and its kin).**
  A field block is at most `max_head_bytes` in HEADERS and CONTINUATION before HPACK reads it, and an empty CONTINUATION counts as a frame that carries nothing; past either, `ENHANCE_YOUR_CALM`.
- **A header block that decodes to far more than it weighs.**
  HPACK's decoder stops at `max_head_bytes` decoded, through `set_max_header_list_size`, and the connection ends with `ENHANCE_YOUR_CALM`, since the table is lost; a block of 3 KB that decodes to 60 KB is refused.
- **Floods of SETTINGS, PING, PRIORITY, RST_STREAM, empty frames and frames of unknown types.**
  At most 1,000 in a row that carry nothing of a request; a request's head or DATA with bytes starts the count again, and WINDOW_UPDATE, which a long download sends many of and which costs no answer, doesn't count.
- **A window pushed past 2^31 - 1**, as above.
- **A client that opens streams and never reads.**
  Its responses wait for windows that never open and are reset after `write_timeout`; the bytes that its socket doesn't take stop the server reading it past 256 KiB, and close it after `write_timeout`.

Tests: `kera-h2/src/server_tests.rs` drives `ServerConnection` with frames written by hand, from RFC 9113's text, through each rule above; `keratine-core/src/h2_tests.rs` speaks to the server on the loopback with hand-made frames, several streams of one connection among them, run on four workers at once; and `keratine-client/src/server_tests.rs` sends the client of #29 to the server, four requests at once from four threads over one connection with a body of 200,000 bytes among them.
Every HTTP/1.1 test of `keratine-core` passes unchanged.

h2spec 2.6.0, run by hand from its container image (`docker run --rm --network host summerwind/h2spec:2.6.0 -h 127.0.0.1 -p 8080`) against `example-todo`, passed 145 of its 146 tests on 20 December 2026, as it had against a scratch server with `http2` on.
The one it failed, 3.5 #2, sends bytes that aren't the preface and expects GOAWAY or a closed connection; this server reads such bytes as HTTP/1.1, by design, and answers a 400, which h2spec reads as a frame.

Left out:

- The `Upgrade: h2c` of RFC 7540, which RFC 9113 removed.
- Server push: the server never sends PUSH_PROMISE.
- gRPC's own framing and response trailers, extended CONNECT for WebSockets (RFC 8441), and priorities (RFC 9218).
- Streaming bodies either way: a request is given to its handler whole and a response is written from memory, as over HTTP/1.1.
- HTTP/3, which needs QUIC.

Rejected:

- One stream at a time on the worker that holds the connection, as above.
- A thread per connection that reads, and workers that write: two threads for every connection, where a parked connection holds none now.
- Blocking writes under the connection's lock, as above.
- A separate `ServerConfig` for HTTP/2: the limits that HTTP/1.1 has (`max_head_bytes`, `max_body_bytes`, the timeouts) mean the same for a stream, so only `http2` and `max_concurrent_streams` are new; the rest of `kera_h2::ServerConfig` keeps its defaults.

### Turns between connections (#60)

Until #60 the requests that a read gave past its first went into one queue that every connection shared, first in, first out, and `notes/load.md` ("HTTP/2 with prior knowledge against HTTP/1.1 (#36)") measured the cost: with 50 connections of 10 streams each the rate held, and the p99 rose to 87 ms on `/health` and 113 ms on `/api/todos`.
Two things made it.
A connection that opened many streams at once put them all ahead of the next connection's requests, so its burst came before everyone else's.
And a worker that read a request ran it at once, ahead of every request already queued, while the queue's one `eventfd` was a single entry in the `epoll` set's ready list among the sockets, so the queue drained at one job in each round of the sockets that were ready: the first request of a read was fast, which kept the p50 at 0.33 ms, and a queued one waited.
A third case went with them: a connection of 100 streams whose handlers wait held every worker, so a second connection's one request was never read until one came free.

How jobs are taken now, in `server.rs`:

- **Each connection has a queue of its own,** an `h2::Queue` in the `H2Conn`, which holds its requests in the order they came, how many of them workers hold, and whether it is in the ring.
- **The connections that have a request waiting take turns in a ring,** the server's `Ring`, a `VecDeque` of connections behind one lock.
  A worker takes one request from the connection at the front, and the connection goes to the back if it has another waiting, so a connection's burst waits behind the others' requests and not in front of them.
- **The worker that read requests takes a turn too.**
  It puts what it read in its connection's queue and runs the request at the front of the ring, so a request that has just come no longer passes those already waiting.
  When no other connection has one waiting, the request at the front is the first of its own, so it runs on the worker that read it as #36 had it, with no other thread woken.
- **A connection takes at most all but a quarter of the workers,** rounded so that a quarter of them, at least one, stays for the rest: 24 of the default 32, 3 of 4, 1 of 2 and 1 of 1.
  A connection at its limit leaves the ring, its other requests wait in its queue, and it comes back at the back once one of its requests has been answered.
  So one connection, whatever streams it opens and however long its handlers take, leaves workers to read the other connections and run their requests; `one_connection_of_many_streams_leaves_workers_for_another` in `keratine-core/src/h2_tests.rs` holds four workers' worth of handlers on a connection of 100 streams, and another connection's one request is answered within 1 second, where before the change it was never read.
- The ring's lock is taken before a connection's queue's, and neither while the connection's state is held; no lock is held across a handler, as before.
- **Stopping is as before.**
  The workers go on taking turns while the server stops, and once the threads have stopped, or `stop_timeout` has run out, the requests still in the connections' queues are refused with `REFUSED_STREAM`, as the shared queue's were.

The limit is derived from `workers` rather than set on its own: a setting of its own would have to be kept below `workers` by whoever sets the two, and the quarter is a rule that holds for any count.
Tomcat has the same limit as `maxConcurrentStreamExecution`, 20 of its 200 threads by default (https://tomcat.apache.org/tomcat-10.1-doc/config/http2.html); Keratine's is higher because its HTTP/2 in cleartext is for a proxy that puts many clients on a few connections, which a tenth of the workers would starve when only one connection is open.
What it costs that proxy is a quarter of the workers while it is the only connection with work, and only for handlers that take long enough for 24 of them to be busy at once.

`notes/load.md` ("Turns between HTTP/2 connections (#60)") has the runs before and after.

Rejected:

- A limit on the requests being handled across the server, as Jetty's `QoSHandler` has (https://jetty.org/docs/jetty/12/programming-guide/server/http.html): `workers` already is one, and it doesn't say whose requests wait.
- Keeping the shared queue and only the limit: it bounds what one connection holds, and the queue would still serve a burst ahead of the next connection's request, and a fresh request ahead of the queued ones.
- Workers that always empty the ring before they read a socket: a ring that never empties would leave new connections unread, which the turn that a reader takes avoids, since each read still runs one request.
- One ring entry per request rather than per connection, which is the shared queue again.
