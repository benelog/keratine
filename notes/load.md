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

## Stalled clients

40 clients each sent half a request head and stopped.
With the first server, which timed out each read after 30 seconds, `/health` waited 29.8 seconds for a worker.
With `head_timeout`, it waited 9.7 seconds, and every stalled client got a 408 at 10 seconds.
`notes/decisions.md`, "The server", says why that wait remains.

## In a browser

In Chrome, on each database: two todos added (one by Enter, one by the button), one ticked done, the other deleted, and the page reloaded with the done one still struck through.
An empty title is stopped by the form before it reaches the server, and the console logged no error.
