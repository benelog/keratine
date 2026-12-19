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

## AEAD throughput

Measured on 20 December 2026, on the same machine, shared with other builds: the load average was 12 to 25.
`bazel run //kera-aead/bench:bench -- 5 16384 16` seals 16 MB in TLS's largest records, 16,384 bytes with a 5-byte header as associated data, with AES-128-GCM, ChaCha20-Poly1305 and AES-256-GCM in turn, five rounds; `bench` is built as the test harnesses are, and `bench_o3` with `o3 = True`.
Each rate is in MB a second of the process's CPU time, which leaves out the time the other builds took the processor, though not what they did to its caches and clock.
The code before issue #10 was measured with the same program, built against a copy of `kera-aead` from the commit before (4 MB, two rounds, since it is slow), in three runs that alternated old and new.

| Build | Run | AES-128-GCM | ChaCha20-Poly1305 | AES-256-GCM |
|---|---|---|---|---|
| dev, before | 1, 2, 3 | 4.7, 3.7, 2.0 | 121.8, 92.7, 49.5 | 3.6, 2.7, 1.8 |
| dev, after | 1, 2, 3 | 179.8, 133.7, 76.5 | 122.9, 92.6, 53.1 | 137.9, 107.6, 61.5 |
| O3, before | 1, 2, 3 | 4.4, 3.8, 2.1 | 320.6, 330.9, 144.8 | 3.2, 3.6, 1.5 |
| O3, after | 1, 2, 3 | 303.3, 232.8, 134.5 | 308.4, 230.2, 134.2 | 258.8, 184.1, 114.2 |

The table gives each run's first round, but the second for the first O3 run, whose first round had not reached speed; the other rounds kept the same ratios.
The machine's speed changed by more than twice between runs, so only rates from the same round compare: in a dev build AES-128-GCM sealed 1.36 to 1.52 times as fast as ChaCha20-Poly1305 in each of the 15 rounds, and at O3 0.97 to 1.02 times in all but that first round, at 0.86.
The issue's 1.7 and 44 MB/s came from the test harness, by a method that wasn't recorded; the dev rows before show the same ratio of about 25.
