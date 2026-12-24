# Decisions: responses and errors

One part of the decisions; `notes/decisions.md` lists the others.
How one is sent is in `server.md`, and how its bytes are compressed in `gzip.md`.

## A response's body (#159)

A body was a `Vec<u8>`, in `Response` and in what a filter read.
`keratine-static` copied a file that lives in the program into one for each request, and HTTP/1.1 copied it again behind the head.
A body is now a `Body`, made by `From` out of a `Vec<u8>` or a `&'static [u8]`; `Response::bytes` and `with_body` take either, so a call with a `Vec` reads as before.
Only a call whose argument has no type of its own, such as `.collect()`, has to name `Vec<u8>` now.

**What a filter sees: `body() -> Option<&[u8]>`.**
`None` is for a body that isn't in memory whole, of which there is none yet.
A filter has to say what it does with such a body before there is one, so the day that there is, it compiles and does that.
`keratine-gzip` was the filter to try it on: `wants_gzip` is false for `None`, and the response goes on as it came.

- **`body() -> &[u8]` with an `is_whole()` beside it.**
  Rejected: a filter that doesn't ask compiles, takes a stream for an empty body, and sends that in its place.
- **`body() -> &Body`, with the methods on that.**
  Rejected for now: every filter would take one step more to the same `Option`, and nothing else about a body is of use to one yet.

`body_text()` still gives a `String`.
It is for looking at, in tests and logs, and never was the body itself, since it replaces what isn't UTF-8; it will be empty for a body that isn't in memory, and its doc sends a filter to `body`.

**How the bytes go.**
Over HTTP/1.1 the head and the first of the body are copied together up to 64 KiB, the piece that a secure layer is given at a time, so a small response still goes in one write and one record, and the rest of a larger one goes from where it is.
That holds for a `Vec` too, so a large answer that a handler made is no longer in memory twice while it is copied, and the 64 KiB are let go once they have gone.
A static file of up to 64 KiB is therefore copied once a request where it was copied twice, and a larger one not at all but for its beginning.
With 16 KiB in place of 64, a file of 60,000 bytes took a second write and cost the server no less (`notes/load.md`, "Static files with no copy in the response (#159)").
A vectored write of the head and the body would copy nothing in cleartext, and was left out: it is a second way through `Link::push` for the sake of at most 64 KiB.
Over HTTP/2 `ServerConnection::respond` takes a `Vec<u8>` or a `&'static [u8]`, as std's `Cow`, since `kera-h2` knows nothing of `keratine-core`; the DATA frames are still written into the connection's output, which is one copy, where there were two.
What waits for a slow client and is the program's own is not counted as memory; `decisions/limits.md` ("Responses that wait for their clients (#122)") says how.

**How a streamed body would join.**
What `Body` holds is private, so a third kind breaks no `match`: it needs a constructor of its own, and `body()` is `None` for it.
How it is produced, by a worker that blocks or by a callback as the socket takes it, is open, and so are these, which it has to settle:

- **Its length.**
  `response_bytes` and `response_parts` write `Content-Length` from the body; one of unknown length needs chunks over HTTP/1.1, and the end of the connection for an HTTP/1.0 client.
- **The bytes as they come.**
  `Outgoing` already sends one run of bytes and then turns to the next, which is where the next piece would be asked for; `kera-h2`'s server takes a whole body, and would need to take one in parts, as its client's `send_data` does.
- **`Response` is `Clone`.**
  What makes a stream mostly isn't, so either clones share it, or `Clone` goes; no filter in this repository clones a response.
- **A filter that changes a stream,** as one that compresses it would, needs a way to take the body out of the response and wrap it, which can be added beside `body()`.
- **`max_unsent_bytes`** would count what has been produced and not yet sent, as `held` in `Outgoing` does now.
- **A failure halfway** has no status left to say it with, and has to end short, as a cut response does.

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
