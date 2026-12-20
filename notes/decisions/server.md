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

Until #63 a parked connection's buffered bytes counted against nothing but its own limits, so a thousand clients that each sent most of a 10 MiB body held up to 10 GiB between them, and nothing limited connections but the process's descriptors.
`max_buffered_bytes` and `max_connections` bound both now ("Limits on connections, bodies and waiting requests (#63)" below); a proxy in front, which buffers to disk, is still the remedy for large uploads from many clients.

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
So a connection whose shard is stuck waits for two looks of the poller, 20 to 40 ms, not for a handler to finish; with the poller's marking left out, a request on such a shard took 2.9 seconds in #59's test.
A shard that is merely busy keeps coming back from its waits, so it is never marked, and the help costs a worker's turn three atomic counts and a load.

**How help starts (#68).**
The poller sleeps up to 250 ms when nothing is due, so in #59 its looks every 20 ms began only when a sleep ended that found a shard held, and help took up to about 270 ms to start.
Now the worker that takes a shard's last waiting place, which it knows from what its count of waiting workers was before it took one away, wakes the poller through an `eventfd` in the poller's set, `held`, so the looks begin at once.
A flag, `is_watching`, says the poller is looking already: the worker raises `held` only if it finds the flag clear and is the one that sets it, and the poller clears it before each look reads the shards and sets it again while it goes on looking.
Of a worker's taking the last place and the look's reading of that shard, one sees the other, since all four are sequentially consistent, so a shard held just after a look still wakes the poller, and `held` is raised at most once between two looks.
The poller goes on looking until 250 ms pass with no shard held, not only while one is: a busy server's shards are held now and then, and a first version, which stopped at the first look that found none held, was woken twice a look under load, by its timer and by `held`, 77 to 105 times a second.
In the common path, then, a worker's turn pays one comparison more, of a value it already has; the turn that takes a shard's last place loads the flag too, which the poller writes at each look.
Under full load the poller wakes about 70 times a second where it woke 10 to 36, and each wake takes the shards' table locks twice, to find the earliest deadline and those that have passed, which is most of its cost: `perf` gave its thread 15 of 9,185 samples of the server on `/health`, against 1 of 8,614 before, and the rates and the server's processor time for each request stayed within the noise (`notes/load.md`, "Waking the poller for a held shard (#68)").
`a_shard_whose_workers_are_all_held_is_helped_by_the_others` holds the four workers of one shard in handlers three times, each 600 ms after the last, once the poller has stopped looking and gone back to its long sleep, and a request on a fifth connection of that shard is answered each time in under 100 ms; it took 20 to 25 ms in two runs, and with the wake left out 164 to 184 ms in two, which the test refused.

- **A shard marked to watch, for a worker of another shard about to wait.**
  Rejected: a worker of another shard that already waits on its own set doesn't go round until an event comes, so on a quiet server no one would look, and each worker would have to tell a held shard from a busy one itself, which the poller's two looks do once for all.
- **Looking every 20 ms always.**
  Rejected: an idle server would wake 50 times a second for nothing, where the wake costs only the turns that take a shard's last place.
- **Marking the shard stuck at the wake, without the second look.**
  Rejected: a shard whose last worker was just taken is as often busy as held, and a busy one marked stuck would have the other shards' workers polling its set on every turn.

**HTTP/2's jobs cross the shards.**
The ring of #60 stays one for the server, with its lock order and its turns ("Turns between connections (#60)" in `decisions/http2-server.md`), so one connection's streams still run on as many workers as are free, of every shard.
Its signal, an `eventfd` in every shard's set, is armed in each shard's set in turn, and a worker about to wait takes a job that waits in the ring, so that a job armed in a shard whose workers are all held goes to the first worker free anywhere.
`a_connection_s_streams_run_on_the_workers_of_every_shard` runs six handlers of 300 ms of one connection on eight workers in two shards in under 550 ms; with the signal armed in the first shard alone and no worker taking jobs before it waits, it took 601 ms, the four workers of one shard twice over.
A job whose signal is armed in a shard whose workers are all held waits for that shard to be helped, so before #68 it too could wait out the poller's sleep: under load the test took 572 to 584 ms three times, and on two processors (`taskset -c 0-1`), with the wake of #68 left out, it took 571 and 573 ms in 2 of 45 runs and 300 to 349 ms in the others; with it, 300 to 342 ms in 40 runs.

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

Jetty's `NetworkConnectionLimit` and `QoSHandler`, on the same page, limit the connections and the requests in hand; they were left out here, and #63 answers them ("Limits on connections, bodies and waiting requests (#63)" below).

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

**A standard error that can't be written doesn't change the exit (#74).**
`eprintln!` panics when its write fails, in Rattle's std as in Rust's, and a panic ends the process with SIGILL, so with standard error on a full disk `example-todo` stopped cleanly and then exited 132, from `eprintln!("some log records weren't written")`, which a supervisor reads as a crash.
Every message that a server writes to standard error itself, `example-todo`'s own, `keratine-core`'s on a second signal and `kera-otlp`'s about a collector, now goes through `writeln!(std::io::stderr(), …)` with its error ignored, as `kera-log` already wrote its reports and `Console` its records: a message that can't be written has nowhere else to go.
A logger in their place was rejected: the messages say that the logger or the collector failed, or come before there is one.
`example-todo:full_disk_test` starts the program with standard error and `--log` on `/dev/full`, whose every write fails with ENOSPC as a full disk's does, sends three requests, which are answered while each log line fails, and checks that SIGTERM ends it with 0; before the change it failed with `exit status 132 on SIGTERM`.
A full file system of its own, a small `tmpfs`, would need root or a user namespace, which the machine refused (`unshare: write failed /proc/self/uid_map: Operation not permitted`), and `ulimit -f` is a different failure, SIGXFSZ, whose default action ends the process.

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

## Limits on connections, bodies and waiting requests (#63)

Nothing limited the connections but the process's descriptors, nor the bodies that connections held but each one's own `max_body_bytes`: a thousand clients that each sent most of a 10 MiB body held up to 10 GiB, and over HTTP/2, where a connection may hold about 26 MiB of bodies ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`), more.
Nor did anything bound the HTTP/2 requests that wait for a worker, but `max_concurrent_streams` on each connection.
Jetty 12 has two components for these, both off until a program installs them ([Server, HTTP](https://jetty.org/docs/jetty/12/programming-guide/server/http.html) and [`QoSHandler`'s javadoc](https://javadoc.jetty.org/jetty-12/org/eclipse/jetty/server/handler/QoSHandler.html), read on 20 December 2026): `NetworkConnectionLimit`, past whose count "no more TCP connections will be accepted", and `QoSHandler`, which limits "the number of _active_ concurrent requests" with `setMaxRequestCount`, keeps those past it suspended for up to `setMaxSuspend`, and past `maxSuspendedRequestCount` makes a request "fail fast with status code `503`".
Keratine has three settings now, each over the whole server, with defaults that change nothing for a program below them.

**`max_connections`: three quarters of `ulimit -n` by default.**
It counts the connections in the table of open descriptors that `stop` waits on ("Stopping on a signal, within a deadline (#56)" above), which a connection enters at its accept and leaves before its socket closes, or over HTTP/2 when it has sent its last bytes and lingers, so every listener and every shard counts in the one number.
The poller asks before each accept; at the limit it stops watching the listeners, as it does when accept fails, and new connections wait in the kernel's backlog, std's 128 and then the clients' SYN retries, as Jetty's do past its limit.
A connection that closes while the server is at the limit raises an `eventfd` in the poller's set, under the table's lock that the poller's question takes too, so the next is accepted at once and no close is missed; `connections_past_the_limit_wait_and_are_served_once_others_close` holds two connections against a limit of two, and a third that sent its request is answered within 200 ms of one closing, having waited unread before.
Accepting past the limit and closing at once was rejected: the client would see a reset, where waiting gets it its answer late.
The default is the soft limit on descriptors less a quarter of it, at most 1,024, which stays for the program: 768 connections under 1,024, the soft limit that systemd gives a service and many shells give a user, and 523,264 under the 524,288 of the machine that measured it.
Before, the descriptors ran out for the connections and for everything else at once: accept failed and rested 50 ms, and so would a handler's `File::open`, the pool's new connection to its database, the log's roll to a new file and the collector's connection; now the connections run out first, and the rest of the program keeps its quarter.
A server that reaches the default would have run out of descriptors without it, so below it nothing changes.
A count of its own as the default, such as Tomcat's `maxConnections` of 8,192, was rejected: a parked connection costs about 5 KiB ("Stalled clients" in `notes/load.md`: a thousand in 5.4 MiB), so a count would turn away kept-alive clients that cost little; `usize::MAX` turns the limit off but for the descriptors.
Raising the soft limit to the hard one at startup, as Go does, was left for an issue of its own, since it changes the process and not the server.

**`max_buffered_bytes`: a quarter of the memory by default.**
A request's body counts from its head until its response has been written, as much as its `Content-Length` says from the head on, or as its chunks or its DATA come when it has none; over HTTP/1.1 each connection holds it in a `Held`, and over HTTP/2 each stream through `kera_h2::Room`, a trait of two methods that the server's `Budget` implements and `ServerConnection::set_room` takes, which a stream takes from at its head or its DATA and gives back when it is answered, refused or reset, or the connection is dropped.
A body that doesn't fit gets 503 with `Retry-After: 1`, after the observers hear of it as for a 413; over HTTP/1.1 the connection closes after it, as after a 413, and a client that waits for `100 Continue` gets it before sending its body; over HTTP/2 the stream is given out as `Event::Busy`, answered, and the rest of its body dropped, as for `TooLarge`.
The whole declared length is taken at the head, not each byte as it comes, so that a refusal comes before the body and never halfway through one that said its length; the cost is that a slow upload holds its length from its head.
A body counts until its answer, and not only while its connection is parked, since a body in a handler's hands, or in an HTTP/2 connection's queue, is memory too, and one number then bounds every body the server holds.
Pausing the reads of a connection that finds no room, in place of a 503, was rejected: a paused connection keeps what it holds, so all of them could pause on a full budget until `body_timeout`, and a paused HTTP/2 connection would stop its other streams with it.
The default is a quarter of the smaller of the process's control group's `memory.max`, found through `/proc/self/cgroup`, and the machine's `MemTotal`, or 1 GiB if neither can be read, and never less than `max_body_bytes`, so that one body of the largest size fits when nothing else is held: 128 MiB in Cloud Run's default 512 MiB, a dozen bodies of 10 MiB at once, and 7.6 GiB on the machine that measured it.
A fixed default was rejected: 1 GiB protects nothing in a container of 512 MiB and refuses uploads needlessly on a large machine.
Since #67, `kera_cgroup::memory_limit` reads it, and cgroup v1's `memory.limit_in_bytes` too, in the process's group and each above it ("Processors and memory from the control group (#67)").
It bounds bodies only: heads, responses and what handlers make are not counted.

**`max_queued_requests`: 4,096 HTTP/2 requests waiting by default.**
Over HTTP/1.1 `workers` already is the limit that Jetty's `maxRequestCount` sets: a request waits in its socket, unread, until a worker takes the connection's event, which costs the server nothing, and a 503 there would turn a wait into a failure, so HTTP/1.1 gets no new limit.
Over HTTP/2 the server reads whole requests into each connection's queue (#60), and nothing but each connection's `max_concurrent_streams` bounded those, so `max_queued_requests` is what Jetty calls its suspended requests.
It is an atomic count, taken when a worker queues a request and given back when a worker takes it, outside the ring's lock, so the lock order (the ring, then a connection's queue) and the turns of #60 are as they were; a request past it is answered 503 with `Retry-After: 1` at once by the worker that read it, with no handler, and refusals such as a 408, which run none either, aren't counted.
`a_flood_of_streams_over_many_connections_stays_within_the_queue_limit` sends ten streams on each of three connections against two workers and a limit of four: six of the first connection's and nine of the second's are refused while both handlers are held, a watcher sampling every 200 µs never saw more than four waiting, and the rest are answered once the handlers go.
4,096 is a wait, by Little's law, of about 40 ms at the 100,000 requests a second that `/api/todos` on SQLite reached in #59's runs and about 120 ms at MySQL's 35,000, eight times the 500 that #60's load of 50 connections of 10 streams holds open, and at most 64 MiB of heads at `max_head_bytes`.
A time limit, as Jetty's `setMaxSuspend`, was left out: a request that has waited is answered late rather than refused, and its client's timeout decides; refusing with `REFUSED_STREAM` in place of 503 was rejected, since it carries no `Retry-After` and observers would not hear of it.

**Tests.**
Besides the three above, `bodies_past_the_byte_limit_get_503_until_room_comes_back` holds 80 of a budget of 100 with a body half sent, and a body of 30 waiting for `100 Continue` gets 503 with `Retry-After: 1` and no `100 Continue`, a chunked body is refused at its second chunk, a GET still goes, and the room comes back once the first is answered and when a connection goes with its body half sent; `a_stream_s_body_past_the_byte_limit_gets_503` does the same over HTTP/2, with HTTP/1.1 refused from the same budget; and `kera-h2`'s `bodies_take_room_from_their_head_until_they_are_answered` drives `Room` through a body with a length and one without, a refusal, an answer, a reset and a dropped connection.
With the poller's question before accept left out, the first failed; with the reservation at the head left out, the second; with the queue's count left out, the flood; and with `kera-h2` taking no room at a stream's head, its own test.

**What they cost.**
`example-todo` with the limits at their defaults, on and far from their thresholds, against `4db1b48` without them, ran within the noise of each other in alternating runs ("Limits on connections, bodies and waiting requests (#63)" in `notes/load.md`); the limits add a lock of the descriptors' table before each accept, two atomic operations for each request with a body and for each HTTP/2 request queued, and a sum over its streams' room each time an HTTP/2 connection reads or answers.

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
Nothing bounds how many handshakes one peer starts, and connections in all only by `max_connections`, as for cleartext ("Limits on connections, bodies and waiting requests (#63)" below); a firewall or a proxy that limits connections by address is the remedy, as for any flood.
A ClientHello is at most 64 KiB (`kera-tls`), and application data is read out of the layer as each read is fed, so a peer can't make the layer hold more than a record.

Left out, as the issue asked: reloading a certificate without a restart, several certificates chosen by `server_name`, client certificates, ACME, and redirecting cleartext to HTTPS, which is a `before` filter that the application writes; a proxy in front is still the place for those, for TLS 1.2 and RSA certificates, which `kera-tls` doesn't serve, and for large uploads from many clients.

Tests: `keratine-tls/src/tests.rs` serves the same app in cleartext and over TLS on the loopback with a certificate made by OpenSSL, and checks `keratine-client` over HTTP/1.1 and over HTTP/2 chosen by ALPN with four requests at once on one connection, bodies of 300,000 bytes both ways, `kera-tls`'s client offering no protocol, `http/1.1` alone, and both against `Tls::http2(false)`, close_notify after `Connection: close` and after the client's own, four clients that stall in the handshake against two workers while another is served, cleartext sent to the TLS port, clients that close halfway through a ClientHello and through a request, and a wrong chain, key or path.
A missing close_notify, planted in `Link::close`, failed four of them.
`example-todo`'s `serves_the_api_over_https_to_keratine_client` creates and lists todos over HTTPS through `keratine-client`, and every cleartext test of `keratine-core` passes unchanged.
