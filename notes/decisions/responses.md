# Decisions: responses and errors

One part of the decisions; `notes/decisions.md` lists the others.
How one is sent is in `server.md`, and how its bytes are compressed in `gzip.md`.

## A response's body (#159)

A body was a `Vec<u8>`, in `Response` and in what a filter read.
`keratine-static` copied a file that lives in the program into one for each request, and HTTP/1.1 copied it again behind the head.
A body is now a `Body`, made by `From` out of a `Vec<u8>` or a `&'static [u8]`; `Response::bytes` and `with_body` take either, so a call with a `Vec` reads as before.
Only a call whose argument has no type of its own, such as `.collect()`, has to name `Vec<u8>` now.

**What a filter sees: `body() -> Option<&[u8]>`.**
`None` is for a body that isn't in memory whole, of which there was none until #180.
A filter had to say what it does with such a body before there was one, so the day that there was, it compiled and did that.
`keratine-gzip` was the filter to try it on: `wants_gzip` is false for `None`, and the response goes on as it came.

- **`body() -> &[u8]` with an `is_whole()` beside it.**
  Rejected: a filter that doesn't ask compiles, takes a stream for an empty body, and sends that in its place.
- **`body() -> &Body`, with the methods on that.**
  Rejected for now: every filter would take one step more to the same `Option`, and nothing else about a body is of use to one yet.

`body_text()` still gives a `String`.
It is for looking at, in tests and logs, and never was the body itself, since it replaces what isn't UTF-8; it is empty for a body that isn't in memory, and its doc sends a filter to `body`.

**How the bytes go.**
Over HTTP/1.1 the head and the first of the body are copied together up to 64 KiB, the piece that a secure layer is given at a time, so a small response still goes in one write and one record, and the rest of a larger one goes from where it is.
That holds for a `Vec` too, so a large answer that a handler made is no longer in memory twice while it is copied, and the 64 KiB are let go once they have gone.
A static file of up to 64 KiB is therefore copied once a request where it was copied twice, and a larger one not at all but for its beginning.
With 16 KiB in place of 64, a file of 60,000 bytes took a second write and cost the server no less (`notes/load.md`, "Static files with no copy in the response (#159)").
A vectored write of the head and the body would copy nothing in cleartext, and was left out: it is a second way through `Link::push` for the sake of at most 64 KiB.
Over HTTP/2 `ServerConnection::respond` takes a `Vec<u8>` or a `&'static [u8]`, as std's `Cow`, since `kera-h2` knows nothing of `keratine-core`; the DATA frames are still written into the connection's output, which is one copy, where there were two.
What waits for a slow client and is the program's own is not counted as memory; `decisions/limits.md` ("Responses that wait for their clients (#122)") says how.

A body that is made as it is sent is a third kind, which breaks no `match`, since what `Body` holds is private; the next section is about it.

## A body made as it is sent (#180)

A large export was a `Vec<u8>` made whole before its first byte went, and a response that has no end couldn't be made at all.
`Response::stream(content_type, next)` calls `next` for each piece as the client takes the last, and `Response::from_source(content_type, source)` takes a `BodySource`, whose `next(&mut self, &BodyWaker) -> Result<Piece, HttpError>` gives `Bytes`, `NotYet` or `End`.
`body_channel(max_bytes)` makes a `BodySender`, which any thread pushes into, and a `BodyReceiver`, which is such a source.

**A source that the server pulls from, with a sender on top.**
Decided on 24 December 2026.
The server asks for the next piece only when the client has taken what came before, so the memory for a body is bounded by the pull itself, and an export needs no thread, no queue and no limit to set.
A source with nothing to give says `NotYet` and keeps the waker, and the body holds no worker until something wakes it.

- **A pull alone, that waits for its next piece.**
  Rejected: a stream of events would hold a worker for each client that listens, so as many listeners as workers would stop the server.
- **A sender alone, which each handler's thread writes into.**
  Rejected as the base: every export would need a thread and a queue, and a queue's limit is a second bound beside the one that the client's reading gives.
  It is a source of some 200 lines over the pull, and the server knows nothing of it.
- **An `io::Read`.**
  Rejected: it has no way to say "nothing yet" that brings a waker, and a program that has a reader wraps it in a closure of four lines.

**A full queue: the program chooses at each call.**
`send` waits for room, and `try_send` returns `SendError::Full` at once with nothing queued.
An export's own thread wants to wait, since there is nothing else for it to do; a thread that tells many clients must not, since the slowest would hold up all of them, and what to do instead, such as to drop the client or to skip a message, is the program's to know.
A setting of the channel was rejected, since the call is where the reader of the code asks which it is, and one that panics or drops in silence was never in question.
A piece larger than `max_bytes` goes into an empty queue, so no piece waits for ever.
`send` in the handler itself, before it returns the response, would wait for a server that hasn't got the source yet, and hold the worker for good; its documentation says to use `try_send` there, as nothing in a type could tell the two apart.
Both say `SendError::Closed` once the client has gone, which ends a thread's loop; a client that takes nothing is gone after `write_timeout`, so `send` waits no longer than that.

**How a body ends.**
`End` or `finish` ends it in good order: the last chunk, or END_STREAM.
A failure has no status left to say it with, so the body ends short, in a way that the client can tell: over HTTP/1.1 the connection closes with no last chunk, over TLS with no close_notify either, and over HTTP/2 the stream is reset with `INTERNAL_ERROR`, and the connection's others go on.
An HTTP/1.0 client in cleartext can't tell, since the connection's end is its only sign of the body's end.
The error goes to `keratine.app` at `ERROR` as a 5xx does, with the request's method and path and how many bytes went.

- **A sender dropped without `finish` fails the body.**
  A thread that returns early with `?` would otherwise make a truncated export look whole.
  Of an endless body it is the end, since such a body has no whole to fall short of.
- **An error page when the first piece already fails** was rejected: the server would have to hold the head until the first piece is there, which a quiet stream of events may take an hour to have, and whose client waits for the head to know that it is connected.
  A handler checks what it can before it returns.

**Its length isn't known.**
There is no `Content-Length`; over HTTP/1.1 the body goes in chunks, and to an HTTP/1.0 client until the connection's end, with `Connection: close`.
A `HEAD`, a 204 and a 304 get the head alone, and the source is dropped without a call.
Letting a program state a length that it knows, as for a download copied from elsewhere, was left out: the server would have to check it against what the source gives, and nothing here needs it yet.

**What bounds the memory.**
Over HTTP/1.1 the next piece is asked for once the last has gone to the socket whole.
Over HTTP/2 it is asked for while the stream's own window has room (`data_room`) and the connection has at most 256 KiB for its socket, those in the writer's hands counted.
So a body holds a piece or two, whatever its length, and the size of a piece is the program's.
A piece that waits counts under `max_unsent_bytes`, and one whose client takes nothing for `write_timeout` is cut, both as for a whole body (`limits.md`); a quiet body, which has nothing to send, has no deadline.
It does take a place under `max_connections`, and over HTTP/2 under `max_concurrent_streams`, so 100 quiet streams fill one connection.

**Where the source runs.**
On a worker, with no lock of the server held, so a source that takes its time holds that worker and nothing else.
Over HTTP/1.1 the worker that has the connection goes on with its body; over HTTP/2 each pull is a task among the connection's requests, under the same share of the workers.
A worker lets others have their turn after 20 ms with one body, so a few fast downloads don't take every worker.
Pieces aren't gathered into larger ones: each goes as it comes, since the server can't know that a small piece isn't the one that a client waits for, so a program that writes rows joins some KiB of them itself.
`BodyReceiver` gives all that is queued as one piece, which does this for a sender.

**A body that is quiet.**
Over HTTP/1.1 its connection is parked, in its own phase, with an `epoll` event that says only that the peer has gone (`EPOLLRDHUP`), since bytes that come belong to a next request that nobody reads yet, and would report without end.
A client that closes its own side alone and goes on reading counts as gone; no browser and no common client does that, and telling it from one that left takes a write.
A client that vanishes with no FIN shows only when something is written to it, so a program whose stream may be quiet for long sends something now and then, or has the server ask it again (`longest_quiet`, #181).
The waker puts the connection into its shard's queue of work, as an HTTP/2 connection with requests waiting is put there.
Arming `EPOLLOUT` from the waking thread was rejected, since it races the worker that parks the connection, and needs the table's lock on a thread of the program's.
A wake that comes between `NotYet` and the parking isn't lost: it sets a flag (`Bell`), which the worker looks at after it has parked the connection.
The waker holds the server weakly, so a thread that keeps one keeps no connection alive, and a wake for a body that has ended does nothing.

**The source is dropped by a worker.**
Its `Drop` is the program's code, and may give a database connection back or take a lock, so where the poller finds a client gone or a deadline past, it hands the source to a worker instead.

**A server that stops.**
`stop` closes new work and lets what is open finish within `stop_timeout`, which is right for an export and useless for a stream of events, which would take the whole time at every stop and be cut.
So a source says whether it is endless (`is_endless`, `BodyReceiver::endless`): the server ends such a body in good order at once, and any other goes on until `stop_timeout` and is then cut, and counted.
Ending every body that is quiet was rejected, since an export that waits for its query is quiet too.
While the server drains, nothing is ended: clients are told to go elsewhere for their next request, and a stream goes on until the stop.

**`Response` stays `Clone`.**
Its clones share the one source, which goes with the first that is sent or asked, and the others fail as a body that failed.
Taking `Clone` away would have broken programs that keep a response of bytes to send again, for the sake of a kind that they don't use.

**What a filter does with it.**
`body()` is `None`, as #159 had it, so `keratine-gzip` passes it on as it came, with its `Vary`.
Compressing it was left out: a compressor that holds bytes back until it has a block would hold an event back too, and `kera-gzip` has no flush.
`take_source()` takes the source out, for a filter that puts its own around it with `with_body(Body::from_source(..))`.

**What an observer and the log say.**
`finished` comes when the response is final, which is before the first piece, so `elapsed` is the time to the head and the size is unknown; the log's line ends with `streamed` to say so.
Moving `finished` to the body's end was rejected: it comes on the request's thread with nothing between it and `started` (`observers.md`), and a stream of events would show in the log when it ends, a day later.
A query that a source runs therefore comes after its request's span has ended, and gets a trace of its own.

**A database export.**
`query_each` calls back for each row and returns at the last, so it can't be the inside of a pull, which returns after each piece.
An export pages by key instead, one query a piece, which also gives its connection back to the pool between two, or runs `query_each` on a thread of its own with `send`.

**Tests.**
`keratine-core/src/stream_tests.rs` has each of these over HTTP/1.1 and over HTTP/2 where both have it.
The first piece is read before the second is made; a body of 64 MiB whose client doesn't read stops being made after a few pieces, and then comes whole; a client that leaves, by closing or by a reset, has its source dropped while the body is quiet; one that takes nothing is cut after `write_timeout`; forty quiet bodies on two workers leave `/health` answering; and no wake is lost with four threads that push into one body.
`keratine-tls/src/tests_streamed.rs` sends 50 MB over TLS with both protocols and has a source fail halfway, read by `keratine-client`.
A bug planted for each failed the test meant for it: the look at `Bell` after parking left out, for each protocol, the bound on the output, the writer not told to come back, `EPOLLRDHUP` not asked for, a stalled body kept, endless bodies not told of the stop, a failure sent as a clean end, for each protocol, chunks to an HTTP/1.0 client, the source asked for a `HEAD`, a reset stream's source kept, and a sender not woken when its client goes.
Two of these had passed every test at first, the wake over HTTP/2 and the writer not told, and got tests of their own (`a_wake_before_the_source_has_answered_counts`, `a_body_that_waits_for_a_writer_is_not_forgotten`).
With `example-stream`, `curl -N` showed a row of `/export?rows=3&delay=400` every 400 ms and a line of `/ticks` every second, over HTTP/1.1 and with `--http2-prior-knowledge`, on 25 December 2026; SIGTERM with two of the latter open ended the program in 100 ms with status 0.
`/ticks` has since become `/events` ("Server-sent events (#181)").

## Server-sent events (#181)

A page that shows something as it happens listens with the browser's `EventSource` (WHATWG HTML, 9.2, "Server-sent events"), whose stream is an ordinary response of the type `text/event-stream` that doesn't end.
`event_stream()` gives an `EventSender` and the `Response`; `Event` is one event, and `Request::last_event_id` is where a client that comes back left off.
It is a small layer over `body_channel(..)` and `endless()`, in `keratine-core/src/event.rs`.

**An `Event` is a value that writes itself.**
Its `Display` is the wire's text, so a program that needs another queue, or a sender that waits, sends `event.to_string()` through a `BodySender`.

- **Any text is data.**
  A CR, an LF and a CR LF each end a line in the format, so each starts a new `data:` line, and arrives as an LF; that the three can't be told apart on arrival is the format's.
  A client drops one space after the colon, so one is always written, and data that begins with a space keeps it.
  Data of no bytes still takes its line, since a client drops an event with none.
- **A name and an id are refused, not cleaned, if a control character is in them.**
  A line break would add a field, and a client ignores an id with a NUL.
  The rest of the control characters go with them, since no name or id needs one, and an id comes back in a header field.
  An id with a space at an end is refused too, since a header field loses it, and the id that comes back would be another.
  The error is a 500 for the log, as `Cookie`'s are, and doesn't show the text.

**A listener that falls behind is ended.**
`EventSender::send` never waits, since the thread that tells many clients must not be held up by the slowest.
Once 64 KiB wait, it says `SendError::Full`, and the stream ends in good order after what is queued.
An `EventSource` then comes back by itself with the last id that it got, and a program that sends what came after that id loses nothing; if what it missed is more than 64 KiB, it gets that much more at each return.

- **To skip the event and go on**, which a program that keeps `BodySender`s may do.
  Rejected as the default: neither the page nor the program would see the gap.
- **To drop the oldest that wait.**
  Rejected: it is the same gap, elsewhere.
- **A setting for the queue's size.**
  Left out until something needs it; `body_channel` takes one.

**The server asks a quiet stream again, so nobody sends the comment.**
A quiet stream needs a line now and then: a proxy closes a connection that says nothing for 30 to 60 seconds, and a client that vanished without closing shows only when something is written to it.
The standard suggests a comment every 15 seconds or so.
`BodySource::longest_quiet` is how long a source may be left alone after a `NotYet` before the server asks it again, and the source of `event_stream` gives a comment when it is asked and has said nothing for 15 seconds.
The poller wakes four times a second in any case, and once a second it looks through one list of such bodies and has a worker ask those whose time has come, so a listener costs an entry in the list and, while it is quiet, one short turn of a worker every 15 seconds.
The comment comes 15 to a little over 16 seconds after the last event.
A stream with news gets none.

- **A thread or a timer for each listener.**
  Rejected: it would undo what #180 gained.
- **One thread of the events' own, started with the first stream.**
  Rejected: it needs the same list, and is a thread that no one stops and that a program didn't ask for, where the poller is there already and ends with the server.
- **The program's own thread, through a method that sends a comment.**
  Rejected: it is forgotten, and nothing shows that until a proxy is in front; and a program whose events come from its handlers has no such thread.
- **HTTP/2's PING from the server.**
  Rejected: it does nothing for HTTP/1.1, and a proxy counts what a stream sends.

Over HTTP/2 the comment does a second thing: `kera-h2` ends a connection whose client sends 1,000 PINGs with no DATA between them, and a comment is DATA.
A vanished client isn't found at the first comment: the write goes into the socket's buffer, and Linux gives up on the peer when its retransmissions run out, about 15 minutes after with its default `net.ipv4.tcp_retries2`, or at once if the peer's machine answers with a reset.
That time is Linux's documentation's, and wasn't measured here.
A `TCP_USER_TIMEOUT` on the socket would shorten it, for which std has `setsockopt_user_timeout`; it was left out here, since it would hold for every response and not for events alone.

**No list of listeners in core.**
The program keeps its senders in a `Vec` behind a `Mutex`, or in a map by user or by job, and tells them with `retain(|listener| listener.send(&event).is_ok())`, which forgets those that have gone.
A type for it was rejected: what a listener that comes back missed is the program's to know, and it has to be sent under the same lock that puts the listener in the list, or an event falls between the two.
`references/web.md` of `keratine-web` and `example-stream` show that lock.

**What the response says.**
`Cache-Control: no-cache` goes with it.
nginx's `X-Accel-Buffering: no` is left to the program, since it names one proxy's setting.
`keratine-gzip` passes the stream on, as any body that isn't in memory.
A stop ends the stream at once and a drain doesn't, as for any endless body.

**Tests.**
`keratine-core/src/event_tests.rs` reads what `Event` writes with the standard's own steps ("Interpreting an event stream"), and has the comment over HTTP/1.1 and over HTTP/2, the stream that falls behind, and a list that forgets who left.
`keratine-tls/src/tests_streamed.rs` has six listeners each over HTTP/2 with TLS, HTTP/1.1 with TLS and HTTP/1.1 in cleartext, on a server of four workers, read with `send_streaming`, each event before the next is sent, while `/health` answers.
A bug planted for each failed the test meant for it: a CR taken for no line break, the space after the colon left out, a name and an id not checked, a full stream that goes on, a source that is never asked again, one asked again only much later, and a comment at every `NotYet`.
The tests also found that a sender kept its body's waker after the client had gone, and so the server's entry for it, for as long as the program kept the sender; the receiver now lets go of it.

**In a browser.**
Headless Chrome 159 with a profile of its own opened `example-stream`'s page over HTTP/1.1 on 25 December 2026, read over its DevTools protocol.
The page showed `welcome: hello` and a second at a time, `second 26\nof its minute` with its line break, up to the id 1798140331.
SIGTERM then ended the server with status 0, and the page's `onerror` came at once.
The server was started again 4 seconds later, and 6 seconds after the stream had ended the browser asked by itself with `Last-Event-ID: 1798140331`, got `welcome: back after 1798140331`, the six seconds that it had missed, and then each new one as it came.
`curl -N` showed the same events over HTTP/1.1 and with `--http2-prior-knowledge`, and `Last-Event-ID: abc` got a first visit's.
A quiet stream of a program with no thread of its own, the sample of `references/web.md`, said its comment to `curl` 15.4 seconds after its last event.

## A file name in `attachment` (#154)

`Response::attachment` takes any file name (#154).
Until then a name such as `한글.pdf` went into `filename="…"` as raw UTF-8, which most clients read as ISO-8859-1 and some guess to be UTF-8 (RFC 6266, Appendix D).
A name outside ASCII now goes in `filename*`, encoded as RFC 8187 says, after a `filename` for a client that doesn't read the other, with `_` in place of each character that ASCII lacks; a name that is all ASCII is written as before.
`percent_encode` was not used for `filename*`: it escapes ``!#$&+^`|`` too, which RFC 8187's `attr-char` has, and though a client decodes those escapes all the same, the function that leaves exactly the `attr-char`s is a loop of ten lines.

## Cookies (#151, #166)

A `Cookie`'s text is checked where it is given, and a bad one is an error (#151).
Its name, value, path and domain were written as they were, so a value from input could add attributes with a `;`, such as `x; Domain=example.com; Max-Age=99999999`, and one with a CR or an LF lost the whole header later, in silence.
`Cookie::new`, `path` and `domain` return a `Result` now, as every method that input can reach does: a name is a token, a value RFC 6265's `cookie-octet`s (4.1.1), in double quotes or not, and a path and a domain have no control character and no `;`.
The error is a 500 whose message names the cookie and not its value, since the value is often a session's secret and the message goes to the log.
`expire_cookie` returns a `Result` for the same reason, so a handler can end with it, with no `Ok` around it.

- **Encoding the value.**
  Rejected: `Request::cookie`, and every script and server that reads the cookie, would have to decode it the same way.
- **Leaving a bad cookie out in silence.**
  Rejected: a login would then fail with nothing to say why.
- **`expire_cookie` that returns a `Response`, unchanged for a name that isn't a token.**
  Rejected for the same silence: browsers keep such a cookie when a script sets it, so a logout would leave it in place and say nothing.

A `Cookie` whose name starts with `__Host-` or `__Secure-` gets what browsers ask of that prefix (#166).
The draft that revises RFC 6265 (`draft-ietf-httpbis-rfc6265bis`, 4.1.3 and 5.4) has a browser ignore one with no `Secure`, and a `__Host-` one with a domain or a path other than `/`, comparing the prefix without case.
`expire_cookie("__Host-session")` sent no `Secure`, so a logout answered as if it had worked and left the session's cookie in the browser.
Both prefixes set `Secure` now, whatever `secure` was given, as `SameSite::None` already did, and so `expire_cookie` does too; `path` and `domain` fail for a `__Host-` name, with a 500 whose message names the cookie.
So no `Cookie` can be made that a browser would ignore for breaking these rules, and `with_cookie` still returns a `Response`.

Headless Chrome 159.0.8154.112 and Firefox 162.0, each with a new profile, were tried on 24 December 2026 against a `keratine-tls` server on the loopback, called `kera.test`, and did the same in every case.
Over HTTPS, `expire_cookie` left `__Host-session` and `__Secure-session` in the browser before the change, in capitals or not, and dropped them after it; it dropped `session` both times, whether that was set with `Secure` or without.
Both browsers ignored a new `__Host-` cookie with no `Secure`, with `Path=/admin` or with `Domain=kera.test`, and a new `__Secure-` one with no `Secure` alone.
Over cleartext HTTP, both ignored `session` with `Secure`, and kept and dropped it without.
Both hold `__Http-` to rules too, which revision 22 of the draft doesn't name: `expire_cookie("__Http-session")` still leaves its cookie, and `secure(true)` with `max_age(0)` is the way to drop it.

- **`Secure` on every cookie that `expire_cookie` drops.**
  Rejected: over cleartext HTTP a browser ignores it, so a program that serves plain HTTP would stop dropping its cookies.
- **An error for a prefix with no `Secure`.**
  Rejected: `secure` returns a `Cookie` and could not say so, so the error would come from `with_cookie`, which every handler that sets a cookie would then have to unwrap, for a mistake with one possible remedy.
- **A panic when such a cookie is added.**
  Rejected: a cookie is made in a handler, so the panic would end the server and every request in flight at the first login, not at startup.
- **Sending `Path=/` and no domain for a `__Host-` name, whatever was given.**
  Rejected: the caller asked for a cookie of another reach, and only the caller knows whether the name or the path is the mistake.
- **Letting `domain("")` through for `__Host-`, which both browsers kept.**
  Rejected: the draft asks a server for no `Domain` attribute at all, and an empty one says nothing that leaving it out doesn't.

`TestClient` reads `Max-Age` as a browser does (RFC 6265, 5.2.2), where it looked for `max-age=0` anywhere in the field, and so dropped a cookie whose value had that text or whose `Max-Age` was `05` (#166).
The last `Max-Age` counts, one that isn't a number is ignored, and zero or less drops the cookie.

## A header that can't be sent (#152)

A response's header that can't be sent is logged by its name, at `WARN` to `keratine.app` (#152).
One whose name isn't a token, or whose value has a CR, an LF or a NUL, is left out of the response, which keeps a value from adding a header; a redirect whose `Location` was built from input with a line break then went out as a 302 with none, and its author saw a blank page and no line.
The line has the request's method and path, escaped by `for_log`, and the names, escaped too, as `keratine: GET /go was answered without Location: …`; the value stays out, since it may be a secret, as a `Set-Cookie`'s is.
It is `keratine.app` and not `keratine.server`, since the handler or the filter that wrote the header is what has to change, as with a 5xx.
A header that the server writes itself and drops from a handler's response gets no line, whatever its value: `Content-Length`, `Date`, `Connection` and `Transfer-Encoding`, and over HTTP/2 the others that `is_ours` in `h2.rs` lists.
A client that finds a route with such a header can cause a line for each request, and no more, since one response's names share a line; that is what `log_requests` and a 5xx cost already, so nothing counts or bounds them, and `keratine.app=error` turns them off.
Through an `Async` appender's default a `WARN` waits for room where a request line is dropped, so such a flood slows its own requests down before it loses a warning.
A response with nothing wrong isn't looked at twice.
Over HTTP/1.1 `head_bytes` checks every byte as before, and its contract is as it was: `response_bytes` compares the length that came back with that of the lines it gave, and looks for the line that is missing only if they differ; over HTTP/2 `response_parts` had the check in its own loop.
Both give the names back to the caller, which has the request again from `App::run`, without its body.
A check in `App::handle` was rejected: it would show the warning to a test that has no server, and put the request's trace id on it, which has ended by the time the response is written, but it would read every header twice, and could come to disagree with what the server leaves out.
A 500 in place of the response was rejected too, since a client could then turn a page that works but for one header into an error.

## An error's headers, code and cause (#158)

An `HttpError` carries its response's headers, a code and its cause's type (#158).
A 401 has to have `WWW-Authenticate` (RFC 9110, 15.5.2) and a 429 or a 503 usually has `Retry-After`, and a handler that needed one gave up the error for a response of its own, which passed by `on_error`.
`with_header` keeps the fields on the error, and `error_response` puts them on the page, the default one or the application's; a field that the page has already stays, since the page knows its own body, such as its `Content-Type`.
They are checked where every response's are, as it is written, so one that can't be sent is left out and logged by its name, with no second check.
`unauthorized` sets no `WWW-Authenticate` by itself, since only the application knows its scheme, and a made-up one would open a browser's password dialog or name a scheme that isn't there.
`with_code` is the application's name for the failure, which the default JSON has as `code`, after the two fields it had, and only if there is one.
A 5xx's code is shown too, unlike its message: the application wrote it for its clients, where a message may be a database's own text.
RFC 9457's `application/problem+json` as the default page was rejected: it would change every client's `error` field, and an application that wants it writes it in `on_error`, from `code()`.

`exception.type` names the type that `?` converted, such as `kera_json::error::JsonError`, where it was `HttpError` for every 5xx.
`std::any::type_name` asks for `T: Any`, which in Rattle neither `E: std::error::Error` nor `E: 'static` gives, so the blanket `From` asks for `Error + Any`, which `DbError`, `JsonError`, `std::io::Error` and any other struct or enum with no parameters meets.
Three kinds of error no longer convert with `?`, and `.map_err(HttpError::internal)?` takes each of them, with no type's name:

- One that borrows, as the `PoisonError` of `count.lock()?` in a handler, which holds the guard: `a lifetime may not live long enough`.
- One of a type parameter with no `Any` bound, in an application's own generic function: `` `HttpError` doesn't implement `From<E>`, since `E` doesn't implement `Spelled` ``.
- One whose type has a parameter, as `jobs.send(7)?` with its `SendError<u32>`, or a `Box<io::Error>`.
  It compiles, and a proved build refuses it at the `?` with ``no proof can be generated yet for `Any` for a type that its `TypeId` doesn't determine in the logic``.

That was judged a fair price for the name of the errors that handlers meet most, a database's, a parser's and a file's: each is refused as the program is built and never at run time, the remedy is the one that a `String` already needs, and no crate or example here used `?` on such an error.
A panic ends the process before it can poison a lock, so `.lock().unwrap()` can't fail.
`HttpError::internal` still takes any `Display`, a `&str` too, and names no type, so its errors are `HttpError` in the log, as are those that the application makes with a status.
The name is found as the error is converted, which costs a lock and a lookup in std's table of names for each 5xx, and is a `&'static str`, so a clone of the error copies a pointer; std builds each type's name once and keeps it.
It goes to the log and to the request's span alone: it says how the server is built, which is no client's business, so no default page shows it.

- **The type's name from the text of `Debug`.**
  Rejected: a derived `Debug` starts with the type's name or its variant's, and one that is written by hand with anything.
- **Keeping the cause itself, as a `Box<dyn Error>`.**
  Rejected: `HttpError` is `Clone`, which a boxed error isn't, and an `on_error` page that could downcast the cause would tie a page to a driver's types.
