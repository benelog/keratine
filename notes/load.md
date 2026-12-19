# Load

Measured on 19 December 2026, on an 8-core x86-64 machine with 32 GiB, with the example built by `bazel build //example-todo:todo` (a dev build, not O3) and its default 32 workers.

The client was a Python script with 50 threads, each holding one kept-alive connection and sending 400 requests, as `ab -k -c 50 -n 20000` would.
Python's client is likely the bottleneck, so the rates are a floor.
MySQL 8.4 ran in Docker on the same machine.

| Request | SQLite | MySQL |
|---|---|---|
| `GET /api/todos`, one todo | 5,476/s, p50 3.2 ms, p99 24.9 ms | 4,376/s, p50 4.5 ms, p99 24.8 ms |
| `GET /health` | 5,737/s, p50 3.2 ms, p99 21.1 ms | 5,627/s, p50 3.3 ms, p99 21.2 ms |
| `POST /api/todos` | 4,352/s, p50 5.1 ms, p99 22.5 ms | 2,146/s, p50 12.1 ms, p99 27.3 ms |

Every one of the 60,000 requests on each database succeeded, the server logged no error, and its resident memory stayed under 13 MiB.
With 50 connections and 32 workers, 18 connections wait for a worker until another closes, which the p99 shows.

200 concurrent `POST`s from 20 clients, each on its own connection, all returned 201, and the list then held all of them.

## Prepared statements kept per connection

Measured on 20 December 2026 on the same machine, with the example built the same way, against MySQL 8.4 in Docker, on port 18081 and its own database.
Other builds and load tests were running at the time, with a load average between 39 and 66 on the 8 cores, so these numbers are noisy: runs of the same binary differ by up to a quarter, and more for the single connection.
Before is the driver that prepared and closed a statement for each query with parameters; after keeps up to 64 per connection (`statement_cache`).
The two binaries ran back to back, alternating, on a table emptied before each run and holding one todo.

With the same client, 50 threads of 400 kept-alive requests, two rounds each:

| Request | Before | After |
|---|---|---|
| `GET /health` | 5,091/s and 4,258/s | 4,951/s and 5,676/s |
| `GET /api/todos`, no parameter | 3,249/s and 3,361/s | 3,187/s and 3,282/s |
| `GET /api/todos/1`, one query with a parameter | 2,980/s and 2,427/s | 3,307/s and 2,602/s |
| `POST /api/todos`, a transaction of an insert and a select | 1,030/s and 793/s | 932/s and 973/s |

At this load the difference is within the noise: the Python client and the machine's other work set the pace, not the round trips that the cache saves.
Every request of every run succeeded, and the server logged no error.

With one connection sending requests one after another, three rounds each, where a request's time is mostly its round trips to MySQL:

| Request | Before | After |
|---|---|---|
| `GET /api/todos/1` | 254/s, 262/s, 249/s (p50 1.9 to 3.0 ms) | 1,171/s, 332/s, 684/s (p50 0.3 to 1.6 ms) |
| `POST /api/todos` | 90/s, 69/s, 102/s | 84/s, 80/s, 120/s |

A read by id, which before took COM_STMT_PREPARE, COM_STMT_EXECUTE and COM_STMT_CLOSE and now takes only the execution, was faster in every round, by 1.3 to 4.6 times.
A `POST` spends most of its time committing, so saving the preparations of its two statements didn't show.

## Stalled clients

40 clients each sent half a request head and stopped.
With the first server, which timed out each read after 30 seconds, `/health` waited 29.8 seconds for a worker.
With `head_timeout`, it waited 9.7 seconds, and every stalled client got a 408 at 10 seconds.
`notes/decisions.md`, "The server", says why that wait remains.

## In a browser

In Chrome, on each database: two todos added (one by Enter, one by the button), one ticked done, the other deleted, and the page reloaded with the done one still struck through.
An empty title is stopped by the form before it reaches the server, and the console logged no error.
