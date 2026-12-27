# Decisions: stopping the server

One part of the decisions; `notes/decisions.md` lists the others.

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
  Nor does an HTTP/1.1 one that lingers after a refusal (#131, "The server" in `decisions/server.md`).
  Nor does one whose bytes TLS refused, over either (#141).
  Such a connection stays in the table that `max_connections` counts (#138) but is left out of what `stop` waits for and of `Stopped::cut`; `stop_does_not_wait_for_a_connection_that_lingers_after_goaway` took a second when it wasn't.
  RFC 9113's two GOAWAYs, a first that names the highest stream id and a second after a round trip, were not taken: a stream that the client opened as the one GOAWAY went is not answered, and the RFC lets the client send it again.

Jetty's `NetworkConnectionLimit` and `QoSHandler`, on the same page, limit the connections and the requests in hand; they were left out here, and #63 answers them ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`).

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
Since #81, `Logger::flush` sends the records that wait for the collector too, so a program that forgets `Otel::flush` loses its last spans and metrics but no log record ("Observers, and OpenTelemetry in a crate of its own" in `decisions/observers.md`).
The traces go after the server, since the requests that finish while it stops make spans and records too.
The logs, written from threads of their own by `kera-log`'s `Async` ("Writing logs from a thread of their own (#58)" in `decisions/logging.md`), are flushed after them, since the collector's appender can still log, and they hold the line that says the server stopped.
With `stop_timeout`'s 5 seconds, the stop takes at most 8, inside the 10 that Cloud Run gives after SIGTERM.

**A standard error that can't be written doesn't change the exit (#74).**
`eprintln!` panics when its write fails, in Rattle's std as in Rust's, and a panic ends the process with SIGILL, so with standard error on a full disk `example-todo` stopped cleanly and then exited 132, from `eprintln!("some log records weren't written")`, which a supervisor reads as a crash.
Every message that a server writes to standard error itself, `example-todo`'s own, `keratine-core`'s on a second signal and `kera-otlp`'s about a collector, now goes through `writeln!(std::io::stderr(), …)` with its error ignored, as `kera-log` already wrote its reports and `Console` its records: a message that can't be written has nowhere else to go.
A logger in their place was rejected: the messages say that the logger or the collector failed, or come before there is one.
`example-todo:full_disk_test` starts the program with standard error and `--log` on `/dev/full`, whose every write fails with ENOSPC as a full disk's does, sends three requests, which are answered while each log line fails, and checks that SIGTERM ends it with 0; before the change it failed with `exit status 132 on SIGTERM`.
A full file system of its own, a small `tmpfs`, would need root or a user namespace, which the machine refused (`unshare: write failed /proc/self/uid_map: Operation not permitted`), and `ulimit -f` is a different failure, SIGXFSZ, whose default action ends the process.

**A start that fails exits 2 or 1, and a test reads both (#175).**
`example-todo` exits 2 when `prepare` fails, for settings that it can't run with, with the message on standard error alone, and 1 when `serve` fails, for a start that failed, with the message in the log, which `main` flushes before `exit`, since `exit` runs no destructor and the log's threads would end with their queues.
`example-todo:exit_status_test` starts it with an option, a port, a collector's URL and a log level that it can't read, for 2, and with a database and a certificate that aren't there and a port that a first copy, started with `--port 0`, holds, for 1.
It fails with `exit status 1, not 2` when the two statuses are exchanged in `main`, and with `not in the log file` when the flush is taken out, 20 runs of 20 at a load average of 41, because the log's writer gathers records for 10 ms before it writes.
The files that can't be read are missing ones, not ones without permission, which root could read.
Its cases compare how a message starts, so what the system or the database says after that may change.
The three shell tests of `example-todo` share `running.sh`, which finds the port, sends a request, and stops the program; a third copy of those functions was rejected.

**Tests.**
`keratine-core/src/tests.rs` and `h2_tests.rs` call `stop` in the test's process: a request in hand gets its whole response with `Connection: close` while a new connection is refused and an idle one is closed; a handler past `stop_timeout` is cut, with `cut` at 1; an idle server with a silent client and a half head stops at once; and an HTTP/2 response of 200,000 bytes against the client's first window of 65,535 finishes after GOAWAY once the client gives windows back, and is cut at the deadline if it never does.
SIGTERM can't go to the test's own process without ending the runner, and Rattle's library can't start a process, so `keratine-core/stop:stop_test` is a shell test that starts `keratine-core/stop:serve` and talks to it over bash's `/dev/tcp`.
Idle, it exits 0 within about 30 ms on SIGTERM and on SIGINT; with a request in hand, the response comes whole, a new connection is refused meanwhile, and it exits 0; with a handler past a `stop_timeout` of 500 ms, it exits 0 at about 530 ms with no response; and a second SIGTERM ends it at once with 143.
The listeners left open, planted in the poller, failed it where a new connection is to be refused.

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
`stop` itself doesn't drain: a program calls it for reasons of its own, and tests call it, while the drain is for what the platform does after its signal; a program that wants a drain on a stop of its own calls `stop_after` ("A drain from code, and a readiness route (#75)" below).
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
`keratine-core/stop:stop_test` sends the signals to a child: while it drains, a new connection and a request in hand are answered with `Connection: close`; a drain of 1.5 seconds refuses a connection no sooner than that, and the server exits 0 after it; HTTP/2 frames written with `printf` and read with `od` show the first GOAWAY, the whole answer, the answer to a stream opened after the GOAWAY, then the second GOAWAY, which names that stream; a second signal ends a drain of a minute at once with 0, and a third ends a stop with 143.
#56's runs, with no drain, check what they did.
With `begin_draining` left out of the drain, which then only waited, the shell test failed as it then was, and so did both drain tests in the test's process.

**What `stop_test` waits for (#224).**
Until 27 December 2026 the test slept for 0.1 to 0.3 seconds before each signal and held each step to an upper limit of 1 to 2.5 seconds, and a loaded machine failed it with nothing wrong in the server.
With 24 runs at once and 10 busy loops on one processor it failed 48 runs of 48, 47 at `draining: the answers took` and one at `draining: took`; with 64 at once and 30 loops, six of its eight steps were run by themselves, and each failed in most of 128 runs, four on their upper limits.
In the other two the request had been answered before the server acted on the signal: the request in hand without `Connection: close`, and over HTTP/2 with the answer before the first GOAWAY, the failure that a full run of the tests had met.
The order over HTTP/2 was the test's timing, not the server's: with the time of each printed by the server, in 400 runs of that step, 40 at once with 10 and with 20 loops, all 135 that failed had the handler return before `stop_on` had taken the signal, by 0.2 to 249 ms, and in all 265 that passed it returned after.
The server can still send an answer ahead of the first GOAWAY, if a worker writes it between the drain's beginning and that connection's turn to be told, but the GOAWAY is then queued right behind it, as on a connection that opens during the drain, so no answer leaves a draining server without one.

Now no step counts on what the server has done by a certain time:

- **A handler holds its request until the test lets it go.**
  `/held` makes a file once it has the request and answers once the test has made another, so the signal finds a request in hand, and its answer comes after what has to come before it: the refused connection, or the GOAWAY in the frames read so far.
- **`/state` says when the drain has begun,** by `App::draining`, which is set after what makes the responses say `Connection: close`.
  The server's log was not waited for: its line comes before the drain begins, and a thread can lose its processor between the two.
- **A refused connection says that the stop has begun,** and so that the first signal was taken; two SIGTERMs sent before the first is read are one.
- **"At once" is told from a timeout or a drain of 60 seconds, by a limit of 20.**
  A stop that waits one out fails, and a machine has to hold the test up for 20 seconds to fail it wrongly.
  The server's `idle_timeout` and `head_timeout` are 60 seconds too, since at their default of 10 they closed what a planted bug had left open, within the limit, and the test passed.
- **A `stop_timeout` of 500 ms is held to 500 to 4,000 ms by the server's own count,** `Stopped::took`, which has none of the test's delays; the default, 5 seconds, is what a server that ignored the setting would take.
- **The lower limit on a drain holds on any machine,** but a slow one may see the refusal late, and so miss a drain that ended too soon.

It takes 3 seconds in place of 10, and passed 96 runs of 96 with 24 at once and 10 loops, and 128 of 128 with 64 at once and 30 loops.
Under the second load a run took about a minute, so its size is `medium`, since Bazel ends a `small` test after 60 seconds.
Bugs planted in the server were refused in every run, 4 or 16 of each, with 48 at once on one processor or two: a stop that waits for `stop_timeout` with nothing in hand, one that cuts a request in hand, never cuts, or takes half or the default of `stop_timeout`, a port left open, a response without `Connection: close` while it stops or drains, a second signal ignored or ending the process with another status, a drain that refuses connections at once, ends early, never ends or ends the process at the second signal, and over HTTP/2 a first GOAWAY that is missing or comes with the answer, a second that is missing, and a connection that ends with its first answer.
`descriptors_test`, which starts the same server, counts on time only for the start, which it gives 10 seconds, and passed 128 runs of 128 with 64 at once and 30 loops.

Checked by hand on 20 December 2026, with Rattle at 3237c1496 and curl 8.18.0: `example-todo` with `--drain 3` answered `curl -i` with `200 OK` and `Connection: close` 0.5 and 2.5 seconds after `kill -TERM`, and `curl --http2-prior-knowledge` with a 200 over HTTP/2; at 3.26 seconds curl's connection was refused (exit 7), and the program exited 0 at 3.27; with `--drain 30`, a second SIGINT 0.3 seconds after the first ended the drain, and the program exited 0 at 0.34.

**Measured on a rollout (#89).**
The 15 seconds above were reasoned from the platform's documents; on 21 December 2026 a rollout counted what the drain saves.
`tools/rollout/run.sh` made a kind v0.33.0 cluster, one node of Kubernetes v1.37.0 with kube-proxy in iptables mode, under Docker 29.10.1 on the 8-processor machine of #59, and ran `example-todo` built with `--config=release` in `ubuntu:24.04`: three replicas, rolled one at a time (`maxSurge: 1`, `maxUnavailable: 0`), with `/ready` probed each second, `limits.cpu: 1` and the default grace period of 30 seconds.
`tools/rollout/load.py` loaded it from the host through the Service's NodePort at the node's address, so that kube-proxy chose each connection's pod: 20 kept-alive connections sent `GET /api/todos` for 75 seconds, each following `Connection: close` and opening a new connection after a failure, retrying nothing, and `kubectl rollout restart` came 10 seconds in and took 3 to 4.

| `--drain` | Runs | Requests | Failed in each run |
|---|---|---|---|
| 0 | 4 | 322,000 to 344,000 each | 68, 45, 42 and 42: refused on a new connection 29, 15, 13 and 10 times, and closed before an answer on a kept-alive one 39, 30, 29 and 32 times |
| 3 | 2 | 338,000 each | 0 and 0 |
| 15 | 4 | 319,000 to 343,000 each | 0 in each |

With no drain every failure came within the 3 seconds of the rollout, and each old pod logged `Todo stopped in 20 ms`.
A refusal is kube-proxy still sending a new connection to a pod whose port had closed; a close before an answer is a kept-alive connection that the stop closed while its client's next request was on the way, which a client that retries an idempotent request, as Go's and the browsers' do, would hide, and one that sent a POST can't.
With a drain each old pod logged `Todo stopped in 3012 ms` or `in 15024 ms`, and its kept-alive connections were told `Connection: close` and moved, so nothing failed.
On kind, kube-proxy runs on the one node and learns of the endpoints' removal within a second, so 3 seconds sufficed there; a cloud load balancer in front, which learns from health checks some seconds apart, wasn't measured, so the advice stays at 15, which costs a rollout 15 seconds of each old pod and nothing else.
On Cloud Run, the same day, [til](https://github.com/benelog/til) at Keratine 6ace08d, which ends with `stop_on` and no drain, ran as a revision of `--cpu 1` with no traffic on the second generation: after three requests and 15 minutes idle, Cloud Run took the instance away with SIGTERM, and it logged `keratine: SIGTERM came; stopping within 5000 ms` and its own `stopped` line 10 ms later, well inside the 10 seconds before SIGKILL.
On the first generation it didn't start, as "Names on Cloud Run's first generation (#49)" in `decisions/client.md` says, so its stop there wasn't seen; #56's `docker stop` under `runsc` is what stands for it.

## A drain from code, and a readiness route (#75)

#62's drain came only after a signal, through `stop_on`: `Server::stop` never drained, and `stop_after(drain)` was there for tests alone, so a program that stopped for a reason of its own, such as a deploy hook, couldn't ask for one.
Nor could a program see that the server drained, so a readiness route couldn't fail meanwhile, which is how Kubernetes learns sooner than from the endpoints' removal alone that a pod is going, and how many servers pair the two.

**The drain: `Server::stop_after(drain)`, made public.**
It is `stop_on` after its signal: it drains for `drain`, while the ports stay open and each response says `Connection: close` or GOAWAY, and then stops as `stop` does, with `stop_timeout` counted from the drain's end, and a drain of zero is `stop`.
It logs `keratine: draining for 15000 ms, then stopping within 5000 ms` to `keratine.server` when it drains, as `stop_on` names its signal, and `Stopped::signal` is `None`.
A drain on `stop` itself, as `stop(drain)`, was rejected: it would change every caller of `stop`, tests included, to say what `stop_after` already said.
Like `stop` and `stop_on` it takes the server, so a second call can't happen, and it watches no signal: SIGTERM and SIGINT, if `Shutdown` took them, wait unread, and the drain runs its whole length.
A stop asked for from a handler, as an admin endpoint would, has to reach `main`, which holds the server; a channel that `main` reads works for a program that doesn't also wait for a signal, and one that waits for both is left for later, since `stop_on` waits on its `signalfd` alone.

**The reading: `App::draining()`, a value the program clones.**
A handler gets only its `&Request`, and nothing is looked up by name, so the reading is a value that the program takes from the app before it starts and moves into its readiness closure, as it does a repository.
`Draining` holds an `Arc<AtomicBool>` that the app keeps, and the server sets it when the drain begins, beside the flag that its connections read, and again when the stop begins, so that `is_on()` is false until the server begins to leave, by a drain or by a stop with none, and true from then on.
`Server::draining() -> bool` was rejected: `stop_on` and `stop_after` take the server, so nothing holds it while it drains, and a handler never holds it.
A field on `Request` was rejected as well: it would grow every request for the one route that reads it.
The flag that the connections read stays a field of the server's own, set only by the drain, since an HTTP/2 connection that sees it sends its first GOAWAY, which a stop without a drain doesn't want; the app's is a second store, at the drain and at the stop, and costs the requests nothing.
`example-todo` serves `/ready` so, beside `/health`, which stays 200 while the server drains, so that a liveness probe doesn't restart a pod that is leaving anyway.

**Tests.**
`keratine-core/src/tests.rs`'s `a_drain_from_code_fails_a_readiness_route_and_says_connection_close` has `/ready` answer 200 with no `Connection: close` on a kept-alive connection, then calls `stop_after` with 600 ms: the same connection's next `/ready` gets 503 with `Connection: close` and is closed, a new connection's `/ready` gets 503, another's `/hello/b` is served with `Connection: close`, and after the drain the port is refused and the handle still reads true.
`a_stop_with_no_drain_sets_the_handle_too` checks that `stop` sets it, and `example-todo`'s `ready_answers_503_while_the_server_drains_and_health_stays_200` serves its own routes through a drain of 400 ms.
With the handle's set at the drain's start left out of `begin_draining`, so that only the stop set it, the first test failed at `assertion failed: seen.is_on()` 150 ms into the drain.
