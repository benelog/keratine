# Decisions: the server's workers

One part of the decisions; `notes/decisions.md` lists the others.
How they wait on connections and answer them is in `server.md`.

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
A worker of another shard, before it waits on its own set, takes an event of a stuck shard without waiting, and goes on between the two while either has one ("What a worker does first while a shard is held (#235)" below); the poller unmarks the shard at its first look after one of the shard's own workers has come back.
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
Workers past the processors are there for handlers that wait, such as on a database or another service, while the processors serve other requests; after the change, 64 and 128 workers answered `/health` as fast as 32, so the multiple costs little where handlers don't wait; #203 measured up to 1,024 ("How many workers for handlers that wait (#203)" below).
The processors are counted by `kera_cgroup::available_parallelism`, which since #67 reads a control group's CPU quota as well as the affinity mask, so a container limited to one processor gets 8 workers in one shard; "Processors and memory from the control group (#67)" below says how.
Past about 32, `/api/todos` waits for the pool's connections instead, 10 by default: with the default pool, 64 workers answered up to a fifth fewer than 32, and with a pool of 64 connections as many, so a database's handlers want a pool about as large as the workers, which is `keratine-db`'s to say.

**Options weighed.**

- **`SO_REUSEPORT`, a listener for each shard.**
  Rejected: accepting wasn't contended, since one poller accepts, and the kernel spreads connections by a hash of their addresses, which for a few clients from one host, such as a proxy's, can be uneven, where turns are even.
- **Separate threads for sockets and for handlers, as Jetty's selectors and its `QueuedThreadPool`.**
  Rejected again, as in "The server" in `decisions/server.md`: each request would cross threads, which measured a quarter slower.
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

## How many workers for handlers that wait (#203)

A plain handler that waits holds its worker, and nothing that a user reads said how many to set, or what they cost.
`README.md`, the web guide and `ServerConfig::workers` say it now: the requests a second at the peak times the seconds that each waits, and the default for the rest.
`notes/load.md` ("Workers for handlers that wait (#203)") has the measurement.

- **The rule holds as calculated.**
  32, 128 and 256 workers whose handlers wait 100 ms answered 317, 1,267 and 2,534 requests a second, 99% of workers / wait.
- **More workers cost a fast route little.**
  Up to 256 no loss of rate showed, for 5 to 16% more processor time a request, and 1,024 cost about a tenth of the rate where server and client share the processors.
  An idle worker of a shard sleeps on the shard's set, and more of them mean more sleeps and wakes: 0.3 voluntary context switches a request with 32 workers on 8 processors, and 1.35 with 128 and more.
- **So the guide names no limit but memory,** 72 KiB a worker, and sends a program with more than about 1,000 waits at once to async handlers.
- **The default stays at four for each processor.**
  A larger one would serve handlers that wait for longer, and cost little here; but the pool's default follows it, and with it the connections that a database has to allow, so it is a decision of its own.

**A held server's shards shared unevenly.**
With 1,000 connections in 4 shards and every worker held, the first shard had 74% of the answers, the second 25%, and the last two half a percent each, which `tools/workers/shards.py` showed.
A server with workers enough never comes to it, which is what the rule is for; #235 mended it ("What a worker does first while a shard is held (#235)" below).

## What a worker does first while a shard is held (#235)

With every worker in a handler that waits, all shards are marked stuck.
A worker that came back then went through the stuck shards from the first, and took up to 64 events of them before it looked at its own set.
Each event was a handler of 100 ms, so the workers of every shard but the first served the first, and those of the first the second, for as long as they had requests.
Of 1,000 connections, 452 had no answer in 15 seconds, where a fair turn comes every 3.1.

**Chosen: its own shard first, and one event of another at a time.**
While some shard is stuck, a worker looks at its own set without waiting, and takes an event of a stuck shard only once its own has none, or after 16 of its own in a row (`OWN_PER_HELP`).
After that one event it looks at its own again.
It remembers where it helped last and looks from the shard after that one, so the stuck shards take turns.
It sleeps on its own set, as before, once neither has anything.

- **On a held server each shard has its own workers,** so each gets a quarter of the answers, and every connection its turn in 3.2 s at p99, as on one shard, where it was 13 s (`notes/load.md`, "The shards of a held server share its workers (#235)").
  `the_shards_of_a_held_server_share_its_workers` holds three shards and wants a fifth of the answers for each; the code before gave 316, 160 and 4 of 480.
  It takes three shards: with two, the workers of each helped the other, and the shares came out even.
- **A held shard is helped as soon as before.**
  A worker with nothing of its own goes to the stuck shard at once, and stays with it while its own set is empty.
- **After 16 of its own, since a busy shard would otherwise never help.**
  Without the count, a shard whose set always has a request left the others of a held shard waiting for 9.8 seconds in `a_shard_that_is_never_without_requests_helps_a_held_one`, until the held handlers ended.
  16 fast requests are over within a millisecond or so, and of slow ones a shard gives away one in 17 at most.
  With 1 and with 4 in its place the shares of the held server were as even, in two runs each, so the number isn't a fine one.
- **It costs nothing while no shard is stuck,** the same load of one counter; while one is, a worker that finds its own set empty makes one system call more before it sleeps.

**Weighed.**

- *Begin at the shard after the worker's own, and keep the 64.*
  Every shard would have its helpers, but a worker would still be away from its own for 6.4 s at a time with handlers of 100 ms.
- *One event of a stuck shard, then one of its own, always.*
  Fair as well when every shard is stuck; but a held server's shard isn't marked at every look, and one that isn't gets no help while its workers give away half of their time.
  This was reasoned, and the runs with 1 didn't show it.
- *No help from a worker whose own shard is stuck.*
  Its shard may have no request left while another has hundreds, and it would sleep until the poller had unmarked its shard and nudged it, a look or two later.
  Its own shard first gives the same shares and leaves no worker idle.

**What it doesn't do.**
A slow route still takes the workers of fast ones: with 250 connections that ask for `/wait?ms=100` and 48 for `/health`, spread over 4 shards of 8 workers, every request waited its turn of 0.8 s, where before most took 0.2 to 0.3 s and some had no answer in the 10 seconds.
With all of the 250 on one shard, which the poller's turns make unlikely, `/health` on the others got about 1,000 answers a second where it had 1,300 to 2,700, at the same p99 of 100 ms (`notes/load.md`).
The slow shard's own workers no longer go to the others first, and theirs are away for a whole handler each time they help.
Workers enough, or an async handler, are the remedy, as in the section above; a worker that each shard keeps from helping might be another, and wasn't tried.
