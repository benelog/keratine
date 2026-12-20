# Decisions: the server, its observers and logging

One part of the decisions; `notes/decisions.md` lists the others.

## The server

Worker threads wait on every connection at once with `epoll`, and a poller thread accepts connections and closes those whose time is up.
A connection that waits for bytes, whether it is new, kept alive between requests, or halfway through a head or a body, is parked in a table and holds no thread.
Its socket is in an `epoll` set that reports it once and then not until it is armed again (`EPOLLONESHOT`), and all the workers wait on that set.
The worker that gets the event reads what has come, and `wire.rt` and `head.rt` take what they can from the bytes, as before.
If that makes a whole request, the same worker runs the app and writes the response; either way it then closes the connection or parks it again, arming its event itself.
So `workers` bounds requests being read, handled and answered, not connections, and `notes/load.md` measured a server with four workers answering `/health` in a fraction of a millisecond while a thousand clients held connections open without sending.

The first server gave each worker a connection to serve in turn, which was the simplest model with no readiness I/O.
A client that stalled held a worker, so as many stalled clients as there were workers stopped the server for `head_timeout`, and kept-alive connections used up workers while they idled.

The timeouts bound the whole of each part, not each read, and the poller keeps them now.
The head has `head_timeout` (10 seconds) to arrive in all, the body `body_timeout` (60 seconds), and a request that runs out gets a 408; an idle kept-alive connection gets `idle_timeout` more and is closed without a word.
The first version had only a timeout per read, of 30 seconds: a byte every 29 seconds would have held a worker for days.
The poller sleeps until the earliest deadline it knows of, at most a quarter of a second, and looks through the table only when one has passed.
A worker that parks a connection doesn't wake it, so a deadline can be kept up to a quarter of a second late.

How the pieces fit:

- **Sockets don't block, and what can't wait doesn't.**
  The poller writes only a 408, and that and the other refusals (a 400, a 413, `100 Continue`) go in one write or not at all.
  A client that hasn't read its earlier responses can fill its socket's buffer, and then a `100 Continue` that doesn't fit closes the connection instead of waiting.
- **A worker writes in blocking mode only when it has to.**
  A response that fits in the socket's buffer goes in one write; a larger one turns blocking on for the rest, within `write_timeout`, and off again.
- **A worker serves requests that a client sent ahead.**
  After a response, the bytes already read may hold the next request whole, and the worker serves it without parking, since `epoll` reports only bytes that are still in the socket.
- **A token can't reach the wrong connection.**
  A slot's token carries its generation, so an event for a connection that has gone finds nothing.
  The event is armed with the table's lock held, so no thread can take the connection before it is in its slot, and only the holder of the lock closes a parked one.
- **Accept failing doesn't spin.**
  When the process runs out of descriptors, accept fails while connections wait in the backlog, and a level-triggered listener would wake the poller over and over; it stops listening for 50 ms instead.
- **`stop`** raises an `eventfd` that wakes the poller, which closes the ports and the connections with no request in hand, while the workers serve the requests in hand with `Connection: close`; once those are done, or `stop_timeout` has run out, a second `eventfd` ends every thread ("Stopping on a signal, within a deadline (#56)" below).
- **An HTTP/2 connection is parked in the same table** (#36), shared as an `Arc` with the workers that answer its streams, and armed for writing as well when the socket hasn't taken all its bytes.
  Its requests run as jobs: a second `eventfd` in the same set, armed once for each job, wakes one idle worker each time.
  The poller looks at the HTTP/2 connections at most every 100 ms for their timeouts, which are each stream's, and `stop` sends them GOAWAY; "HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2.md` says why.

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
  Rejected for now: a response would have to be written in pieces as the socket takes them, for a gain only against clients that don't read, which `write_timeout` already bounds.
  A worker that holds a connection while writing is the one remaining way a slow client holds a thread.
- **An `async` runtime.**
  Rejected: Rattle has none, and handlers that are plain functions are simpler to write and to prove.

What remains: a parked connection's buffered bytes count against nothing but its own limits, so a thousand clients that each send most of a 10 MiB body hold up to 10 GiB between them.
`max_body_bytes` is the knob, and a proxy in front, which buffers to disk, is the remedy for large uploads from many clients.
Nor is there a limit on connections but the process's descriptors; when they run out, new connections wait in the backlog.

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, and a missing `Host` in HTTP/1.1.

## Stopping on a signal, within a deadline (#56)

A Keratine program didn't stop on SIGTERM: `example-todo` ended with `join`, which waits forever, and nothing called `stop`.
In a container the program is PID 1, which the kernel shields from a signal that it has no handler for, so under runc `docker stop` waited its 10 seconds and killed it with SIGKILL (exit 137), and under runsc it died at once with 143.
Either way the requests in flight were cut and the traces that `keratine-otel` held were lost, and Cloud Run, Kubernetes and systemd all send SIGTERM and kill after a grace period, Cloud Run's of 10 seconds.
Spring Boot's `server.shutdown=graceful`, Go's `http.Server.Shutdown` and Jetty's `GracefulHandler` were the precedents.

**The API: `Shutdown::subscribe()` first in `main`, then `server.stop_on(shutdown)`.**
Rattle's `std::signal::Signals` runs no handler: it blocks the signals and reads them from a `signalfd`, which works only if every thread blocks them, and a thread blocks what its parent blocked when it started.
So the subscription comes before any thread starts, and `Signals::new` itself refuses once one has, which `subscribe` passes on with a message that says where the call goes.
`App::start` taking the subscription itself was rejected for that reason: by the time the app starts, `Otel::start` and a database's pool have started threads, so it would always fail.
A type of Keratine's own was kept rather than `stop_on(signals)`, so that the signals are chosen once, SIGTERM and SIGINT for Ctrl-C, and the error says what to do; [til](https://github.com/benelog/til/blob/64c580b/src/main.rs) took the same steps by hand, and a program that wants neither keeps `join` and `stop`.
A signal that comes before `stop_on` stays pending, so one sent while the program starts stops the server as soon as it has started; the cost is that a program that subscribes and never calls `stop_on` can be stopped only by SIGKILL.

**What stopping does, after Jetty's `GracefulHandler`.**
Jetty 12's programming guide ([Server, HTTP, `GracefulHandler`](https://jetty.org/docs/jetty/12/programming-guide/server/http.html), read on 20 December 2026) has it stop the server "in a graceful way, by rejecting new requests but allowing existing requests to complete within a configurable timeout", the `Server`'s `stopTimeout`, which its example sets with `server.setStopTimeout(10_000)`, and says why: "stopping the server causes all TCP connections to be closed, so trying to write a response will result in a failure."
Keratine takes that shape, a bound on the requests in hand and then the close, as `ServerConfig::stop_timeout`.
It differs where Jetty "will start rejecting new requests with status code 503" and stops its connectors only once the requests in hand are done:

- **The ports close at once.**
  The poller drops the listeners as soon as `stop` begins, so the kernel refuses a new connection, and a load balancer or a client takes it elsewhere having sent nothing; a 503 is an answer, which a browser shows as an error page.
- **A connection with no request in hand is closed, not answered.**
  An HTTP/1.1 connection that waits for its next request, or is halfway through a head or a TLS handshake, is closed with close_notify where the socket takes it, as one is at `idle_timeout`; nothing of it was handled, and a client may send a request again that met a closed connection (RFC 9112, 9.3.1).
  A request whose head has come is in hand, its body still arriving included, and is served with `Connection: close`, which is read after the handler, so that a request handled while the server began to stop says it.
  An HTTP/2 connection sends GOAWAY with `NO_ERROR` and the last stream the client opened, which is how RFC 9113 (6.8) has a server refuse new requests on a connection that stays open, as #36's `stop` already did, and answers the streams it has.
- **An HTTP/2 response that waits for the client's windows goes on until the deadline.**
  #36's `stop` cut such a response when it closed the connections; now the workers and the poller run on while the server stops, taking WINDOW_UPDATEs and sending what they allow, so the response finishes if the client reads it, and is cut at the deadline if it doesn't.
  A connection that has sent its last bytes and only lingers, reading what the client still sends for up to a second, doesn't hold the stop.
  RFC 9113's two GOAWAYs, a first that names the highest stream id and a second after a round trip, were not taken: a stream that the client opened as the one GOAWAY went is not answered, and the RFC lets the client send it again.

Jetty's `NetworkConnectionLimit` and `QoSHandler`, on the same page, limit the connections and the requests in hand; they are management features of their own, weighed and left out here.

**The deadline: `stop_timeout`, 5 seconds by default, and what it cuts.**
`stop` waits until no connection is open, or until `stop_timeout` has run out from the call, or from the signal for `stop_on`.
Then it shuts both sides of every connection still open, with no close_notify over TLS, so an HTTP/1.1 client gets a response short of its `Content-Length` or none, and an HTTP/2 client a stream with no END_STREAM before the close; neither can take what it got for a whole response.
A handler that still runs can't be stopped, since a thread can't be interrupted, so its worker is let go and `stop` returns without it; the process ends when `main` returns, as `exit_group` ends every thread.
`Stopped::cut` counts the connections cut, and `keratine.server` logs them at `WARN`.
5 seconds leaves room, under Cloud Run's 10, for what `main` sends after the server and for the process to end; a request that takes longer is cut either way, by the deadline here or by SIGKILL there.
The open connections are counted by descriptor in a table that each connection's `Tracked` enters at its accept and leaves before its socket closes, so a descriptor that `stop` shuts can never be one that has closed and been given out again, such as a database's connection; it costs a lock at each accept and each close.

**A second signal ends the process at once,** with status 128 + its number (143 for SIGTERM), as the signal's default action would have, and with no flush: whoever sends it has chosen not to wait.
It is watched only while the server stops; one that comes during the flush after `stop_on` has returned stays pending, blocked, and the flush's own timeout bounds that wait instead.

**After the server: the traces, then the logs, then exit.**
`example-todo` stops the server, logs that it stopped, flushes `keratine-otel` with `Otel::flush` and a second, which waits up to that for the spans and again for the log records, then its console and its file with `Logger::flush` and a second, and returns, which exits 0.
The traces go after the server, since the requests that finish while it stops make spans and records too.
The logs, written from threads of their own by `kera-log`'s `Async` ("Writing logs from a thread of their own (#58)"), are flushed after them, since the collector's appender can still log, and they hold the line that says the server stopped.
With `stop_timeout`'s 5 seconds, the stop takes at most 8, inside the 10 that Cloud Run gives after SIGTERM.

**Tests.**
`keratine-core/src/tests.rs` and `h2_tests.rs` call `stop` in the test's process: a request in hand gets its whole response with `Connection: close` while a new connection is refused and an idle one is closed; a handler past `stop_timeout` is cut, with `cut` at 1; an idle server with a silent client and a half head stops at once; and an HTTP/2 response of 200,000 bytes against the client's first window of 65,535 finishes after GOAWAY once the client gives windows back, and is cut at the deadline if it never does.
SIGTERM can't go to the test's own process without ending the runner, and Rattle's library can't start a process, so `keratine-core/stop:stop_test` is a shell test that starts `keratine-core/stop:serve` and talks to it over bash's `/dev/tcp`.
Idle, it exits 0 within about 30 ms on SIGTERM and on SIGINT; with a request in hand, the response comes whole, a new connection is refused meanwhile, and it exits 0; with a handler past a `stop_timeout` of 500 ms, it exits 0 at about 530 ms with no response; and a second SIGTERM ends it at once with 143.
The listeners left open, planted in the poller, failed it at "a new connection was taken while stopping".

Checked by hand on 20 December 2026, with Rattle at 3237c1496: `example-todo` started with `bazel run` exited 0 between 27 and 48 ms after `kill -TERM` when idle; a POST whose body was half sent at the signal got its whole 201 with `Connection: close` once the rest came, while a new connection was refused, and the program exited 0 at 365 ms; and an idle HTTPS connection got close_notify, which `openssl s_client -msg` printed.
With Docker 29.10.1 and the binary mounted into `ubuntu:24.04`, as in `decisions/client.md` ("Names on Cloud Run's first generation (#49)"), `docker stop` took 231 ms under runc, where the program is PID 1, and 246 ms under runsc release-20261214.0, and the container's exit code was 0 under both, where #49 saw 137 and 143.

## Observers, and OpenTelemetry in a crate of its own

A developer who writes a handler wants to see what it did: how long each request took, which SQL it ran, and how often, so that an N+1 is found before it ships.
OpenTelemetry is the common form for that, and a viewer such as Spider Sense, a collector and UI in one jar, already reads it.

A JVM gets traces from an agent that rewrites bytecode as classes load, so the application changes nothing.
Rattle has no such moment: a program is compiled and proved ahead of time, and Keratine looks nothing up by name at run time.
So a Keratine application is traced only where it hands something a tracer, and that is two calls in `main`.

`keratine-core` and `keratine-db` know nothing of OpenTelemetry.
Each offers an observer trait instead, `RequestObserver` with `App::observe` and `StatementObserver` with `Database::observed`, which costs an empty `Vec` or a `None` when nothing observes.
`keratine-otel` is the one crate that knows both tiers, and it implements both traits on one `Otel`, so neither tier depends on the other, as before.
`kera-otlp` has what isn't Keratine's: ids, W3C trace context, spans, the OTLP JSON encoding and the exporter, over std and `kera-json` alone.

- **The router names the route.**
  A span is named after the route's pattern, such as `GET /api/todos/{id}`, since a name per path would make a viewer group every id apart; so `Router::find` now returns the pattern with the handler.
  A request that no route took, a 404 or a `before` filter's answer, is named after its method alone, as the conventions say.
- **The current span lives in a thread-local.**
  The server serves a request on one thread from its first byte to its last, so the request's span is in a thread-local from `started` to `finished`, and a statement's observer reads it there for its parent.
  Passing it through `Request` was rejected, since `Database` is called from code that holds no request, as a repository is.
  `RequestObserver`'s documentation states the thread rule, since a server that one day serves requests on readiness I/O would break it.
- **Statements are observed in the pool.**
  `PooledConnection` times every call that reaches the driver, in one method, so a transaction's `BEGIN`, `COMMIT` and savepoints are spans too, of `StatementKind::Transaction`.
  Wrapping a driver's `Connection` was rejected, as it would need every driver's options type to name the wrapper; a driver now only says what it connects to, in `Connect::target`.
  The SQL goes into `db.query.text` with its `?` or `:name` placeholders; the parameters never leave the process.
- **The exporter never blocks a request.**
  A span goes into a bounded queue, and a thread of its own sends batches every half second, or at 512 spans, over a new connection each.
  Past 4,096 waiting spans it drops them and counts them, and a collector that isn't running is said once on standard error, not once a batch.
- **JSON, not protobuf.**
  OTLP/HTTP takes either, `kera-json` already writes JSON, and a protobuf encoder would be a new crate for no gain on a developer's machine.
  Ids are hex, as OTLP's JSON form says, and 64-bit numbers are strings, as protobuf's JSON mapping says.
- **Ids come from SplitMix64.**
  A trace id names a trace and guards nothing, so it needs to be unlikely to collide, not unpredictable; one seed from `/dev/urandom` and an atomic counter make ids without a system call or a lock.
- **A refused request is observed too.**
  A request that the server answers before it is whole, a 400, 408, 413, 431 or 501, never reaches `App::handle`, so the server tells the observers itself, through `RequestObserver::refused`, before it sends the error.
  It carries the method and target when the head was read, and `keratine-otel` makes it a server span of its own trace, named `HTTP` with the method `_OTHER` when the head couldn't be read.
  A connection that closes between requests, or idles out, is not a request and is not reported.
- **Sampling follows the caller.**
  A request whose `traceparent` says unsampled sends nothing, and every other request is traced, which is right for development; a ratio sampler can come when a production deployment needs one.
- **Configuration is OpenTelemetry's.**
  `Otel::from_env` reads `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_SERVICE_NAME` and `OTEL_SDK_DISABLED`, and gives `None` without an endpoint, so an application that is not asked to trace doesn't.
- **A remote collector is reached over TLS 1.3.**
  An `https://` endpoint goes through `kera-tls`, with the chain checked against the system's bundle, or the PEM file that `OTEL_EXPORTER_OTLP_CERTIFICATE` names, and the certificate against the endpoint's host, as the MySQL driver checks its server.
  The certificates are read at the first batch, not at startup, so a missing bundle is said by the exporter once, as a collector that is down is, and doesn't stop the application.
  `bazel run //kera-otlp:live_check -- URL [CA_FILE]` posts one span; on 20 December 2026 it was taken by a local TLS 1.3 server with a private P-256 CA, by host name and by IP address, and refused with the system's bundle alone.
- **A collector that asks for credentials gets headers.**
  `kera_otlp::Headers` goes on every request that an `HttpSink` makes, with `Headers::basic_auth` for RFC 7617's `Authorization: Basic`, and `Otel::from_env` reads `OTEL_EXPORTER_OTLP_HEADERS` and each signal's own `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `..._METRICS_HEADERS` and `..._LOGS_HEADERS`, whose headers go in place of the common ones of the same name, as the specification says.
  A name has to be a token and a value can't hold a control character, so a header from configuration can't add a line to the request, and the five headers that the sink writes itself are refused.
  The values are often secrets, so `Debug` prints the names alone and no error message quotes a value; they are not wiped, since the environment that they came from keeps them anyway.
  Before this, a collector that wanted a key needed a local collector or a proxy in front, which a viewer on a developer's machine, such as OpenObserve, shouldn't.

Checked on 20 December 2026 against Spider Sense 0.1.0 standalone, which reads OTLP/JSON: `example-todo --otel http://localhost:4000` showed each route as an endpoint, each statement with the routes that ran it, a caller's `traceparent` joined, and a request's queries as children of its span.
A scratch program that ran one `SELECT` 20 times a request was named by `findings` as an N+1, with its traces.
Checked on 20 December 2026 against two viewers that install as one program: otel-desktop-viewer 0.10.1 on `http://localhost:4318` kept the example's traces, metrics and logs, and OpenObserve's latest image, with `OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:5080/api/default` and `OTEL_EXPORTER_OTLP_HEADERS=Authorization=Basic%20…`, kept all three as well, where it answered 401 without the header.
Jaeger's all-in-one image took the traces and answered 404 at `/v1/metrics` and `/v1/logs`.

- **Metrics are what spans don't show.**
  A pool that is full shows as requests that wait with no slow statement, so `Database::observed` shows the observer the pool, through a `PoolView` that holds no connection, and `keratine-otel` sends `db.client.connection.count` by state, `.max` and `.pending_requests`, as OpenTelemetry's conventions name them.
  Beside them go `http.server.request.duration` and `db.client.operation.duration`, histograms with the conventions' bounds, so that a viewer that keeps no spans still has latency.
  Sums and histograms are cumulative from the start of the process, so a batch that is lost loses no count, and they go every 5 seconds from a thread of their own to `/v1/metrics` beside `/v1/traces`, or where `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` says.
  On 20 December 2026, six requests at once over a pool of two, with Spider Sense standalone reading, were named by `findings` as `pool-exhausted`, with 2 of 2 connections used and 4 callers waiting.

- **Logs go beside traces.**
  An `Otel` is a `kera_log::Appender`, which sends each record to `/v1/logs` as an OTLP log record, and a `kera_log::Context`, which adds `trace_id` and `span_id` to a record made while a request is served, so a file's pattern prints them with `%X{trace_id}` (#20).
  A record carries the trace and span of the request on its thread, from the thread-local that the spans use, as its own `traceId` and `spanId`, not as attributes.
  Records are grouped into one instrumentation scope per logger name, since Spider Sense reads the scope as the logger, and the logger's thread goes as `thread.name`.
  A 5xx's record carries `exception.type` and `exception.message`, through `Logger::log_with`; Rattle has no stack walking, so there is no `exception.stacktrace`.
  The endpoint is `/v1/logs` beside `/v1/traces`, or `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, and `OTEL_LOGS_EXPORTER=none` sends none; the console and the file still get every record.
- **A request's own line is in its trace.**
  `log_requests` writes the line before the observers hear that the request ended, so the thread-local still holds its span, and a file's line and the collector's record both carry its trace id.
  On 20 December 2026, `example-todo --otel http://localhost:4000` against Spider Sense 1.0.0 standalone, with its table renamed under it to force a 500, showed the 5xx's record under `keratine.app` with the trace and span of the request, `exception.type` and `exception.message`, and its request line under `keratine.requests` in the same trace; the trace's page listed the record beside its two spans, and standard error printed the same message as before.
- **One batcher for spans and records.**
  `Exporter` and `LogExporter` are the same queue and thread over a different encoder, so both drop past `max_queue` rather than block the thread that made them.
  Their own failures go to standard error with `eprintln!`, never to a logger, so that a collector that is down can't feed its failure back into the logs it fails to take.

## Compression where no proxy compresses: `keratine-gzip` (#53)

The server sends a body as the handler made it, and behind nginx or Caddy the proxy compresses.
Cloud Run's front end terminates TLS and doesn't compress what a container answers, so there an application compresses or sends everything in full.
[til](https://github.com/benelog/til/blob/64c580b/src/compress.rs), which runs there, wrote a filter of 60 lines over `after`, and `keratine-gzip` is that filter, moved with its tests, and settled on the points below.

- **A crate of its own, beside keratine-core.**
  Decided on 20 December 2026.
  Core already takes `kera-json` and `kera-log`, and could have taken `kera-gzip` and offered `app.compress()`, as it offers `app.log_requests()`.
  A crate of its own was taken, as `keratine-otel` is one, so that a program behind a proxy builds and proves none of it, and core takes only what the web tier itself needs; the cost is one more label.
  The filter needs nothing of core's but `after`, `Request` and `Response`, so core has no hook to add for it.
- **The name says what it is tied to.**
  It takes core's `Request` and `Response`, so it is a `keratine-*` crate and not a `kera-*` one, and it writes one coding, gzip, as `keratine-otel` names OpenTelemetry and `keratine-sqlite` names SQLite.
  `keratine-compress` was rejected, since it would promise codings that it doesn't have; brotli or zstd would be a crate beside it, tied to its own coder.
- **One call, and it is a filter.**
  `app.after(keratine_gzip::filter)` turns it on.
  `after` filters run in the order they were added, so it goes last, after those that set headers or change a body; `example-todo` adds it in `main`, after `routes::build`.
  A function that adds the filter for the application, as `keratine_gzip::enable(&mut app)`, was rejected, since it would hide the filter's place in that order, which decides what it sees.
- **What is compressed is til's rule, with one more test.**
  The request's `Accept-Encoding` takes gzip, the response has no `Content-Encoding`, its status allows a body (not 1xx, 204 or 304) and is not 206, its body has at least 512 bytes, and its type is text, JSON, JavaScript, XML, a web manifest, XHTML or SVG.
  Added here: the gzip has to be smaller than the body, or the body goes as it is, so a body that doesn't shrink costs one compression and no bytes.
- **`Accept-Encoding` is read as RFC 9110 (12.5.3) writes it.**
  Every field of the name is one list, a weight of 0 with up to three zeros after the point refuses gzip, `x-gzip` counts as `gzip` (8.4.1.3), and `*` covers gzip when gzip isn't named.
  til read only the first field and knew neither `x-gzip` nor `*`; a weight that isn't a number counts as accepting, as it did in til.
- **Every response says `Vary: Accept-Encoding`.**
  It is added, not set, since a page may vary by `Cookie` too, and left out only when a `Vary` already names `Accept-Encoding` or `*`.
  A response that isn't compressed says it too, since the same URL may be compressed another time, and a cache must not hand gzip to a client that didn't ask for it.
- **Nothing is compressed twice.**
  A response with `Content-Encoding` is left alone, and a proxy in front follows the same rule, so one behind a proxy that compresses sends gzip that the proxy passes on.
  A handler that compresses ahead, such as one that serves static files compressed once at startup, sets `Content-Encoding` itself; `accepts_gzip`, `compressible` and `MIN_SIZE` are public for it.
- **A HEAD is compressed as its GET would be.**
  RFC 9110 (9.3.2) says that a server SHOULD send the same header fields for a HEAD as for a GET, and MAY leave out those whose value is known only while making the content.
  Core answers a HEAD with the GET route, whose body the server leaves out, so the filter compresses that body, and `Content-Length` and `Content-Encoding` are those of the GET: a client that sizes a download by its HEAD gets the size that the GET sends.
  Leaving a HEAD alone was rejected: it would save one compression, on a request that is rare and whose route has already made the whole body, and would give the fields of another representation than the GET's.
- **A range is of the bytes sent.**
  Core doesn't answer `Range`: it sends a 200 with the whole body, which RFC 9110 (14.2) allows a server to do, so a `Range` request gets the whole compressed body.
  A handler that answers a 206 itself sends a range of a representation that it chose, so the filter leaves a 206, and any response with `Content-Range`, alone; compressing a range would give bytes that are a range of nothing.
  Ranges over a compressed file, if static files (#52) answer them, are ranges of the gzip bytes, which that handler compresses itself and marks with `Content-Encoding`.
- **A strong `ETag` becomes weak when the body is compressed.**
  A strong validator names one representation's bytes (RFC 9110, 8.8.1), and the gzip is other bytes of the same content, so `"x"` goes out as `W/"x"`, as nginx does.
  `If-None-Match` compares weakly (13.1.2), so a client that holds either form still gets a 304 from a handler that compares as the RFC says; a 304 has no body and keeps its `ETag` as the handler wrote it.
  Apache's way, a suffix such as `"x-gzip"`, was rejected, since every `If-None-Match` then needs the suffix taken off before it can match, and a server that forgets gets no 304s.
- **No settings.**
  The size and the types are constants, as in til, and the level is `kera-gzip`'s one; a setting can come when an application needs one.

What it costs is in `notes/load.md` ("gzip filter: keratine-gzip"): about 0.25 ms of CPU time for `example-todo`'s page with three todos, and 2.3 ms for its page with a thousand, 155,803 bytes that go out as 5,245.

## HTTPS: TLS from a crate beside the server (#39)

The server listened in cleartext only, so HTTPS needed a proxy in front, and a browser, which speaks HTTP/2 only over TLS, could never reach it over HTTP/2.
`kera-tls` answers handshakes as a state machine fed bytes since #38, and this puts it under the server.

**Where TLS lives: in `keratine-tls`, beside the server.**
Decided on 20 December 2026, after measuring both ways.
One way was for `keratine-core` to take `kera-tls`, so that every application builds and proves the TLS stack whether it serves HTTPS or not; the other was a server written over a layer that a crate beside it supplies.
What the first costs: on 4 cores, with std already proved and no cache, proving the crates that `keratine-core` takes above std (kera-h2, kera-hpack, kera-json, kera-log, kera-time and keratine-core, with their tests) took 98 s and 574 s of actions, and proving the twelve crates of `kera-tls` and under it that `keratine-core` doesn't take (kera-aead, kera-ecc, kera-rsa, kera-sha, kera-webpki-algs, kera-wipe, webpki, pki-types, untrusted, base64, zeroize and kera-tls) took 111 s and 681 s of actions, so the first build of a program that serves no HTTPS would have about doubled above std.
What the second costs: `secure.rs` in `keratine-core`, about 220 lines, of which two traits, `Secure` for a listener and `SecureConnection` for one connection, are the API, and `Link` carries a connection's socket with its `Option<Box<dyn SecureConnection>>` through the HTTP/1.1 and HTTP/2 paths.
`Box<dyn T>` and `Arc<dyn T>` work in the dialect now (#38 found it), so the layer is a trait object chosen at run time per listener, with no generic parameter on `Server` and no enum that names TLS, and it proved with no change.
So the second was taken: it costs a trait, and it follows "A module names what it is tied to" and the precedent of `keratine-gzip` and `keratine-otel`, crates that know core and one thing more.
`keratine-tls` is the one crate that knows both, about 160 lines that pass `kera_tls::ServerConnection`'s calls through and give `ServerConfig::from_pem`'s errors at startup; the cost is one more label for a program that serves HTTPS.

How it fits the server ("The server" above):

- **The handshake runs on a parked connection.**
  A connection accepted by a TLS listener gets its layer from `Secure::open` and is parked like any other; the worker that gets its event reads what came, feeds it to the layer, and sends what the layer answers, such as the server's flight.
  The flight is a few kilobytes into a new socket's empty buffer, so it goes at once; one that doesn't is finished within `write_timeout`, as a response is.
- **The handshake counts against `head_timeout`.**
  A client that stalls in it is closed when that runs out, without a word, as an idle connection is, and holds no worker meanwhile; the first request gets `head_timeout` again from the handshake's end.
  A deadline of its own was weighed and left out: a handshake is one round trip, and one more setting would bound nothing that `head_timeout` doesn't.
- **What is decrypted goes into the same `Inbox`.**
  The proved framing and head parser (`wire.rt`, `head.rt`) read the same bytes as in cleartext, and a response goes out as records, sealed 64 KiB at a time so that a large body isn't doubled in memory, within `write_timeout` as before.
  `100 Continue` and the refusals go through the layer too, in one write or not at all.
- **Closing sends close_notify where it can without waiting.**
  A connection closed after `Connection: close`, a refusal, an idle timeout or the client's own close_notify sends close_notify in one write if the socket takes it; a client that cuts the connection without one is closed as a cleartext one is.
  A handshake that fails sends its alert the same way, which is what cleartext sent to the TLS port gets: one alert record in the clear, then the close.
- **ALPN chooses the protocol, never the first bytes.**
  The server offers `h2` and then `http/1.1`, and a connection whose handshake chose `h2` goes to `h2.rs` with what it has read, its bytes through the layer both ways; RFC 9113 (3.2) has HTTP/2 over TLS chosen by ALPN alone, so the preface's test of the first bytes is for cleartext listeners only.
  Over HTTP/2, close_notify goes after the last GOAWAY, before the server shuts its side.
- **One server, several listeners.**
  `App::serve(vec![Listen::plain(..), Listen::tls(..)])` serves cleartext and TLS from one set of workers, so a health check or a proxy may keep the first; every layer's `start` runs before any port is bound, so a mistake fails with nothing listening, and `Tls::from_pem_files` has already refused a wrong chain or key when it was built.
  `Request::is_secure` and `scheme` tell a handler which listener its request came to, for a redirect or a `Secure` cookie; a proxy in front that ends TLS says so in a header, such as `X-Forwarded-Proto`, which the application reads if it trusts the proxy.
- **`h2` over TLS is on by default, `h2` in cleartext off.**
  Decided by the user on 20 December 2026: a browser gets HTTP/2 with no setting, and `Tls::http2(false)` offers `http/1.1` alone on that port, while `ServerConfig::http2` (#36) stays off; over TLS the client asks for `h2` by ALPN and the server agrees, while in cleartext the first bytes choose for any client ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2.md`).

**What bounds handshakes.**
A handshake costs the server an X25519 or P-256 key exchange and an ECDSA signature, about 2.1 ms of one core in a dev build (`notes/load.md`, "HTTPS: handshakes and kept-alive requests (#39)").
It runs on a worker, so `workers` bounds the handshakes being computed at once, and a flood of ClientHellos can take at most the workers' share of the cores, slowing other requests as a flood of requests would, with no state but a parked connection's few kilobytes until its `head_timeout`.
Nothing bounds how many handshakes one peer starts, nor connections in all but the process's descriptors, as for cleartext ("The server" above); a firewall or a proxy that limits connections by address is the remedy, as for any flood.
A ClientHello is at most 64 KiB (`kera-tls`), and application data is read out of the layer as each read is fed, so a peer can't make the layer hold more than a record.

Left out, as the issue asked: reloading a certificate without a restart, several certificates chosen by `server_name`, client certificates, ACME, and redirecting cleartext to HTTPS, which is a `before` filter that the application writes; a proxy in front is still the place for those, for TLS 1.2 and RSA certificates, which `kera-tls` doesn't serve, and for large uploads from many clients.

Tests: `keratine-tls/src/tests.rs` serves the same app in cleartext and over TLS on the loopback with a certificate made by OpenSSL, and checks `keratine-client` over HTTP/1.1 and over HTTP/2 chosen by ALPN with four requests at once on one connection, bodies of 300,000 bytes both ways, `kera-tls`'s client offering no protocol, `http/1.1` alone, and both against `Tls::http2(false)`, close_notify after `Connection: close` and after the client's own, four clients that stall in the handshake against two workers while another is served, cleartext sent to the TLS port, clients that close halfway through a ClientHello and through a request, and a wrong chain, key or path.
A missing close_notify, planted in `Link::close`, failed four of them.
`example-todo`'s `serves_the_api_over_https_to_keratine_client` creates and lists todos over HTTPS through `keratine-client`, and every cleartext test of `keratine-core` passes unchanged.

## Logging: `kera-log`, a logger passed as a value

Keratine and its applications wrote with `eprintln!`: no level, no logger name, no file and no rotation.
`kera-log` is the logging crate, std alone, with what Logback gives a JVM application as the bar.

- **A logger is a value, not a global.**
  The application builds it in `main` and passes it on, as it does a `Database`, and `App::logger` takes it for Keratine's own messages.
  Three shapes were weighed on 20 December 2026 (#20): a value, macros over a global logger installed once, as Rust's `log` crate does, and Keratine's own messages alone.
  A global was rejected because AGENTS.md wants no global state and no lookup at run time, and because a test that wants a logger of its own would share one with every other test in the process; a value costs a parameter, and a test builds one with an appender that keeps its lines.
- **Levels are read once per named logger.**
  `log.named("todo.repository")` takes the level of the longest name that is the logger's own or an ancestor's, as Logback's `<logger name=...>` does, so `enabled` is one comparison and a record that is off is never formatted: the macros check it before `format!`.
  Levels are fixed when the logger is built; changing them at run time, as Logback's JMX does, is not offered, since it would need a lock or an atomic per logger for a feature that a development server rarely needs.
  The spec string, such as `info,todo.repository=debug`, is RUST_LOG's form; the application decides where it comes from, and `example-todo` reads `TODO_LOG`.
- **Appenders are the root's.**
  Every logger writes to every appender of the logger it was named from; Logback's per-logger appenders and additivity were left out, as a small application has one console and one file.
- **A failing appender never panics.**
  A panic aborts the process, so an appender returns its failure, and the logger says it once on standard error, drops records while it lasts, and says when the appender works again.
  `RollingFile` closes its file after a failure and opens it again at the next record, so a directory made again or a disk with room works again; a file deleted while open is still written, unseen, as Logback's is, until the next roll.
- **Rolling is by size, by day, or both, in UTC.**
  Days are UTC, computed from the records' own times by `kera-time`, which `keratine-core`'s `Date` header uses too, and which has no zone database (`decisions/time.md`, "Zones: fixed offsets now, the zone database later (#54)").
  An archive is named by the day its records began and an index within that day, as `todo.2026-12-20.0.log`, and the next index is read from the directory, so archives of an earlier run are counted and, with `keep` or `keep_days`, deleted with the rest.
  A file left by an earlier run counts as begun on the day it was last changed, so a daily file rolls at the first record of a later day even across a restart.
  Rolling happens on the thread that writes, under the appender's lock, and compressed archives are out of scope; `Async` moves the writing to a thread of its own ("Writing logs from a thread of their own (#58)").
- **Patterns are Logback's, parsed once.**
  `Pattern::parse` refuses an unknown conversion word, so a typo shows at startup and not as a blank column.
  `%d` takes Logback's letters (`yyyy`, `MM`, `dd`, `HH`, `mm`, `ss`, `SSS`, quoted text and `X` for the zone, always `Z`), and `%logger{n}` shortens names as Logback does.
- **The console's default prints what Keratine printed before.**
  `Logger::console` writes `%msg%n`, and Keratine's messages keep their text, `keratine:` included, so an application that sets no logger sees the same lines; a file pattern with `%logger` shows the name beside it.
- **The server names its threads.**
  `keratine-poller` and `keratine-worker-N`, through the dialect's `thread::Builder`, so `%thread` tells them apart; a thread with no name prints as `thread-N` from its id.
  If Linux refuses one of them, the threads already started are stopped and `start` returns the error, where `thread::spawn` would have panicked.
- **No appender keeps records in memory.**
  One would grow without bound in a server, so the crates' tests each define their own, and only `Console`, `RollingFile` and `Async`, whose queue is bounded, are public.
- **Context fields are a trait.**
  A `Context` adds key-values to every record, which `%X{key}` prints; `keratine-otel`'s `Otel` is one, adding the trace and span ids that it keeps in a thread-local (#20).
- **A call can add attributes to its own record.**
  `Logger::log_with(level, message, &[("exception.type", "HttpError")])` gives an appender key-values for that record alone, which patterns don't print and OpenTelemetry's appender sends as attributes.
  They are `&str` pairs, not typed values, as a record is plain text everywhere else in `kera-log`.

## Writing logs from a thread of their own (#58)

With `log_requests`, each request wrote its line to the console and the file on the worker that answered it, under the file's lock and with two `write` calls, and on 20 December 2026 that cost about a quarter of the O3 `example-todo`'s throughput (`notes/load.md`, "Request logging from a thread of its own (#58)").
`Async::new(appender)` wraps any appender, as Logback's `AsyncAppender` does and as Jetty's `AsyncRequestLogWriter` does for its request log, and `example-todo` wraps its console and its file.

- **The worker copies the record, and the writer lays it out.**
  The issue proposed formatting on the worker, so that the time, the thread and the trace id are read where they are true; they are, since the logger reads them and the record's copy holds them, so only the pattern runs on the writer, which takes that cost off the worker too.
  A copy, not a line, is what lets `Async` wrap any appender, whose input is a `Record`.
  An appender that reads the thread it runs on would read the writer's: `keratine-otel`'s `Otel` reads the request's trace from a thread-local, and it already only queues, so it is not wrapped.
- **The queue is bounded, and a full one drops records below `WARN`.**
  `WhenFull::DropBelow(Level::Warn)` is the default: a request line that finds 8,192 records waiting is dropped and counted, and a warning or an error waits for room.
  A request log that waits ties the server's rate to the disk or the terminal, the cost that `Async` is there to remove; one that drops loses lines, but a request line is one of many, and the count is said on standard error at most once a second.
  A warning or an error is rare and is what explains a failure, so losing it costs more than the wait, which lasts until the writer takes the queue.
  Logback's `AsyncAppender` chose the same by default, though from 80% full (`discardingThreshold`), and its `neverBlock` drops all; Jetty's writer drops and warns; Log4j 2's async loggers wait by default.
  `WhenFull::Wait` and `WhenFull::Drop` give the other two, and `capacity` the size; 8,192 is about a tenth of a second of the measured rate, and a few megabytes of copies.
- **The writer takes the whole queue at once.**
  It swaps the queue for an empty one under the lock and hands the records to `Appender::append_all`, which `Console` makes one `write` and `RollingFile` one `write` between rolls, under one taking of its lock.
  The thread that logs holds the lock for a push, and wakes the writer only when the queue was empty, since the writer sleeps on nothing else.
- **Flushing is the program's to call.**
  `Logger::flush(timeout)` waits until each appender has written what it was given, and says whether all was; a program calls it after its server has stopped and before it exits, since `std::process::exit` runs no destructor, and `example-todo` calls it last in its stop ("Stopping on a signal, within a deadline (#56)") and before each exit that follows an error.
  Dropping an `Async`, with the last clone of its logger, writes what is queued and joins the thread.
  A record still queued when the process dies, as a panic aborts it, is lost, which a synchronous appender would have written.
- **Rejected.**
  One `Async` over both appenders, to copy and queue each record once, was tried as a scratch build and gained nothing that the machine's noise didn't hide, so an `Async` wraps one appender.
  `std::sync::mpsc::sync_channel` gives a bounded queue but neither a batch taken in one step nor a count of what was dropped, which a `Mutex` around a `Vec` and three `Condvar`s give.
