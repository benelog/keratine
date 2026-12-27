# Async handlers

One part of the decisions; `notes/decisions.md` lists the others, and `async-drivers.md` goes on with the async halves of the drivers.

## `async fn` handlers beside the plain ones, tried and measured (#193)

A handler is a plain function on a worker, so one that waits 100 ms for another service holds its worker for 100 ms.
#193 tried `async fn` handlers beside the plain ones, to see whether Rattle can run them, what they cost to build and what they gain.
The code of this section is on the branch `async-handlers-experiment`, at `88b4ab2`, whose server is as it was measured at `3625664`, with more tests since.
It recommended to wait, and on 25 December 2026 it was decided to go on all the same: "What a future waits for: `kera-async` (#204)" below is the first part, "`async fn` handlers beside the plain ones (#205)" has the handlers as they are on `main`, #193 lists the others, and "What async handlers gain, with a database and without (#213)" says what came of it.

**In short.**

- A worker can run one, memory safe with no contract, no `unsafe` and no handwritten proof; it needs a second name, `get_async`, and a handler that boxes its future.
- The build takes no longer than the machine's noise.
- At 1,000 connections and a wait of 100 ms, 32 workers answer 9,850 requests/s instead of 319; but 1,024 workers with plain handlers answer 9,100, with 66 MiB more memory and no new code.
- **Recommended: wait**, until an application has more requests waiting at once than about 1,000 threads can hold, or Rattle's std has a reactor; and until then, set `ServerConfig::workers` to the number of requests that wait at once.

### 1. Can a worker run one?

Yes.
Rattle has `async fn`, `Future`, `Waker` and `std::task::Wake`, but its std has no executor, no timer to `.await` and no reactor for sockets.
On the branch the server's own workers and turns are the executor, `timer.rs` is a timer with one thread, and there is no reactor.
A route is registered beside the plain ones, and a handler with state goes through `with_async`, the twin of `with`:

```rust
async fn quote(req: &Request) -> HandlerResult { .. }
app.get_async("/quote", |req: &Request| Box::pin(quote(req)));

async fn later(timer: &Timer, req: &Request) -> HandlerResult {
    timer.sleep(millis(req)?).await;
    Ok(Response::text("waited"))
}
app.get_async("/async", with_async(&timer, |timer: &Timer, req: &Request| Box::pin(later(timer, req))));
```

**How it holds the request that it borrows.**
The server wraps the handler's future in one that owns the request, and gets the request back with the answer, so the borrow lives inside a future that the compiler lays out and nothing is `unsafe`:

```rust
pub type Answering<'a> = Pin<Box<dyn Future<Output = HandlerResult> + Send + 'a>>;

fn running(handler: AsyncHandler, request: Request) -> Running {
    Box::pin(async move {
        let answer = (*handler)(&request).await;
        (request, answer)
    })
}
```

**How it gives its worker back.**
A worker polls the future; one that isn't ready is parked with its connection, as a body that has nothing to send is (#180), and its waker rings the same `Bell`, which puts the connection among the ring's turns for any worker.
Over HTTP/2 the future is kept in the connection's state by its stream, and the other streams go on.
`async_requests_hold_no_worker` has 100 requests waiting on a server of one worker, which answers `/health` meanwhile.

**Whether `app.get` can take both kinds.**
Not for closures, which is how nearly every route here is written.
`keratine-core/async-shapes` on the branch has a `get` for both, by a trait with a marker type for each kind; it proved, and it takes a plain function, a function that returns a boxed future, and a plain closure with its parameter's type written.
It refuses:

- `|req| Ok(..)`, which `get` takes today: `this needs a type annotation`.
- `|req: &Request| Box::pin(slow(req))`, the async closure: `this needs a type annotation`.
- The same with its result written, `-> Pending<'_>`: `this has to work for every lifetime, and doesn't`.

So it would break routes that compile today and still not take an async closure, and the branch has `get_async` instead.

**Why the handler boxes its own future.**
`app.get_async("/quote", quote)` is what one would like to write, and the compiler says "`fn(&Request) -> future` doesn't implement `Fn<(&Request,), Output = PinBox<..>>`".
A trait that boxes it, blanket over `F: Fn(&'a Request) -> Made`, compiled and ran, and the proof refused it: ``no proof can be generated yet for a `dyn` that hides a generic associated type with a lifetime``.
A handler that takes an `Arc<Request>` and not a reference proved with the bare name, since its future borrows nothing; it was left, since every handler, `with` and `guarded` take `&Request`.
`keratine-core/async-shapes/src/refused.rs` holds the other three that a user would meet, with their errors: an `async` closure, a closure that lends its own state to the future, and a lock held over a wait (``this holds a value from `guards`, but `MutexGuard<u32>` doesn't implement `Send` ``), the last of which is the compiler refusing a real bug.

**`after` filters, the request log and observers.**
They run once the future is ready, on the worker that saw it ready, with the time from the request's start, so a wait is in the log's duration.
`before` filters run first and stay plain.
A thread-local context moves with `set_aside` and `take_up`, which observers have had since #188, around each poll; so `keratine-otel` should need no change, though only an observer written for the test was run, which followed 20 requests over their waits.

**What else was tried**, each over HTTP/1.1 and, except the timeout, over HTTP/2:

- *A client that leaves* has its future dropped, which takes its timer's place back.
  Over HTTP/1.1 the server learns of it from the connection's end, so a client that closes only its sending side is taken to have left, as in Go's `net/http`, and gets no answer; a plain handler's still does.
- *A timeout* is `timeout(limit, future).await`, which gives `Err(Elapsed)` and drops the future; the test's handler answers 504, and nothing panics.
- *Stopping*: a request that is done within `stop_timeout` is answered, and one that isn't is dropped with its connection.

A drop halfway is a new thing for a handler's author: every `.await` is a place where the function may end, so what has to happen after one belongs in a `Drop`.

**What the tests refuse.**
Five bugs were planted, one at a time, with the crate unproved, and each made the test that it concerns fail: the observers' context not taken up again, a client's end not watched over HTTP/1.1, a reset stream not looked at over HTTP/2, and a wake that comes before the connection is parked not looked for, over each protocol.
The first test of the reset passed with its bug, since another stream's answer had the server look at the reset one too; it waits for the reset alone now.
The wake before the parking had no test until then.

### 2. What does it cost to build?

The proof passes with no contract, no handwritten answer in `proofs/`, no `unproved` and no `axioms`, for the server, the tests and a program that uses it.
It says what the proof of every `.rs` module here says, that the code is memory safe.
**It doesn't say that a future is ever polled again**: `Waker`'s methods promise nothing, and Rattle's own notes say that no contract rules out a waker that does nothing, so a lost wake is a request that waits for ever in a proved program, and only tests look for it.

The branch adds 537 lines to `keratine-core/src` that aren't tests.
Seconds, for `main` with the benchmark's program and for the branch, in three rounds that took turns, each after a line added to `keratine-core`, so that nothing came from the cache:

| | Before | After |
|---|---|---|
| Both programs and the crate's tests proved, elapsed | 193, 127, 149 | 140, 129, 157 |
| The proof of `keratine-core` | 110, 51, 69 | 54, 55, 68 |
| The verdict of `example-stream`, which has no async handler | 42, 42, 42 | 51, 39, 46 |
| The verdict of the benchmark's program, with two async handlers after | 44, 41, 42 | 50, 39, 46 |
| The proof of `keratine-core` alone, processor time | 178, 180 | 192, 179 |
| The same, peak memory | 2.54, 2.56 GB | 2.70, 2.68 GB |

Another program kept the load average at 14 to 23 meanwhile, so a few percent can't be told from this; the memory, 5% more, is the one difference that both runs agree on.
The benchmark's program grew from 1,083,176 to 1,163,568 bytes at O3.

### 3. What does it gain?

Measured on 25 December 2026 on the 8-core laptop, a Core Ultra 7 258V with Linux 7.0, at `--config=release`, with the server on processors 0 to 3 and the client on 4 to 7, no request log, HTTP/1.1 and 1,000 kept-alive connections.
The handler waits 100 ms: `thread::sleep` in the plain one, the timer in the async one.
Two runs of each, 15 s, and 12 s for the rows marked with a star, which came half an hour later:

| | Requests/s | p50 | p99 | Failed | Threads | Peak memory | Processor time a request |
|---|---|---|---|---|---|---|---|
| Plain, 32 workers | 319, 319 | 1,102, 1,103 ms | 3,209, 3,211 ms | 468, 468 | 35 | 4.5 MiB | 75, 85 µs |
| Plain, 256 workers | 2,535, 2,537 | 118, 117 ms | 2,202, 2,206 ms | 244, 244 | 259 | 20 MiB | 52, 49 µs |
| Plain, 1,024 workers * | 9,100, 9,107 | 100, 100 ms | 103, 104 ms | 0, 0 | 1,027 | 74 MiB | 47, 52 µs |
| Async, 32 workers | 9,880, 9,829 | 100, 101 ms | 104, 104 ms | 0, 0 | 35 | 8.6, 8.0 MiB | 54, 57 µs |
| Async, 32 workers * | 9,862 | 100 ms | 103 ms | 0 | 35 | 8.2 MiB | 52 µs |

- **Plain handlers are bound by workers / 100 ms**, as calculated, and async ones by the connections, 10,000/s here.
- **As many workers as connections is most of the gain.**
  1,024 workers have 92% of the async rate and the same p99, for 66 MiB more, about 70 KiB a thread.
- **It ends where connections pass the threads.**
  At 4,000 connections for 10 s, one run each, async handlers on 32 workers answered 38,631/s with a p99 of 102 ms in 17 MiB, and plain ones on 1,024 workers 9,538/s with a p99 of 6.6 s and 735 failed.
- **The failed requests are connections closed without a word.**
  A new connection whose first request no worker has read within `head_timeout`, 10 s, looks to the poller like a client that sent nothing.
  It was so on `main` too: with one worker held for 14 s, a second client that had sent its whole request was closed after 10.0 s with no answer.
  Since #201 such a client waits up to `body_timeout` more, and none failed in the same run ("A request that no worker reads in time (#201)" in `limits.md`).
- **HTTP/2, 100 connections of 10 streams**, 8 s, one run each: async 9,877/s with a p99 of 105 ms; plain on 32 workers 315/s with a p99 of 4.2 s.

`/health`, a plain handler with 50 connections:

- In 12 runs of 4 s of each that took turns, `main` had a median of 162,511/s (99,623 to 181,152) and the branch 145,290/s (109,186 to 176,551); the whole machine slowed down during the runs, and processor time a request, which that moves less, was 21.4 and 19.4 µs.
  So no cost was seen, and one under about a tenth can't be ruled out by the rates.
- An async handler that is ready at once took 17.9 to 18.0 µs of processor time where `/health` took 17.1 to 18.2.
- More workers may cost it something: two runs of 4 s each had 161,748 and 176,012/s with 32 workers, 129,469 and 140,278 with 256, and 117,191 and 137,332 with 1,024, with a p99 of 2, 6 and 5 ms.
  The runs were short and the load rose from 7 to 28 during them, and #59 saw no difference up to 128 workers.
  #203 measured it on a quiet machine and saw no such loss at 50 connections on these processors ("How many workers for handlers that wait (#203)" in `workers.md`).

**What the machine did meanwhile.**
No build and no other load of this work ran beside a measurement.
Another program, a browser, took about 2.5 processors just before the first runs and wasn't stopped, since it wasn't this work's.
The load average was 9 falling to 3 during the 15 s runs, 2 to 8 during the starred ones, 20 to 28 during those at 4,000 connections, and 17 to 56 during `/health`, mostly from the load itself.

**To repeat it**, on the branch:

```sh
bazel build --config=release //keratine-core/async-bench:async_bench //keratine-core/bench:load
taskset -c 0-3 bazel-bin/keratine-core/async-bench/async_bench 8080 32
taskset -c 4-7 bazel-bin/keratine-core/bench/load 127.0.0.1:8080 '/async?ms=100' 15 1000 0
bazel test //keratine-core:keratine_core_test
```

`async_bench` takes the port and the workers and serves `/plain?ms=`, `/async?ms=`, `/ready` and `/health`.
The load client's last number is the HTTP/2 streams on each connection, and 0 leaves HTTP/2 out; on the branch it counts the time until the last answer, since a rate over the planned seconds is wrong for a handler that waits.
Threads, memory and processor time came from `/proc/PID/status` and `/proc/PID/stat`.

### Recommended: wait

An async handler works, and the server's side of it is small.
What speaks against it now is what it would be for:

- **It has nothing to wait on.**
  The timer is all that a handler can `.await`; the HTTP client, the pool and the drivers block, and a blocking call in an async handler holds the worker as before.
  So the first useful step is a reactor and an async client, not `get_async`.
- **More workers do nearly as well up to about 1,000 waits at once**, by a setting that exists.
- **It would be a second way to write everything** that waits: handlers, the client, the pool, transactions, each driver, and `Drop` in place of the lines after a wait.
- **What a lost wake does is outside the proof**, where a blocked thread has the kernel to wake it.

Wait for one of these, and look again:

- An application that has more than about 1,000 requests waiting at once, such as a gateway, a chat or long polling, or whose memory can't hold a thread for each.
  Server-sent events don't count, since their bodies hold no worker already (#181).
- A reactor in Rattle's std, or threads that its runtime switches, with which plain handlers would gain the same with no second way.
- An application that calls a slow service *beside* fast routes and can't size its workers for both.

Until then the setting to turn is `ServerConfig::workers`: the requests a second times the seconds each waits, plus some for the rest.

**Weighed beforehand, and not tried.**

- *Threads that the runtime switches*, as Go's and Java's virtual ones: the best for a handler's author, and nothing in Rattle's std sets a stack aside.
- *A callback*, as Servlet's `AsyncContext` and Spring's `DeferredResult`: it needs no future, and it is a second public way as well, whose calls nest.

### What would have to follow

In this order, since each needs the one before:

1. **A reactor**: an `epoll` set for outgoing sockets that wakes a `Waker`, beside the timer that the branch has, with async connect, read and write over it.
   The server's `poll.rs` has the calls, but it is private to `keratine-core`, and the client and the drivers need it without that crate, so it would be a `kera-*` crate.
   Looking up a name blocks in std's `to_socket_addrs`, so it needs a thread, or async messages of its own.
   Done in #204: "What a future waits for: `kera-async` (#204)" below.
2. **`kera-tls`'s client.**
   The server's side is a state machine already, `ServerConnection`, which takes and gives bytes; the client's was written over a blocking `Read + Write`, and needed the same shape.
   Done in #206: "The client as a state machine (#206)" in `tls.md`.
3. **`keratine-client`.**
   `kera-h2` has no I/O at all, and `keratine::wire` and the response's head are parsed by proved functions without any.
   The loops that read an HTTP/1.1 message are written over a blocking `Source`, and an HTTP/2 connection is shared by a `Mutex` and a `Condvar`, whose waiting threads would be wakers.
   Done in #210: "The HTTP client's futures (#210)" below.
4. **`keratine-db`'s pool and traits.**
   `Pool::acquire` waits on a `Condvar`, and needs a queue of wakers that keeps #66's handoff; `Connection` and `Connect` block, and need async twins, as do `query_each` and `transaction`, which take closures.
   A transaction whose future is dropped halfway has to roll back, or close its connection, with no thread to wait on.
   Done in #207: "`keratine-db`'s async half (#207)" below.
5. **The drivers.**
   Done for PostgreSQL in #208, MySQL in #209, libSQL in #211 and SQLite in #212: `async-drivers.md`.

What was there before them:

| Driver | Apart from its I/O already | Still to be written as async |
|---|---|---|
| `keratine-postgres` | `message.rs`, `scram.rs`, `sql.rs` | `channel.rs`, which has all the I/O, and `connection.rs`, about 960 lines that call it in sequence |
| `keratine-mysql` | `frame.rt`, `replies.rt`, `rows.rt`, `fields.rt` | `packet.rs`'s `Channel`, which has all the I/O, and `connection.rs`, about 1,070 lines |
| `keratine-libsql` | `wire.rs`, the JSON | Little: its I/O is `keratine-client`'s, so it follows the client |
| `keratine-sqlite` | Nothing to part | The waits for a lock alone: a query is work in C on the caller's thread (#212, `async-drivers.md`) |

A database's handlers gain least: the pool's connections, about as many as the workers by default, bound them next, so a handler that no longer waits for a worker waits for a connection.

Not tried on the branch: an async handler over TLS, one with `keratine-otel`, one that takes its body as it comes (`App::upload`), and async filters; #205 below has the first three, and says why the last is left out.

## What a future waits for: `kera-async` (#204)

On 25 December 2026 it was decided to go on with #193, database drivers included, and this is its first part: a crate over std alone with timers, a TCP socket, name lookups and `block_on`.
`keratine-core` doesn't depend on it, but its async handlers wait for it (#205), and #207 to #211 will use it.

**How it is built.**
A `Reactor` is one thread, which sleeps in `epoll_wait` until a socket is ready, the first timer's time comes, or an `eventfd` says that something changed.
It wakes `Waker`s and polls no future, so the same socket serves a task of `keratine-core`'s workers and one under `block_on`.

- **One thread does both sockets and timers.**
  The branch's timer had a thread and a `Condvar` of its own; here the first timer's time is `epoll_wait`'s timeout, and a new timer raises the `eventfd` only if it comes before the time at which the thread wakes anyway.
  Timers taken back don't wake it, so a stale time costs one look at nothing.
- **A reactor is a value, passed to what needs it**, as the logger and the pool are, and no global.
  Its thread ends with the last clone, socket and future that hold it.
- **A socket is in the set from its making to its drop, and is armed for one event by each wait** (`EPOLLONESHOT`).
  Linux looks at the socket as it is armed, so what came between a read that found nothing and the wait is reported, and no flag has to remember it.
  A socket at rest in a pool reports nothing, and one whose peer broke it wakes the thread once and not over and over.
- **Every wait has a place of its own**, by a number that is given once.
  Several futures may wait for one socket, an event wakes all of them that it concerns, and one that is dropped takes back its own place only.
  So when several requests share an HTTP/2 connection and the one that reads is dropped, the others needn't be told.
- **A socket's token is such a number too, and not its descriptor.**
  Linux gives a closed descriptor's number to the next socket, and the thread may hold an event of the old one by then; its token finds nothing.
- **A socket is taken out of the set before it is closed.**
  Linux does that by itself only once every copy of the descriptor is closed (`epoll(7)`), and after the close it can't be done any more.
- **No lock is held while a waker is cloned, woken or dropped**, since each runs its owner's code, and the last owner of a task may drop the reactor itself there.

**What a drop leaves.**
Nothing in the set's arms, the timers or the questions; `Reactor::waits` counts them.
A `read`, a `write` or a `wait` that is dropped while it waits has moved no byte, since the bytes move in the poll that ends it.
A `write_all` may have written a part, so what holds the stream has to give it up, or keep count with `write`.

**Limits have names.**
`Limit::new("read_timeout", length)` goes with each wait, and the error says `nothing came for 30 s (read_timeout)`, as #162 has the drivers say.
It holds one wait for the peer and begins again with the next; `Reactor::timeout` holds several together, such as a connection's addresses, its TLS handshake and its login.
An `io::Error` from Rattle's std gives no access to what it was made from, so `ran_out` tells a limit from the kernel's own `ETIMEDOUT` by the error number that only the kernel's has.

**A write under a limit tries again meanwhile**, and doesn't wait for Linux's word alone, which comes only once a third of the buffer is free (#233): `stalls.md` ("A write under a limit: `Stall` (#233)").

**Names are looked up on threads**, 4 at most by default (`ReactorConfig::lookup_threads`), since std's resolver blocks.
A question starts a thread while there are fewer, and a thread ends when it finds no question, so a program that looks up nothing has none.
A thread can't be stopped in the middle of a question, so names that no server answers can hold all of them for as long as the resolver tries, and the questions behind them wait or run out of time.
An IP address needs no thread.

**What was rejected.**

- *Edge-triggered events, armed once*, as tokio has them: one system call fewer for each wait, and a readiness flag for each direction, whose clearing races with the next event.
  The simpler one was taken without a measurement.
- *A lock for each socket*, in place of one for the reactor: also left until a measurement asks for it.
- *A waker for each direction of a socket*, as `poll_read` in tokio keeps: a second reader would take the first one's place, and the first would wait for ever.
- *A name for connecting to a host*: the client tries its addresses within one limit for all, and the drivers give each address the limit, so the loop is theirs, over `look_up` and `connect`.
- *`keratine-core`'s `poll.rs` moved here*: its poller asks for other events and shares its set between threads, so about 60 lines of system calls are there twice, until the server needs this crate anyway.
- *An executor with `spawn`*: the server's workers are one, and `block_on` runs a program without a server.
- *DNS messages of its own over the reactor*: std's resolver reads `/etc/hosts` and `/etc/resolv.conf` as the plain client does, and two resolvers could give two answers.

**What the proof says**, and what the tests have to.
The build proves the crate and its tests memory safe, with no contract, no answer by hand, no `unproved` and no `axioms`.
It doesn't say that a wait ends once the socket is ready, so 22 bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| `block_on` forgets a wake that came before it sleeps | `a_wake_before_the_thread_sleeps_is_kept` and three more |
| A nearer timer doesn't wake the thread | `a_nearer_time_wakes_the_thread_from_its_sleep` and five more |
| The `eventfd` is cleared after the thread has read the timers | `a_timer_set_before_the_thread_sleeps_ends_its_sleep` |
| A read waits before it tries | `what_is_ready_at_once_waits_for_nothing` |
| A socket's token is its descriptor | `a_closed_descriptors_event_wakes_nobody_who_waits_for_its_successor` |
| A socket isn't taken out of the set before it is closed | `a_copied_descriptor_leaves_nothing_in_the_set` |
| A dropped `Sleep` stays in the queue | `a_dropped_read_takes_its_wait_back_and_has_read_nothing` and five more |
| A dropped `Wait` stays with its socket | the same, `a_dropped_write_takes_its_wait_back` and two more |
| A dropped `Wait` leaves the socket armed | the same two |
| A dropped `Wait` takes another's place back | `a_socket_wakes_all_who_wait_for_it_and_only_those` |
| A dropped question stays, or is asked all the same (two bugs) | `names_are_looked_up_on_a_few_threads_that_end` |
| Threads for names have no limit | the same |
| Those whom an event didn't concern aren't armed again | `a_socket_wakes_all_who_wait_for_it_and_only_those` |
| A socket armed for one is not armed for a second | the same |
| A second poll keeps the first one's waker | `a_later_poll_changes_whom_to_wake` |
| An error alone ends no wait | `an_error_alone_ends_every_wait` |
| A socket reports over and over, after a wait or from its making (two bugs) | `bytes_that_nobody_reads_keep_no_thread_busy`, `a_broken_socket_that_nobody_waits_for_keeps_no_thread_busy` |
| A waker runs under the lock | `the_last_may_be_dropped_by_a_waker_on_the_reactors_thread` |
| `connect` doesn't ask how it ended | `a_refused_connection_and_a_reset_one_say_so` |
| The reactor's end doesn't wake its thread | `the_thread_ends_with_the_last_that_holds_the_reactor` |

Five of the bugs passed the tests as they were first written, and a test was added or sharpened for each: a late clear of the `eventfd`, a socket that goes on reporting unread bytes, an error alone, another's place, and a waker under the lock.
Two further changes made no bug: with an event that wakes one reader of several, or a socket that is taken for armed when it isn't, the next `epoll_ctl` puts it right.

Each test ran 40 times in a row without a failure.
None of them asks that something be quick: a wake that is lost is a test that waits for ever, which it gives up after 30 s.

**Not measured**, since the machine was on its battery; to be measured later, on mains power:

- What a wait costs in processor time, one `epoll_ctl` to arm it and one to give it up, against edge-triggered events.
- Whether the one lock is contended with as many workers as processors, all waiting on sockets.
- Whether a timer for each wait with a limit costs more than one for each socket.

## `async fn` handlers beside the plain ones (#205)

`App::get_async` and its like, on `App` and on a group, register a handler whose future holds no worker while it waits, over HTTP/1.1, HTTP/2 and TLS.
It is the experiment's design ("`async fn` handlers beside the plain ones, tried and measured (#193)" above) written again for `main`, with what the experiment didn't try.

**How it is built.**
`later.rs` has a `Later`: the future, which owns its request, a `Bell` that its waker rings, and what the observers keep for the request while it is on no thread.
The worker that ran the filters polls it once, at once, so a handler that is ready costs no parking.
One that isn't is kept with its connection over HTTP/1.1 (`Phase::Later`), and by its stream over HTTP/2 (`State::deferred`), and its waker has any worker poll it again, as a quiet body's does.

- **The server polls, and brings nothing to wait for.**
  `keratine-core` takes `kera-async` for its tests alone: a waker is all that the two have in common, so a program with no `Reactor` still runs handlers that a thread of its own wakes, and one that has no async handler builds no reactor.
- **The application starts the reactor, after `Shutdown::subscribe`**, which refuses once a thread has started, and passes clones by `with_async`'s state and by constructors.
  An `App` that started one by itself would do so before or without the program's `subscribe`, and a global would be a lookup.
- **`with_async` and `guarded_async` are structs that implement `Fn`.**
  Their futures borrow the state, which outlives the call only if the future holds it, so each future has a clone of an `Arc`.
  A function that returns `impl for<'a> Fn(&'a Request) -> Answering<'a>` over that `Arc` was refused with `a lifetime may not live long enough`.
  Since their constructors carry the `Fn` bounds, a closure's parameters need no types, unlike `with`'s.
- **`guarded_async` has the state of both in one**, where the plain ones nest as `guarded(guard, with(&state, handler))`: a guard's future and a handler's are two boxes that borrow one state, and a nesting would clone it twice for each request.
- **`Upload::fold_async` and `form_async` have an end that waits.**
  What ends an upload is where a program tells a database or a store what came; the pieces have a way to wait already, `Taken::NotYet`.
  `BodySink::finish` stays plain, and the server's own trait, `Takes`, has both ends, by a blanket impl over `BodySink`.

**A wait has no deadline, and is never late.**
The server's limits are for clients, and here the client is the one that waits, so neither `head_timeout` nor #201's 503 concerns it, and nothing cuts a handler that waits for ever.
A handler sets its own limit, with `Reactor::timeout`.
What the client sends meanwhile stays in its socket until the answer, and doesn't make it late either.

**How many may wait** is bounded by one future for each HTTP/1.1 connection and one for each open HTTP/2 stream: `max_connections`, and `max_concurrent_streams` on each.
`max_queued_requests` doesn't count them, since it is for requests that no worker has begun.
A body that came whole counts against `max_buffered_bytes` until the answer, as a plain handler's does, so many waits don't add up to more bodies than that.

**A client that leaves drops the future**, on a worker, and never on the poller or the reactor's thread, since a `Drop` is the program's code and may take its time.
Over HTTP/1.1 the server sees the end of what the client sends, which a client that closes its sending side alone gives too; it is taken to have gone, as Go's `net/http` takes it, since a client that has truly gone looks the same until something is written.
`stop` drops those that still wait at `stop_timeout` on the thread that called it, and waits up to 250 ms for one that a worker is dropping, as for an upload's sink.

**Left out.**

- *`async` `before` and `after` filters*: one would turn every request under its prefix into a future, plain handlers' too, and with them the path that `/health` takes. `guarded_async` has the case that asks for one, a session looked up over the network.
- *An `async` handler on an upload's head*: the client waits for `100 Continue` meanwhile, and the sink that it returns can say `NotYet` until it knows.
- *An `async` `BodySink::take`*: `NotYet` with a waker is that already.
- *A limit on waits of its own*: the bounds above hold, and a second number would have to be explained beside them.

**What the proof says.**
All of it in `keratine-core`, and the tests there and in `keratine-tls`, `keratine-otel` and `keratine-test`, is proved memory safe with no contract, no answer by hand, no `unproved` and no `axioms`; it passed on the first proved build.
As above, it doesn't say that a future is polled again, so bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| The observers' context isn't taken up again before a poll | `an_observer_follows_a_request_over_its_waits` |
| The context set aside as an upload's body ends is lost | the same |
| The client's end isn't watched over HTTP/1.1 | `a_client_that_leaves_drops_the_future` and two more |
| A reset HTTP/2 stream keeps its future | `an_h2_client_that_resets_drops_the_future`, `an_upload_s_end_may_wait` |
| A closed HTTP/2 connection keeps its futures | the same two |
| A wake before the connection is parked is lost, over HTTP/1.1 | `a_wake_before_the_parking_is_seen` |
| A wake before the future is listed is lost, over HTTP/2 | the same |

Not setting the observers' context aside as an upload's body ends makes no bug: the same worker polls the future at once, and finds it where it was.

Each of the 21 new tests ran 40 times without a failure, ten at once on 8 processors.

**What it costs a plain handler.**
A look at whether the route's handler is a future, and over HTTP/2 a look at an empty list; no lock, no allocation and no system call.
`/health` took -1.8% of processor time a request over HTTP/1.1, and +1.2% over both protocols, each with a standard error of about 1%, so none was seen (`notes/load.md`, "`/health` beside async handlers (#205)").

What an async handler gains with a database is in "What async handlers gain, with a database and without (#213)" below.

## `keratine-db`'s async half (#207)

`AsyncDatabase` is a `Database` whose methods are futures: `query`, `query_each`, `execute_many`, `insert`, `transaction` and the rest, and `with_lock` on its `AsyncPooledConnection`.
The SQL, `Params`, rows, errors, `PoolConfig`, `TransactionOptions` and observers are the plain half's.
A driver has it by implementing `AsyncConnection` and `AsyncConnect`, as `async-drivers.md` tells of each, and `notes/adding-a-database.md` ("The async half") says what each method has to do.

```rust
let db = drivers.open_async(&url, &reactor, PoolConfig::default())?;
let id = db.transaction(|tx| Box::pin(async move {
    let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id").await?;
    tx.execute("UPDATE list SET newest = :id", named_params! { id: id }).await?;
    Ok::<i64, DbError>(id)
})).await?;
```

### Two databases, each with a pool

An `AsyncDatabase` is a type of its own with connections of its own, and doesn't share a pool, nor its limit, with a `Database`.

- **A connection is of one kind.**
  A plain one reads a blocking socket, and an async one a socket in a reactor's set, with TLS over it that is driven in another way.
  So one pool would hold two kinds, and at its limit a caller who finds only the other kind at rest would have to close one and log in again.
  With plain and async handlers side by side that is a login for request after request.
- **Plain calls over async connections**, by `block_on`, would make one kind do for both.
  It was left: every plain query would then pay for the reactor's thread and two switches.
- **The type says whether a call holds the thread.**
  A service that an async handler uses holds an `AsyncDatabase`, and can't call the blocking `query` by mistake, as it could with one `Database` that had both `query` and `query_async`.
- **What it costs:** a program that uses both adds the two `max_connections` up against what its server allows, and sets them.
  A migration at startup runs over a `Database` that is dropped afterwards, which closes its connections.

### The pool

The rules are #66's and #78's ("The pool's size, and its handoff (#66)" in `keratine-db.md`), with wakers where threads slept.
A connection that comes back goes on top of the resting ones, and the waker of the one that has waited longest is used, but whoever asks first takes it.
Giving the connection to the waiter by name was measured there twice and lost, and a task that waits for a worker is slower to come than a thread.

- **A waiter keeps its number until it has a connection or gives up.**
  One that was woken and came too late has its old place again, in front of those that came after it, where a thread went to the back of the `Condvar`'s queue.
- **A connection is never in a waiter's hands before it runs**, so one that is dropped, or whose time is up, can lose the wake alone.
  One that was woken and goes without a connection wakes the next in its stead, and one whose time is up looks for a connection before it looks at the time.
- **What a caller holds is a place** (`Place`), one of `max_connections`, from the moment that the pool counts it.
  Its `Drop` closes what is in it and gives it back, so a future that is dropped while a connection opens, is checked, logs in or runs a statement needs no code of its own.
- **`acquire_timeout` is one `Sleep` on the reactor** over the wait, the check of a resting connection and the opening of one in its place.
  The check's second and the opening's limit are the pool's, which drops the driver's future, so the driver has no limits to set for either.
- **A waiter that is held and not polled** can keep a wake to itself, as a future that was polled once and set aside does.
  Those behind it then wait for the next connection to come back, or find the resting one when their time is up.

### A future dropped halfway closes its connection

**Closing was taken, over a rollback on another thread.**

- After a statement whose reply wasn't read, a rollback can't be sent before the rest of that reply has been read, however long the statement runs, by a task that nobody owns: `kera-async` has no `spawn`, and a thread of the pool's own would be there for this alone.
- Closing does it in a drop, with no wait, and the database rolls back what was open.
  It costs a login, for a client that left or a time that ran out, neither of which should be the usual case.
- PostgreSQL and MySQL may notice the end only once the statement that is running is done, so a transaction's locks can outlive the future by that long.
  Cancelling the statement on the server, by a second connection, is a thing of its own.

**How the pool knows.**
A connection is marked broken before each call of the driver, and the mark is cleared when the call has given its result; so a call that was dropped, or even forgotten with `mem::forget`, leaves it marked, and `Drop` needs to run nowhere for that.
A transaction, a savepoint or a lock is also dropped *between* two calls, at a wait for something else, when no mark is set.
Each therefore holds a guard that breaks the connection unless the work was ended, for a holder who goes on: `reactor.timeout(limit, tx.transaction(…))` inside another transaction would otherwise leave the savepoint's half behind, and the outer COMMIT would keep it.

**What goes back to the pool** is a connection that isn't broken and whose driver says that no transaction is open.
A plain connection's `Drop` asks the database where the driver doesn't know, and rolls back what a script left open; here nothing can wait, so:

- `in_transaction` is no future, and answers from the last reply; `None` closes the connection.
- After an error that didn't say, as MySQL's, the pool has the driver ask at once outside a transaction, and inside one only before the next statement, so that a ROLLBACK that follows is sent without a question.
  That is one round trip after such an error, which the plain half pays when the connection comes back.
- `AsyncDatabase`'s own methods roll back what a script left open before they let the connection go, as the plain half does, and a connection that the program holds and drops in that state is closed.

### The closure of `transaction`

`work` is `for<'t, 'c> FnOnce(&'t mut AsyncTransaction<'c, 'env>) -> Waiting<'t, T, E>`, a boxed future that borrows its transaction, as an async handler's borrows its request.

- **`'env` lets it borrow what is around it**, such as a title from the request.
  A closure whose future has to live for any `'t` can otherwise borrow only what is `'static`: over `&'t mut Transaction<'c>` alone, a captured `&str` was refused with `a value is dropped while it is borrowed`.
  A `&'t mut AsyncTransaction<'c, 'env>` says by itself that `'env` outlives `'t`.
- **The struct says nothing of `'env: 'c`.**
  With that bound written the crate compiled and its tests passed, and the proof refused each closure that called a method of `tx`: `no proof can be generated yet for a call that needs a bound between lifetimes which the function's trait doesn't have`.
  `AsyncLocked<'c, 'env>` is there for the same reason, where the plain `with_lock` lends the connection itself.
- **A closure that takes the transaction by value** proved as well: `|mut tx| async move { … }`, with no box and no lifetimes, whose connection comes back through a slot that the transaction's `Drop` fills.
  It reads better, and was left because a transaction that is moved out of its closure then compiles, and is an error only at run time.

### Observers

An observer hears a statement as its future becomes ready, on the thread that polled it, with the time from its first poll.
Around each poll the server has set the thread's context, so a statement is in the span of its request after any number of waits ("`async fn` handlers beside the plain ones (#205)" above); `keratine-otel` needed no change, and its test runs ten requests over three connections and two workers.
One that was dropped is heard too, with an error of the kind `Connection`, since the database may have run it.
If a time limit in the handler dropped it, it is in the request's span; if the client left, the server drops the whole future with no context set, and the statement is a trace of its own, as the request is in none.

### What was left out

- *`query_each` with a callback that waits*: a box for each row, or a cursor that the caller drives.
  It would let a slow client hold a large result back; one can come with an application that needs it.
- *A call that gives a held connection back and waits for it*, for one on which a script left a transaction open: the login is the price of a script that ends badly.
- *One body for both halves*, in `pooled.rs` and the transactions: the rules of a broken connection, a lost transaction and a savepoint that can't be ended are there twice, about 250 lines.
  Rattle has no way to write a function once for both, and the plain API was to stay as it is.
- *SQLite*, which #212 settled: "SQLite's async half: only its locks are waited for (#212)" in `async-drivers.md`.

### What the proof says, and what the tests have to

The crate and its tests are proved memory safe, with no contract, no answer by hand, no `unproved` and no `axioms`.
That says nothing of a waiter that is never woken or a transaction that stays open, so bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| A returned connection wakes the one that came last | `a_returned_connection_wakes_the_one_that_waited_longest` and two more |
| A waiter that was woken too late goes to the back | `a_newcomer_may_be_first_and_the_woken_one_keeps_its_turn` |
| A woken waiter that is dropped wakes nobody | `a_waiter_that_is_dropped_loses_no_connection`, `a_waiter_whose_time_is_up_as_it_is_handed_a_connection_takes_it` |
| A dropped waiter stays in the queue, and one that was served does (two bugs) | the first three above and more |
| The time is looked at before the connections | `a_waiter_whose_time_is_up_as_it_is_handed_a_connection_takes_it` |
| A returned connection wakes nobody | `a_returned_connection_wakes_the_one_that_waited_longest` and five more |
| A later poll keeps the first one's waker | `a_later_poll_changes_whom_to_wake`, `a_newcomer_may_be_first_and_the_woken_one_keeps_its_turn` |
| `acquire_timeout` ends no wait | `a_waiter_whose_time_is_up_as_it_is_handed_a_connection_takes_it` |
| The check has no second of its own | `a_resting_connection_is_checked_after_the_interval_and_no_longer_than_a_second`, which waits for ever |
| The check outlasts `acquire_timeout`, or the opening after it does (two bugs) | `a_dead_connection_and_the_one_in_its_place_have_acquire_timeout_together`, which waits for ever at the second |
| A place that is dropped halfway isn't given back | `a_caller_dropped_while_its_connection_opens_or_is_checked_gives_the_place_back` and three more |
| A connection that is dropped halfway goes back to the pool | the same and fourteen more |
| A call under way isn't marked | `a_statement_dropped_at_any_wait_closes_its_connection`, `a_transaction_dropped_at_any_wait_leaves_none_open` and three more |
| A broken connection goes back to the pool | the same two and five more |
| A connection with an open transaction goes back, or a single call leaves the ROLLBACK to the drop (two bugs) | `a_transaction_that_a_script_left_open_is_not_kept` |
| A transaction or a lock dropped between two calls leaves its holder unaware | `a_transaction_dropped_under_its_holder_breaks_the_connection`, `a_savepoint_that_is_dropped_takes_its_transaction_with_it` and two more |
| The driver isn't asked after an error that said nothing, outside a transaction or inside (two bugs) | `after_an_error_that_says_nothing_the_driver_asks`, `a_transaction_that_the_database_ended_runs_nothing_more` |
| A transaction that the database ended runs on | `a_transaction_that_the_database_ended_runs_nothing_more` |
| A savepoint that couldn't be ended is forgotten | `a_savepoint_that_cannot_be_ended_rolls_back_the_whole` |
| A refused COMMIT leaves the transaction open | `a_commit_that_the_database_refused_is_rolled_back` |
| A lock is asked for once, is not noted as a transaction, or keeps its connection when it wasn't let go (three bugs) | `a_lock_is_waited_for_and_let_go_whatever_the_work_gives` and two more |
| The observer isn't told of a dropped call | `observers_hear_every_statement_and_those_that_were_dropped` |

Two of the bugs passed the tests as they were first written, and the tests were sharpened: the made driver forgot what it knew of a transaction as each call began, which hid a call that wasn't marked, and the pool's own ROLLBACK hid that of a refused COMMIT.

`many_callers_over_few_connections_all_get_one_or_give_up` has 16 threads and three connections, with every third caller dropped after up to 200 µs, wherever it is then.
Every test of the crate ran 30 times without a failure.

What an `AsyncDatabase` gains and costs beside a `Database` is in "What async handlers gain, with a database and without (#213)" below.

## The HTTP client's futures (#210)

`Client::send_async`, `get_async` and `send_streaming_async`, and `StreamingResponse::read_body_async`, are the plain calls as futures, over HTTP/1.1, HTTP/2 and TLS.
They are methods of the same `Client`, and share its configuration, its idle connections and its HTTP/2 connections with the plain calls, also at the same time.

**The reactor comes with each call**, `client.send_async(&reactor, &request)`, as it does with `kera_async::TcpStream::connect`.

- *A client that is given one when it is built*, as it is its trust anchors, was rejected: a call without it would be an error at run time, a new one in `ClientError`, where this doesn't compile.
- *Two types of streamed response*, one for each way to read, were rejected: a thread may read what a future asked for, and the other way round.

**How it is built.**
What a response's bytes mean, what an HTTP/2 exchange does between two waits and which failures go again are written once; a thread and a future differ in how they wait (`connection.rs`, `client.rs`, `h2.rs`).
Finding a connection is the one sequence that is there twice, as `dispatch` and `dispatch_async`.

- *One `async` code for both*, whose plain half polls a future that never waits, was left without a trial: every plain call would go through a future.
- *The plain calls as `block_on` of the futures* was rejected, since a program with plain calls alone would need a reactor's thread.

**One socket for both kinds.**
A connection's socket always blocks, and a future's reads and writes ask Linux not to, one by one (`MSG_DONTWAIT`), so nobody changes a mode that another counts on.
`epoll` doesn't care, so a future waits on a second descriptor of the same socket, which `kera-async` watches from the first future on, and which stays with the connection in the pool.
So a pooled connection that a future has used holds two descriptors, and the reactor's thread lives until the client goes.

**Who reads an HTTP/2 connection.**
Threads pass a reader's turn among them ("Streams from several threads" in `http2.md`).
Futures have none: each that waits is woken by the socket for itself, the first that is polled reads what came, for all, and wakes those whose streams it concerns.

- **So a future that is dropped has nothing to pass on**, and one that is kept and not polled, as in a `poll_fn` that has gone on to something else, holds nobody up either.
  A turn among futures was rejected for that second case: its holder would be woken and not read, and every other stream would run into its time limit.
- **While a thread has the turn, no future waits for the socket**, or the bytes that the thread is about to read would wake them over and over.
  The thread wakes those whose streams it read for, and all of them once it gives the turn up.
- **A future leaves its waker before it lets the lock go**, so what another reads for it after that wakes it.
  Wakers are woken and dropped with no lock held, since that may run their owner's code, which may drop another request.
- **What it costs**: bytes that come wake every future that waits on the connection, at most 100 by the client's own limit on streams, and those whose streams they don't concern find nothing.
  It wasn't measured.
- *A read on the reactor's thread*, which would need no future at all, was rejected: it decrypts up to 256 KiB while every other socket's wait is held up.

**What is sent goes into an outbox first**, and from there to the socket, so a future that finds no room, or is dropped, leaves the bytes in their order.
Whoever waits then waits for room too, and sends what is there, whosever it is.
A thread writes it without the lock, which it held before, and which would have held a worker in a future's poll.
If the server takes nothing for `write_timeout`, the connection fails for all, as it did.

**What a dropped future does to its connection.**

| Dropped | HTTP/1.1 | HTTP/2 |
|---|---|---|
| While it waits for another to open the connection | Nothing | Nothing |
| While it looks a name up, connects or shakes hands | The socket is closed, and one of those who waited for it opens its own | The same |
| From then until the response is whole | The connection is closed, with close_notify over TLS | The stream is reset with `CANCEL`; the connection and its other streams go on |
| `read_body_async` alone, with its `StreamingResponse` kept | Nothing: it has read nothing, and the next read goes on | The same |
| A `StreamingResponse` before its end | As a request | As a request |

None of it waits, since a server drops a handler's future on a worker: a reset that the socket has no room for goes with what the connection sends next, and a close_notify not at all.
Whether the server acted on the request can't be known, so whoever keeps state by it, as the libSQL driver its baton (#211), has to give that up.

**The limits** are the plain calls', part by part, and the errors are the same.
The one difference is that `connect_timeout` bounds looking up the name too, since a future can give up on that.
What is sent again is what `send` sends again: an idempotent request that a kept connection left unanswered, and one that the server refused.
The client follows no redirect, for futures either.

**What the proof says**, as for the parts above: all of it is memory safe, with no contract, no `unproved` and no `axioms`.
It doesn't say that a future is woken, or that a connection isn't left half read, so the tests drop a request at its first wait, the next at its second, and so on until one gets through: over HTTP/1.1, over it and TLS, with a body of 24 MiB that the server is slow to take, and over HTTP/2 beside another request on the same connection, by a future and by a thread.
Twenty-one bugs were planted, one at a time with the crate unproved, such as a reader that wakes nobody whose stream it read, a dropped stream that isn't reset, a future that leaves the socket non-blocking and a POST that goes again.
Each made at least one test fail; five passed at first, and the tests were sharpened for them.

## Bytes that are always there: a budget for reads (#215)

A read on a reactor tries the socket first and waits only if it finds nothing.
So a future whose peer sends faster than it reads never waited, and held the thread that polled it until the bytes stopped: a handler with a large result held its worker as a plain one does.
Now a read that would be the next after 256 KiB without a wait has the future wake itself, and gives the thread back first.
`kera_async::Budget` is that count, and one for each connection.

### What is counted, and how much

**A read costs the bytes that it found, and at least 16 KiB; the budget is 256 KiB.**
That is 16 reads of the drivers' and the client's buffers, as many as an HTTP/2 connection takes in one turn (`READS_AT_ONCE`).

- *Reads alone*, as Tokio counts operations: 128 for each poll of a task, a number that its source calls "chosen somewhat arbitrarily".
  A read there and here takes as much as its buffer holds, and MySQL's grows with the packet that it waits for, so 16 reads could be many megabytes.
- *Bytes alone*: a peer that sends one byte at a time would have 262,144 system calls for its budget.
- *Time*, such as a millisecond: it would bound a slow callback too, but asks for a clock at each read, and a test couldn't say when a pause comes.
- **The number wasn't measured.**
  It has to be small enough that other requests don't wait long for the thread and large enough that a turn of the server's ring is little beside it.
  #213 measured a result of 100,000 rows with it against a plain handler's: 9% fewer requests over PostgreSQL and 3% over MySQL, which has the cost of the future in it too.

**It counts since the last wait, and not since the poll began**, which is where Tokio's begins again.
Tokio's runtime sets the count as it polls a task; here the server's workers poll, and `keratine-core` doesn't depend on `kera-async`, so nothing tells a socket that a poll has begun.
A wait gives the thread back, so the count begins again there.
A future that waited for something else in between, such as a timer, may pause once though it needn't have, and one that reads from several connections in one poll has the budget of each.

**The future pauses before a read and not after one**, so one that is dropped there has read nothing, as at any other wait, and a result that ends with its budget pauses for nothing.
The time limits don't count a pause, since nobody waits for the peer, but `Reactor::timeout` looks at its time in one: before, it couldn't end a loop of reads that never waited.
The server also hears at a pause that its client has gone, and drops the future.

**It wakes itself**, by its waker before it says that it isn't ready.
The server's ring puts it behind the turns that wait, and a worker takes one turn and then looks at its sockets, so a request that comes meanwhile is next.
*A wait for the socket in place of a wake* would do as well where bytes are there, and was left: it takes two `epoll_ctl`s and a wake by the reactor's thread, and its time limit would begin.

### Where it is

- **In `TcpStream::read`, where every user has it**, and with it both drivers over a `Wire`.
  `Wire` doesn't know more of a unit of work than that: under TLS, what is decrypted and not yet read is at most what one read of 16 KiB brought, with the part of a record before it, so a count of what came from the socket bounds it.
  `query_each`'s callback runs for the rows of about 256 KiB at most between two pauses; how long that takes is the program's.
- **A `Wire` that blocks reads a socket of its own**, which has no budget, so `now` never meets a pause.
- **The HTTP client keeps one for its socket**, since it reads by calls of its own (`MSG_DONTWAIT`), and over HTTP/1.1 pauses as `TcpStream::read` does.
  Over TLS one read of the client's may take many of the socket's, since a record may hold no data, as a KeyUpdate or an empty one does, and `kera-tls` sets no limit on how many come.
  So that loop stops once the budget is spent, for HTTP/2's reads too, which hold the connection's lock.
- **HTTP/2's own bound is enough for a future that reads for itself**: one turn is 16 reads, and the wait for the next begins with a look at the socket by `epoll`, which gives the thread back even if bytes are there.
  It isn't for one whose stream another reads for, a thread or a future on another worker, as its data is then there without a wait.
  A streamed body therefore has a budget for what it fetched so.
  A whole response has none: it only copies, and at most `max_body_bytes`.
- **`TcpStream::write` has none.**
  What it writes is in memory already, so it ends; a loop that makes what it writes, for a peer that takes it as fast, would hold its thread.
  The HTTP client's uploads are such a loop, and keep a `Budget` for each body ("A request's body as it is made (#221)" in `client.md`).

### What the proof says, and what the tests have to

The crates and their tests are proved memory safe as before, with no contract, no answer by hand, no `unproved` and no `axioms`.
That a future gives its thread back is for the tests.
In `keratine-postgres`, in cleartext and over TLS, and in `keratine-client`, over HTTP/1.1 with chunks and without, TLS and HTTP/2, a server of one worker has a handler read a result that never ends and that it is slower to read than the peer to send, and answers `/health` five times meanwhile; then the client leaves, and the future is dropped.
The driver's test takes `keratine-core` by `test_deps`, so the driver itself still knows no web tier.
Bugs were planted, one at a time with the crates unproved:

| Bug | Refused by |
|---|---|
| `TcpStream::read` doesn't pause | `a_result_that_never_stops_coming_holds_no_worker` and three more |
| The client doesn't pause before a read into the caller's buffer | `a_body_that_never_stops_coming_holds_no_worker` and two more |
| It doesn't before one of a chunk | `a_chunked_body_that_never_stops_coming_holds_no_worker` |
| It reads TLS records without data for as long as they come | `tls_records_without_data_hold_no_thread` |
| A body over HTTP/2 whose data others read doesn't pause | `a_future_whose_http2_stream_a_thread_reads_for_gives_its_thread_back` |
| A pause wakes nobody | nine tests, four of which wait for ever |
| A pause leaves the budget spent | `a_read_that_never_waits_gives_its_thread_back` and two more |
| A small read costs its bytes alone, or a large one 16 KiB (two bugs) | `a_read_that_never_waits_gives_its_thread_back` |
| A wait on a `TcpStream` leaves the budget as it was | `a_read_that_had_to_wait_begins_a_new_budget` |

The last of them in the HTTP client makes no test fail: it costs a pause that wasn't needed, and nothing else.
`only_a_connection_on_a_reactor_gives_its_thread_back_while_bytes_come` has a `Wire` that blocks read 4 MiB by one `now`, which would take a pause for an error.

## What async handlers gain, with a database and without (#213)

#193's experiment recommended to wait, and the work went on: the reactor (#204), the handlers (#205), `keratine-db`'s async half (#207), the drivers (#208, #209, #211, #212), the TLS client (#206) and the HTTP client (#210) are on `main`.
This is what it gained, measured by `//keratine-db/bench:handlers`, which has each handler as a plain one and as an `async fn` (`notes/load.md`, "Async handlers with a database (#213)").

**What it gained.**

- **Waits past the threads.**
  4,000 connections whose handlers call a service of 100 ms had 38,703 answers a second from 32 workers, where plain handlers on 1,024 had 9,971, with a p99 of 6.3 s.
- **The same rate for less memory up to there.**
  At 1,000 connections the two are level, about 9,700 a second and a p99 of 115 ms, in 29 MiB against 108.
- **A server that answers whatever its handlers wait for.**
  With one worker, over PostgreSQL, MySQL, MariaDB, libSQL and SQLite, `/health` was answered within a millisecond while four queries, or four transactions, of 300 ms ran, and only after all four with plain handlers.

**What it didn't gain.**

- **Nothing for quick queries, and it costs them.**
  A query by key over PostgreSQL had 22% fewer answers at 50 connections and 31% fewer at 1,000, at 2.3 and 3.8 times the processor time a request; over MySQL 21% to 22% fewer at 2.4 times.
  Each wait goes through the reactor's one thread and back to a worker, where a blocked thread is woken by the kernel at once.
- **Nothing for slow queries until the pool is larger**, as #193 expected: with 32 connections and queries of 100 ms, 309 a second in every arrangement.
  With as many connections as requests, plain handlers on 1,024 workers and async ones on 32 are level.

**When plain handlers with more workers are the better choice:** for anything that computes or queries quickly, and for waits up to about 1,000 at once in a program that has the memory, since the rate is the same, the code is simpler, and nothing is dropped halfway.
So plain handlers stay the first that the guides show, and `README.md`, `web.md` ("When to use one") and `database.md` ("Plain or async") say when to change.

**What the plain halves pay.**
The plain drivers run the async ones' code by `now` since #208 and #209.
`example-todo`'s `/api/todos` takes 1.7% ± 0.4% more processor time a request over PostgreSQL than before #204, and 2.0% ± 0.5% over MySQL, with no loss of rate that shows; `/health`, which has no database, took 1.8% ± 1.5% more, so a part of that may come from elsewhere.

**A client that leaves in the middle of a transaction**, over each of the five servers: its connection was closed within a millisecond, nothing of the transaction was kept, and the next writer of its row went on.
Over PostgreSQL, MySQL and MariaDB that writer waited until the statement that was running had ended, 2 s for one of 3 s of which 1 had passed: the server looks at its connection only then.
Sending a cancel, as PostgreSQL's protocol and MySQL's `KILL QUERY` have it, would need a second connection from a future that is being dropped, and isn't done.
libSQL let the writer in after half a second and SQLite at once.

**Left out.**

- *`async` filters, an `async` `BodySink::take` and a limit on waits*, as "`async fn` handlers beside the plain ones (#205)" says.
- *Making the async half cheaper for quick queries*, such as by trying a socket for some microseconds before a wait: it wasn't tried, since a plain handler has the better figures there already.
- *One handler that takes both*, so that an application needn't choose: the compiler refuses it for closures (#193).
