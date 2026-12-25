# Decisions: the server's limits

One part of the decisions; `notes/decisions.md` lists the others.

## Limits on connections, bodies and waiting requests (#63)

Nothing limited the connections but the process's descriptors, nor the bodies that connections held but each one's own `max_body_bytes`: a thousand clients that each sent most of a 10 MiB body held up to 10 GiB, and over HTTP/2, where a connection may hold about 26 MiB of bodies ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`), more.
Nor did anything bound the HTTP/2 requests that wait for a worker, but `max_concurrent_streams` on each connection.
Jetty 12 has two components for these, both off until a program installs them ([Server, HTTP](https://jetty.org/docs/jetty/12/programming-guide/server/http.html) and [`QoSHandler`'s javadoc](https://javadoc.jetty.org/jetty-12/org/eclipse/jetty/server/handler/QoSHandler.html), read on 20 December 2026): `NetworkConnectionLimit`, past whose count "no more TCP connections will be accepted", and `QoSHandler`, which limits "the number of _active_ concurrent requests" with `setMaxRequestCount`, keeps those past it suspended for up to `setMaxSuspend`, and past `maxSuspendedRequestCount` makes a request "fail fast with status code `503`".
Keratine has three settings now, each over the whole server, with defaults that change nothing for a program below them.

**`max_connections`: three quarters of `ulimit -n` by default.**
It counts the connections in the table of open descriptors that `stop` waits on ("Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md`), which a connection enters at its accept and leaves before its socket closes, so every listener and every shard counts in the one number.
One that has sent its last bytes and lingers counts until it closes, over both protocols: over HTTP/1.1 after a refusal (#131), over HTTP/2 after its GOAWAY (#138), and over either after the alert for bytes that TLS refuses (#141).
Until #138 an HTTP/2 connection left the count as it began to linger, with its socket still open, so clients that broke the protocol one after another could take the server past its limit, out of the descriptors that it leaves to the program.
At the limit, one that lingers over HTTP/2 keeps a new connection in the backlog for a second at most, however much its client sends.
The reasons that `decisions/server.md` ("The server") accepts this for over HTTP/1.1 hold here, with a shorter bound: a flood gains nothing by it, since a connection that says nothing holds its place for ten times as long, and closing at once would reset the client before it has read why it was sent away.
The poller asks before each accept; at the limit it stops watching the listeners, as it does when accept fails, and new connections wait in the kernel's backlog, std's 128 and then the clients' SYN retries, as Jetty's do past its limit.
A connection that closes while the server is at the limit raises an `eventfd` in the poller's set, under the table's lock that the poller's question takes too, so the next is accepted at once and no close is missed; `connections_past_the_limit_wait_and_are_served_once_others_close` holds two connections against a limit of two, and a third that sent its request is answered within 200 ms of one closing, having waited unread before.
`connections_that_linger_after_goaway_count_against_the_limit` does the same with two HTTP/2 connections that got their GOAWAY and stay open on the client's side, and with one that is silent and one that goes on sending, which are let go after a second; with the place given up at the GOAWAY, as before #138, the third was served at once.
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
A body that goes to its handler as it comes (#188) counts for its length up to 64 KiB, from its head to its answer (`requests.md`, "A request's body as it comes (#188)").
A body counts until its answer, and not only while its connection is parked, since a body in a handler's hands, or in an HTTP/2 connection's queue, is memory too, and one number then bounds every body the server holds.
An HTTP/2 connection that fails gives the room of its unfinished bodies back as it fails, before its GOAWAY or its alert has gone and while it lingers, as HTTP/1.1 gives it back as it begins to linger (#131, #144); so does one that closes, whatever holds the rest of its state in memory.
That covers an error of the protocol, a field block that doesn't come in time, bytes that TLS refuses, a client that goes away, and a request that came whole but is dropped before it was queued.
What a handler has in hand, or what waits for a worker in the connection's queue, keeps its room until its handler is done, though the answer goes nowhere, as for a stream that is reset.
Until #144 all of it waited for the connection's state to be dropped: a second later for one that lingered, and up to `write_timeout` before that for a client that didn't take its GOAWAY, so a client that declared large bodies and then broke the protocol, one connection after another, had others answered 503 for room that nobody used.
Pausing the reads of a connection that finds no room, in place of a 503, was rejected: a paused connection keeps what it holds, so all of them could pause on a full budget until `body_timeout`, and a paused HTTP/2 connection would stop its other streams with it.
The default is a quarter of the smaller of the process's control group's `memory.max`, found through `/proc/self/cgroup`, and the machine's `MemTotal`, or 1 GiB if neither can be read, and never less than `max_body_bytes`, so that one body of the largest size fits when nothing else is held: 128 MiB in Cloud Run's default 512 MiB, a dozen bodies of 10 MiB at once, and 7.6 GiB on the machine that measured it.
A fixed default was rejected: 1 GiB protects nothing in a container of 512 MiB and refuses uploads needlessly on a large machine.
Since #67, `kera_cgroup::memory_limit` reads it, and cgroup v1's `memory.limit_in_bytes` too, in the process's group and each above it ("Processors and memory from the control group (#67)" in `decisions/workers.md`).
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
`a_connection_that_failed_gives_the_room_of_an_unfinished_body_back_before_it_lingers` (#144) has a body of 90 answered while a connection that failed with a body of 80 half sent lingers, and `a_body_in_a_handler_s_hands_keeps_its_room_until_it_is_done_when_its_connection_fails_or_closes` holds 30 for a handler, on a connection that fails and on one that closes, and not the 60 of the body behind it; `keratine-tls`'s `a_connection_that_tls_ended_gives_its_bodies_room_back_before_it_lingers` does the first with a record that doesn't open, behind a head alone and behind a whole request that no worker had begun; and `kera-h2`'s `a_connection_that_fails_keeps_room_only_for_the_bodies_in_hand` counts what goes back, once each.
Each of them failed with the code before.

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
  One that the socket doesn't take whole waits in memory until its client has read it, so the clients and not the workers bound how many wait; since #122 `max_unsent_bytes` holds them together under a limit of their own ("Responses that wait for their clients (#122)" below).
  Such a response gives its request's body back to the budget once a worker has first tried to send it.
- **What stays with the process after a body is gone** (#199): the buffers that wait for the next upload's pieces, an eighth of the limit at most, and what Rattle's allocator keeps in each thread's heap and in a store that all share ("The memory that stays after an upload (#199)" in `requests.md`).

**Whether any of it should count.**
Heads, buffers and handlers' values are bounded already, by `max_head_bytes` and `max_connections`, and by the workers, and the quarter that the default takes leaves the other three quarters for them: the 256 MiB container peaked at 107 MiB with the limit full.
Counting a buffer's capacity in place of its length was rejected: the capacity changes as bytes come, it would refuse bodies whose pages the kernel never gave, and the factor it adds is under the room the default leaves.
Responses held for clients that read slowly are the one part that grows with the connections and not the workers, and they are bounded, but not by this limit: a response exists only after its handler has run, so a 503 for it would throw away work already done, and a client that reads slowly would get its responses refused instead of late.

## Responses that wait for their clients (#122)

A response that its client reads slowly waits in memory whole: over HTTP/1.1 with its parked connection, since #101, and over HTTP/2 in its stream until the client's windows open, or among its connection's bytes until the socket takes them.
`write_timeout` cuts a client that takes nothing for that long, but one that takes a little each time kept its response for as long as it liked, and nothing bounded their sum.
Measured first ("Responses that slow clients leave waiting (#122)" in `notes/load.md`): 100 clients that each took a little of a 10 MiB response held 1,031 MB of the server's memory over HTTP/1.1, two connections of 50 streams each held 1,012 MB over HTTP/2, and in a container of 512 MiB the kernel killed the server within seconds.

**`max_unsent_bytes`: a quarter of the memory by default, over every connection and both protocols.**
What counts is each response that waits, whole, since its memory is let go only when the last of it has gone, and the bytes that an HTTP/2 connection has for a socket that takes no more.
A response counts from the first time that it can't go as it is written, so one that goes in one write never comes near the count.

A body made as it is sent (#180) counts for the piece that waits, and none is asked for while one does (`responses.md`, "A body made as it is sent (#180)").

**A body that is the program's own bytes counts for what is held of it, which is little or nothing (#159).**
Such a body, as `keratine-static` sends, takes no memory however many clients wait for it, and cutting one frees none, so counting it whole would cut honest downloads to make room that is there already.
What is held of it does count: over HTTP/1.1 the up to 64 KiB that were copied behind the head, until they have gone, and over TLS the piece of 64 KiB that was protected last; over HTTP/2 the frames that wait for the socket, which are a copy, but nothing while the stream waits for the client's windows.
A response that holds nothing isn't in the table, so it can't be chosen.
One that holds a little is taken to have no more than that left to go, as if it were a response of that size: by all that it has left, a long download over TLS would be cut before the responses that hold the memory, and give back 64 KiB.
Not counting such responses at all was rejected, since 2,048 slow clients over TLS hold 128 MiB in those pieces, and a client with wide windows holds a whole file in frames.
The largest response of an HTTP/2 connection, which doesn't count against the limit, is still told by its size, whoever the bytes belong to, since all of it may come to wait in frames.

Past the limit, the server cuts the response that would wait longest, and frees its memory, before the worker goes on; over HTTP/1.1 that ends its connection, short of its `Content-Length` and over TLS with no close_notify, and over HTTP/2 it resets its stream with `CANCEL`, as `write_timeout` does, and the connection's other streams go on.
An HTTP/2 client that opens its windows wide and then doesn't read its socket has many responses in one queue of bytes, of which none can be taken out, so its connection is closed.

**The largest one doesn't count, so the bound is the limit, the largest response, and what the workers have in hand.**
A program may have a response larger than the limit, and a slow download of it has to end whole when nothing else waits, or only small ones do.
What a worker makes and hasn't tried to send isn't counted, as before; the workers bound it.
Over HTTP/2 this held only for responses that wait for the client's windows until #143: a connection forgot which of its responses was the largest while a worker had its bytes in hand to write, so a response of 32 MiB whose client had opened its windows wide was cut under a limit of 1 MiB with nothing else waiting.
In a container of 512 MiB, whose limit is 128 MiB, the clients above left the server at 141 MB of resident memory, and its peak was 254 MB, as eight workers made 10 MiB answers at once, each of which was copied behind its head until #159.
A quarter was taken for the reason that `max_buffered_bytes` takes one: a fixed number protects nothing in a small container and cuts honest clients on a large machine; the two together leave half of the memory for the rest.
`start` logs it after the bodies' limit, as `keratine: responses that wait for slow clients held to 134217728 bytes (128 MiB) at once`, and the poller logs a warning, a line a second at most, with how many cuts were made, since the request log and the observers heard of each of them as answered.
A cut counts where it is made: a stream that was reset, an HTTP/1.1 connection whose socket was shut, or an HTTP/2 connection that was closed, which is one however many responses it had, since its queue of bytes doesn't say, so the line speaks of `3 responses or HTTP/2 connections`.
Until #147 the choice was what counted, though over HTTP/2 what was chosen may have gone, or be in a worker's hands, by the time that the connection's lock is taken, and then nothing is cut.

**The one that would wait longest, at the rate its client has taken it.**
The time that the rest of a response will take is what it left divided by what its client took each second since it began to wait, and it is that time, with the size, that the memory is held for.
What went before it began to wait doesn't count for the rate, since that only filled the socket's buffers.
The bytes that an HTTP/2 connection has for its socket have one rate together, which lasts until all of them have gone, over every answer that joins them and while a worker has them in hand to write.
Until #146 it started over at each answer, since the worker that brings one takes all the bytes that wait to write them, so a client that took 1 KiB a second looked like a new one, and one that had read fast lost what it had shown.
Such answers come from requests that the server had read before, since it reads no more of a connection for which over 256 KiB (`HIGH_WATER`) wait.
A response that has just begun has shown no rate, so every one starts as if its client had taken 16 KiB a second for five seconds: a new one of 10 MiB comes out at about eleven minutes, before a download that has shown 100 KB/s and after a client that takes 1 KB/s, so a flood of new connections doesn't push out a steady download, nor do clients that trickle outlive an honest new one.
Below the limit no rate is asked of anyone, so at the defaults a download of any slowness ends whole while the server isn't full of them.
Past it, a download that has longer to go than a new response is taken to have, since its client is slower than 16 KiB a second or since it is much larger, goes before the new ones of a flood: it would hold its memory longer, and nothing tells its client from one that does so on purpose.

**What was rejected.**

- **A least rate, below which a response is cut,** as Kestrel's `MinResponseDataRate`: it cuts an honest slow client with the memory empty, and bounds no memory, since enough clients just above the rate hold as much as they like.
- **Taking no new requests until there is room:** the clients that hold the memory would stop the server for everyone, which is what #101 ended.
- **Not giving an HTTP/2 connection's requests to workers while its unsent bytes are past `HIGH_WATER`,** which these notes had proposed: behind a gateway one connection carries many users, and one that reads slowly would stop the others' requests; a client that reads its second response before its first would wait for itself until `write_timeout`.
  It would bound each connection, too, and not their sum.
- **Cutting the response that has moved least:** a new one has moved nothing, whoever's it is, and a large one that moves fast may hold less for less time than a small one that hardly moves.
- **Counting the responses in `max_buffered_bytes`:** slow readers would then make the server refuse uploads.

**How it fits.**
`keratine-core/src/unsent.rs` has a table of the connections whose responses wait, each with what it holds, its largest response, and the rate of the one that would wait longest; an HTTP/1.1 connection writes its line as it is parked, and an HTTP/2 one wherever it arms its event again, under the lock that it holds.
The table's lock is the last one taken, and the cut is made with none held.
So another worker may note a connection between the choice and the cut: one that has an HTTP/1.1 connection in hand parks it again before it sees that its socket is shut, and one that has an HTTP/2 connection's lock arms its event again, as the poller does ten times a second.
A connection that was chosen therefore keeps its line in the table, marked as being cut, and what it holds stays out of the sum and out of the choice, whatever is noted of it meanwhile; counted again, it had another response cut for the same bytes, over HTTP/1.1 until #143 and over HTTP/2 until #148.
Over HTTP/1.1 the mark goes with the connection, and over HTTP/2 `cut_longest` takes it away under the connection's lock, whether it finds something to cut or not, and what is left of the connection is counted from then on.
Meanwhile the sum is short of what the cut will leave, so another worker may see room that isn't there, but the one that cuts looks again once it has.
The sum is an atomic, read once for an HTTP/2 answer and for an HTTP/1.1 response that waits, so only past the limit does anyone look through the table.
`ServerConnection` remembers whether any response has waited since it last found none, so an answer that goes at once doesn't have its connection's streams looked through either.
The count costs nothing that could be measured, and the whole change about 1% of the requests per second over HTTP/2 for `/health`, and nothing over HTTP/1.1 (`notes/load.md`).
`kera-h2`'s `ServerConnection` says which responses wait with `waiting`, and `cancel` resets one; the policy is the server's.
An HTTP/2 connection's unsent bytes are kept in pieces now (`pieces.rs`), small ones joined up to 64 KiB so that answers share a write as in #69, and large ones as they came: one buffer for all, grown by doubling and copied down after each write, took up to twice what it held, and the 20 clients with wide windows in the container above left the server at 214 MB, with a peak of 367 MB, where the pieces left it at 121 MB, with a peak of 261 MB.

**Tests.**
`responses_that_slow_clients_leave_are_held_to_the_limit_and_a_steady_download_ends_whole` has eight clients leave 32 MiB each beside a download that has read half of its own and reads 512 KiB more as each of them comes, under room for three and a half: the download ends whole with the request behind it, five of the eight are cut short, and the other three get all of theirs once they read, and the answer behind it.
It waits after each client until that one is counted, or one has been cut for it, and the download's receive buffer is held small, so that it still waits in the server when the eighth comes.
`a_response_larger_than_the_limit_goes_alone_and_beside_small_ones` sends 32 MiB under a limit of 1 MiB, and `a_response_larger_than_the_limit_goes_alone_from_the_socket` does over HTTP/2 with wide windows.
`streams_that_wait_for_windows_are_held_to_the_limit_and_the_rest_go_on` has fifteen of a connection's twenty streams reset and the rest read to their end, beside another connection's download, and `a_connection_whose_client_leaves_its_bytes_in_the_socket_is_cut_past_the_limit` closes two connections with wide windows that ask for four responses of 32 MiB each and read nothing, and leaves a third its response, half of which that client had read since it began to wait.
`the_response_that_would_wait_longest_is_the_one_cut` checks the choice and the count alone, and `a_connection_cut_while_a_worker_has_it_in_hand_is_not_counted_again` the count after a cut.
`a_connection_that_is_being_cut_is_not_cut_again_for_the_same_bytes` holds a worker between its choice of an HTTP/2 connection and the cut, while the other worker notes the connection and looks for room, and sees one stream reset of six; `a_cut_that_finds_nothing_to_cut_is_not_counted` has the client give up its streams in that gap.
`the_rate_of_a_slow_connection_lasts_over_its_further_answers_until_all_has_gone` has an answer join 32 MiB that a client has read half of, and reads the rate that is noted before and after, and again once all has gone.
Each of these three failed with the code before #146, #147 and #148, and the test that closes two connections counted three cuts.
With the limit never enforced, or with the response that would wait shortest cut in place of the longest, each of these failed but the two that send one response larger than the limit, which passed.
With the largest forgotten while a worker writes, `a_response_larger_than_the_limit_goes_alone_from_the_socket` failed, and with a connection counted again after its cut, `a_connection_cut_while_a_worker_has_it_in_hand_is_not_counted_again`.
With 16 busy loops on 8 cores and four tests at a time, these tests, 11 with the one for #94, passed in all of 268 runs.

`slow_clients_of_the_program_s_own_bytes_hold_nothing_and_are_not_cut` has eight clients leave 32 MiB each under a limit of one byte, and `streams_of_the_program_s_own_bytes_wait_for_windows_and_hold_nothing` twenty streams of 1 MiB under a limit of one (#159); both failed with such bodies counted whole.
`a_response_that_holds_little_is_not_cut_before_those_that_hold_much` failed with all that a download has left in its pace, and `a_response_of_the_program_s_own_bytes_larger_than_the_limit_goes_alone_once_its_windows_open` with the largest forgotten while its stream waits and holds nothing.

**What the first and the fourth of these tests got wrong (#143).**
With 24 busy loops on 8 cores and four copies of a test at a time, the first failed in 56 runs of 60 and the fourth in 17 of 60, and as they are now neither did in 60.
The first took its download to be waiting still when the eighth client came, and on a busy machine it had ended, so four of the slow ones fitted and four were cut.
The fourth had its third connection read nothing either, and ask 300 ms before the others.
Of clients that have taken nothing of responses of one size, the one that has waited longest has shown the slowest rate, so that one was cut when the limit was passed before another connection had two responses waiting; the server, which forgot the largest, passed the limit a response sooner than it should have.
That choice stands: what it has seen of the three is all that the server knows of them, and a client that reads is told apart as soon as it has read, which the third one now does first.

## A client that vanishes (#187)

A client whose machine loses power or network sends no FIN, so the server learns of it only when Linux gives up on data that nobody acknowledges.
Until then a listener of `event_stream` kept its place in `max_connections`, its queue of up to 64 KiB and its sender in the program's list, and `write_timeout` didn't help, since a small event goes into the socket's buffer and counts as written.
Every accepted connection now has Linux's `TCP_USER_TIMEOUT` (tcp(7)), set by `accept_some` to twice `write_timeout` and a second, 61 seconds by default.
It is the socket's, so it holds over TLS and HTTP/2 as over HTTP/1.1, and for every response.

**Measured**, on 25 December 2026 on Linux 7.0, with `example-stream`'s `/events`, which sends an event each second, and Linux's default `net.ipv4.tcp_retries2` of 15.
The server and the client were containers on a network of their own, and `docker network disconnect` took the client's link away.
The time is from there until the server closed its socket.

| | Before | After |
|---|---|---|
| The client's address no longer answers ARP, as on one network | 797 s | 62, 62, 79, 79, 80 s |
| Packets go out and nothing comes back, as behind a router | 797 s | 62, 62, 63, 63 s |

The "before" is one run each, 13 minutes and 17 seconds, where Linux's documentation of `tcp_retries2` has 924.6 seconds for the least.
`tools/vanish/run.sh` repeats the first row (`tools/README.md`); its commit's parent is the "before", with `example-stream`'s argument of an address added.
The second had a fixed ARP entry for the client in the server's container beside it.
Those of the first row that took some 80 seconds are Linux's timer: watched in `/proc/net/tcp` in one of them, it had 7 seconds left to the time asked, and two seconds later 21.
What set it anew was not looked for; the second row never had it, so the address that can't be reached is likely to be behind it.
So the bound is about a minute, and no exact one.

- **Twice `write_timeout`, and not once.**
  The option doesn't tell a client that has vanished from one that is alive and has closed its window because it doesn't read: Linux counts both, the second from when the window closed.
  The server's own time for a slow reader starts again when its socket takes something, which may be later than that.
  A program that sent as fast as its socket took it, to a client that read 1,000 bytes each half second into a small receive buffer, was ended by an option of 5 seconds 1.3 seconds after the socket had last taken some, and by one of 3 seconds after 0.2.
  So with the two times equal Linux would cut a download that `write_timeout` still allows.
  A response has a try at the socket at the latest when its `write_timeout` is up, so the server cuts one whose client takes nothing within twice that and the poller's delays, and the second is for those.
  Linux then ends only what the server can't see.
- **Not a field of `ServerConfig`.**
  Rejected: it would have to stay above twice `write_timeout` to keep that field's promise, and a program that says how long a client may take nothing has said what it needs.
- **Not above 15 minutes.**
  The option replaces Linux's own time, so a longer one would keep a vanished client for longer than none does.
  A `write_timeout` of more than 449.5 seconds, `Duration::MAX` included, leaves the socket as it was, and then a client that is alive and doesn't read is never cut by Linux.
- **The option off while a response waits in the server.**
  Rejected: it takes system calls for each such response, and the last few hundred kilobytes of a download are in the socket when nothing waits in the server any more.

What ends sooner than before: a client that is alive and reads nothing for a minute loses what is in the socket's buffer for it.
That is an event stream whose page is suspended, which comes back with its `Last-Event-ID`, or the end of a download whose client pauses, which `write_timeout` would have cut had it been larger.

The option counts only what was sent; a connection that is quiet is the next section's.

**Tests**, in `keratine-core/src/stream_tests.rs`.
`a_client_that_rests_for_less_than_write_timeout_gets_its_whole_download` pauses four times for three quarters of `write_timeout` with its window closed, longer in all than the option's time, and gets all of 24 MiB; with the option at half of `write_timeout` it was reset.
`a_stream_whose_pieces_nobody_acknowledges_is_ended` stands in for a vanished client with one whose window is closed, which needs no network of its own; without the option its stream went on.
`what_a_client_may_leave_unacknowledged_follows_write_timeout` has the sum and its bounds.
The build proves the call's `requires` with no answer written.

## A client that vanishes while its body is quiet (#195)

`TCP_USER_TIMEOUT` counts only what was sent, so until #195 a client that vanished while nothing was sent to it was kept for as long as that lasted.
`head_timeout`, `body_timeout` and `idle_timeout` end the connections that wait for a client, and `event_stream` writes a comment after 15 quiet seconds, so what was left was a body made as it is sent, by a source or a `BodySender` with no `longest_quiet`, such as a long poll or an export whose next row takes long.
Its program had to know of it, to send something or give a `longest_quiet`.
Now Linux probes every connection that is quiet for 30 seconds, and each 10 seconds after a probe that isn't answered (`SO_KEEPALIVE`, `TCP_KEEPIDLE`, `TCP_KEEPINTVL`, tcp(7)), and ends one whose client hasn't been heard of for the 61 seconds that #187 set.

**Measured** with `tools/vanish/run.sh` on 25 December 2026 on Linux 7.0, with `example-stream`'s `/quiet`, which says a line and then nothing.
The client was disconnected about 5 seconds after that line.

| | Before | After |
|---|---|---|
| `/quiet` over HTTP/1.1 | still open after 1,200 s | 65.5, 65.8, 65.8 s |
| `/quiet` over HTTP/2, with `curl` as the client | not measured | 55.8 s |
| `/events`, to which a second's event is always on its way | 62 to 80 s (#187) | 80.0 s |

**What the two options do together**, measured with a small server in Python whose listeners had each combination, and a client that vanished about 2 seconds after the one piece it got.
The times are for a client whose address no longer answers ARP, and for one whose packets go out and nothing comes back.

| Idle, interval, count | `TCP_USER_TIMEOUT` | Ended after |
|---|---|---|
| None | None, or 61 s | not within 1,000 s |
| 15 s, 15 s, 9 | None | 153, 154 s |
| 15 s, 15 s, 4 | None | 77, 77 s |
| 15 s, 15 s, 4 | 61 s | 61, 61 s |
| 15 s, 15 s, 2 | 61 s | 61, 61 s |
| 15 s, 15 s, 4 | 11 s | 31, 31 s |
| 15 s, 15 s, 4 | 900 s | 906, 906 s |
| 2 s, 2 s, 4 | 11 s | 12, 12 s |
| 30 s, 10 s, 4 | 61 s | 61 to 71 s over four runs |
| 30 s, 10 s, 4 | None | 71, 71 s |
| 5 s, 1 s, 4 | 11 s | 11, 11 s |

So the count is not looked at where the other option is set, as tcp(7) says, and Linux looks at that one's time only when a probe is due.
The row of 15 and 11 seconds shows what follows: one probe was sent, and the next look ended the connection, so there a single lost packet would end the connection of a client that is alive.

- **The times follow `write_timeout`, as #187's does.**
  The first probe goes after half of the time for what is unacknowledged and the next ones after a sixth of it each, at most 30 and 10 seconds and at least one, so about four probes go unanswered before the end by the defaults, and more with a `write_timeout` of 5 seconds.
  With one under 1.5 seconds, two lost packets in a row, or one, are enough.
  With one of more than 449.5 seconds, `Duration::MAX` included, #187 sets nothing, and the count of 4 ends the connection after about 70 seconds.
  That breaks no promise of a long `write_timeout`: probes are sent only when nothing waits for the client, and one that is alive answers them.
  A `write_timeout` a little under that limit has the longest time, up to 15 minutes, since #187's time then counts.
- **30 seconds, and not Go's 15.**
  Go 1.27's `net/http` has probes on for every connection that it accepts, by `net.Listen`'s defaults of 15 seconds, 15 seconds and 9 (`net/dial.go`).
  At 15 every quiet stream of events would be probed as its comment is about to go, which doubles what it costs, and a phone's radio is woken twice as often for any other quiet body, while the end comes no sooner than the 61 seconds.
- **On every connection, set on the listener.**
  An accepted socket takes the options over, as `getsockopt` showed on each, so they cost a connection no system call.
  Setting them only while a body is quiet was rejected: it takes system calls each time that a body turns quiet and goes on, over HTTP/2 for a connection with many streams, and saves next to nothing, since an ordinary connection is closed by its own timeouts before 30 quiet seconds by the defaults.
  A connection whose handler takes longer than that is probed too, which keeps a NAT's entry for it alive.
- **Not a field of `ServerConfig`,** as #187's time isn't: whoever sends anything has the same bound already.
- **Leaving it as it was** was rejected: it needs the program's author to know of it, and the connection, its place in `max_connections` and its source were kept for ever.

**A client that is alive and quiet.**
Its kernel answers a probe, whatever its program does: with the client's processes frozen by `docker pause` for 200 seconds, none of ten connections ended, among them those of 30, 10 and 61 and of 2, 2 and 11 seconds in the table above, and `curl` kept `/quiet` for 200 seconds over HTTP/1.1 and HTTP/2.
A machine that sleeps whole, or is off its network for more than about a minute, doesn't answer and is taken for one that vanished, which is what ends sooner than before: a quiet body used to outlast that if nothing was sent meanwhile.
A phone whose processor sleeps while its radio stays connected was not measured; if it answers, each probe costs it a wake.

**Tests**, in `keratine-core/src/stream_tests.rs`.
`a_client_that_is_alive_keeps_a_body_that_is_quiet_for_longer_than_its_probes_take` has a client over HTTP/1.1 and one over HTTP/2 get nothing for 5 seconds, where an unanswered probe ends a connection after 2, and then the rest of their bodies.
It reads in `/proc/net/tcp` that Linux has a probe due on both connections, since a server that never probes would keep them too.
Without `SO_KEEPALIVE`, with the first probe 30 times later, and with a deadline of 1.6 seconds put on a quiet body, it failed.
`a_quiet_connection_is_probed_within_the_time_for_what_is_unacknowledged` has the times.
A client that vanished takes a network to take away, so `tools/vanish/run.sh STREAM_BINARY /quiet` is the check of that.
The build proves the calls' `requires` with no answer written.

## A request that no worker reads in time (#201)

A request waits in its socket until a worker reads it, which costs the server nothing (#63, above).
But the poller closed a connection at `head_timeout` without looking into its socket, so when every worker was held for longer than that, a client that had sent its whole request was closed with no answer and no line in the log: 468 of 1,000 connections in a run of 15 seconds ("What does it gain?" in `async.md`).
The same held for a kept-alive connection's next request, for a body, which got a 408, and over HTTP/2, where an open connection got GOAWAY for being idle with a request in its socket.

**Chosen: more time, and a 503 once that has run out too.**
When a client's time is up, the poller asks the socket whether it holds bytes that nobody has read (`FIONREAD`, `poll::has_unread`).
If it does, the time that ran out was the server's, and the connection stays where it is for up to `body_timeout` more, 60 seconds by default.
A worker that is free within that reads and serves it as if nothing had happened; otherwise the poller answers 503 with `Retry-After: 1`.
If the socket is empty, nothing has changed: a slow client gets its 408 and a silent one is closed, on time, though every worker is held.

- **More time first, since a wait that ends is better than a failure.**
  It is what #63 decided for HTTP/1.1, where a 503 "would turn a wait into a failure", and for the HTTP/2 requests in the queue.
  In the run above none of the 1,000 connections failed any more ("Requests that wait for a worker past `head_timeout` (#201)" in `load.md`).
- **A bound, since a server whose handlers never return would keep every client.**
  Its connections would fill `max_connections`, each with a client that has long left: with bytes still unread in front of it, the end of what a client sends can't be seen.
  70 seconds from the accept, by default, is past the 30 or 60 that most clients and proxies wait, so the 503 seldom comes before the client would have given up.
- **`body_timeout` as that bound, and no new setting.**
  It is already how long the bytes of one request may hold a connection, in a body and after a refusal, and a program that wants short waits has it short.
  A field of its own was rejected until someone needs the two apart, and `head_timeout` again was too short for a server that is held for 20 seconds.
- **Once for each part of a request.**
  The head, the body, or each wait for more of an upload can be late once; the next part starts anew.
  Once a worker has read what waited, a client that has more to send gets `head_timeout` or `body_timeout` for it again, within the same bound, since it may have had no window to send it in.
  So a client that sends a byte just as its time runs out gains `body_timeout` at most, and once.
- **The poller asks only when a time has run out,** one system call then and none on any other path.
  It asks under the table's lock, with the connection left in its slot, because parking it again would put it at the end of the `epoll` set's queue, behind every connection that came later.
- **The 503 is written by the poller, which doesn't wait and runs no handler.**
  It reads a turn's worth, 64 KiB at most, to learn what was asked: a HEAD gets no body, HTTP/2 gets its answer on its stream, the observers' `refused` hears of the method and the target, and a request that is malformed gets the 400 that it would have had.
  The write goes whole or not at all, as a 408's does, and the connection then lingers.

What each wait gets now, where every worker is held:

| What waits unread when its time is up | Until a worker is free | After `body_timeout` more |
|---|---|---|
| A new connection's request | waits | 503 |
| A kept-alive connection's next request, at `idle_timeout` and `head_timeout` | waits | 503 |
| The rest of a head | waits; then the client has `head_timeout` for what is still missing | 503 if the head is whole with it, 408 if not |
| The rest of a body, at `body_timeout` | waits; then `body_timeout` for what is still missing | 503 |
| The next piece of a body for `App::upload` | waits | 503 by the program's error page, once a worker is free, since the handler has begun |
| A new HTTP/2 connection's preface and requests | wait | 503 on each stream, and the connection goes on |
| A new request on an open HTTP/2 connection, at the same time as over HTTP/1.1 | waits | 503 on its stream |
| The rest of an HTTP/2 body or field block, or a window for a response | waits; then `head_timeout` for what is still missing | what was read counts, and what is still missing ends as before: a 408, `ENHANCE_YOUR_CALM`, `CANCEL` |
| A TLS handshake | waits | closed without a word |
| What a refused client still sends, for a second after the last | the poller reads and drops it | closed |

**A TLS handshake is still closed without a word at the end,** 70 seconds in by default.
No status can be sent before the handshake ends, and ending it takes milliseconds of processor time for each client, in which the poller would keep every other connection waiting.
An alert would tell the client no more than the close does, and `SecureConnection` has no way to ask for one.

**A client that lingers after a refusal** lost it to a reset when the workers were held, since the poller closed the connection over the bytes that it was still sending.
The poller now drops them itself, 64 KiB a second at most, which is enough for a client that reads the refusal and stops, and not for one that writes a large body to its end first; that one still gets its refusal only if it reads as it writes.

**In the log,** one `WARN` a second at most, for all of them together: `keratine: no worker read what clients had sent before their time ran out: 468 wait up to 60000 ms longer, and 0 that had waited so long were answered 503 or closed; more `workers` than 32 would handle more at once`.

**Rejected.**

- *A 503 at `head_timeout`.*
  A server that is held for 11 seconds would refuse everyone who came in the first of them, where all can be answered.
- *Reading the requests on the poller, into a queue as HTTP/2 has.*
  They would take memory where they cost nothing in their sockets, need a limit as `max_queued_requests` is, and make the poller parse everything on a busy server.
- *`recv` with `MSG_PEEK`.*
  It says no more here, and std's `TcpStream::peek` can fail under gVisor (#49).
- *Closing it, but with a line in the log.*
  The client can't tell that from a server that broke, nor whether its request was run.

**What it doesn't do.**
A client that has given up while it waited is still served when a worker comes to it, as one in HTTP/2's queue is, since the server can't see that it left.
Nor does it make the wait fair: in the run above, connections waited more than 10 seconds on a server that comes round to each in 3.
With one shard of 32 workers none was late, so it comes of the shards, and probably of how they help each other, which was read in the code and not shown ("Shards of workers, and how many (#59)" in `workers.md`); under a load that lasted 82 seconds, 324 of them got their 503.

**Tests**, in `keratine-core/src/late_tests.rs`, hold every worker in a handler.
`a_client_that_has_sent_its_request_is_answered_however_long_every_worker_is_held` has a new connection, a kept one and one whose client ended its side answered with 200 after 1.5 seconds under a `head_timeout` of 0.5, half a head answered 408 after that, and a silent client closed on time meanwhile.
`the_same_over_http2_on_a_new_connection_and_on_an_open_one`, `a_body_that_waits_unread_in_its_socket_is_taken_once_a_worker_is_free`, `a_request_that_no_worker_reads_in_body_timeout_more_gets_503`, `a_body_that_no_worker_reads_in_body_timeout_more_is_refused`, `what_a_refused_client_still_sends_is_dropped_while_every_worker_is_held` and `a_client_that_waits_for_a_worker_past_its_time_is_said_once_in_the_log` have the rest of the table, and `keratine-tls`'s `tests_late.rs` a handshake and a request over TLS.
All but one of them were seen to fail with the code before; `what_a_refused_client_still_sends_is_dropped_while_every_worker_is_held` wasn't run on it, and fails where the poller doesn't drop those bytes.
Each ran 40 times without a failure, those in `keratine-core` also on one busy processor.
With the bound left out, with every socket taken for one with unread bytes, with a lingering connection's bytes not dropped, with HTTP/2's timeouts not put off, with no bound for them, and with no limit on a client's time once it is read, the tests of each failed.
