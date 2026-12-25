# Decisions: the server

One part of the decisions; `notes/decisions.md` lists the others.
Stopping and draining are in `stopping.md`, the limits on connections, bodies and waiting requests in `limits.md`, and HTTPS in `https.md`.
Its workers, their shards and what they are counted from are in `workers.md`.
What an application writes against is in `routes.md`, `requests.md` and `responses.md`.

## The server

Worker threads wait on every connection at once with `epoll`, and a poller thread accepts connections and closes those whose time is up.
A connection that waits for bytes, whether it is new, kept alive between requests, or halfway through a head or a body, is parked in a table and holds no thread.
Its socket is in an `epoll` set that reports it once and then not until it is armed again (`EPOLLONESHOT`), and the workers wait on that set; since #59 there is a set and a table for each shard, and each worker waits on its own shard's ("Shards of workers, and how many (#59)" in `decisions/workers.md`).
The worker that gets the event reads what has come, and `wire.rt` and `head.rt` take what they can from the bytes, as before.
If that makes a whole request, the same worker runs the app and writes the response, or as much of it as the socket takes; either way it then closes the connection or parks it again, arming its event itself.
So `workers` bounds requests being read, handled and answered, not connections, and `notes/load.md` measured a server with four workers answering `/health` in a fraction of a millisecond while a thousand clients held connections open without sending.

The first server gave each worker a connection to serve in turn, which was the simplest model with no readiness I/O.
A client that stalled held a worker, so as many stalled clients as there were workers stopped the server for `head_timeout`, and kept-alive connections used up workers while they idled.

The timeouts bound the whole of each part, not each read, and the poller keeps them now.
The head has `head_timeout` (10 seconds) to arrive in all, the body `body_timeout` (60 seconds), and a request that runs out gets a 408; an idle kept-alive connection gets `idle_timeout` more and is closed without a word.
A client whose bytes no worker has read by then, since every worker is held, isn't late: it gets up to `body_timeout` more and then a 503 ("A request that no worker reads in time (#201)" in `decisions/limits.md`).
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
  The poller writes only a 408, and a 503 for a request that no worker read in time (#201), and those and the other refusals (a 400, a 413, `100 Continue`) go in one write or not at all.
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
  #193 tried `async fn` handlers beside the plain ones, on a branch, and `decisions/async.md` has what it found.

Until #63 a parked connection's buffered bytes counted against nothing but its own limits, so a thousand clients that each sent most of a 10 MiB body held up to 10 GiB between them, and nothing limited connections but the process's descriptors.
`max_buffered_bytes` and `max_connections` bound both now ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`); a route of `App::upload` (#188), or a proxy in front, which buffers to disk, is the remedy for large uploads from many clients.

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
