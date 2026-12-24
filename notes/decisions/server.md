# Decisions: the server

One part of the decisions; `notes/decisions.md` lists the others.
Stopping and draining are in `stopping.md`, the limits on connections, bodies and waiting requests in `limits.md`, and HTTPS in `https.md`.

## The server

Worker threads wait on every connection at once with `epoll`, and a poller thread accepts connections and closes those whose time is up.
A connection that waits for bytes, whether it is new, kept alive between requests, or halfway through a head or a body, is parked in a table and holds no thread.
Its socket is in an `epoll` set that reports it once and then not until it is armed again (`EPOLLONESHOT`), and the workers wait on that set; since #59 there is a set and a table for each shard, and each worker waits on its own shard's ("Shards of workers, and how many (#59)" below).
The worker that gets the event reads what has come, and `wire.rt` and `head.rt` take what they can from the bytes, as before.
If that makes a whole request, the same worker runs the app and writes the response, or as much of it as the socket takes; either way it then closes the connection or parks it again, arming its event itself.
So `workers` bounds requests being read, handled and answered, not connections, and `notes/load.md` measured a server with four workers answering `/health` in a fraction of a millisecond while a thousand clients held connections open without sending.

The first server gave each worker a connection to serve in turn, which was the simplest model with no readiness I/O.
A client that stalled held a worker, so as many stalled clients as there were workers stopped the server for `head_timeout`, and kept-alive connections used up workers while they idled.

The timeouts bound the whole of each part, not each read, and the poller keeps them now.
The head has `head_timeout` (10 seconds) to arrive in all, the body `body_timeout` (60 seconds), and a request that runs out gets a 408; an idle kept-alive connection gets `idle_timeout` more and is closed without a word.
On a kept-alive connection the head's time starts at its first byte (#132).
One deadline, `idle_timeout` and `head_timeout` after the last answer, served for both at first, so a request that began late in it had only what was left for its head: against `example-todo`, a head sent in two parts 1.5 seconds apart got 200 after 5 seconds of idling and 408 after 19.
Now a connection is idle from its answer (`Conn::is_idle`) until a byte comes that isn't part of an empty line, which ends that state and gives the head `head_timeout` from then.
It ends once for each request, so later bytes move nothing, and empty lines, which RFC 9112 (2.2) has a server skip, begin no request: a client that sends one now and then is closed when a silent one is, without a word, and so is one that sent only the CR of one.
So a client can hold a connection between two requests for `idle_timeout` and twice `head_timeout` at most.
Moving the deadline at each empty line was rejected for that bound, and closing a silent connection at `idle_timeout` alone, which the new deadline would allow, since it would shorten what programs have now.
A request that the client sent ahead begins as its predecessor's answer has gone, and an empty line sent ahead, as some clients put after a POST's body, no longer counts for one.
The first version had only a timeout per read, of 30 seconds: a byte every 29 seconds would have held a worker for days.
The poller sleeps until the earliest deadline it knows of, at most a quarter of a second, and looks through the table only when one has passed.
A worker that parks a connection doesn't wake it, so a deadline can be kept up to a quarter of a second late.

A timeout of `Duration::MAX` is no timeout (#137).
`Instant + Duration` panics when the sum doesn't fit, and a panic ends the process, so a program that turned a timeout off that way died as it accepted its first connection.
Every deadline that comes from `ServerConfig`, `stop_timeout`'s and the drain's included, is made by `time_after` in `server.rs`, which gives a time a century off where the sum doesn't fit, and the sum of `idle_timeout` and `head_timeout` stays at `Duration::MAX`.
Past that nothing changes: the poller sleeps a quarter of a second at most whatever the earliest deadline is, a shard keeps its earliest one in nanoseconds that stop short of 584 years, and `kera-h2` compares how long something has taken with its timeout, which adds nothing.
An `Option<Duration>` for each timeout was rejected: every program that sets one would write `Some`, for a value that few turn off.
`a_timeout_of_duration_max_is_no_timeout` serves both protocols with every timeout at `Duration::MAX`, a response that waits for its client among them, and stops; and it drains with no end.

How the pieces fit:

- **Sockets don't block, and what can't wait doesn't.**
  The poller writes only a 408, and that and the other refusals (a 400, a 413, `100 Continue`) go in one write or not at all.
  A client that hasn't read its earlier responses can fill its socket's buffer, and then a `100 Continue` that doesn't fit closes the connection instead of waiting.
- **A refused connection lingers, so that its client sees why (#131).**
  A 400, 408, 413, 431 or 503 goes before the rest of the request has come, and the socket was closed with it; Linux answers bytes that come to a closed socket with a reset, which fails a client that writes its whole body before it reads, and may take back the answer.
  Against `example-todo`, Python's `http.client` got `BrokenPipeError` for each of 30 POSTs of 20 MB, where `curl`, which reads while it sends, got the 413.
  Now the server does what RFC 9112 (9.6) describes: it sends the refusal and close_notify, shuts its own side, so that a client that reads to the end sees it at once, and parks the connection (`Phase::Lingering`) to read and drop what comes, over TLS without opening it.
  It ends when the client closes, when it has sent nothing for a second, or when the time that the request had is up, whichever comes first.
  A second is what an HTTP/2 connection lingers after its GOAWAY (`h2.rs`): past a round trip and a retransmission or two, and short enough that a client that keeps its socket and says nothing costs little.
  The time that the request had is `body_timeout` from its head's end, or what is left of `head_timeout` for one whose head didn't end, and the second for a 408, so a client can't hold a refused connection longer than one whose body was taken.
  The bytes aren't counted: a client may send bodies one after another on a kept-alive connection as fast, so a limit in bytes would bound nothing new, and it would reset the client with a large file, which is the one that this is for.
  A lingering connection holds its descriptor, its place in the table and its place under `max_connections`; the request's bytes, its body's room in `max_buffered_bytes` and the TLS layer are let go as it begins, and it takes a worker only to drop a turn's worth, 64 KiB, at a time.
  At `max_connections`, connections that linger keep new ones in the kernel's backlog, up to a second for each silent client, and up to `body_timeout` for one that goes on sending.
  A flood gains nothing by it, since a connection that sends nothing holds its place for `head_timeout`, ten times as long; closing at once when the server is full was rejected, since a server past `max_buffered_bytes` is when its 503s have to be read.
  `stop` doesn't wait for one that lingers, as over HTTP/2, nor count it as cut; one still there when the server has stopped is closed, which may reset it.
  Checked by hand on 22 December 2026 against `example-todo`: `http.client` got the 413 for each of 30 POSTs of 20 MB, and so did a client that wrote all of its body before it read.
  nginx's `lingering_close` does the same, with 5 seconds of silence and 30 in all.
  A response with `Connection: close` to a request that has come whole is closed at once as before, even when the client has sent more behind it: a client that asked for the close sends nothing more, and one that had sent its next request ahead to a server that drains or stops may still be reset, which is left as it was.
  A refusal that the socket doesn't take at once closes the connection as before too.
- **So does one whose bytes the TLS layer refuses, once its alert has gone (#141).**
  Cleartext sent to the TLS port, a handshake with nothing in common and a record that doesn't open had the alert written and the socket closed at once, so a client that was still sending got a reset: with 16 MiB behind the bytes that were refused, its writes failed with `Broken pipe` over HTTP/1.1, over HTTP/2 and before the handshake alike.
  Over HTTP/1.1 and in the handshake the same `linger` sends the alert, shuts the server's side, lets the layer go, and reads and drops, until a second of silence or the connection's own deadline: what is left of `head_timeout` in a handshake or a head and of `body_timeout` in a body, and `head_timeout` at most for a connection that was idle, whose `idle_timeout` is for a client that says nothing.
  Over HTTP/2 the alert goes behind the bytes that wait for the socket, which were sealed before it, and the connection lingers a second from then, as after its GOAWAY; the streams that it had are let go, since nothing more can be sealed for them.
  When a worker is writing outside the connection's lock (#69), it is told of the alert as of any other bytes, and sends it after its own; before, the socket was shut with no alert at all.
  Such a connection holds no worker, counts against `max_connections` and doesn't hold up `stop`, as one that lingers after a refusal.
  A fatal alert from the client is answered with none, and its connection lingers too, which ends as the client closes.
  Checked by hand on 23 December 2026 against `example-todo`, with Python's `ssl` over OpenSSL: of 30 connections each, all that sent 20 MB of cleartext read the alert `decode_error`, and all that sent 20 MB behind a record that doesn't open read `bad_record_mac`, over HTTP/1.1 and HTTP/2; with a build from the day before, every one of the 90 ended in `Broken pipe`.
- **A refusal of a HEAD has no body, as a route's answer has none (#134).**
  RFC 9110 (9.3.2) forbids it, and the refusals wrote theirs, over HTTP/2 as DATA that a client may take for a protocol error.
  Over HTTP/1.1 the connection reads whether the request is a HEAD from the first five bytes of its head, before the head is whole or parsed, since a head that is too long, never ends or can't be parsed is refused too, and the answer of a route asks the same field.
  `Inbox::first` gives those bytes and takes none, and the build proves that they are the first `count` of what no request has taken, or all of it when that is less.
  Over HTTP/2 `answer` reads it from the head that every event carries, whichever way the request is answered.
- **A response that the socket doesn't take whole is parked with its connection (#101).**
  A response that fits in the socket's buffer goes in one write, as before; what is left of a larger one waits in the connection (`Phase::Answer`), whose event is armed for writing alone, and a worker sends more each time the socket has room.
  A worker sends at most a MiB of it a turn, so that clients that read as fast as it writes don't keep the workers either.
  Nothing is read from the connection until the response has gone, so requests sent ahead wait for it, and are then served from the bytes already read.
  `write_timeout` bounds the wait for the client to take any of it, and starts again when it has, so a slow download goes on for as long as its client reads.
  Linux reports room only once about a third of the socket's buffer is free, so a slow client can be reading and bring no event within `write_timeout`; the poller therefore tries a write when the time is up, and cuts the connection only if the socket takes nothing.
  A response cut that way has no close_notify over TLS, so its client can't take it for a whole one.
  What the responses that wait hold together is bounded by `max_unsent_bytes` since #122 ("Responses that wait for their clients (#122)" in `decisions/limits.md`).
  What TLS says of its own waits the same way since #123 ("HTTPS: TLS from a crate beside the server (#39)" in `decisions/https.md`), so no worker writes to a socket in blocking mode at all.
- **A worker serves requests that a client sent ahead.**
  After a response, the bytes already read may hold the next request whole, and the worker serves it without parking, since `epoll` reports only bytes that are still in the socket.
- **A token can't reach the wrong connection.**
  A slot's token carries its generation, so an event for a connection that has gone finds nothing.
  The event is armed with the table's lock held, so no thread can take the connection before it is in its slot, and only the holder of the lock closes a parked one.
- **Accept failing doesn't spin.**
  When the process runs out of descriptors, accept fails while connections wait in the backlog, and a level-triggered listener would wake the poller over and over; it stops listening for 50 ms instead.
- **`stop`** raises an `eventfd` that wakes the poller, which closes the ports and the connections with no request in hand, while the workers serve the requests in hand with `Connection: close`; once those are done, or `stop_timeout` has run out, a second `eventfd` ends every thread ("Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md`).
- **An HTTP/2 connection is parked in the same table** (#36), shared as an `Arc` with the workers that answer its streams, and armed for writing as well when the socket hasn't taken all its bytes.
  Its requests run as jobs: a second `eventfd` in the same set, armed once for each job, wakes one idle worker each time.
  The poller looks at the HTTP/2 connections at most every 100 ms for their timeouts, which are each stream's, and `stop` sends them GOAWAY; "HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md` says why.

Options weighed:

- **`epoll` from Rattle's std, in the dialect.**
  Taken.
  `std::os::linux` has `epoll_create1`, `epoll_ctl_add`, `epoll_ctl_mod`, `epoll_wait` and `eventfd2` as plain functions over byte buffers, with contracts, and `TcpStream` has `set_nonblocking` and `as_raw_fd`.
  `keratine-core/src/poll.rs` wraps them in about 150 lines, whose only `unsafe` hands each new descriptor to an `OwnedFd`, and the build proved the calls' `requires` (the command's number in `may_pass`, the buffer's size) with no proof written.
  So keratine-core stays proved with no axioms, and nothing new calls C.
- **A small C shim over `epoll`.**
  Rejected: std had what was needed, and a shim would have added axioms to the verdict of every program that serves HTTP, and a C file to a crate that had none.
- **Waiting for an `epoll` wrapper in Rattle's std, with types for events and interest.**
  Not needed to fix the problem; `poll.rs` is private to keratine-core and small enough to give way to one.
- **A poller that reads every connection and queues whole requests for the workers.**
  Tried first, and rejected: each request crossed threads twice, and `/health` with kept-alive clients ran about a quarter slower than on the old server.
  Workers that wait on the set themselves read and answer in one thread, as the old server did.
- **A thread per connection.**
  Rejected: a thousand stalled clients would be a thousand threads, each with its stack, and a flood would make more.
- **Writing responses from the event loop too, so that a worker never holds a connection.**
  Rejected at first, for a gain only against clients that don't read, which `write_timeout` was thought to bound; it bounded each write and not the response, so two clients that read 32 MiB at 600 KB/s held both workers of a server and `/health` went unanswered (#101).
  The workers do it now, as above, and not the poller, for the reason that they read.
- **A deadline for the whole response, with the worker still blocked (#101).**
  Rejected: it would cut a large file on its way to a slow but honest client, and as many slow clients as workers would still stop the server until it ran out.
- **An `async` runtime.**
  Rejected: Rattle has none, and handlers that are plain functions are simpler to write and to prove.

Until #63 a parked connection's buffered bytes counted against nothing but its own limits, so a thousand clients that each sent most of a 10 MiB body held up to 10 GiB between them, and nothing limited connections but the process's descriptors.
`max_buffered_bytes` and `max_connections` bound both now ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`); a proxy in front, which buffers to disk, is still the remedy for large uploads from many clients.

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, two `Host` fields, a missing `Host` in HTTP/1.1, and an absolute form whose authority has no host or has user information (#136).

`Response::attachment` takes any file name (#154).
Until then a name such as `한글.pdf` went into `filename="…"` as raw UTF-8, which most clients read as ISO-8859-1 and some guess to be UTF-8 (RFC 6266, Appendix D).
A name outside ASCII now goes in `filename*`, encoded as RFC 8187 says, after a `filename` for a client that doesn't read the other, with `_` in place of each character that ASCII lacks; a name that is all ASCII is written as before.
`percent_encode` was not used for `filename*`: it escapes ``!#$&+^`|`` too, which RFC 8187's `attr-char` has, and though a client decodes those escapes all the same, the function that leaves exactly the `attr-char`s is a loop of ten lines.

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

A `before` filter returns `Result<Option<Response>, HttpError>`, named `BeforeResult` (#155).
`Ok(None)` goes on, `Ok(Some(response))` answers, and `Err(error)` is answered as a handler's error is: by `on_error` or the default page, with a 5xx logged and its message hidden, then through the `after` filters, and in an observer's `Outcome::error`, with no route.
It returned an `Option<Response>` until then, so a filter that refused a request wrote the refusal by hand, in a form of its own beside `on_error`'s, no observer saw an error, and a `DbError` had to become a response in the filter, with nothing in the log.
A redirect to a login page is no error, so a filter can still answer with a response of its own.
`after` stays as it is: it sees a response that is made, and what fails there has nowhere to go.

- **A second method beside `before`, for filters that fail.**
  Rejected: it would be two of `before` and two of `before_path` for one difference.
- **`Result<(), Response>`.**
  Rejected: an error would be a response that the filter wrote again, which is what this ends, and a redirect that is no error would be an `Err`.

A prefix of `App::path` and a path under it join with one slash (#114): the slashes that end the prefix are dropped, for routes, nested prefixes and filters alike.
Joined as they were, `path("/", …)` registered `//nested` for `/nested`, a pattern with an empty segment that no request matched, with no error at startup.
Refusing such a prefix with an `assert!` was rejected, since `/` as "no prefix" and `/api/` each have one plain meaning; a slash that ends a route's own path stays, since `/todos/` is another path than `/todos`.

A group is a `Routes`, whose filters are for the paths under its prefix (#156).
The closure of `App::path` got the `App` itself until then, so `api.before(…)` read as the group's and ran for every request, and `api.config(…)` set the whole application from inside a group.
`Routes` has the methods that add routes, `path`, `before` and `after`, and no other, so those that set the application don't compile there.
There is one `Routes`, at the root of the `App`, which every group's closure gets in turn with its own prefix in force; so the router still sees every route of the application, and the check of #153 finds a route that two groups register.
`App` keeps `get`, `before` and the rest as methods that hand on to it, since `app.get(…)` is how an application is written.

- **A filter goes by the path, not by the routes that the group registered.**
  It is for the prefix itself, with a slash at its end or not, and every path under it, compared segment by segment, whether or not a route is there and wherever a route was registered.
  A filter for the group's own routes alone was rejected: a path with no route would then answer 404 to a client that isn't logged in, which tells it what exists, and a route added elsewhere under `/admin` would be open with nothing in its code to say so.
- **A path is under a prefix however it is written.**
  Segments are decoded before they are compared, as the router does, so `/%61dmin` is `/admin`.
  A segment with an encoded slash is compared both whole, as a parameter takes it, and split, since a route such as `/files/*` gives its handler `private/a` for `/files/private%2Fa`, which a guard on `/files/private` would else let through.
  The path is read once for each place in the prefix where a `*` may begin, whole before it and split after it.
  Two readings, all whole and all split, weren't enough: `/{team}/files/*` served `private/x` for `/a%2Fb/files/private%2Fx` past a guard on `/{team}/files/private`, since neither reading has both the parameter and the prefix.
  A segment that doesn't decode is kept as it came, so the guard runs for `/admin/%ZZ` too, though no route can match it.
  Each of these errs to the side of running: a guard that runs for a path that is served by nothing costs a 401 in place of a 404.
  An empty segment is one, as in the router, so `//admin` isn't under `/admin`, and no route of the group matches it either; a wildcard route whose handler folds slashes or `..` checks what it folded itself.
- **`before` runs from the outside in, and `after` from the inside out, whatever the order of the code.**
  A filter's place is the number of segments in its group's prefix, 0 for the application's, and filters as deep as each other run in the order they were registered.
  So an inner filter can rely on the outer guards having let the request through, and the outermost `after` sees the response as every group left it, which `keratine_gzip::filter` needs.
  The place is found as a filter is registered, so a request pays nothing for it.
  The order of registration alone was rejected: a guard that `main` adds to the application after the routes are built would run after a group's filters, and an `after` that compresses, written above a group, would hand the group's a body that it can't read.
  An `after` in the reverse of its registration within one group, as some frameworks have it, was rejected too: `example-todo` adds gzip last so that it runs last, and two lines of one block run as they are read.
- **`before_path` is gone.**
  `before_path("/admin/*", …)` missed `/admin`, and `before_path("/admin", …)` missed all below it, so each read as a guard over more than it guarded, and one had to be registered twice.
  A group does what it did, `app.path("/admin", |admin| { admin.before(…); })`, with no route in it if the routes are elsewhere, and a prefix may have parameters.
  What is lost is a filter for one exact path or for a pattern with `*`; a filter that wants that reads `req.path()`.
  Keeping it beside the group's was rejected, since the shorter of the two ways would be the one that leaves a path open.

A handler gets what a check found from `guarded(guard, handler)` (#157).
`guard` is `Fn(&Request) -> Result<T, HttpError>`, `handler` is `Fn(&Request, T) -> HandlerResult`, and the two make a handler as any other, which `get` and the rest take.
A filter gets a `&Request` and can't add to it, so a route behind a login filter looked its session up a second time in the handler, and a handler that left the lookup out compiled.
Now the handler names the `User` that it takes, so it can't be registered without a guard that gives one, and the session is looked up once.
The guard runs as part of its route, after the router: its error is answered as the handler's own, an observer sees it with the route's pattern, and it can read path parameters.
So it isn't a way to close a prefix, which stays a group's `before`: a path with no route answers 404 without asking it.
It is a function that returns `impl Fn(&Request) -> HandlerResult`, in `guard.rs`; Rattle infers the closures' types from its bounds and proves it with no answer, so neither a method on `App` nor a boxed struct was needed.

- **Attributes on the request, as a servlet has.**
  Rejected: a lookup by name at run time, which the design principles leave out, and a handler whose filter is missing would compile and fail on a request.
- **Two guards that nest, `guarded(a, guarded(b, handler))`.**
  It doesn't compile, since the inner one takes the request alone, and a form that took it would hand the values over as nested pairs or need a function for each count of guards.
  A guard that calls both and returns a tuple is plain code, stops at the first that fails by `?`, and lets the second use what the first found.
- **A guard for a whole group, whose value every handler of the group gets.**
  Left out: `Routes` would need the value's type as a parameter, and each route names its guard in a few words as it is.

A handler gets its state from `with(&state, handler)` (#168).
`handler` is `Fn(&S, &Request) -> HandlerResult`, a function by its name or a closure, and `with` clones the state once, as the route is registered.
A handler owns what it uses, so `example-todo` cloned its repository into a name of its own before each of six closures, and a handler written as a function needed a closure around it.
With a guard, the two nest: `guarded(current_user, with(&todos, rename))`, where `rename` takes the state, the request and what the guard found.
For that, `with` returns a struct, `With`, in `state.rs`, that implements `Fn` twice, for `(&Request,)` and for `(&Request, T)`, where `guarded` returns an `impl Fn`; Rattle lets a program implement `Fn` for a type of its own, and proves it with no answer.
Which of the two a `With` is follows from the function in it, so a handler that takes a `User` still can't be registered without a guard, and the error names what the function lacks: `` `With<Todos, {closure}>` doesn't implement `Fn<(&Request,), …>`, since `{closure}` doesn't implement `Fn<(&Todos, &Request), …>` ``.
Its result is any type, so a guard and a filter take their state the same way, as `guarded(with(&users, current_user), …)` does.
The price is that a closure under `with` writes the types of its parameters, since `with` has no bound that says how many there are; the handlers' closures already wrote theirs.

- **A third function, `guarded_with(&todos, guard, handler)`, beside a `with` that returns an `impl Fn(&Request)`.**
  It compiled, and closures needed no types under it, but a guard with state and a filter with state would each want one more, where one `with` covers all.
- **`with(&todos, guarded(guard, rename))`, the state outside.**
  `guarded` would have to return a function of the state too, and a guard that needs another store than the handler does would have no place for it.
- **The state as one of the guard's values, in a tuple.**
  It needs no new function, but each request would clone the state, and each guard would be written for the state of the handlers behind it.
- **State on `App`, found by its type, as axum's `Extension` and actix-web's `web::Data` are.**
  Rejected: a lookup at run time, which the design principles leave out, and a handler whose state was never registered would compile and fail on a request.
- **State as a type parameter of `App` and `Routes`, as axum's `State` is.**
  Rejected: every function that takes a `Routes` would name the type, and all routes would share one state, or need a way to take a part of it.
- **A method on `Routes` for each, such as `get_with`.**
  Rejected: it doubles the methods, and doesn't reach `guarded`.

A parameter is read as a type through its `FromStr` (#172).
`path_param_as`, `param_as` and `require_param_as` are `path_param`, `param` and `require_param` with a type, as `body_as` is `body_json` with one.
A path value that doesn't parse names no resource, so it is a 404; a query or form one is a 400 that names the parameter and says what the type's `FromStr` said, so `T::Err` has to be `Display` there.
Missing is `None` in `param_as`, a 400 in `require_param_as`, and in a path a 500, since the pattern lacks the name.
An empty value, as a form sends for a field left blank, is there, so it is wrong for a number.
`param_as` drops the space around the value, as `param_i64` does; a path has none to drop.
`path_param_i64` and `param_i64` stay with the messages they had, since applications use them.

- **A closed set, `param_bool`, `param_u32` and so on.**
  Rejected: a method for each type and place, and none for an application's own enum, which `FromStr` covers.
- **`query_param_as` and `form_param_as`.**
  Left out: `param_as` reads both, the query string first, as `param_i64` does, and the client writes both, so telling them apart protects nothing.
- **A `bool` that takes `on`, `1` and `yes`.**
  Left out: Rattle's `FromStr` takes `true` and `false` alone, as Rust's does, and a type of the application's own can take more.

Two routes of one method with the same shape panic as the second is registered (#153).
The same shape is the same literals, parameters and `*` in the same places, whatever the parameters are called, as `/todos/{id}` and `/todos/{name}` have, and one path that two modules register.
The first registered ran and the other never did, with nothing to say so; it is a bug in the application that is there at startup, so `Router::add` asserts it, as `PathPattern::parse` asserts a malformed pattern, and names both patterns.
So there is no rule left for equally specific patterns: two that match one path have equal ranks only where each part is of the same kind, up to a `*` or the path's end, and a literal in one place equals the path's own text there, so the two have one shape.
Patterns that overlap without that, as `/{a}/new` and `/todos/{id}` do on `/todos/new`, are ranked from the first segment on, and both stay.
A HEAD route beside a GET one stays too, since HEAD falls back to GET and a route of its own overrides that.
A name that comes twice in one pattern panics as well, as `/a/{id}/b/{id}`, where `path_param("id")` gave the first and nothing gave the second.
A warning in the log was rejected: a route that never runs has no use to anyone, so the program shouldn't start with it.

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

## Shards of workers, and how many (#59)

`workers` was 32 on any machine, every worker waited on one `epoll` set, and every park and unpark took one `Mutex` over the one table of parked connections.
On 8 cores, `/health` answered half as many requests with 64 or 128 workers as with 32, and `/api/todos` on SQLite a third fewer (`notes/load.md`, "Workers past the core count, and shards (#59)").

**What was contended.**
`perf` isn't allowed on the machine, so a scratch build counted instead: each lock of the table was tried with `try_lock` first and its failures counted, the time it was held was timed, each worker's `epoll_wait` was timed, and `/proc/PID/task/*/status` gave the context switches.

- The fall came where the workers outnumbered the requests in hand, not where they passed the cores: against 50 connections, 40 workers answered 116,046/s and 56 answered 52,028/s, and 64 workers answered 124,851/s against 100 connections and 48,953/s against 25.
  Turning the request log off didn't change it, so the logger, which #58 had moved off the workers, was not what they shared.
- With 32 workers, a fifth to a quarter of the table's locks found it taken, and it was held 0.77 µs on average; with 64, more than a third, and it was held 1.87 µs.
  The lock is held across `epoll_ctl`, which takes the set's own mutex in the kernel, the one that `epoll_wait` takes to hand out an event; so every worker queued on two locks, the second of them while holding the first.
- With 64 workers, 46% of the waits on the set slept, against 1% with 32, and the process made four to five times the voluntary context switches: with more workers than requests in hand, the idle ones sleep on the set, and each request wakes one, through the set's locks again.

**What was done: shards, as Jetty's selectors.**
The table, its set and the workers are split into shards, `min(processors, workers / 4)` of them, at least one and at most 64; each has its own `epoll` set and table, and its share of the workers wait on its set alone.
The poller gives each new connection to the next shard in turn, and the connection stays in that shard, over HTTP/2 too; its token carries the shard in 8 bits beside its slot's 24 and its generation's 32, so an event finds its table, and the poller's timeouts and `stop` go through every shard.
After it, about 1% of the table's locks found it taken, at 32 workers and at 64, and 64 workers answered `/health` at 225,443/s and 272,629/s against 84,131/s and 97,302/s before.
More of the waits slept after the change than before, 37% at 64 workers, so sleeping on a set was not what cost; sharing one set and one lock among every worker was.
At 64 workers, one shard answered 91,476/s, as one set did before, two 129,602/s, four 194,219/s and eight 222,632/s, and 16 or 32 shards at 128 workers did no better than 8 within the noise, so the count follows the processors.

**A shard whose workers are all held.**
A connection that stays in one shard can wait while that shard's workers are all in handlers that wait, such as on a slow query, though other shards' workers are free; with one set, any free worker took it.
So each shard counts its workers that wait and how often they come back from waiting, and the poller, which looks every 20 ms while some shard has no worker waiting, marks a shard stuck when none of its workers waits and none has come back since its last look, and arms a nudge in the set of the shard with the most workers waiting.
A worker, before it waits on its own set, takes the events of a stuck shard without waiting, up to 64 a turn, until one of the shard's own workers comes back; the poller unmarks the shard at its next look.
So a connection whose shard is stuck waits for two looks of the poller, 20 to 40 ms, not for a handler to finish; with the poller's marking left out, a request on such a shard took 2.9 seconds in #59's test.
A shard that is merely busy keeps coming back from its waits, so it is never marked, and the help costs a worker's turn three atomic counts and a load.

**How help starts (#68).**
The poller sleeps up to 250 ms when nothing is due, so in #59 its looks every 20 ms began only when a sleep ended that found a shard held, and help took up to about 270 ms to start.
Now the worker that takes a shard's last waiting place, which it knows from what its count of waiting workers was before it took one away, wakes the poller through an `eventfd` in the poller's set, `held`, so the looks begin at once.
A flag, `is_watching`, says the poller is looking already: the worker raises `held` only if it finds the flag clear and is the one that sets it, and the poller clears it before each look reads the shards and sets it again while it goes on looking.
Of a worker's taking the last place and the look's reading of that shard, one sees the other, since all four are sequentially consistent, so a shard held just after a look still wakes the poller, and `held` is raised at most once between two looks.
The poller goes on looking until 250 ms pass with no shard held, not only while one is: a busy server's shards are held now and then, and a first version, which stopped at the first look that found none held, was woken twice a look under load, by its timer and by `held`, 77 to 105 times a second.
In the common path, then, a worker's turn pays one comparison more, of a value it already has; the turn that takes a shard's last place loads the flag too, which the poller writes at each look.
Under full load the poller wakes about 70 times a second where it woke 10 to 36, and each wake took the shards' table locks twice, to find the earliest deadline and those that had passed, which was most of its cost until #91 ("A wake that takes no lock (#91)" below): `perf` gave its thread 15 of 9,185 samples of the server on `/health`, against 1 of 8,614 before, and the rates and the server's processor time for each request stayed within the noise (`notes/load.md`, "Waking the poller for a held shard (#68)").
`a_shard_whose_workers_are_all_held_is_helped_by_the_others` holds the four workers of one shard in handlers three times, each 600 ms after the last, once the poller has stopped looking and gone back to its long sleep, and a request on a fifth connection of that shard is answered each time in under 100 ms; it took 20 to 25 ms in two runs, and with the wake left out 164 to 184 ms in two, which the test refused.

- **A shard marked to watch, for a worker of another shard about to wait.**
  Rejected: a worker of another shard that already waits on its own set doesn't go round until an event comes, so on a quiet server no one would look, and each worker would have to tell a held shard from a busy one itself, which the poller's two looks do once for all.
- **Looking every 20 ms always.**
  Rejected: an idle server would wake 50 times a second for nothing, where the wake costs only the turns that take a shard's last place.
- **Marking the shard stuck at the wake, without the second look.**
  Rejected: a shard whose last worker was just taken is as often busy as held, and a busy one marked stuck would have the other shards' workers polling its set on every turn.

**A wake that takes no lock (#91).**
Each wake of the poller took every shard's table lock twice, once to find the earliest deadline before it slept and once to see whether one had passed, and under load, where workers take the same locks for each connection they park or take, it spun on them: 7 of its 15 samples in #68's profile were in `os::lock::contend`.
Now each shard keeps its earliest deadline in an `AtomicU64` beside its table, as nanoseconds after an `Instant` of the shard's own, with `u64::MAX` for none; the poller reads it without the lock, and takes the lock only for a shard whose deadline has come, to close what has passed and set the value again.
The value is written only while the table's lock is held: a park lowers it with `fetch_min`, and `expire` stores what it found, which may raise it, so a raise can't undo a lower value that a park wrote at the same time.
It means what `Parked::earliest` meant, that no parked connection's deadline is earlier: a worker that takes a connection out leaves it as it was, and the poller's look once it has come finds nothing to close and sets it right, as before.
A park that the poller's read misses is seen at its next wake, within 250 ms, which is what a read under the lock gave too, since a park after the read was missed the same way.
`the_poller_takes_no_table_lock_on_a_wake_where_no_deadline_has_come` parks a connection in each shard with its deadline 10 seconds off, holds every shard's table lock for a second, and counts the poller's wakes meanwhile: 4 in each of 20 runs on two processors, where the test asks for 2; with the lock taken again for the check of what has passed, it counted 0, and with it taken in `earliest` alone, 1, the wake already past it, and the test refused both.
Under load on `/health` at O3, the poller's processor time fell from 16 to 31 ms in 10 seconds to 6 to 11 ms, every run after below every run before, and its voluntary context switches from 67 to 72 a second to 56 to 58, which fits a dozen waits a second for a table lock that slept rather than spun, now gone; the rates and the server's processor time for each request stayed within the noise (`notes/load.md`, "The poller's deadlines read without a lock (#91)").

- **One atomic for the earliest deadline of all the shards.**
  Rejected: `expire` in one shard could then raise it only by reading every other shard's table, under their locks, which is what the poller did before.
- **`try_lock`, and a shard whose table is busy left for the next wake.**
  Rejected: under load a table is busy often, so a deadline that has passed could wait for many wakes, and the wake would still take the locks that are free.

**HTTP/2's jobs cross the shards.**
The ring of #60 stays one for the server, with its lock order and its turns ("Turns between connections (#60)" in `decisions/http2-server.md`), so one connection's streams still run on as many workers as are free, of every shard.
Its signal, an `eventfd` in every shard's set, is armed in each shard's set in turn, and a worker about to wait takes a job that waits in the ring, so that a job armed in a shard whose workers are all held goes to the first worker free anywhere.
`a_connection_s_streams_run_on_the_workers_of_every_shard` runs six handlers of 300 ms of one connection on eight workers in two shards in under 450 ms; with the signal armed in the first shard alone and no worker taking jobs before it waits, it took 601 ms, the four workers of one shard twice over.
A job whose signal is armed in a shard whose workers are all held waits for that shard to be helped, so before #68 it too could wait out the poller's sleep: under load the test took 572 to 584 ms three times, and on two processors (`taskset -c 0-1`), with the wake of #68 left out, it took 571 and 573 ms in 2 of 45 runs and 300 to 349 ms in the others; with it, 300 to 342 ms in 40 runs.
With #91's lock-free wake as well, 40 runs on two processors at a load average of 32 to 35 took 301 to 330 ms, and one 385 ms, so the bound came down from 550 ms to 450 ms, which still refuses the 600 ms of one shard's workers twice over, and the test then passed 20 runs in a row there.

**The default: four workers for each processor.**
`ServerConfig::workers` is four times `std::thread::available_parallelism()` by default, at least 8 and at most 256, which is 32 on the 8 cores that measured it, the default before.
Workers past the processors are there for handlers that wait, such as on a database or another service, while the processors serve other requests; after the change, 64 and 128 workers answered `/health` as fast as 32, so the multiple costs little where handlers don't wait.
The processors are counted by `kera_cgroup::available_parallelism`, which since #67 reads a control group's CPU quota as well as the affinity mask, so a container limited to one processor gets 8 workers in one shard; "Processors and memory from the control group (#67)" below says how.
Past about 32, `/api/todos` waits for the pool's connections instead, 10 by default: with the default pool, 64 workers answered up to a fifth fewer than 32, and with a pool of 64 connections as many, so a database's handlers want a pool about as large as the workers, which is `keratine-db`'s to say.

**Options weighed.**

- **`SO_REUSEPORT`, a listener for each shard.**
  Rejected: accepting wasn't contended, since one poller accepts, and the kernel spreads connections by a hash of their addresses, which for a few clients from one host, such as a proxy's, can be uneven, where turns are even.
- **Separate threads for sockets and for handlers, as Jetty's selectors and its `QueuedThreadPool`.**
  Rejected again, as in "The server" above: each request would cross threads, which measured a quarter slower.
  A shard's workers both wait on its set and run handlers, which is Jetty's Execute-Produce-Consume on every thread.
- **Workers that take any shard's events whenever theirs has none.**
  Rejected: looking at another set costs a system call for each, on every turn that finds its own set empty, where helping only a stuck shard costs an atomic load.
- **Arming outside the table's lock, to hold it shorter.**
  Rejected: a connection that the poller closed meanwhile, at its deadline or at `stop`, could have its descriptor given out again before the arm, which would then watch another socket under the old token.
- **A default of one worker for each processor.**
  Rejected: it would leave the processors idle while handlers wait on a database, which is what most handlers of a web application do.

## Processors and memory from the control group (#67)

Since #59 the server's workers and shards follow the processors, and since #66 `keratine-db`'s pool does too, but Rattle's `std::thread::available_parallelism` counts the processors in the thread's affinity mask and nothing else.
A container that Docker's `--cpus 1`, Kubernetes' `resources.limits.cpu: 1` or Cloud Run's 1 vCPU limits to one processor's time sets no affinity, only a CPU quota in its control group, so on a machine of 64 cores it got 256 workers in 64 shards and a pool of 64 connections, for the time of one processor.

**How the count is read: as Rust's std and the JVM read it.**
Rust's std reads the quota in `available_parallelism` (`cgroups::quota` in `library/std/src/sys/pal/unix/thread.rs`), and so do the JVM, through `-XX:+UseContainerSupport`, on by default since JDK 10 (`CgroupSubsystem::active_processor_count` in HotSpot), and Go's `GOMAXPROCS` since Go 1.25.
`kera_cgroup::available_parallelism` does what they do:

- `/proc/self/cgroup` names the process's group: a v1 line that lists the controller, such as `5:cpu,cpuacct:/docker/0123abcd`, comes before v2's `0::/system.slice/app.service`, since a hybrid system keeps the controller in v1, as Rust's std decides.
- `/proc/self/mountinfo` says where the hierarchy is mounted, and what group its mount shows: a `cgroup2` mount for v2, and for v1 a `cgroup` mount whose options name the controller.
  A container on a v1 host without a group namespace mounts its own group at `/sys/fs/cgroup/cpu,cpuacct` while `/proc/self/cgroup` names it as `/docker/ID`, so the mount's root, the fourth field, is taken off the group's path, as Rust's `find_mountpoint` does.
  If `mountinfo` can't be read, the places where systemd and Docker mount them are tried, `/sys/fs/cgroup` for v2 and `/sys/fs/cgroup/cpu` and `/sys/fs/cgroup/cpu,cpuacct` for v1.
  The process's own group has to be there (with `cgroup.controllers` in v2, as Rust checks), or the files are another group's and nothing is read.
- The quota is `cpu.max`'s `QUOTA PERIOD` in v2, and `cpu.cfs_quota_us` over `cpu.cfs_period_us` in v1, where -1 is none, and `max` in v2; each group from the process's own up to the mount is read, and the smallest counts, since a parent's quota limits its children, as Rust walks up too.
- The processors are the quota over its period, rounded up, and never more than the affinity mask allows.
- A file that is absent or can't be read, or doesn't parse, is no quota, as in Rust, so nothing that the system shows makes it fail; on a machine with no quota the count is the affinity mask's, as before.

**Rounded up, as the JVM does, not down, as Rust does.**
Rust's std divides and truncates, then takes at least 1, so 1.5 processors are 1; the JVM takes the ceiling of the quota over the period.
Rounding up was taken: a quota of 1.5 lets the process run on two processors at once for part of each period, and the workers are four a processor anyway, so the difference is 4 workers and one shard; rounding down would leave half a processor's time to fewer threads than the quota allows.

**Where it lives: `kera-cgroup`, which both `keratine-core` and `keratine-db` take.**
The reading is general, a program that is not a Keratine one may want it, and `keratine-db` needs it as much as the server does, while neither may depend on the other, so it is a `kera-*` crate on std alone, as `AGENTS.md` says of general code.
Its `available_parallelism` has the signature of std's, so a caller swaps one for the other; `cpu_quota` and `memory_limit` give the parts, and `Cgroup::under(root)` reads the same files under another directory, which is how its tests write v1, v2, `max`, half a processor and a quota above the affinity mask.
`max_buffered_bytes`' default (#63) read v2's `memory.max` in the process's own group alone, with code of its own in `server.rs`; it now takes `kera_cgroup::memory_limit`, which shares the finding of the group with the quota, walks up as it does, and reads v1's `memory.limit_in_bytes`, where a value of 2^62 or more is v1's way of saying none (9223372036854771712 with 4 KiB pages).

**Options weighed.**

- **The JVM's CPU shares, `cpu.weight` or `cpu.shares`,** which the JVM counted before JDK 19, as Kubernetes' `requests.cpu` sets them, were not read: they are a weight relative to other groups and limit nothing when the machine is idle, which is why the JDK stopped counting them, and neither Rust nor Go reads them.
- **`cpuset.cpus.effective`** isn't read either: a cpuset limits the affinity mask, which `sched_getaffinity` already counts.
- **Reading the files once and keeping the answer** was rejected for now: they are read when a `ServerConfig` or a `PoolConfig` is made by default, a few small files once at startup, and a quota changed while the program runs is then seen by the next.
- **An `Option` in `ServerConfig` for the processors** was rejected: `workers` already is what a program sets when it knows better.

**Checked in a container.**
The server now logs `keratine: 8 workers in 1 shard` at info when it starts, so what it chose shows in every program's log.
On 21 December 2026, with Docker 29.10.1 on the 8-processor machine of #59, `example-todo`'s binary mounted into `ubuntu:24.04` as #56 did, and every container held to two processors with `--cpuset-cpus 6,7`, since another session was measuring on the other six:

| Runtime, hierarchy | `--cpus` | The server started |
|---|---|---|
| runc, cgroup v2 (`cpu.max` at `/sys/fs/cgroup`) | 1 | 8 workers in 1 shard |
| runc, cgroup v2 | none (`max 100000`) | 8 workers in 2 shards, the two processors of the mask |
| runc, cgroup v2 | 0.5 | 8 workers in 1 shard |
| runc, cgroup v2 | 1.5 | 8 workers in 2 shards |
| runc, cgroup v2 | 4, above the mask | 8 workers in 2 shards |
| runc, `--cgroupns=host` (`0::/system.slice/docker-ID.scope`) | 1, and none | 1 shard, and 2 |
| runsc (gVisor), a v1 hierarchy mounted from the container's group (`1:cpu:/ID`) | 1, and none (`-1`) | 1 shard, and 2 |

Workers are 8 in every row, since 4 a processor is under the least of 8 on one or two processors, so the shards tell the processors apart.
The unit test in `keratine-core` checks that the default is `(4 × kera_cgroup::available_parallelism()).clamp(8, 256)` on the host, 32 on its 8 processors, and that 8 workers on 1 processor wait in 1 shard and 32 on 8 in 8.
gVisor shows cgroup v1's layout even on a v2 host, with each controller's mount rooted at the container's own group, the case of Rust's `find_mountpoint`, so a gVisor sandbox gets its quota read too; Cloud Run's first generation, which runs one, wasn't tried.
On Kubernetes, in #89's kind cluster (v1.37.0, a node of cgroup v2 on the same 8 processors), a pod of `example-todo` with `limits.cpu: 1` and `memory: 256Mi` saw `100000 100000` in `cpu.max` and 268435456 in `memory.max`, and started with `keratine: 8 workers in 1 shard` and `request bodies held to 67108864 bytes (64 MiB) at once`; the same image with no limits started with `32 workers in 8 shards` and 7,764 MiB, the machine's.
On Cloud Run, on 21 December 2026, [til](https://github.com/benelog/til) at Keratine 6ace08d, a revision of `--cpu 1` and `--memory 512Mi` in asia-northeast1 with no traffic, started on the second generation with `keratine: 8 workers in 2 shards` and `request bodies held to 134217728 bytes (128 MiB) at once`.
The memory is the revision's, a quarter of it as #80 takes; the two shards are startup CPU boost's, which Cloud Run turns on by default and which gives a revision of 1 vCPU 2 while its instance starts and for 10 seconds after, so the quota that the server reads at its start is 2, and its shards stay 2 for the time of one processor after.
That costs little, since the workers are 8 either way, and a program that wants the shards of 1 deploys with `--no-cpu-boost`, which wasn't tried here.
On the first generation the reading wasn't reached: til looks up its database by name before it starts the server, which fails there ("Names on Cloud Run's first generation (#49)" in `decisions/client.md`).

## Where it listens, in the log and in the error (#169)

`start` logged its workers and its limits and not its address, so a program that only called `app.start(8080)` never said where it was, and nobody learned what port 0 had become.
It now logs `keratine: listening on http://0.0.0.0:8080` for each listener, at `INFO` to `keratine.server`, from `local_addr` and so with the port that was bound.

- **A URL, for cleartext or TLS.**
  The scheme says which in one word that a terminal turns into a link, where `(TLS)` behind an address would be one more thing to read.
  The host is the one bound, `0.0.0.0` included: `localhost` there would hide whether other machines can reach it.
- **Last of the startup lines, and before the poller starts.**
  The last line is where a person looks, and no request can be logged above it.
  If Linux then refuses a thread, the line has been written and `start` returns the error all the same.
- **`example-todo` lost its own two lines,** `Todo: http://localhost:8080` and the one for HTTPS, which said the same.

A port that was taken gave `Address already in use (os error 98)`, which named no address, let alone which of several.
The error is now `cannot listen on 0.0.0.0:8080: Address already in use (os error 98)`, for whatever `TcpListener::bind` refuses, a name that doesn't resolve included, and its `kind()` is the cause's.
Its `raw_os_error()` is `None`, since an `io::Error` holds a number or a text; an error type of Keratine's own would have kept both, and was rejected, since it would change the signature of `start`, `start_at` and `serve` for a number that the kind and the text already tell.
`start` doesn't log the error, as it returns it and the program says it; `example-todo` logs `cannot start: ` and the error, where it named the cleartext port even when HTTPS's was the one taken.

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
