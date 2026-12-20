# Decisions: the server

One part of the decisions; `notes/decisions.md` lists the others.

## The server

Worker threads wait on every connection at once with `epoll`, and a poller thread accepts connections and closes those whose time is up.
A connection that waits for bytes, whether it is new, kept alive between requests, or halfway through a head or a body, is parked in a table and holds no thread.
Its socket is in an `epoll` set that reports it once and then not until it is armed again (`EPOLLONESHOT`), and the workers wait on that set; since #59 there is a set and a table for each shard, and each worker waits on its own shard's ("Shards of workers, and how many (#59)" below).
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
  Rejected for now: a response would have to be written in pieces as the socket takes them, for a gain only against clients that don't read, which `write_timeout` already bounds.
  A worker that holds a connection while writing is the one remaining way a slow client holds a thread.
- **An `async` runtime.**
  Rejected: Rattle has none, and handlers that are plain functions are simpler to write and to prove.

What remains: a parked connection's buffered bytes count against nothing but its own limits, so a thousand clients that each send most of a 10 MiB body hold up to 10 GiB between them.
`max_body_bytes` is the knob, and a proxy in front, which buffers to disk, is the remedy for large uploads from many clients.
Nor is there a limit on connections but the process's descriptors; when they run out, new connections wait in the backlog.

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, and a missing `Host` in HTTP/1.1.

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
So a connection whose shard is stuck waits up to about 270 ms, a look of the poller that finds the shard held and one more, not for a handler to finish; `a_shard_whose_workers_are_all_held_is_helped_by_the_others` holds four workers of one shard in handlers of 3 seconds, and a request on a fifth connection of that shard is answered in under a second, where with the poller's marking left out it took 2.9 seconds.
A shard that is merely busy keeps coming back from its waits, so it is never marked, and the help costs a worker's turn three atomic counts and a load.

**HTTP/2's jobs cross the shards.**
The ring of #60 stays one for the server, with its lock order and its turns ("Turns between connections (#60)" in `decisions/http2-server.md`), so one connection's streams still run on as many workers as are free, of every shard.
Its signal, an `eventfd` in every shard's set, is armed in each shard's set in turn, and a worker about to wait takes a job that waits in the ring, so that a job armed in a shard whose workers are all held goes to the first worker free anywhere.
`a_connection_s_streams_run_on_the_workers_of_every_shard` runs six handlers of 300 ms of one connection on eight workers in two shards in under 550 ms; with the signal armed in the first shard alone and no worker taking jobs before it waits, it took 601 ms, the four workers of one shard twice over.

**The default: four workers for each processor.**
`ServerConfig::workers` is four times `std::thread::available_parallelism()` by default, at least 8 and at most 256, which is 32 on the 8 cores that measured it, the default before.
Workers past the processors are there for handlers that wait, such as on a database or another service, while the processors serve other requests; after the change, 64 and 128 workers answered `/health` as fast as 32, so the multiple costs little where handlers don't wait.
It doesn't read a control group's quota, as the library's `available_parallelism` doesn't, so a container limited to fewer processors than the machine has gets the machine's count; `workers` is set by hand there.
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
  Where new connections still come for a while after the signal, as under Kubernetes, `drain_after_signal` puts off the stop ("Draining before stopping, for Kubernetes (#62)" below).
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
The logs, written from threads of their own by `kera-log`'s `Async` ("Writing logs from a thread of their own (#58)" in `decisions/logging.md`), are flushed after them, since the collector's appender can still log, and they hold the line that says the server stopped.
With `stop_timeout`'s 5 seconds, the stop takes at most 8, inside the 10 that Cloud Run gives after SIGTERM.

**Tests.**
`keratine-core/src/tests.rs` and `h2_tests.rs` call `stop` in the test's process: a request in hand gets its whole response with `Connection: close` while a new connection is refused and an idle one is closed; a handler past `stop_timeout` is cut, with `cut` at 1; an idle server with a silent client and a half head stops at once; and an HTTP/2 response of 200,000 bytes against the client's first window of 65,535 finishes after GOAWAY once the client gives windows back, and is cut at the deadline if it never does.
SIGTERM can't go to the test's own process without ending the runner, and Rattle's library can't start a process, so `keratine-core/stop:stop_test` is a shell test that starts `keratine-core/stop:serve` and talks to it over bash's `/dev/tcp`.
Idle, it exits 0 within about 30 ms on SIGTERM and on SIGINT; with a request in hand, the response comes whole, a new connection is refused meanwhile, and it exits 0; with a handler past a `stop_timeout` of 500 ms, it exits 0 at about 530 ms with no response; and a second SIGTERM ends it at once with 143.
The listeners left open, planted in the poller, failed it at "a new connection was taken while stopping".

Checked by hand on 20 December 2026, with Rattle at 3237c1496: `example-todo` started with `bazel run` exited 0 between 27 and 48 ms after `kill -TERM` when idle; a POST whose body was half sent at the signal got its whole 201 with `Connection: close` once the rest came, while a new connection was refused, and the program exited 0 at 365 ms; and an idle HTTPS connection got close_notify, which `openssl s_client -msg` printed.
With Docker 29.10.1 and the binary mounted into `ubuntu:24.04`, as in `decisions/client.md` ("Names on Cloud Run's first generation (#49)"), `docker stop` took 231 ms under runc, where the program is PID 1, and 246 ms under runsc release-20261214.0, and the container's exit code was 0 under both, where #49 saw 137 and 143.

## Draining before stopping, for Kubernetes (#62)

Since #56 a SIGTERM closed the ports at once, which is right where nothing sends traffic after the signal, as on Cloud Run, and wrong under Kubernetes.
There a pod's SIGTERM and its removal from its Service's endpoints happen at about the same time, and the kube-proxies and the load balancers in front learn of the removal over the next seconds, so new connections went on arriving at a port that refused them, and clients saw errors at every rollout.
#56 advised a `preStop` hook that sleeps, which works but has to be written into every Deployment.
The remedy in a server is a "lame duck" period, as gRPC's servers, Envoy's drain and Linkerd's proxy have: after the signal it goes on accepting and serving, and tells each client to go elsewhere.

**The setting: `ServerConfig::drain_after_signal`, zero by default.**
For that long after the signal `stop_on` drains, and then stops as #56's does, with `stop_timeout` counted from the drain's end, so the stop is the same with or without a drain.
While it drains, the ports stay open and every connection is served as before, but every HTTP/1.1 response carries `Connection: close`, read after the handler as #56's is, and HTTP/2 connections get GOAWAY.
A kept-alive HTTP/1.1 connection that waits for its next request is left open, and its next request is served and told to close; closing it at the drain's start was rejected, since a request that its client had sent meanwhile would meet the close and have to be sent again, where serving it costs nothing.
`stop` itself doesn't drain: a program calls it for reasons of its own, and tests call it, while the drain is for what the platform does after its signal.
Zero keeps #56's behaviour, and is the default since Cloud Run, where nothing comes after the signal, gives 10 seconds in all, of which `stop_timeout` and `example-todo`'s flushes already take 8.

**HTTP/2: RFC 9113's two GOAWAYs.**
RFC 9113 (6.8) has a server that shuts down gracefully send a first GOAWAY with the last stream id 2^31 - 1 and `NO_ERROR`, which tells the client to open no new stream, and after at least a round trip a second that names the last stream it took.
#56 sent only the second; now `kera_h2::ServerConnection::go_away_soon` sends the first, which changes nothing else on the connection, so the streams already on their way are still taken, and answering them doesn't finish it.
A connection open when the drain begins gets it at once, and the second when the drain ends and the server stops, as #56's did; the client closes it sooner once its streams are done.
A connection opened during the drain gets the first GOAWAY after its first answer, not at once, as an HTTP/1.1 one is served once before `Connection: close`: a GOAWAY before any request would send its client to open another connection, which would get the same, round and round until the drain ended.

**The budget, and what to set.**
The drain, `stop_timeout` and what `main` does after `stop_on` come one after the other, and together they have to end before the platform's grace period does, which is 30 seconds by default on Kubernetes (`terminationGracePeriodSeconds`), and counts a `preStop` hook too.
`example-todo` with `--drain 15` ends within 23: 15 of drain, at most 5 of `stop_timeout`, and its flushes, the traces' second twice and the logs' once, which leaves 7 for the process to end and for a handler that a stop would otherwise cut.
15 seconds is a guess on the safe side of how long the kube-proxies, and a cloud load balancer in front that learns by health checks some seconds apart, take to stop sending; a program whose platform says less sets less.
`stop_on` logs `keratine: SIGTERM came; draining for 15000 ms, then stopping within 5000 ms` to `keratine.server`, and `Stopped::took` counts from the signal, the drain included.

**A second signal ends the drain.**
One that comes while the server drains is logged as `keratine: SIGINT came again while draining; stopping within 5000 ms`, and the stop begins at once, within its own `stop_timeout`; a third, while it stops, ends the process with 128 + its number, as #56's second does.
Ending the process at the second was rejected: Ctrl-C twice on a developer's machine should skip the wait, not cut the requests in hand.

**Tests.**
`keratine-core/src/tests.rs` and `h2_tests.rs` drain in the test's process through `Server::stop_after`, which is `stop_on` with no signal: a new connection during the drain is served with `Connection: close`, as are a kept-alive connection's next request and a request in hand at its start, and after it the port is refused; `stop_timeout` runs from the drain's end; and over HTTP/2 a stream in hand gets the first GOAWAY before its answer, a connection opened during the drain gets it after its first answer, and both get the second, naming stream 1, when the drain ends.
`kera-h2`'s `server_tests.rs` checks that `go_away_soon` names 2^31 - 1 once, takes a stream on its way, doesn't finish the connection, and leaves `go_away` to name the last stream.
`keratine-core/stop:stop_test` sends the signals to a child: with a drain of 1.5 seconds, a new connection is answered with `Connection: close`, a connection after the drain is refused, and the server exits 0 after it; HTTP/2 frames written with `printf` and read with `od` show the first GOAWAY, the whole answer, then the second; a second SIGINT ends a drain of 10 seconds at once with 0, and a third SIGTERM ends a stop with 143.
#56's runs, with no drain, are as they were.
With `begin_draining` left out of the drain, which then only waited, the shell test failed at `draining: the answers took 1522 ms`, the kept-alive connection held open until the stop, and both drain tests in the test's process failed.

Checked by hand on 20 December 2026, with Rattle at 3237c1496 and curl 8.18.0: `example-todo` with `--drain 3` answered `curl -i` with `200 OK` and `Connection: close` 0.5 and 2.5 seconds after `kill -TERM`, and `curl --http2-prior-knowledge` with a 200 over HTTP/2; at 3.26 seconds curl's connection was refused (exit 7), and the program exited 0 at 3.27; with `--drain 30`, a second SIGINT 0.3 seconds after the first ended the drain, and the program exited 0 at 0.34.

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
  Decided by the user on 20 December 2026: a browser gets HTTP/2 with no setting, and `Tls::http2(false)` offers `http/1.1` alone on that port, while `ServerConfig::http2` (#36) stays off; over TLS the client asks for `h2` by ALPN and the server agrees, while in cleartext the first bytes choose for any client ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`).

**What bounds handshakes.**
A handshake costs the server an X25519 or P-256 key exchange and an ECDSA signature, about 2.1 ms of one core in a dev build (`notes/load.md`, "HTTPS: handshakes and kept-alive requests (#39)").
It runs on a worker, so `workers` bounds the handshakes being computed at once, and a flood of ClientHellos can take at most the workers' share of the cores, slowing other requests as a flood of requests would, with no state but a parked connection's few kilobytes until its `head_timeout`.
Nothing bounds how many handshakes one peer starts, nor connections in all but the process's descriptors, as for cleartext ("The server" above); a firewall or a proxy that limits connections by address is the remedy, as for any flood.
A ClientHello is at most 64 KiB (`kera-tls`), and application data is read out of the layer as each read is fed, so a peer can't make the layer hold more than a record.

Left out, as the issue asked: reloading a certificate without a restart, several certificates chosen by `server_name`, client certificates, ACME, and redirecting cleartext to HTTPS, which is a `before` filter that the application writes; a proxy in front is still the place for those, for TLS 1.2 and RSA certificates, which `kera-tls` doesn't serve, and for large uploads from many clients.

Tests: `keratine-tls/src/tests.rs` serves the same app in cleartext and over TLS on the loopback with a certificate made by OpenSSL, and checks `keratine-client` over HTTP/1.1 and over HTTP/2 chosen by ALPN with four requests at once on one connection, bodies of 300,000 bytes both ways, `kera-tls`'s client offering no protocol, `http/1.1` alone, and both against `Tls::http2(false)`, close_notify after `Connection: close` and after the client's own, four clients that stall in the handshake against two workers while another is served, cleartext sent to the TLS port, clients that close halfway through a ClientHello and through a request, and a wrong chain, key or path.
A missing close_notify, planted in `Link::close`, failed four of them.
`example-todo`'s `serves_the_api_over_https_to_keratine_client` creates and lists todos over HTTPS through `keratine-client`, and every cleartext test of `keratine-core` passes unchanged.
