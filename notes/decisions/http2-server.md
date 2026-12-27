# Decisions: HTTP/2 in the server

One part of the decisions; `notes/decisions.md` lists the others.
The frames of `kera-h2` and the client's side are in `http2.md`, and HPACK in `hpack.md`.

## HTTP/2 in the server: prior knowledge (#36)

`keratine-core` serves HTTP/2 over cleartext TCP to a client that opens with the 24-byte preface (RFC 9113, 3.3), beside HTTP/1.1 on the same port, when `ServerConfig::http2` is on.
In cleartext it serves what a proxy speaks to the server behind it, such as Envoy, HAProxy with `proto h2` or nginx's `grpc_pass`, and what a gRPC client speaks without TLS.
A browser takes HTTP/2 only over TLS, which `keratine-tls` brought in #39: a connection whose handshake chose `h2` by ALPN comes to this code the same way, its bytes through the TLS layer ("HTTPS: TLS from a crate beside the server (#39)" in `decisions/https.md`).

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
A worker that has run a handler takes the lock only to hand the response to the connection, and writes the bytes after letting it go ("Answers written outside the connection's lock (#69)" below).
The lock is never held across a handler or a blocking write, and the connection's lock is never taken while the table's is held, nor the table's while a connection's is.
`workers` still bounds the requests handled at once in all, and `max_concurrent_streams` (100) those of one connection; a request keeps one thread from its first byte to its last, so the thread-local of a trace's span holds as it did ("Observers, and OpenTelemetry in a crate of its own" in `decisions/observers.md`).
The client's work found the same difficulty without `Arc<dyn T>`; as there, the shared value is one concrete type.

**Nothing waits on the socket.**
Bytes that the socket doesn't take wait in the connection, which is armed for writing (`EPOLLOUT`) until they have gone; past 256 KiB of them it stops reading, so a client that doesn't read can't make the server answer more.
A connection whose bytes haven't moved in `write_timeout` is closed.
Finishing a write in blocking mode, as HTTP/1.1 did until #101, would over HTTP/2 hold the lock that every stream of the connection needs, so one client that stopped reading could hold as many workers as it had streams.

**The same `Request` and `Response`.**
`:method`, `:path` and `:authority` make the request that a handler gets over HTTP/1.1: `:authority` becomes `host` when the request has none, and a `host` that differs from it is refused (8.3.1); the `cookie` fields that HTTP/2 may split are joined with `; ` (8.2.3); and the fields come in the order they came, in lower case, which `Headers` reads in any case.
A response's status becomes `:status`, its names go in lower case, and `date` and `content-length` are written as over HTTP/1.1; `connection`, `keep-alive`, `proxy-connection`, `transfer-encoding`, `upgrade` and `te` are left out (8.2.2), and so is a value with a CR, an LF or a NUL, as there.
A HEAD gets the length and no DATA.

**The refusals match HTTP/1.1's.**
A head that HTTP/2 calls malformed is refused with RST_STREAM and `PROTOCOL_ERROR` (8.1.1), as h2spec expects: a name in upper case, a field of HTTP/1.1's connections, `te` other than `trailers`, a pseudo-field missing, repeated, unknown, a response's, or after a field, an empty `:path`, a value with a CR, an LF, a NUL or a space at an end, `content-length` fields that differ, and a `content-length` that disagrees with the DATA, more or less.
What the HTTP/1.1 path answers with a status is answered alike, and its observers hear of it through `RequestObserver::refused`: a method that no route can name (501), a `:path` of `*` or text that isn't UTF-8 (400), no host at all (400), two `host` fields, even equal ones (400, #124), a body past `max_body_bytes` (413) and a body that doesn't come in time (408).
A refusal that answers before the request's end is followed by RST_STREAM with `NO_ERROR`, which asks the client to stop sending it (8.1).

**A client that waits for `100-continue` is told to send its body (#133).**
A request whose last `expect` field is `100-continue`, in any case, as the HTTP/1.1 parser reads it, gets HEADERS with `:status` 100 that don't end the stream (RFC 9110, 10.1.1, and RFC 9113, 8.1); until #133 nothing read the field, and a client without a timeout of its own waited for `body_timeout`'s 408.
`kera-h2` sends it from `open`, since the caller hears of a request only once its body has come: after the head is accepted, the caller wants the body, its length is within `max_body_bytes` and its room is taken, so a body that is refused at its head gets the 413 or the 503 alone, and its client never sends it.
A request that ends with its HEADERS gets none, and neither does one with another expectation, which is ignored as over HTTP/1.1; the field reaches the handler as it came.
The interim block goes through the connection's one HPACK encoder and into the output in one step, as every head does, so the client's table stays in step.
A stream gets one such answer at most, of 9 bytes and an HPACK block of a few, so a client can't ask for more of them than it may open streams: `max_concurrent_streams` bounds those open, `max_resets` those that it opens and resets at once, and past 256 KiB of unread bytes the server stops reading it.
A request that `keratine-core` refuses for its host, its path or its method gets that refusal alone too, since #140 ("The caller refuses a head before its body (#140)" below).
Tests in `kera-h2/src/server_tests.rs`: the 100 before the body and the answer after it, on streams that ask and are answered in turn; none for a request without a body, for another expectation or before a 413 or a 503; and at most 101 for a client that asks and resets a thousand times.
Against `example-todo` on 22 December 2026, `curl` 8.18.0 with `--http2-prior-knowledge -H 'Expect: 100-continue'` read `HTTP/2 100`, sent its 13 bytes, and read the 201.

**The caller refuses a head before its body (#140).**
What HTTP/2 allows in a head and the HTTP/1.1 path refuses, a method that no route can name, a `:path` of `*`, no host, two, one that differs from `:authority`, or text that isn't UTF-8, was looked at only once the whole request had come, so until #140 a client was told by a 100 to send a body that nobody wanted, and any body held its room of `max_buffered_bytes` until its refusal.
Now the caller hands `ServerConnection` a `HeadCheck` with `set_head_check`, as `set_room` takes a `Room`: a trait of one method, which is shown each `RequestHead` that isn't malformed and gives the status to refuse it with, or `None`.
Since #188 it has a second, `takes_pieces`, which says whether the caller takes the body as it comes, and does so for none unless the caller writes it.
Since #232 it has a third, `wants_body`, which is asked of a head whose client waits for a 100, and a no gives the request out at once with neither the 100 nor its body; it says yes unless the caller writes it.
Since #234 it has a fourth, `looks_first`, which is asked of such a head whose body the caller takes whole, and a yes gives the head out as `Event::Check` before the 100, whose body follows `accept_body` as `Event::Body` ("A filter of the head alone: `before_body` (#234)" in `routes.md`).
`open` asks it before the length is held to `max_body_bytes`, before the body takes its room and before the 100, so a bad head is a 400 or a 501 whatever its length says, as over HTTP/1.1; the refused head comes out at once as `Event::Refused` with that status, and goes on as `TooLarge` does: the answer, RST_STREAM with `NO_ERROR` if the request hadn't ended, and what was on its way dropped.
`kera-h2` still knows nothing of routes, methods or hosts, and a caller that sets no check sees every head as before, though a `match` over `Event` needs an arm for `Refused`.
In `keratine-core` the check is `HeadRules` in `h2.rs`, and those rules are written there alone: `request_of`, which makes the `Request` of a head that the check let through, only converts it.
The observers hear of a refusal with the method and target that they got before, and without a target for a method that no route can name.
A refusal takes no place among `max_queued_requests`, as a 413 takes none, where such a request took one before and was a 503 past the limit; the streams of its connection bound them, and each holds a head and no body.
A 404 or a 405 comes after the body, since a route is looked for once the `before` filters have run, as over HTTP/1.1, unless the client waits for a 100: then the filters run on the head (#232, "A body that no route takes" in `requests.md`).
The status goes with the event so that the check runs once for each request; a check that only said yes or no would leave the caller to work out the reason again.
It costs a second look at whether the head's text is UTF-8, under the connection's lock: 0.2 to 0.6 µs a head of six fields in a dev build on a loaded machine, where the server's processor time is about 26 µs a request, and in turns with the code before it `/health` ran at the same rate over HTTP/2 ("A head checked before its body (#140)" in `notes/load.md`).
Rejected: an event for every head, since every caller would have to keep a request between its head and its body, for heads that a client seldom sends.
Tests: `kera-h2`'s `a_head_that_the_caller_refuses_is_given_out_at_once` refuses heads that ask for the 100, that find no room and that are too long, and one with no body; `keratine-core`'s `a_refused_head_gets_its_refusal_and_no_100` sends each of the refusals above with `expect: 100-continue` and no body, `a_refused_head_is_answered_before_its_body_and_takes_no_room` without the field, while another connection's body holds the whole of `max_buffered_bytes`, and `a_refused_head_with_no_body_is_answered_and_reported` holds the observers to what they heard before.
Against the code as it was, the first two of `keratine-core`'s failed, with a 100 and with a 503 in place of the 501, and the third passed.
Against `example-todo` on 23 December 2026, `curl` 8.18.0 with `--http2-prior-knowledge -X BREW -H 'Expect: 100-continue'` and a body read `HTTP/2 501` with no `HTTP/2 100` before it, where the build before read the 100 first.

**The server's side of the connection** (3.4, 6.5): its SETTINGS first, with `SETTINGS_MAX_CONCURRENT_STREAMS` from `max_concurrent_streams`, `SETTINGS_MAX_HEADER_LIST_SIZE` from `max_head_bytes`, and an initial window of 65,535, and a WINDOW_UPDATE that raises the connection's window to 16 MiB (1 MiB until #196); the client's SETTINGS acknowledged, PING answered, PRIORITY read and ignored but a stream that depends on itself (5.3.1), and PUSH_PROMISE from a client a connection error.

**A client's streams** (5.1): odd identifiers that only grow, and an identifier at or below one used is `PROTOCOL_ERROR` for the connection, or `STREAM_CLOSED` if it names a stream that closed lately; HEADERS with CONTINUATION, whose block is decoded even for a stream that is refused, so that HPACK's table stays in step; DATA; trailers, which have to end the stream and are checked and dropped; and DATA or HEADERS after the client ended a stream, which is `STREAM_CLOSED`.
The last 128 streams that closed are remembered with whether the server reset them, so that frames still on their way to a stream the server reset are dropped, as 5.1 asks.

**Flow control both ways** (5.2, 6.9).
A response's DATA goes out as the client's windows allow, in frames that fit its `SETTINGS_MAX_FRAME_SIZE`, and waits for WINDOW_UPDATE within `write_timeout`, after which the stream is reset with `CANCEL`.
The responses that wait for the connection's window share it in turns, and `write_timeout` counts from the last DATA of the window that a response waits for, its stream's or the connection's ("Streams share the connection's window in turns (#130)" below).
A request's body is bounded by `max_body_bytes` for each stream, but for one that the caller takes in pieces, whose window is given back as it takes them, and grows on a long way (`requests.md`, "A request's body as it comes (#188)").
The connection's window is given back as bytes come, once half of it has been taken; a stream's own window is given back only while the bodies that the connection holds come to no more than `max_body_bytes`, or to the oldest stream that is still sending one, whose window also grows with what has come if its head gave a `content-length` (`requests.md`, "A whole body's window (#198)" in "A request's body as it comes (#188)").
So the streams of one connection hold at most `max_body_bytes` of bodies together, plus the oldest's own, plus a window of 65,535 for each of the others, or as much as the budget gave the window of one that is taken in pieces: about 26 MiB with the defaults and no such one, against the 10 MiB of one HTTP/1.1 connection, and the oldest body always finishes, so the streams can't wait on each other for ever.
Since #63 each body also takes its room in the server's `max_buffered_bytes`, shared with every connection, and one that finds none is answered 503 ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`).
A WINDOW_UPDATE that takes a window past 2^31 - 1, or a SETTINGS_INITIAL_WINDOW_SIZE that takes an open stream's past it, is `FLOW_CONTROL_ERROR`, as is DATA beyond a window.

**Timeouts and stopping.**
`head_timeout` holds for each field block, from its HEADERS to its last CONTINUATION, and ends the connection, since nothing else may come in between; `body_timeout` holds for each stream's body, from its head, or for each wait for more of one that is taken in pieces, and answers 408; `idle_timeout`, with `head_timeout` added as a kept-alive HTTP/1.1 connection gets it, holds for a connection with no stream open, which gets GOAWAY with `NO_ERROR`.
The poller looks at every HTTP/2 connection at most every 100 ms for these.
It gives one more time whose client has sent bytes that no worker has read, since every worker is held, and answers its requests 503 after that ("A request that no worker reads in time (#201)" in `decisions/limits.md`); `ServerConnection::is_overdue` tells it when to look for such bytes.
`stop` sends GOAWAY with `NO_ERROR` and the last stream the client opened, answers the streams it has, a response that waits for the client's windows included, until they are done or `stop_timeout` runs out, refuses the queued requests that no worker began by then with `REFUSED_STREAM`, so that a client may send them again (8.7), and then closes the connections; "Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md` says why.
A connection that has sent its last GOAWAY shuts its side and reads and drops what still comes for a second, so that closing it doesn't reset the connection before the client has read the GOAWAY.
Over TLS, a connection is closed with close_notify only once every byte before it has gone; while bytes wait for the socket, or a worker writes them, the socket is shut without it (#145).
That is a client that has taken nothing in `write_timeout`, one cut for `max_unsent_bytes`, and one that ends its side with answers unsent.
The socket may have taken a record in part, and it may have a little room again, since Linux says that a socket can be written only once about a third of its buffer is free, so until #145 the close_notify could go out in the middle of that record; between two records it would not have opened either, since it was numbered after the records that were dropped (RFC 8446, 5.3).
The client then saw a record that doesn't open, a sign of tampering, where the connection had only been cut; now it sees whole records and the end, which without close_notify it can't take for the whole of what was sent.
Sending the rest of the record that was cut, with close_notify behind it, was rejected: the connection is closed because its client doesn't take what it has already.
`keratine-tls/src/tests_cut.rs` reproduces it with a connection cut for `max_unsent_bytes` just after its client has read 128 KiB: it opens each record, decrypts what came of the last, and before the change found the last 24 bytes of it, the length of a close_notify, to be no part of the response, in each of 20 runs.
A connection error lets go of every stream that no handler has in hand as it queues its GOAWAY, with the bodies still arriving, the responses that wait and their room in `max_buffered_bytes` (#144), since nothing more is read or answered; "Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md` says what keeps its room.
For an end that `kera-h2` can't see, the TLS layer's or the socket's, `keratine-core` calls `ServerConnection::abandon`, which does the same with no GOAWAY and drops the requests that weren't given out yet; after either, `respond` and `refuse` send nothing and only give back the room of the request that they name, so the server calls them for every request that it took, whatever became of the connection.
Cancelling the streams one by one from `keratine-core`, as `fail_layer` did for the responses that waited, was rejected: it wrote an RST_STREAM for each into an output that nobody would send, and the server would have to keep a list of streams that `kera-h2` has already.

Limits against the attacks that HTTP/2 servers have met, each with a test in `kera-h2/src/server_tests.rs` that plants it and ends in a bounded refusal, and the first two and a flood also against the server on the loopback in `keratine-core/src/h2_tests.rs`:

- **Rapid Reset (CVE-2023-44487).**
  A stream whose request has been given to a worker counts against `max_concurrent_streams` until its handler has answered, even after the client resets it, so no more requests run at once than that; and a stream reset before its response ended, or refused for being one too many, counts against `max_resets` (100), less one for each response that ended, past which the connection ends with `ENHANCE_YOUR_CALM`.
  Against the server, 2,000 streams opened and reset at once with four allowed ran at most four handlers at a time, and the connection ended after about a hundred.
- **CONTINUATION without end (CVE-2024-27316 and its kin).**
  A field block is at most `max_head_bytes` in HEADERS and CONTINUATION before HPACK reads it, and an empty CONTINUATION counts as a frame that carries nothing; past either, `ENHANCE_YOUR_CALM`.
- **A header block that decodes to far more than it weighs.**
  HPACK's decoder stops at `max_head_bytes` decoded, through `set_max_header_list_size`, and the connection ends with `ENHANCE_YOUR_CALM`, since the table is lost; a block of 3 KB that decodes to 60 KB is refused.
- **Floods of SETTINGS, PING, PRIORITY, RST_STREAM, empty frames and frames of unknown types.**
  At most 1,000 in a row that carry nothing of a request; a request's head, its end or DATA with bytes starts the count again, and so does DATA with bytes that the server sends (#139); WINDOW_UPDATE, which a long download sends many of and which costs no answer, doesn't count.
  Before #139 only what the client sent started it again, so a client that took one long response and sent a PING each second was cut after some 17 minutes.
  A response's HEADERS don't start it again, nor does a response that waits for a window, so a client that takes nothing of its response is still cut after 1,000.
  The flood stays bounded for a client that opens a stream's window one byte at a time: each byte is a WINDOW_UPDATE of 13 bytes that buys 1,000 PINGs, and it could always buy as many with a request's head or one byte of a request's body, so it gains nothing.
  A PING is answered with its own 17 bytes, and past 256 KiB of answers that the client doesn't read the server stops reading it.
  Rejected: leaving PING out of the count, or counting by time, since the first has no bound and the second needs a rate that suits every client.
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
- A request's body as it comes: a request is given to its handler whole, as over HTTP/1.1.
  A response's body can be made as it is sent since #180 (`responses.md`, "A body made as it is sent (#180)"), over `kera-h2`'s body in parts ("A response's body in parts (#179)" below).
- HTTP/3, which needs QUIC.

Rejected:

- One stream at a time on the worker that holds the connection, as above.
- A thread per connection that reads, and workers that write: two threads for every connection, where a parked connection holds none now.
- Blocking writes under the connection's lock, as above; since #69 no write is made under it in answering.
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
  Since #87 `ServerConfig::workers_per_connection` sets it, as below.
  A connection at its limit leaves the ring, its other requests wait in its queue, and it comes back at the back once one of its requests has been answered.
  So one connection, whatever streams it opens and however long its handlers take, leaves workers to read the other connections and run their requests; `one_connection_of_many_streams_leaves_workers_for_another` in `keratine-core/src/h2_tests.rs` holds four workers' worth of handlers on a connection of 100 streams, and another connection's one request is answered within 1 second, where before the change it was never read.
- The ring's lock is taken before a connection's queue's, and neither while the connection's state is held; no lock is held across a handler, as before.
- **Stopping is as before.**
  The workers go on taking turns while the server stops, and once the threads have stopped, or `stop_timeout` has run out, the requests still in the connections' queues are refused with `REFUSED_STREAM`, as the shared queue's were.

The limit is derived from `workers` by default, since the quarter is a rule that holds for any count.
#87 made it a setting too, `ServerConfig::workers_per_connection`, for the two servers that the quarter doesn't fit: one behind a single proxy connection with long handlers, which wants every worker for that connection, and one that wants a tighter share.
It is an `Option<usize>`: `None`, the default, is the quarter of whatever `workers` is, and `Some(n)` is held to between 1 and `workers` when the server starts (`connection_limit` in `server.rs`), so no one has to keep the two in step, and `Some(usize::MAX)` means every worker.
It bounds the turns and nothing else: `may_join` and `next_job` compare a connection's requests in hand with it, as they did with the quarter, so a connection at the limit leaves the ring and comes back once one of its requests has been answered, and the connections with requests waiting still take turns, one request a turn.
At `workers`, one connection whose handlers wait can hold every worker, and then another connection's request waits unread until one of them ends, as before #60; that is what a program that sets it asks for.
`a_connection_takes_every_worker_when_the_setting_says_so` in `keratine-core/src/h2_tests.rs` holds all four workers on one connection of 100 streams with the setting at `usize::MAX`, and `a_connection_takes_no_more_workers_than_the_setting_says` two of four with it at 2.
A plain `usize` whose default is the quarter of `ServerConfig::default()`'s workers was rejected: a program that sets `workers: 8` alone would keep a limit of 24, which the server would hold to 8, and so lose the quarter without asking for it.
Tomcat has the same limit as `maxConcurrentStreamExecution`, 20 of its 200 threads by default (https://tomcat.apache.org/tomcat-10.1-doc/config/http2.html); Keratine's is higher because its HTTP/2 in cleartext is for a proxy that puts many clients on a few connections, which a tenth of the workers would starve when only one connection is open.
What it costs that proxy is a quarter of the workers while it is the only connection with work, and only for handlers that take long enough for 24 of them to be busy at once.

`notes/load.md` ("Turns between HTTP/2 connections (#60)") has the runs before and after.

Rejected:

- A limit on the requests being handled across the server, as Jetty's `QoSHandler` has (https://jetty.org/docs/jetty/12/programming-guide/server/http.html): `workers` already is one, and it doesn't say whose requests wait.
  #63 bounded the requests that wait instead, with `max_queued_requests` ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`).
- Keeping the shared queue and only the limit: it bounds what one connection holds, and the queue would still serve a burst ahead of the next connection's request, and a fresh request ahead of the queued ones.
- Workers that always empty the ring before they read a socket: a ring that never empties would leave new connections unread, which the turn that a reader takes avoids, since each read still runs one request.
- One ring entry per request rather than per connection, which is the shared queue again.

### Answers written outside the connection's lock (#69)

Until #69 a worker that had run a handler took the connection's lock, handed the response to `kera-h2`, wrote the frames to the socket with a `sendto`, and armed the connection's event again with an `epoll_ctl`, all before letting it go.
#57's trace charged about 20 s of a 6-second run to the waits for that lock inside `answer`, an inference from `answer`'s time less its callees'; the issue's comment, from `perf`, found the ring's lock of #60 spinning about as much.
So the first step was to charge each wait to the function that waited: `tracer json` gives every zone of a trace with its start and length, and a wait (`os::lock::contend`) belongs to the innermost zone around it, which a script found for each.
In two traces of the O3 build before the change at a load average of 25 and 34, 2 and 3 seconds over HTTP/2 with 10 streams on 50 connections, the waits came to 13.9 and 20.6 s: the connection's lock, in `answer` and in `H2Conn::armed` as a worker took the connection out of the table, had 2.6 and 14.2 s of them, and the ring's, in `take_or_refuse`, `serve` and the worker's loop, where O3 inlined `take_turn`, `job_done` and `take_job`, had 10.7 and 5.0 s.
In four more, at a load average of 5 to 35, the connection's lock had 1.2 to 3.3 s of 18 to 20 s, and the ring's about 16 s.
So the diagnosis held only in part: the connection's lock was held across a `sendto` and an `epoll_ctl` for every answer, and its waits were long when Linux took a holder off its processor, which a loaded machine does more, but the ring's lock is where most of the waits are on any machine.
`notes/load.md` ("HTTP/2 answers written outside the connection's lock (#69)") has the traces and the runs.

How an answer reaches the socket now, in `keratine-core/src/h2.rs`:

- **Under the lock, the response becomes bytes.**
  `respond` encodes the head with HPACK and frames it, the secure layer seals the frames into records over TLS, and the bytes join those that wait for the socket, all in one hold of the lock.
  So the bytes wait in the order the header blocks were encoded and the records numbered, which HPACK's table and TLS's sequence numbers need, whoever writes them.
- **One worker at a time writes, outside the lock.**
  A three-valued atomic beside the lock says whether a worker is writing and whether others have left it more: a worker that finds no one writing takes the waiting bytes, in cleartext the protocol's own buffer with no copy, lets the lock go, and writes what the socket takes without waiting.
  A worker that finds one writing adds its bytes, marks that there is more, and goes back to the ring, so its answer goes in the writer's next write.
- **A writer that finds nothing left lets go without the lock.**
  It changes the atomic from writing to no one with a compare-and-swap, which fails if someone marked more meanwhile; only then does it take the lock again, take what was added, and write again, up to 16 writes in a row, after which the socket's readiness for writing hands the rest to a worker, as it did.
  So an answer takes the lock once, where taking it again after each write, to look for more, would take it twice.
- **What the socket doesn't take goes back in front,** and the connection is armed for writing, as before; `HIGH_WATER`, `write_timeout` and the linger of a closing connection are unchanged, and a connection whose bytes are in a writer's hands counts as having bytes waiting.
  Since #122 those bytes are pieces, small ones joined and large ones kept as they came, and `max_unsent_bytes` bounds what they and the streams' waiting bodies hold ("Responses that wait for their clients (#122)" in `decisions/limits.md`).
- **No one else writes while a writer is out.**
  Reading, the poller's sweep, GOAWAY at a drain or a stop, and a refusal add their frames and mark more for the writer, so no bytes pass another's; a connection closed meanwhile is shut without the TLS layer's close_notify, which could land in the middle of the writer's record.
  So is one closed while bytes wait for the socket with no writer out (#145, "Timeouts and stopping" above).
  A connection whose protocol has finished is closed by the writer once its last bytes have gone, so the writer is made to take the lock again when that is due.
- **The event is armed again only when what the connection waits for changes,** as when bytes are left for the socket; before, every answer made an `epoll_ctl` under the lock.
- **The socket is shared,** an `Arc<TcpStream>` in `secure.rs`'s `Link`, which a writer writes to while the worker that reads holds the lock; Linux reads and writes a socket from two threads at once.

The coalescing is there for when writes are slow, such as large responses or a client that reads slowly; under the load of `/health` few answers finished while another's write was in progress, and the traces after the change counted 0.05 to 0.3% fewer writes than answers, 585,339 for 587,230 in one.
What the change took away is the system calls under the lock, which shows as processor time: untraced, the server spent 12% less of it on each HTTP/2 request and answered 20% more of them, in runs that took turns with the build before.
The waits it left are short ones and few: `H2Conn::armed`, which only notes a token, waited 0.05 to 0.15 s in four traces after the change against 0.58 to 0.99 s in four before; `answer`'s own waits, now for other workers' handing in of their responses and for the reading worker's decoding, came to 0.2 to 3.6 s against 0.6 to 2.3 s, so the traces don't show those gone, and they are 1 to 18% of all the waits.
The ring's lock is most of what workers wait for over HTTP/2, about 16 of 18 to 20 s in every trace, before and after, and it is the next thing to take away.

Rejected:

- A second lock for the socket, held across the write: the workers would queue on it as they had on the connection's, only later, where with the atomic a worker leaves its bytes and goes.
- A flag in the state, under the lock, in place of the atomic: it was built first, and a trace found `answer` still waiting 8.0 µs an answer, since each answer took the lock twice, once to hand in its response and once after its write, to look for more.
- A thread for each connection that writes: two threads for every connection, as #36 rejected.
- A copy of the socket's descriptor (`TcpStream::try_clone`) for the writer: a descriptor more for every HTTP/2 connection, where an `Arc` shares the one there is.
- Reading outside the lock as well: the read is one system call, the frames it brings have to be decoded under the lock in any case, since HPACK's table is the connection's, and a connection is read by one worker at a time, so little would be gained.

### An answer left while its connection is parked (#94)

A worker that parks an HTTP/2 connection reads what it waits for with `H2Conn::interest`, arms its event in the shard's set for that, and then tells it the token with `armed`, all with the table's lock held.
A worker that answers one of its streams between the first and the last, and leaves bytes that the socket didn't take, can't arm the connection for writing, since it has no token yet; the connection then stays armed for reading alone, and the bytes waited for the poller's sweep, up to 100 ms, or for the client to send something.
#69 found the window, and it predates #69: any answer that the socket didn't take whole could fall in it.
So `armed` looks again, under the connection's lock, at what the connection waits for, and arms it for writing, as an answer would have, if that changed since `interest` looked.
Since a worker that leaves bytes takes the same lock, one of the two sees the other: either `armed` comes first and the worker finds the token, or the worker comes first and `armed` finds its bytes.

`h2_tests::an_answer_left_unsent_while_its_connection_is_parked_goes_without_the_sweep` makes the window happen every time: a hook under `#[cfg(test)]` holds the parking that a PING's read starts between `interest` and `armed`, while a handler answers 16 MiB that the client, with its windows open wide, doesn't read yet, and the sweep is left out.
With the look again, the rest of the body came 6 to 14 ms after the parking was let go, in 30 runs; without it, 2,605,056 of the 16,777,216 bytes came, and then nothing until the client's read gave up after 3 s, in each of 3 runs.

Rejected:

- Arming the event once more after `armed`, outside the connection's lock, from what `armed` gives back: a worker that arms it meanwhile for something else could be overwritten, and the connection be armed for reading past `HIGH_WATER`, where under the lock the two take turns.
- A shorter sweep: it would only shorten the wait, and it looks at every connection.

### The ring's lock taken once a job, with no system call under it (#93)

#69's traces charged most of the lock waits over HTTP/2 to the ring of #60, about 16 of 18 to 20 s a trace, on a quiet machine and a loaded one alike.
A worker took the ring's lock to take a job, in `take_turn`, `take_job` or `take_waiting_job`, and again in `job_done` once it had answered, so twice a job; and `arm_jobs`, which arms the signal that wakes the next worker, made its `epoll_ctl` with the lock held, whenever a turn waited and the signal wasn't armed.

How the ring is taken now, in `keratine-core/src/server.rs`:

- **Once for each job taken.**
  `job_done` takes only the connection's queue's lock, to count one fewer request in hand, and takes the ring's only when that lets a connection at its limit take a turn again, which under `/health 5 50 10` never happens: a connection's 10 streams are below its limit, 12 of the 16 workers that the traced server had.
- **A connection joins the ring in two steps.**
  Under its queue's lock alone, a connection that may take a turn is marked as in the ring (`may_join`); the ring's lock is then taken to put it at the back.
  Between the two, no one else puts it there, since its queue says it is in, and no one takes from it, since it isn't in the ring yet, so a connection is in the ring at most once, as before.
  `enqueue` does the same, so the requests that a read gave go into their connection's queue before the ring's lock is taken, and under that lock only the ring changes.
- **The signal is armed once the lock is let go.**
  `arm_jobs` chooses, under the lock, whether to arm it and in which shard's set, and marks the ring armed; `arm` makes the `epoll_ctl` after.
  Until then no worker can be woken for the jobs, and no other worker arms the signal, since the ring says it is armed; an `epoll_ctl` that fails takes the lock once more to mark it unarmed, and the next change to the ring tries again, as a failure did before.
- The ring's lock is still taken before a queue's; a queue's lock is also taken alone, and let go before the ring's is taken, so the two never wait for each other.

#60's turns, its limit per connection, its tests and `finish`'s refusal of the requests that no worker began are as they were.

In eight traces of the O3 server under `/health 5 50 10`, taking turns, the ring's waits fell from 8.0 to 16.9 s a trace to 2.0 to 3.4 s, and from 39 to 98 µs of waiting for each HTTP/2 request to 9 to 15 µs.
Some of the waits moved to the connection's lock in `answer`, 2.1 to 9.5 s against 0.3 to 6.5 s, since workers that no longer queue at the ring meet sooner at the connection whose streams they answer; all the waits together fell, 7.0 to 14.9 s against 12.3 to 20.6 s.
The rate untraced didn't change beyond what the machine's other work moved it by; `notes/load.md` ("The ring's lock taken once a job (#93)") has the traces and the runs.

Rejected:

- Folding `job_done` into the same worker's next take, as the issue proposed first: a worker that waits on its sockets before it takes again would hold its count of one in hand through the wait, up to 10 s, and leave a connection at its limit out of the ring meanwhile, so it would have to settle the count before each wait, taking the lock anyway; the queue's own lock counts it with no lock shared by every worker.
- A ring for each shard (#59), with a worker taking from another shard's when its own is empty: the waits fell below a quarter without it, and it would split the one order in which connections take turns into one for each shard; it stays the next step if the ring's waits come back.

### Streams share the connection's window in turns (#130)

Until #130 a WINDOW_UPDATE for the connection went to the oldest response that waited, which took all of it, so a second response sent nothing until the first had ended, and `expire` counted `write_timeout` from each stream's own last DATA.
A client with large stream windows and the default connection window, reading two responses of 1.6 MB from `example-todo` at 40 KB/s, got `RST_STREAM` with `CANCEL` on the second after 30 seconds, with none of its bytes.

- **The responses that wait take turns, a DATA frame each.**
  `send_all` starts with the stream after the one that sent last and goes round until the connection's window is used or every response waits for its own window, so a client that opens the window by less than a frame at a time still feeds each of them.
  The stream that sent last is remembered by its identifier and not its place in the table, since `tidy` moves the places when a stream goes; the identifiers rise along the table, so the next turn is that of the first one above it, or of the first of all.
- **An answer handed in by `respond` sends at once what the windows allow.**
  It passes no one: while the connection's window is open, every other response that waits does so for its own stream's.
- **`write_timeout` counts from the last DATA of the window that a response waits for.**
  Turns alone wouldn't end the resets, since each of a hundred responses to a slow client may wait longer than that for its next turn.
  A stream whose own window is open waits for the connection's alone, so its time runs from the connection's last DATA, whichever stream sent it; one whose own window is closed keeps its own time, since its client is the one that holds it back, however much the other streams send.
  A client that never opens the connection's window is still cut after `write_timeout`, with every response that waits for it.
  A client may close an open window by lowering `SETTINGS_INITIAL_WINDOW_SIZE` (6.9.2), and the time that the stream waited behind others until then doesn't count.
- **What waits is bounded by `max_unsent_bytes`, as before.**
  A client that takes a little of one response now keeps all of its connection's, where each had to be fed before, and responses that advance together are held longer than ones that end one after another, so more of that memory is the limit's to bound and less the timeout's.
  The rate that `waiting` shows of a stream is what its turns gave it since it began to wait, so the server's choice of the response that would wait longest reads each stream's share of the connection, where all but the oldest had shown none.

A turn costs a header of nine bytes, the copy of its frame and nothing of the rest of its body; the output's memory is taken once for all the turns that a WINDOW_UPDATE gives, and what comes while no response waits has no stream looked at.

The turns count frames and not bytes, so the client's openings decide the shares when they cut a frame short each time: two responses whose window opens by 20,000 bytes at a time send 16,384 and 3,616 of each.
None is left out, and the client chooses the openings, so a count of the bytes left of a turn wasn't worth its state.

Tests in `kera-h2/src/server_tests.rs`, each of which failed with the code as it was: two responses that advance together as the window opens by 4,000 bytes at a time, a turn that goes on after the stream that sent last has gone, ten responses that each wait 30 seconds for a turn under a `write_timeout` of 5, one whose own window stays closed reset while the connection sends, and one whose own window a SETTINGS closes.

Rejected:

- Priorities (RFC 9218), which would let a client say what it wants first: a scheme to parse and keep, where equal turns already end the starvation.
- Resetting the time of every stream that waits when the connection sends: it walks them all for each frame, where one time for the connection says the same.

### A response's body in parts (#179)

`respond` takes a whole body, so a body whose end isn't known yet, an export or a stream of events, couldn't be sent.
`start_response` sends the head alone, `send_data` gives the body a piece at a time and ends it, and `reset` ends one that failed halfway with RST_STREAM, since END_STREAM would call it whole.
The calls are made for a caller that pulls each piece from a source when there is room, and leaves a stream open for hours when the source has nothing (#180).

- **A piece is taken whole, and `data_room` says when to make the next.**
  It is `max_waiting_data` (64 KiB) less what waits on the stream for the client's windows, so fewer bytes than that and one piece wait on a stream, for a caller that asks first.
  Small pieces join in one buffer, and what has gone of it is dropped, as a piece joins, once it is half of the buffer.
  Some may wait although the windows are closed, so that a WINDOW_UPDATE finds bytes to send without a round through the source.
  What the windows let go is in the output, which the caller bounds, as it does for whole bodies.
- **A stream with nothing to send isn't waiting.**
  Nothing of it is in `waiting`, no timeout runs, it takes no turn, and `write_timeout` runs from the piece that found a window closed, not from the last one sent.
- **`take_stopped` names the bodies that ended before the caller ended them,** each once and with why: the client's reset, this side's for a timeout or `cancel`, or the connection's end.
  A quiet stream makes no call that could fail, so its caller has no other way to hear of it.
  Until it is told, the stream counts against `max_concurrent_streams`, as a request in hand does after its client resets it, so Rapid Reset can't have more sources open than streams.
- **A client that leaves a body of which nothing waits doesn't count against `max_resets`.**
  A reset is the only way to leave a stream of events, so a proxy's connection would otherwise end after a hundred of its clients had left; the handler has run and the client has taken all there was, as with a whole response that ended.
- What waits goes on taking turns (#130), and a piece given while the connection's window is closed waits for its turn as `respond`'s body does.

The states and the windows ask `rules.rt` what they asked before, so no contract changed: a body in parts is a stream whose `send_end` comes later.
The PINGs of a client count while a stream is quiet, as they do on an idle connection, so 1,000 with no DATA between them end the connection; a stream of events sends something now and then for its proxies anyway.

Rejected:

- `send_data` taking what the windows allow and giving the count, as the client's side does: the caller would have to keep the rest of each piece, and a server's caller is asked again by whichever thread reads the WINDOW_UPDATE.
- An `Event` for a body that stopped: every event is a request to answer, which `keratine-core` queues for a worker, and this is neither.
- Trailers: a second field block to hold until the last DATA has gone, for which nothing in Keratine has a use yet.

Tests in `kera-h2/src/server_tests.rs`, under "Bodies in parts".
