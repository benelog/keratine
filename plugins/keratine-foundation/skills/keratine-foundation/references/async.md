# What an `async fn` waits for: `kera-async`

Rattle has `async fn`, `.await`, `Future`, `Waker` and `std::task::Wake`, and its std has nothing that wakes a future.
`kera-async` has a reactor, one thread over Linux's `epoll`, with timers, TCP sockets and name lookups to wait for, and `block_on` to run a future.
It pays where more waits run at once than a program wants threads for: a wait that is short costs more as a future than as a blocked thread.
It isn't tokio: there is no `spawn`, no task, no `select!`, no channel, no listener and no global runtime.

```rust
// BUILD.bazel: deps = ["@keratine//kera-async:kera_async", "@rattle//library/std"]

use kera_async::{block_on, ran_out, Limit, Reactor, TcpStream};
use std::io;
use std::time::Duration;

async fn ask(reactor: &Reactor, host: &str, port: u16, question: &[u8]) -> io::Result<Vec<u8>> {
    let connecting = Some(Limit::new("connect_timeout", Duration::from_secs(10)));
    let reading = Some(Limit::new("read_timeout", Duration::from_secs(30)));
    let mut last = io::Error::new(io::ErrorKind::Other, format!("no address for {}", host));
    for address in reactor.look_up(host, port, connecting).await? {
        let stream = match TcpStream::connect(reactor, address, connecting).await {
            Ok(stream) => stream,
            Err(error) => {
                last = error;
                continue;
            }
        };
        stream.write_all(question, reading).await?;
        let mut answer = Vec::new();
        let mut buffer = vec![0u8; 16384];
        loop {
            let count = stream.read(&mut buffer, reading).await?;
            if count == 0 {
                return Ok(answer);
            }
            answer.extend_from_slice(&buffer[..count]);
        }
    }
    Err(last)
}

fn main() {
    let reactor = Reactor::start().expect("a thread");
    match block_on(ask(&reactor, "localhost", 7000, b"hello\n")) {
        Ok(answer) => println!("{}", String::from_utf8_lossy(&answer)),
        Err(error) if ran_out(&error) => println!("too slow: {}", error),   // nothing came for 30 s (read_timeout)
        Err(error) => println!("failed: {}", error),
    }
}
```

## The reactor

| Call | Gives |
|---|---|
| `Reactor::start() -> io::Result<Reactor>` | The thread, started. Every clone is the same reactor, and the thread ends with the last clone, stream and future of it |
| `Reactor::start_with(ReactorConfig { lookup_threads })` | The same, with the most threads that look names up at once, 4 by default |
| `reactor.sleep(length)`, `reactor.sleep_until(instant)` | A future of `()` |
| `reactor.timeout(limit, future).await` | `Ok` of what the future gives, or `Err(Elapsed)`, and then the future is dropped where it was. `Elapsed` converts to `io::Error` |
| `reactor.look_up(host, port, limit).await` | `io::Result<Vec<SocketAddr>>`, by std's resolver on a thread; an IP address needs none |
| `reactor.waits() -> Waits { sockets, timers, names }` | How many wait now, for a log or a test |
| `block_on(future)` | What the future gives; this thread sleeps meanwhile |

Start it after `std::signal::Signals::new` or Keratine's `Shutdown::subscribe`, which refuse once any thread has started.

## A socket

| Call | Does |
|---|---|
| `TcpStream::connect(&reactor, address, limit).await` | Connects to one `SocketAddr` |
| `TcpStream::from_std(&reactor, stream)` | Takes a connected `std::net::TcpStream`, such as an accepted one, and makes it non-blocking |
| `stream.read(&mut buffer, limit).await` | `io::Result<usize>`: waits for the first byte; 0 once the peer has ended its side |
| `stream.write(bytes, limit).await` | Writes what there is room for, and gives how much |
| `stream.write_all(bytes, limit).await` | Writes all |
| `stream.try_read(&mut buffer)`, `stream.try_write(bytes)` | The same without waiting: `ErrorKind::WouldBlock` |
| `stream.wait(Interest::Read, limit).await` | Waits until a try is worth it; also `Interest::Write` and `Interest::Either` |
| `Stall::new(limit)`, `stall.took()`, `stall.is_over(tried)`, `stall.next_try()`, `Stall::slice(limit)` | For a loop over `try_write` under a limit: `took` after a write that went, `is_over` of the `Instant` before one that found no room, and else `wait` until `next_try` at most; `slice` is the write timeout for a socket that blocks |
| `Budget::new()`, `budget.pause().await`, `budget.spend(bytes)`, `budget.renew()` | For a loop over `try_read`: `pause` before each try, `spend` what it found, `renew` after a `wait` |
| `stream.get_ref()` | The `std::net::TcpStream`, for `set_nodelay`, `peer_addr` and `shutdown`; leave it non-blocking |

- All of them take `&self`, so one future may read while another writes, and several may wait at once, each woken for itself.
- **TLS, or any layer that takes and gives bytes,** goes on top by `read` and `write`, or by `try_read`, `try_write` and `wait`; `kera_tls::ClientConnection` is TLS in that shape ([tls.md](tls.md#clientconnection)), where `kera_tls::connect` needs a stream that blocks.
- **A `Limit` is a name and a length**, `Limit::new("read_timeout", Duration::from_secs(30))`, or `None` to wait as long as the kernel does.
  It holds one wait for the peer, and begins again when a byte gets through; `timeout` holds the whole of a future.
- **`write` and `write_all` give up a peer that takes nothing for the limit**, up to a fifth later and 2 s at most, or some 0.4 s under a limit of a second or two, and never one that takes a little at a time.
  `wait(Interest::Write, limit)` does: Linux says that there is room only once a third of the socket's buffer is free, so a loop over `try_write` keeps a `Stall`.
- **`ran_out(&error)`** says that it was a `Limit`, and not the kernel's `ETIMEDOUT`, whose kind is `TimedOut` too.

## What to know

- **Any `.await` may be the last**: a future that is dropped, by `timeout` or by its owner, ends there. What has to happen after one belongs in a `Drop`.
- **A dropped wait leaves nothing behind.** A `read` or a `write` that was dropped while it waited has moved no byte. A `write_all` may have written a part, so close that connection.
- **A lookup that is dropped lets its thread finish**, which takes as long as the resolver tries.
- **A `read` that always finds bytes gives its thread back once in 256 KiB**, as if it had waited, so a peer that sends faster than its bytes are read holds no worker, and `timeout` can end such a loop. A loop over `try_read` keeps a `Budget` for that. `write` has none.
- **A blocking call in a future holds the thread that polls it**, as a `std::thread::sleep` or a query by a plain driver does.
- **A `Waker` of one's own runs on the reactor's thread**: it hands the task on, and neither blocks nor polls there, since every other wait is held up meanwhile. So never call `block_on` in one.
- Every future here is `Send`. A `MutexGuard` held over an `.await` makes a future that isn't, and the compiler says so where it has to be.
- The proof covers memory safety, and not that a future is ever woken, which the crate's tests look for.
- In a Keratine application, `app.get_async` runs futures that wait for these, on the server's workers, so there is no `block_on` there; `keratine-web` describes it. Keratine's HTTP client has futures over a `Reactor` (`Client::send_async`), beside its blocking calls, and so has its database layer (`keratine_db::AsyncDatabase`), with the drivers of MySQL, PostgreSQL, libSQL and SQLite.
