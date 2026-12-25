# Async handlers

One part of the decisions; `notes/decisions.md` lists the others.

## `async fn` handlers beside the plain ones, tried and measured (#193)

A handler is a plain function on a worker, so one that waits 100 ms for another service holds its worker for 100 ms.
#193 tried `async fn` handlers beside the plain ones, to see whether Rattle can run them, what they cost to build and what they gain.
Nothing of it is on `main`: the code is on the branch `async-handlers-experiment`, at `88b4ab2`, whose server is as it was measured at `3625664`, with more tests since; whether to go on is the user's decision.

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
2. **`kera-tls`'s client.**
   The server's side is a state machine already, `ServerConnection`, which takes and gives bytes; the client's `handshake`, `TlsStream` and `Records` are written over a blocking `Read + Write`, and need the same shape.
   That code touches secrets, so its machine code is read again.
3. **`keratine-client`.**
   `kera-h2` has no I/O at all, and `keratine::wire` and the response's head are parsed by proved functions without any.
   The loops that read an HTTP/1.1 message are written over a blocking `Source`, and an HTTP/2 connection is shared by a `Mutex` and a `Condvar`, whose waiting threads would be wakers.
4. **`keratine-db`'s pool and traits.**
   `Pool::acquire` waits on a `Condvar`, and needs a queue of wakers that keeps #66's handoff; `Connection` and `Connect` block, and need async twins, as do `query_each` and `transaction`, which take closures.
   A transaction whose future is dropped halfway has to roll back, or close its connection, with no thread to wait on.
5. **The drivers.**

| Driver | Apart from its I/O already | Still to be written as async |
|---|---|---|
| `keratine-postgres` | `message.rs`, `scram.rs`, `sql.rs` | `channel.rs`, which has all the I/O, and `connection.rs`, about 960 lines that call it in sequence |
| `keratine-mysql` | `frame.rt`, `replies.rt`, `rows.rt`, `fields.rt` | `packet.rs`'s `Channel`, which has all the I/O, and `connection.rs`, about 1,070 lines |
| `keratine-libsql` | `wire.rs`, the JSON | Little: its I/O is `keratine-client`'s, so it follows the client |
| `keratine-sqlite` | Nothing to part | It gains nothing: a query is work in C on the caller's thread |

A database's handlers gain least: the pool's connections, about as many as the workers by default, bound them next, so a handler that no longer waits for a worker waits for a connection.

Not tried on the branch: an async handler over TLS, one with `keratine-otel`, one that takes its body as it comes (`App::upload`), and async filters.
