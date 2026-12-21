# Decisions: the server's limits

One part of the decisions; `notes/decisions.md` lists the others.

## Limits on connections, bodies and waiting requests (#63)

Nothing limited the connections but the process's descriptors, nor the bodies that connections held but each one's own `max_body_bytes`: a thousand clients that each sent most of a 10 MiB body held up to 10 GiB, and over HTTP/2, where a connection may hold about 26 MiB of bodies ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`), more.
Nor did anything bound the HTTP/2 requests that wait for a worker, but `max_concurrent_streams` on each connection.
Jetty 12 has two components for these, both off until a program installs them ([Server, HTTP](https://jetty.org/docs/jetty/12/programming-guide/server/http.html) and [`QoSHandler`'s javadoc](https://javadoc.jetty.org/jetty-12/org/eclipse/jetty/server/handler/QoSHandler.html), read on 20 December 2026): `NetworkConnectionLimit`, past whose count "no more TCP connections will be accepted", and `QoSHandler`, which limits "the number of _active_ concurrent requests" with `setMaxRequestCount`, keeps those past it suspended for up to `setMaxSuspend`, and past `maxSuspendedRequestCount` makes a request "fail fast with status code `503`".
Keratine has three settings now, each over the whole server, with defaults that change nothing for a program below them.

**`max_connections`: three quarters of `ulimit -n` by default.**
It counts the connections in the table of open descriptors that `stop` waits on ("Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md`), which a connection enters at its accept and leaves before its socket closes, or over HTTP/2 when it has sent its last bytes and lingers, so every listener and every shard counts in the one number.
The poller asks before each accept; at the limit it stops watching the listeners, as it does when accept fails, and new connections wait in the kernel's backlog, std's 128 and then the clients' SYN retries, as Jetty's do past its limit.
A connection that closes while the server is at the limit raises an `eventfd` in the poller's set, under the table's lock that the poller's question takes too, so the next is accepted at once and no close is missed; `connections_past_the_limit_wait_and_are_served_once_others_close` holds two connections against a limit of two, and a third that sent its request is answered within 200 ms of one closing, having waited unread before.
Accepting past the limit and closing at once was rejected: the client would see a reset, where waiting gets it its answer late.
The default is the soft limit on descriptors less a quarter of it, at most 1,024, which stays for the program: 768 connections under 1,024, the soft limit that systemd gives a service and many shells give a user, and 523,264 under the 524,288 of the machine that measured it.
Before, the descriptors ran out for the connections and for everything else at once: accept failed and rested 50 ms, and so would a handler's `File::open`, the pool's new connection to its database, the log's roll to a new file and the collector's connection; now the connections run out first, and the rest of the program keeps its quarter.
A server that reaches the default would have run out of descriptors without it, so below it nothing changes.
A count of its own as the default, such as Tomcat's `maxConnections` of 8,192, was rejected: a parked connection costs about 5 KiB ("Stalled clients" in `notes/load.md`: a thousand in 5.4 MiB), so a count would turn away kept-alive clients that cost little; `usize::MAX` turns the limit off but for the descriptors.
Raising the soft limit to the hard one at startup, as Go does, was left for an issue of its own, since it changes the process and not the server; #79 found that Rattle's std can't, and the server says so at startup instead ("The soft limit on descriptors (#79)" below).

**`max_buffered_bytes`: a quarter of the memory by default.**
A request's body counts from its head until its response has been written, as much as its `Content-Length` says from the head on, or as its bytes come, in chunks or in DATA, when it has none; over HTTP/1.1 each connection holds it in a `Held`, and over HTTP/2 each stream through `kera_h2::Room`, a trait of two methods that the server's `Budget` implements and `ServerConnection::set_room` takes, which a stream takes from at its head or its DATA and gives back when it is answered, refused or reset, or the connection is dropped.
A body that doesn't fit gets 503 with `Retry-After: 1`, after the observers hear of it as for a 413; over HTTP/1.1 the connection closes after it, as after a 413, and a client that waits for `100 Continue` gets it before sending its body; over HTTP/2 the stream is given out as `Event::Busy`, answered, and the rest of its body dropped, as for `TooLarge`.
A chunked body counts the data of the chunks that have come whole and what waits in the `Inbox` of the one that is still arriving, its size line included, up to `max_body_bytes`, so that a chunk of the largest body fits when nothing else is held.
Until #98 only whole chunks counted, and an unfinished one, up to `max_body_bytes` on each connection, counted nowhere: with a limit of 10 MiB, 20 connections that each held most of a 10 MiB chunk took the server from 5 to 208 MB of resident memory.
The whole declared length is taken at the head, not each byte as it comes, so that a refusal comes before the body and never halfway through one that said its length; the cost is that a slow upload holds its length from its head.
A body counts until its answer, and not only while its connection is parked, since a body in a handler's hands, or in an HTTP/2 connection's queue, is memory too, and one number then bounds every body the server holds.
Pausing the reads of a connection that finds no room, in place of a 503, was rejected: a paused connection keeps what it holds, so all of them could pause on a full budget until `body_timeout`, and a paused HTTP/2 connection would stop its other streams with it.
The default is a quarter of the smaller of the process's control group's `memory.max`, found through `/proc/self/cgroup`, and the machine's `MemTotal`, or 1 GiB if neither can be read, and never less than `max_body_bytes`, so that one body of the largest size fits when nothing else is held: 128 MiB in Cloud Run's default 512 MiB, a dozen bodies of 10 MiB at once, and 7.6 GiB on the machine that measured it.
A fixed default was rejected: 1 GiB protects nothing in a container of 512 MiB and refuses uploads needlessly on a large machine.
Since #67, `kera_cgroup::memory_limit` reads it, and cgroup v1's `memory.limit_in_bytes` too, in the process's group and each above it ("Processors and memory from the control group (#67)" in `decisions/server.md`).
It bounds bodies only: heads, responses and what handlers make are not counted, and "The byte limit in a container (#80)" below says what that leaves out and checks the limit under `docker run --memory`.

**`max_queued_requests`: 4,096 HTTP/2 requests waiting by default.**
Over HTTP/1.1 `workers` already is the limit that Jetty's `maxRequestCount` sets: a request waits in its socket, unread, until a worker takes the connection's event, which costs the server nothing, and a 503 there would turn a wait into a failure, so HTTP/1.1 gets no new limit.
Over HTTP/2 the server reads whole requests into each connection's queue (#60), and nothing but each connection's `max_concurrent_streams` bounded those, so `max_queued_requests` is what Jetty calls its suspended requests.
It is an atomic count, taken when a worker queues a request and given back when a worker takes it, outside the ring's lock, so the lock order (the ring, then a connection's queue) and the turns of #60 are as they were; a request past it is answered 503 with `Retry-After: 1` at once by the worker that read it, with no handler, and refusals such as a 408, which run none either, aren't counted.
`a_flood_of_streams_over_many_connections_stays_within_the_queue_limit` sends ten streams on each of three connections against two workers and a limit of four: six of the first connection's and nine of the second's are refused while both handlers are held, a watcher sampling every 200 µs never saw more than four waiting, and the rest are answered once the handlers go.
4,096 is a wait, by Little's law, of about 40 ms at the 100,000 requests a second that `/api/todos` on SQLite reached in #59's runs and about 120 ms at MySQL's 35,000, eight times the 500 that #60's load of 50 connections of 10 streams holds open, and at most 64 MiB of heads at `max_head_bytes`.
A time limit, as Jetty's `setMaxSuspend`, was left out: a request that has waited is answered late rather than refused, and its client's timeout decides; refusing with `REFUSED_STREAM` in place of 503 was rejected, since it carries no `Retry-After` and observers would not hear of it.

**Tests.**
Besides the three above, `bodies_past_the_byte_limit_get_503_until_room_comes_back` holds 80 of a budget of 100 with a body half sent, and a body of 30 waiting for `100 Continue` gets 503 with `Retry-After: 1` and no `100 Continue`, a chunked body is refused at its second chunk, a GET still goes, and the room comes back once the first is answered and when a connection goes with its body half sent; `an_unfinished_chunk_counts_against_the_byte_limit_as_it_comes` (#98) holds 64 of a budget of 100 with a chunk of 80 half sent, sees another such chunk refused before its end, a chunk of all 100 fit alone, and the room come back after an answer and after a connection that goes, and without the count it waited in vain for the 64; `a_stream_s_body_past_the_byte_limit_gets_503` does the same over HTTP/2, with HTTP/1.1 refused from the same budget; and `kera-h2`'s `bodies_take_room_from_their_head_until_they_are_answered` drives `Room` through a body with a length and one without, a refusal, an answer, a reset and a dropped connection.
With the poller's question before accept left out, the first failed; with the reservation at the head left out, the second; with the queue's count left out, the flood; and with `kera-h2` taking no room at a stream's head, its own test.

**What they cost.**
`example-todo` with the limits at their defaults, on and far from their thresholds, against `4db1b48` without them, ran within the noise of each other in alternating runs ("Limits on connections, bodies and waiting requests (#63)" in `notes/load.md`); the limits add a lock of the descriptors' table before each accept, two atomic operations for each request with a body and for each HTTP/2 request queued, and a sum over its streams' room each time an HTTP/2 connection reads or answers.

## The soft limit on descriptors (#79)

`max_connections`' default follows the soft `RLIMIT_NOFILE`, and systemd gives a service a soft limit of 1,024 and a hard one of 524,288 (`DefaultLimitNOFILE=` "defaults to 1024:524288" in `man systemd-system.conf`, systemd 259), so a server started there gets 768 connections where the hard limit would allow 523,264.
Go raises the soft limit to the hard one when a program imports `os`, since Go 1.19: its [release notes](https://go.dev/doc/go1.19), in "Runtime", say such programs "change the soft limit to match the hard limit", and that a child process which is a very old C program then gets a limit too high, which setting the hard limit before starting the Go program corrects.
HotSpot does the same at startup in `os::init_2` of `src/hotspot/os/linux/os_linux.cpp`, under `MaxFDLimit`, which `globals.hpp` declares `true` by default ("Bump the number of file descriptors to maximum (Unix only)"): it copies `rlim_max` into `rlim_cur`, logs a failure at `info` and goes on; `-XX:-MaxFDLimit` turns it off, as `java`'s manual page says (openjdk/jdk's `master`, read on 21 December 2026).
Keratine doesn't, because Rattle's std can't set a limit.
`std::os::linux::prlimit64(pid, resource, new, old)` takes the new limit's pointer as a `usize`, and its `requires may_pass` holds only where Rattle's table of system calls (`logic/linux/signatures/src/Signatures.antt` in the Rattle checkout) allows, which is a pid of 0, a resource below 16 other than `RLIMIT_STACK`, and a third argument of 0; the `raw` module that has the call without the precondition is private, and std has no `setrlimit`.
A function in C for it was rejected: only `keratine-sqlite` calls C, and C under `keratine-core` would put foreign code and `axioms` on every Keratine program for one system call.

So the server says what it can't do.
`server::descriptor_limits` reads both limits with `prlimit64`, `default_max_connections` still takes the soft one, and `start`, when the soft limit is below the hard one and `max_connections` isn't already below the soft one's default, logs a warning to `keratine.server` such as `keratine: the soft limit of 1024 descriptors holds max_connections' default at 768, where the hard limit of 524288 would allow 523264; `ulimit -n 524288` before the server starts, or LimitNOFILE= in its systemd unit, raises it`.
It is a warning, though every start under systemd's default gives it, since it costs the server most of the connections it could hold and the operator fixes it in one line; a program that chose fewer connections, below the soft one's default, hears nothing, as does one whose two limits are the same, as in a container whose runtime gives both.
A program that wants to keep the soft limit, as Go's notes say of old C children, needs nothing now; once std can set a limit, the raise goes before `ServerConfig::default()` reads it, which `App::new` calls, and such a program sets the hard limit to the soft one before it starts, as Go's notes advise.

`a_soft_descriptor_limit_below_the_hard_one_is_noted_at_startup` checks the default against `descriptor_limits` and the note's numbers for 1,024 under 524,288, and that a program asking for 100 connections, or limits that are the same, get none; `keratine-core/stop:descriptors_test` starts `serve` under `ulimit -Sn 1024` below the sandbox's hard limit and finds the note in its standard error, and none under a soft limit equal to the hard one.

## The byte limit in a container (#80)

`max_buffered_bytes` had been checked by unit tests alone, so #80 ran `example-todo` under `docker run --memory`, as #67 ran it under `--cpus`.
`start` now logs the limit it holds bodies to at `INFO`, after the workers, as `keratine: request bodies held to 67108864 bytes (64 MiB) at once`: `max_buffered_bytes`, or `max_body_bytes` if that is more, so the default that the memory chose shows in every program's log.
`server::buffered_bytes_for` is the default's arithmetic on a group's limit and a machine's memory, which `the_byte_limit_is_a_quarter_of_the_memory_and_is_logged_at_startup` checks at 256 and 512 MiB, at a group above the machine, at neither known, and against what this process's group and `/proc/meminfo` say, with the line's text.

**The runs.**
On 21 December 2026, with Docker 29.10.1 on cgroup v2 and the 8-processor, 30 GiB machine of #67, `example-todo` built at `1894a4a` with this change (`bazel build //example-todo:todo`, the dev build), its binary mounted into `ubuntu:24.04`, `--cpuset-cpus 6,7` as in #67, and `--memory-swap` equal to `--memory`, so that the container has no swap, as on Cloud Run and Kubernetes' default.
A client on the host opened 30 connections at once, each posting a JSON todo of 9 MiB (`{"title":"xxx…"}`) to `/api/todos` under the default `max_body_bytes` of 10 MiB, sent each body but its last byte, held them 4 seconds, then sent the last bytes; the handler answers 422, since the title is longer than 200 characters, after `body_json` has parsed it.
`memory.current` and `memory.peak` were read from the container's group on the host, `system.slice/docker-ID.scope`; an idle server used 4 MiB.

| `--memory` | The server started | The flood | Bodies held, refused | `memory.current` while held | `memory.peak` |
|---|---|---|---|---|---|
| 256m | `keratine: request bodies held to 67108864 bytes (64 MiB) at once` | HTTP/1.1, each waiting for `100 Continue` | 7 got `100 Continue`, 23 got 503 at their heads | 70 MiB | 88 MiB |
| 256m | | HTTP/1.1, each sending its body at once | 7 held; the server answered 23 with 503 and closed them while they sent (`EPIPE` in the client) | 89 MiB | 107 MiB |
| 256m | | HTTP/2, `curl --http2-prior-knowledge -Z`, 30 streams on one connection | 7 answered 422, 23 got 503 | | 107 MiB |
| 512m | `keratine: request bodies held to 134217728 bytes (128 MiB) at once` | HTTP/1.1, waiting for `100 Continue` | 14 got it, 16 got 503 | 131 MiB | 132 MiB |
| 512m | | HTTP/1.1, at once | 14 held, 16 closed after their 503 | 149 MiB | 151 MiB |
| 512m | | HTTP/2, one connection | 14 answered 422, 16 got 503 | | 168 MiB |
| 256m, `max_buffered_bytes: usize::MAX` | `… 18446744073709551615 bytes …` | HTTP/1.1, waiting for `100 Continue` | 29 got `100 Continue` | | the OOM killer ended it: exit 137, `OOMKilled=true` |

Every held body was answered once its last byte came, and no container but the last lost its server.
None of the 503s showed in the container's log, though `example-todo` calls `log_requests`: the request log has only the requests that a handler or the router answered, and a refusal reaches the observers alone, so a server that refuses for its limit says so only to one that is installed, such as `keratine-otel`'s.
The last row is a scratch build whose `main.rs` turned the limit off, made to see what the same flood does without it: 28 bodies of 9 MiB are 252 MiB, and the kernel killed the server before the client sent their last bytes.
gVisor wasn't tried: `docker info` on this machine listed only `runc` and `io.containerd.runc.v2` on 21 December 2026, where #67's runs had `runsc` registered, so whether gVisor's v1 layout shows `memory.limit_in_bytes`, as it showed the CPU quota, is unchecked.

**What the limit leaves out, as measured.**
At the peak, the container held 1.3 to 1.7 times the bytes of bodies that the limit counted: 107 MiB under a limit of 64 MiB, of which 63 MiB were bodies, and 168 MiB under 128 MiB, of which 126 MiB were.
The rest is what the limit doesn't count:

- **A body's buffer beyond its length, and its copies.**
  The bytes of a body gather in the connection's `Inbox`, a `Vec` that `extend_from_slice` grows by doubling, and `take` gives the handler that same buffer, splitting off what follows; `body_json` then builds the values, here a `String` of the 9 MiB title.
  So a body in a handler's hands is held about twice for as long as the handler keeps both, which the peaks above, reached after the last bytes came and the handlers parsed, include.
- **Kernel buffers.**
  cgroup v2 charges a socket's buffers to the group too, which is the likeliest reason why the flood that sent its bodies at once held 19 MiB more under 256 MiB than the one that waited for `100 Continue`, with the same bodies held.
- **Heads**, at most `max_head_bytes` a connection: 12 MiB for the 768 connections of the default under a soft limit of 1,024 descriptors, and over HTTP/2 at most `max_queued_requests` heads waiting, 64 MiB at 16 KiB.
- **What handlers build**, bounded by the workers: each holds what its handler makes, so 8 workers that each build 10 MiB hold 80 MiB, whatever the limit.
- **Responses.**
  Over HTTP/1.1 a response that the socket doesn't take whole waits in its connection, one a connection, until the client has read it (#101), so the workers no longer bound the responses being sent: `max_connections` does, in number and not in bytes.
  A client that takes nothing for `write_timeout` is cut, but one that takes a little each time keeps its response in memory for as long as it likes, so an application whose responses are large, and whose clients aren't trusted, should set `max_connections` with their size in mind.
  Such a response gives its request's body back to the budget once a worker has first tried to send it.
  Over HTTP/2 a response waits in its stream's `out` in `kera-h2` until the client's window opens, and in the connection's `unsent` until the socket takes it; the connection stops reading past 256 KiB unsent, and `write_timeout` closes it if its client stops reading, but until then one connection can hold the responses of the streams it has open, up to `max_concurrent_streams`, and nothing bounds that sum over the connections in bytes.

**Whether any of it should count.**
Heads, buffers and handlers' values are bounded already, by `max_head_bytes` and `max_connections`, and by the workers, and the quarter that the default takes leaves the other three quarters for them: the 256 MiB container peaked at 107 MiB with the limit full.
Counting a buffer's capacity in place of its length was rejected: the capacity changes as bytes come, it would refuse bodies whose pages the kernel never gave, and the factor it adds is under the room the default leaves.
Responses held for clients that read slowly, over HTTP/2 and since #101 over HTTP/1.1, are the one part that grows with the connections and not the workers, and they should be bounded, but not by this limit: a response exists only after its handler has run, so a 503 for it would throw away work already done, and a client that reads slowly would get its responses refused instead of late.
Bounding HTTP/2's belongs in the ring of jobs, which could stop giving a connection's queued requests to workers while its unsent bytes are past the mark at which it stops reading; that is left for an issue of its own, since it changes `take_job` and `kera-h2`'s `out`, not the budget.
