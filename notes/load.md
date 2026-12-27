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

## SQLite's statements kept (#71)

Measured on 21 December 2026 from 03:58 to 04:02, on the 8-core machine of "Release and dev builds of the server (#57)" below, while other sessions built and loaded their own servers: the load average was between 42 and 67 through the runs, so the rate of one binary differed by up to three times from run to run, and the server's processor time and instructions for each request are the steadier measure.
Before is `example-todo` at `175b939`, whose SQLite driver prepared each statement for one use, and after keeps up to 64 statements on each connection ("SQLite's statements, kept per connection (#71)" in `decisions/sqlite.md`); both were built by `bazel build --config=release //example-todo:todo`, and nothing else differed.
The client was `keratine-core/bench:load` from the same build, with `/api/todos 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on processors 0 to 3 (`taskset -c 0-3`, so 16 workers in 4 shards and a pool of 16), the client on 4 and 5, and two todos in a fresh SQLite file on `/dev/shm`; the two took turns, before, after, after and before, in three sets, and each run started when no other session's load client was running.
`perf stat -e instructions:u,instructions:k -p PID` counted the server's instructions in the second and third sets, on the processors' performance cores.

| Set, at | Build | HTTP/1.1 | HTTP/2 x10 | Server's processor time a request, user and in all | User-space instructions a request | Load average |
|---|---|---|---|---|---|---|
| 1, 03:58:07 | before | 104,187/s, p99 2.24 ms | 113,519/s, p99 9.90 ms | 17.5 and 30.3 µs | | 51 to 55 |
| 1, 03:58:21 | after | 50,439/s, p99 4.78 ms | 90,896/s, p99 15.78 ms | 15.5 and 29.1 µs | | 56 to 60 |
| 1, 03:58:31 | after | 104,043/s, p99 1.44 ms | 95,419/s, p99 8.88 ms | 15.1 and 29.3 µs | | 60 to 67 |
| 1, 03:58:44 | before | 28,795/s, p99 11.85 ms | 62,903/s, p99 24.22 ms | 19.4 and 32.0 µs | | 65 |
| 2, 03:59:08 | before | 60,375/s, p99 7.64 ms | 66,794/s, p99 23.17 ms | 17.8 and 30.8 µs | 84,400 | 58 |
| 2, 03:59:18 | after | 79,590/s, p99 5.72 ms | 99,715/s, p99 12.05 ms | 13.9 and 26.2 µs | 65,900 | 56 to 57 |
| 2, 03:59:28 | after | 92,274/s, p99 4.69 ms | 111,298/s, p99 11.00 ms | 13.4 and 25.5 µs | 65,700 | 57 to 58 |
| 2, 03:59:39 | before | 95,888/s, p99 4.56 ms | 88,417/s, p99 14.09 ms | 16.7 and 28.8 µs | 83,700 | 55 to 58 |
| 3, 04:01:17 | before | 34,425/s, p99 15.29 ms | 34,923/s, p99 60.06 ms | 19.6 and 33.9 µs | 83,200 | 42 to 49 |
| 3, 04:01:27 | after | 42,255/s, p99 9.82 ms | 51,809/s, p99 27.10 ms | 14.2 and 27.6 µs | 65,800 | 49 to 55 |
| 3, 04:01:38 | after | 43,768/s, p99 11.72 ms | 39,989/s, p99 33.89 ms | 13.9 and 26.6 µs | 64,400 | 55 to 62 |
| 3, 04:01:50 | before | 41,773/s, p99 16.34 ms | 30,186/s, p99 56.50 ms | 17.5 and 29.3 µs | 81,400 | 62 to 64 |

Over the six runs of each, after answered 4,507,477 requests against 3,810,930 before, 18% more: a mean of 68,728/s against 60,907/s over HTTP/1.1 (+13%) and 81,521/s against 66,124/s over HTTP/2 (+23%).
The rate rose in four of the six pairs of neighbouring runs and both protocols; the first set's first pair went the other way, and the second set's second pair over HTTP/1.1, where the machine's other work moved the rate more than the cache did.
What the cache saves is clearer in the server's own work: 64,400 to 65,900 user-space instructions a request against 81,400 to 84,400, a fifth fewer, and 13.4 to 15.5 µs of user time against 16.7 to 19.6, while the kernel's instructions stayed at 27,000 to 31,000 a request in both; every request got a 200, and no server logged an error.

`perf record -F 999 --call-graph lbr -p PID` on each server under the same load at 04:00, with the load average at 39 to 46, gave these shares of the server's samples, with what each function calls:

| | Before | After |
|---|---|---|
| Under `App::handle` | 45.4% | 38.0% |
| Under the driver's `query` | 26.4% | 16.7% |
| Under `ksq_prepare` (`sqlite3_prepare_v2` before and `sqlite3_prepare_v3` after, `sqlite3RunParser` and the rest) | 14.0% | 0.01%, a connection's first run of each statement |
| Under `ksq_step` | 7.6% | 10.9% |
| `sqlite3_reset` | | 0.05% |

So the parse that #57 found the largest part of a `GET /api/todos` is gone, and stepping the kept statement is now the driver's largest part.

## SQLite's column names kept, and statements after a constraint error (#84)

Measured on 21 December 2026 from 09:39 to 09:43, on the 8-core machine of "Release and dev builds of the server (#57)" below, while three other sessions built, proved and loaded their own branches: the load average was between 33 and 61 through the runs, and is given for each.
Before is `example-todo` at `d2f9aa5`, whose SQLite driver read a kept statement's column names into new strings at each run, and after keeps them with the statement, keeps a statement after a constraint error, and keeps savepoints ("SQLite's statements, kept per connection (#71)" in `decisions/sqlite.md`); both were built by `bazel build --config=release //example-todo:todo`, and nothing else differed.
Neither request breaks a constraint or takes a savepoint, so what can differ here is the names: a `GET /api/todos` reads two rows of four columns, and a `POST` is a transaction of an insert and a select of the new row.
The client was `keratine-core/bench:load` at O3 from the before build, with `/api/todos 5 50 10`, and for a `POST` the body `'{"title":"load"}'`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on processors 0 to 3 (`taskset -c 0-3`, so 16 workers and a pool of 16), the client on 4 and 5, and two todos in a fresh SQLite file on `/dev/shm`; the two builds took turns, before, after, after and before, for each request in each of three sets, and each run waited until no other session's `load` was running.
`perf` wasn't allowed (`perf_event_paranoid` was 4), so the server's processor time a request is its user and system time from `/proc/PID/stat` over the run, in clock ticks of 10 ms, divided by the requests.

| Request | Set, at | Build | HTTP/1.1 | HTTP/2 x10 | Server's processor time a request, user and in all | Load average |
|---|---|---|---|---|---|---|
| `GET` | 1, 09:39:21 | before | 67,736/s, p99 6.24 ms | 78,447/s, p99 15.68 ms | 15.5 and 26.7 µs | 33 to 36 |
| `GET` | 1, 09:39:31 | after | 68,255/s, p99 6.76 ms | 57,038/s, p99 21.00 ms | 14.7 and 26.0 µs | 36 to 40 |
| `GET` | 1, 09:39:42 | after | 58,521/s, p99 7.91 ms | 61,468/s, p99 19.54 ms | 15.4 and 27.2 µs | 40 to 43 |
| `GET` | 1, 09:39:53 | before | 53,144/s, p99 7.94 ms | 57,457/s, p99 24.08 ms | 16.2 and 28.7 µs | 43 to 47 |
| `POST` | 1, 09:40:03 | before | 22,617/s, p99 17.51 ms | 19,888/s, p99 44.46 ms | 28.8 and 53.7 µs | 47 to 53 |
| `POST` | 1, 09:40:14 | after | 23,741/s, p99 16.75 ms | 23,337/s, p99 35.80 ms | 28.1 and 53.0 µs | 48 to 50 |
| `POST` | 1, 09:40:25 | after | 24,152/s, p99 14.90 ms | 22,637/s, p99 35.17 ms | 27.1 and 51.5 µs | 48 to 50 |
| `POST` | 1, 09:40:35 | before | 23,256/s, p99 17.19 ms | 20,921/s, p99 39.90 ms | 28.4 and 52.0 µs | 49 to 50 |
| `GET` | 2, 09:40:46 | before | 46,450/s, p99 10.01 ms | 37,068/s, p99 37.08 ms | 16.6 and 29.4 µs | 49 to 56 |
| `GET` | 2, 09:40:57 | after | 47,178/s, p99 8.35 ms | 41,002/s, p99 31.22 ms | 15.7 and 29.2 µs | 56 to 59 |
| `GET` | 2, 09:41:08 | after | 42,151/s, p99 10.59 ms | 46,015/s, p99 30.34 ms | 15.4 and 27.8 µs | 59 to 61 |
| `GET` | 2, 09:41:19 | before | 46,920/s, p99 9.01 ms | 54,119/s, p99 21.55 ms | 16.2 and 28.6 µs | 58 to 61 |
| `POST` | 2, 09:41:30 | before | 18,970/s, p99 39.51 ms | 21,570/s, p99 44.70 ms | 26.0 and 46.3 µs | 60 to 61 |
| `POST` | 2, 09:41:42 | after | 22,659/s, p99 28.74 ms | 22,577/s, p99 48.01 ms | 25.9 and 47.9 µs | 60 |
| `POST` | 2, 09:41:52 | after | 24,421/s, p99 19.66 ms | 23,341/s, p99 34.54 ms | 26.9 and 50.8 µs | 56 to 60 |
| `POST` | 2, 09:42:03 | before | 25,297/s, p99 13.90 ms | 23,837/s, p99 32.58 ms | 27.8 and 52.1 µs | 54 to 56 |
| `GET` | 3, 09:42:13 | before | 56,400/s, p99 7.13 ms | 63,306/s, p99 18.92 ms | 16.1 and 28.8 µs | 54 to 57 |
| `GET` | 3, 09:42:23 | after | 70,696/s, p99 6.14 ms | 64,476/s, p99 17.31 ms | 14.7 and 26.5 µs | 57 |
| `GET` | 3, 09:42:34 | after | 65,163/s, p99 6.13 ms | 82,221/s, p99 14.38 ms | 15.3 and 26.9 µs | 54 to 55 |
| `GET` | 3, 09:42:44 | before | 56,169/s, p99 7.62 ms | 48,248/s, p99 27.61 ms | 15.7 and 27.4 µs | 55 to 58 |
| `POST` | 3, 09:42:55 | before | 24,285/s, p99 15.69 ms | 20,058/s, p99 43.70 ms | 27.8 and 51.7 µs | 55 to 58 |
| `POST` | 3, 09:43:06 | after | 20,822/s, p99 28.35 ms | 21,525/s, p99 40.70 ms | 27.0 and 50.6 µs | 53 to 55 |
| `POST` | 3, 09:43:17 | after | 22,476/s, p99 27.17 ms | 22,119/s, p99 44.32 ms | 26.0 and 47.5 µs | 52 to 53 |
| `POST` | 3, 09:43:27 | before | 21,958/s, p99 23.53 ms | 19,947/s, p99 46.01 ms | 28.1 and 52.0 µs | 52 |

The server's user time for a `GET /api/todos` fell from a mean of 16.05 µs (15.5 to 16.6) to 15.2 µs (14.7 to 15.7), about 5%, and every run of after used less than both runs of before in its set; its time in all fell from 28.3 to 27.3 µs.
A `POST`'s user time fell from 27.8 µs (26.0 to 28.8) to 26.8 µs (25.9 to 28.1), with one run of after above one of before in set 2; most of a `POST` is the kernel's and SQLite's commit, which nothing here changed.
The rates moved with the machine's load more than with the build: the mean over six runs of each was 58,661/s against 54,470/s over HTTP/1.1 and 58,703/s against 56,441/s over HTTP/2 for a `GET`, and 23,045/s against 22,730/s and 22,589/s against 21,037/s for a `POST`, after first, which is within what one binary moved from set to set.
Every one of the 9.5 million requests got a 200 or, for a `POST`, a 201, no server logged an error, and every one exited with status 0 on SIGTERM.

## SQLite's writers take turns (#72)

Measured on 21 December 2026 from 04:31 to 04:38, on the 8-core machine of "Release and dev builds of the server (#57)" below, while other sessions proved their crates: the load average was between 9 and 61 through the runs, and is given for each.
Before is `example-todo` at `9bbb9d8`, whose SQLite writers waited for each other in SQLite's busy handler, and after takes turns in Rattle ("SQLite's writers take turns (#72)" in `decisions/sqlite.md`); both were built by `bazel build --config=release //example-todo:todo`, and nothing else differed.
The client was `keratine-core/bench:load` from the same build, with `/api/todos 5 50 10`, and for a `POST` the body `'{"title":"load"}'`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on processors 0 to 3 (`taskset -c 0-3`, so 16 workers and a pool of 16), the client on 4 and 5, and two todos in a fresh SQLite file on `/dev/shm`; the two builds took turns, before, after, after and before, and the other way round in the next set.
`perf stat -e instructions:u,instructions:k -p PID` counted the server's instructions in the last two sets.

`POST /api/todos`, a transaction of an insert and a select:

| Set, at | Build | HTTP/1.1 | HTTP/2 x10 | Instructions a request, user and kernel | Load average |
|---|---|---|---|---|---|
| 1, 04:31:24 | before | 53,842/s, p99 9.58 ms | 29,787/s, p99 31.81 ms | | 16 |
| 1, 04:31:34 | after | 79,984/s, p99 1.00 ms | 78,907/s, p99 9.13 ms | | 14 |
| 1, 04:31:45 | after | 79,785/s, p99 0.88 ms | 69,641/s, p99 8.59 ms | | 12 |
| 1, 04:31:55 | before | 52,381/s, p99 11.01 ms | 27,809/s, p99 35.06 ms | | 11 |
| 2, 04:32:47 | after | 40,525/s, p99 8.51 ms | 36,656/s, p99 22.05 ms | | 31 |
| 2, 04:32:57 | before | 40,744/s, p99 18.55 ms | 28,688/s, p99 35.68 ms | | 30 |
| 2, 04:33:07 | before | 34,128/s, p99 18.82 ms | 20,386/s, p99 48.77 ms | | 27 |
| 2, 04:33:17 | after | 26,410/s, p99 8.92 ms | 26,324/s, p99 32.80 ms | | 32 |
| 3, 04:34:56 | before | 66,860/s, p99 9.26 ms | 38,614/s, p99 26.04 ms | 98,000 and 44,500 | 50 |
| 3, 04:35:06 | after | 43,811/s, p99 4.51 ms | 58,850/s, p99 12.43 ms | 115,100 and 61,300 | 44 |
| 3, 04:35:16 | after | 67,632/s, p99 1.02 ms | 64,180/s, p99 9.03 ms | 114,900 and 61,600 | 39 |
| 3, 04:35:27 | before | 53,005/s, p99 9.35 ms | 26,183/s, p99 35.75 ms | 97,400 and 44,800 | 33 |
| 4, 04:35:38 | after | 75,993/s, p99 0.92 ms | 73,370/s, p99 8.56 ms | 115,100 and 61,800 | 28 |
| 4, 04:35:48 | before | 41,180/s, p99 9.93 ms | 31,535/s, p99 30.37 ms | 100,700 and 46,500 | 25 |
| 4, 04:35:58 | before | 54,858/s, p99 9.49 ms | 48,269/s, p99 19.03 ms | 101,100 and 44,100 | 24 |
| 4, 04:36:09 | after | 62,743/s, p99 1.07 ms | 53,513/s, p99 10.62 ms | 114,200 and 61,900 | 21 |

Over HTTP/1.1, the p99 of after was 0.88 to 1.07 ms in five of its eight runs and 4.5 to 8.9 ms in the three at load averages of 31 to 44, and before's was 9.3 to 11.0 ms in six runs and 18.6 and 18.8 ms in set 2, so every run of after had a lower p99 than every run of before.
The median rose from 0.13 to 0.48 ms to 0.61 to 1.41 ms, since every write now waits its turn in line, rather than most finding the lock free and a few sleeping for milliseconds.
The mean rate over the eight runs of each was 59,610/s against 49,625/s over HTTP/1.1 (+20%) and 57,680/s against 31,409/s over HTTP/2 (+84%), whose p99 fell from 19 to 49 ms to 8.6 to 33 ms.
After was faster in all eight neighbouring pairs over HTTP/2, and in five of the eight over HTTP/1.1; of the other three, one was within 0.6%, and two ran at load averages of 27 to 32 and 44 to 50, where the other sessions' work took the server's processors.
The turn costs the server's processor: about 115,000 user-space instructions a request against 97,000 to 101,000, and 61,000 in the kernel against 44,000; `perf record -F 999 --call-graph lbr` on after put 5.6% of the server's samples under `WriteTurn::take` and 2.0% under `give_back`.
Every one of the 7.9 million `POST`s got a 201, and no server logged an error or exited with a status other than 0.

`GET /api/todos`, which reads outside a transaction and takes no turn, in seven runs of each taking turns the same way, at load averages of 9 to 56: before 140,729, 99,609, 56,450, 59,811, 59,369, 72,858 and 151,520/s over HTTP/1.1, and after 87,223, 88,885, 85,854, 43,427, 58,047, 76,665 and 61,630/s.
The rate of one binary moved by two times from run to run with the machine's load, while the server's work for each request, counted in the last ten runs, stayed the same in both: 61,500 to 66,400 user-space instructions, 24,900 to 30,300 in the kernel, and 14.8 to 21.8 µs of processor time; every request got a 200.

## SQLite's `mmap_size` and a lighter turn, measured and not taken (#90)

Measured on 21 December 2026 from 10:06 to 10:22, on the 8-core machine of "Release and dev builds of the server (#57)" below, while other sessions proved their crates with `rattle verdict --threads 12` and loaded their own servers: the load average was between 27 and 64 through the runs, and is given for each.
Before is `example-todo` at `4d06613`, whose SQLite writers take turns through #72's `WriteTurn`, a `Mutex<bool>` and a `Condvar`.
The candidates ran in one measurement build of the same commit, in which `KERATINE_TURN` chose the turn and `mmap_size=N` in the URL ran `PRAGMA mmap_size = N` on each connection:

- `condvar`, #72's turn as it is;
- `atomic`, the turn as an `AtomicBool` taken by compare-and-swap, with the `Mutex` and `Condvar` only for the writers that have to sleep, counted, so that a writer that gives the turn back with no sleeper makes no system call;
- `spin`, `atomic` with up to 64 `spin_loop`s, while no writer sleeps, before it sleeps;
- `mmap16M` and `mmap256M`, #72's turn with `mmap_size` at 16 MiB and 256 MiB; a run of 10 seconds of `POST`s grows the file to tens of MB.

Both were built by `bazel build --config=release //example-todo:todo`, and the client was `keratine-core/bench:load` at O3 from the before build, with `/api/todos 5 50 10`, and for a `POST` the body `'{"title":"load"}'`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on processors 0 to 3 (`taskset -c 0-3`, so 16 workers and a pool of 16), the client on 4 and 5, and two todos in a fresh SQLite file on `/dev/shm`; the candidates took turns in an order and then in its reverse, in each set, and each run waited until no other session's `load` was running.
`perf` wasn't allowed (`perf_event_paranoid` was 4), so the server's processor time a request is its user and system time from `/proc/PID/stat` over the run, in clock ticks of 10 ms, divided by the requests, and the voluntary context switches a request are summed from `/proc/PID/task/*/status`.
At these load averages the same before build took about twice the processor time for each request that #84 measured an hour earlier at 33 to 61 (53 µs of user time for a `POST` against 27, and 28 to 34 µs for a `GET` against 15 to 17), so only differences between neighbouring runs mean anything.

The second round, with the before build itself and `GET`s:

| Request | Set, at | Build | HTTP/1.1 | HTTP/2 x10 | Server's processor time a request, user and in all | Context switches a request | Load average |
|---|---|---|---|---|---|---|---|
| `POST` | 1, 10:16:53 | before | 25,837/s, p99 17.67 ms | 23,846/s, p99 34.45 ms | 53.1 and 98.5 µs | 1.02 | 27 to 29 |
| `POST` | 1, 10:17:04 | `atomic` | 20,714/s, p99 26.54 ms | 19,502/s, p99 48.28 ms | 57.5 and 104.7 µs | 0.98 | 29 to 30 |
| `POST` | 1, 10:17:15 | `spin` | 22,191/s, p99 28.24 ms | 20,342/s, p99 43.57 ms | 54.3 and 98.8 µs | 0.65 | 30 to 34 |
| `POST` | 1, 10:17:27 | `mmap16M` | 23,809/s, p99 22.65 ms | 19,174/s, p99 41.14 ms | 64.1 and 119.6 µs | 1.11 | 34 |
| `POST` | 1, 10:17:37 | `mmap256M` | 23,623/s, p99 23.79 ms | 20,002/s, p99 48.15 ms | 58.8 and 106.7 µs | 0.74 | 33 to 34 |
| `GET` | 1, 10:17:49 | before | 68,790/s, p99 5.88 ms | 87,806/s, p99 13.15 ms | 27.6 and 49.2 µs | 0.49 | 33 to 37 |
| `GET` | 1, 10:17:59 | `mmap256M` | 80,095/s, p99 4.05 ms | 94,671/s, p99 11.83 ms | 29.1 and 51.2 µs | 0.62 | 35 to 37 |
| `GET` | 1, 10:18:10 | `mmap256M` | 68,795/s, p99 6.30 ms | 69,690/s, p99 15.93 ms | 30.1 and 53.0 µs | 0.50 | 37 to 39 |
| `GET` | 1, 10:18:21 | before | 78,367/s, p99 4.59 ms | 74,577/s, p99 17.87 ms | 31.6 and 56.2 µs | 0.69 | 39 to 41 |
| `POST` | 1, 10:18:32 | `mmap256M` | 22,537/s, p99 23.01 ms | 18,434/s, p99 64.51 ms | 60.1 and 109.3 µs | 0.68 | 41 |
| `POST` | 1, 10:18:43 | `mmap16M` | 22,829/s, p99 28.24 ms | 19,066/s, p99 50.81 ms | 56.0 and 101.2 µs | 0.58 | 41 to 48 |
| `POST` | 1, 10:18:59 | `spin` | 19,998/s, p99 27.15 ms | 19,736/s, p99 46.30 ms | 55.5 and 99.5 µs | 0.83 | 46 to 49 |
| `POST` | 1, 10:19:10 | `atomic` | 20,643/s, p99 33.88 ms | 20,337/s, p99 48.05 ms | 51.4 and 91.9 µs | 0.49 | 45 |
| `POST` | 1, 10:19:21 | before | 25,233/s, p99 24.28 ms | 23,193/s, p99 34.26 ms | 52.3 and 97.2 µs | 0.77 | 44 to 45 |
| `POST` | 2, 10:19:32 | before | 25,047/s, p99 20.88 ms | 25,087/s, p99 32.70 ms | 53.3 and 99.0 µs | 1.06 | 44 |
| `POST` | 2, 10:19:43 | `atomic` | 21,849/s, p99 24.43 ms | 19,122/s, p99 48.90 ms | 53.7 and 99.6 µs | 0.82 | 42 to 44 |
| `POST` | 2, 10:19:54 | `spin` | 22,115/s, p99 25.89 ms | 18,452/s, p99 55.13 ms | 57.9 and 102.5 µs | 0.67 | 42 to 43 |
| `POST` | 2, 10:20:05 | `mmap16M` | 23,106/s, p99 27.67 ms | 20,073/s, p99 45.76 ms | 56.7 and 101.6 µs | 0.56 | 44 to 45 |
| `POST` | 2, 10:20:16 | `mmap256M` | 22,557/s, p99 25.92 ms | 19,398/s, p99 59.91 ms | 55.6 and 100.2 µs | 0.62 | 45 to 46 |
| `GET` | 2, 10:20:28 | before | 59,667/s, p99 8.20 ms | 53,138/s, p99 22.65 ms | 31.8 and 56.3 µs | 0.38 | 46 to 51 |
| `GET` | 2, 10:20:39 | `mmap256M` | 56,524/s, p99 8.18 ms | 71,924/s, p99 16.36 ms | 26.8 and 47.3 µs | 0.34 | 49 to 51 |
| `GET` | 2, 10:20:50 | `mmap256M` | 55,062/s, p99 8.13 ms | 57,435/s, p99 20.69 ms | 29.5 and 52.9 µs | 0.44 | 47 to 49 |
| `GET` | 2, 10:21:01 | before | 47,020/s, p99 9.87 ms | 35,828/s, p99 31.37 ms | 33.7 and 60.8 µs | 0.53 | 49 to 55 |
| `POST` | 2, 10:21:15 | `mmap256M` | 24,461/s, p99 25.07 ms | 21,151/s, p99 36.22 ms | 57.8 and 104.7 µs | 0.83 | 54 to 56 |
| `POST` | 2, 10:21:26 | `mmap16M` | 23,990/s, p99 12.78 ms | 21,114/s, p99 33.69 ms | 64.5 and 125.1 µs | 1.62 | 50 to 54 |
| `POST` | 2, 10:21:36 | `spin` | 27,782/s, p99 9.26 ms | 22,936/s, p99 36.51 ms | 61.7 and 119.7 µs | 1.90 | 45 to 50 |
| `POST` | 2, 10:21:47 | `atomic` | 24,112/s, p99 22.98 ms | 20,821/s, p99 40.12 ms | 56.0 and 103.2 µs | 1.11 | 44 to 45 |
| `POST` | 2, 10:21:58 | before | 25,366/s, p99 12.32 ms | 25,703/s, p99 29.00 ms | 57.2 and 108.5 µs | 1.53 | 41 to 44 |

The first round, from 10:06:35 to 10:13:07 at load averages of 31 to 64, had three sets of `POST`s in the measurement build alone, with `condvar` standing for before; the means over six runs of each:

| Build | HTTP/1.1 | HTTP/2 x10 | Server's processor time a request, user and in all |
|---|---|---|---|
| `condvar` | 25,902/s, p99 11.7 to 25.7 ms | 23,293/s | 55.1 and 102.1 µs |
| `atomic` | 24,602/s, p99 9.3 to 34.3 ms | 21,046/s | 57.0 and 105.5 µs |
| `spin` | 22,763/s, p99 7.6 to 28.5 ms | 21,644/s | 56.4 and 105.1 µs |
| `mmap256M` | 23,803/s, p99 2.5 to 22.6 ms | 21,369/s | 58.4 and 110.9 µs |

Neither lighter turn did better than #72's.
Over HTTP/1.1, `atomic` answered fewer `POST`s than the `condvar` or before run beside it in 8 of 10 pairs, and `spin` in 8 of 10, by means of 21,830/s and 23,022/s against 25,371/s in the second round, with a higher p99 over both protocols; the processor time for each `POST` was the same within the noise, 54.6 and 57.4 µs of user time against 54.0.
`mmap_size` didn't help either: a `POST` used as much processor time or more with it, 58.1 µs (256 MiB) and 60.3 µs (16 MiB) against 54.0, at no higher a rate, and a `GET`'s 28.9 µs against 31.2 is inside the spread of either, 26.8 to 30.1 against 27.6 to 33.7.
Every one of the 7.4 million requests got a 200 or a 201, and every server exited with status 0 on SIGTERM; the request log rolled within each run, and only its last file was searched for errors, which held none.

A test that times the turn alone, in the driver's test harness (a dev build, not O3) on processors 0 to 3, gave 483 to 1,044 ns for a `take` and a `give_back` with no other writer under #72's turn, where `notify_one` makes a `futex` call each time, and 54 to 103 ns for `atomic`; with 16 threads that each held the turn for 5 µs, a turn took 7.1 to 8.3 µs under #72's and 6.3 to 8.5 µs under `atomic`.
So what `atomic` saves is under a microsecond for a write that no other writer waits for, a hundredth of a `POST` here, and nothing once writers queue, as they do under this load.
"`mmap_size` and a lighter turn, measured (#90)" in `decisions/sqlite.md` says why.

## Stalled clients

40 clients each sent half a request head and stopped.
With the first server, which timed out each read after 30 seconds, `/health` waited 29.8 seconds for a worker.
With `head_timeout`, it waited 9.7 seconds, and every stalled client got a 408 at 10 seconds.

Measured again on 20 December 2026, after waiting connections moved out of the worker threads (`notes/decisions/server.md`, "The server"), with `todo --workers 4` on SQLite.
A Python client opened a thousand connections and held them, then timed 100 requests to `/health`, each on a new connection that it closed.

| Held connections | `/health`, 100 requests | Still open after |
|---|---|---|
| 1,000 that sent nothing | p50 0.26 ms, p99 14.9 ms | 1,000 of 1,000 |
| 1,000 that sent half a head | p50 0.16 ms, p99 7.7 ms | 1,000 of 1,000 |

The load average was about 70, from other builds on the machine, which the p99s show.
While it held a thousand connections the server had 1,010 descriptors open and still six threads (the main one, the poller and four workers), and its resident memory was 5.4 MiB.

The server before the change (`server.rs` as of commit `b71ad2b`, in the same example with the same `--workers 4`):

- With 8 clients connected and silent, `/health` waited 20.3 seconds: two rounds of `head_timeout` for its four workers.
- With 1,000, it couldn't take them: in four minutes only about 130 had connected, std's listen backlog of 128 plus the four being served, and the rest waited in SYN retries.

`keratine-core`'s test `waiting_clients_hold_no_worker` checks the same thing in each build: four workers, 8 kept-alive clients that had their answer, 1,000 silent ones, and 16 halfway through a head or a body, and then 50 requests that have to be answered within 2 seconds, with every waiting client still connected.
Against the server before the change, it ran out of the test's time.

## Keep-alive throughput, before and after

The same day, with both builds of `example-todo` (dev builds, default 32 workers, SQLite, request logging on and sent to a file), and the client of the first section: 50 threads, each on one kept-alive connection sending 400 requests.
That script was written again for this run, since the first wasn't kept; it sends each request and reads the response by its `Content-Length`.

The machine was shared with five other Bazel builds and proofs, and its load average was 64 to 71 during the runs in the table, so the numbers vary by tens of percent from run to run; the runs alternated between the builds to share the noise.

| Run | `/health`, before | `/health`, after | `GET /api/todos`, before | `GET /api/todos`, after |
|---|---|---|---|---|
| 1 | 15,776/s, p50 0.4 ms | 27,581/s, p50 0.3 ms | 12,678/s, p50 0.5 ms | 16,092/s, p50 0.4 ms |
| 2 | 22,418/s, p50 0.2 ms | 27,198/s, p50 0.3 ms | 17,524/s, p50 0.4 ms | 22,947/s, p50 0.3 ms |
| 3 | 15,680/s, p50 0.3 ms | 24,961/s, p50 0.2 ms | 9,789/s, p50 0.6 ms | 23,359/s, p50 0.4 ms |

All 240,000 requests returned 200, and neither server logged an error.
So there is no regression to see through the noise: the new server was ahead in every pair, but with this much noise the size of that lead means little.
The rates are four to five times those of the first section, with what looks like the same client, and the machine was busier, so that section's client or its logging was likely the bottleneck there.

A first version, in which the poller read every connection and queued whole requests for the workers, ran `/health` at 21,720 to 24,678/s against 28,113 to 36,407/s for the old server in the same kind of alternating runs (load average 17 to 18), and was dropped for that.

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

## Hashing: kera-sha and RustCrypto's sha2

Measured on 20 December 2026 for #24, on the same machine, under load from other builds.
`bazel run //third_party/rustcrypto-sha2:bench` hashes 64 MiB with `kera-sha` and with the port of sha2's unrolled rounds, in a build like the test harnesses', and `bench_o3` does the same with `o3 = True`; each figure is the best of six rounds.

| `o3 = True` | kera-sha | sha2's unrolled rounds |
|---|---|---|
| SHA-256 | 239 MiB/s | 287 MiB/s |
| SHA-512 | 299 MiB/s | 422 MiB/s |

So the port was 1.2 and 1.4 times as fast at O3.
In the build like the test harnesses' it was about as fast as kera-sha for SHA-256 and 1.1 times as fast for SHA-512; only those ratios were written down, not the rates.

## Checking a certificate chain: kera-x509 and rustls-webpki

Measured on 20 December 2026 for #25, on the same machine, shared with other builds: the load average was 20 to 40.
`bazel run //kera-webpki-algs:bench -- CHAIN_PEM www.google.com 50` checks the chain that `openssl s_client -showcerts` printed for `www.google.com`, a P-256 leaf under WR2's RSA-2048 key under GTS Root R1's RSA-4096 key, against the system's 112 anchors, as `kera-tls` checks it in a handshake, the leaf's DER parsed each time; each figure is wall time a check, over 50 or 100 checks, in a build like the test harnesses'.

| Run | kera-x509 | rustls-webpki |
|---|---|---|
| 1, 50 checks | 170.9, 90.7, 63.5 ms | 98.0, 76.2, 72.2 ms |
| 2, 100 checks | 78.1, 70.1, 226.0 ms | 83.9, 105.2, 78.0 ms |

The best of each, 63 and 72 ms, are within the machine's noise; both spend nearly all of it in `kera-rsa`'s two RSA verifications, which they share.
Reading the bundle took kera-x509 4.6 and 9.4 ms, and turning its anchors into webpki's 0.7 and 3.0 ms more, once for each `TlsConfig`.

Once `kera-x509` was gone (#32), the bench timed webpki alone, and reading the bundle with pki-types' PEM reader and `webpki::anchor_from_trusted_cert`, as `kera_tls::TrustAnchors` does.
On 20 December 2026, at a load average of 7 to 20, two runs of 50 checks on the same chain of `www.google.com` read the 112 anchors in 1.52 and 1.68 ms, and checked the chain in 76.8 to 78.5 ms.

When `kera-rsa` came to reduce in Montgomery form (#47), the bench checked the chain that `openssl s_client -showcerts` printed for `www.google.com` that day, of the same shape, with the binary built from `origin/main` at 408171a and the one built with #47, on 20 December 2026.
The machine was shared with other sessions' builds, so each run also gives the CPU time that `/usr/bin/time` reported, divided by the checks, which counts the bundle's reading and the first check in as well; a run is three figures of wall time, each over 20 checks before #47 and over 200 after.

| When, load average | Before #47 | After #47 |
|---|---|---|
| 15:20, 7 to 14 | 70.4, 67.2, 69.7; 63.0, 67.3, 82.1; 80.5, 81.0, 77.2 ms (69, 70, 79 ms of CPU) | |
| 15:29, 30 to 35 | | 2.53, 3.63, 3.14; 2.40, 3.03, 3.58; 3.15, 6.69, 3.16; 2.73, 2.75, 2.60; 3.03, 3.19, 3.01 ms (2.41, 2.36, 2.51, 2.38, 2.43 ms of CPU) |
| 15:30, 29 to 30, in turn | 335.9, 114.8, 81.2; 122.9, 126.2, 150.8; 93.2, 98.1, 95.3 ms (82, 82, 81 ms of CPU) | 2.84, 3.22, 5.04; 4.50, 3.56, 3.55; 2.57, 2.38, 2.88 ms (2.60, 2.61, 2.33 ms of CPU) |

So a check takes about 2.5 ms of CPU against 70 to 82 before, some 30 times less, and 22 of the 24 figures of wall time after #47 were under 5 ms at a load average near 30, where the figures before it spread from 81 to 336 ms.

## A TLS client's handshake, by part

Measured on 20 December 2026 for #48, on the same machine at a load average under 1, with `kera-rsa` as `origin/main` had it at 57ded04, before #47.
`bazel run //kera-tls:live_check -- HOST 443 --connections 7` made seven connections one after another and printed `TlsStream::handshake_times` for each, in a build like the test harnesses'; each figure is the median of the seven, in ms, and the range follows it.

| Host, chain | Key exchange | Chain | CertificateVerify | Key schedule | Handshake, network included |
|---|---|---|---|---|---|
| `api.turso.tech`, RSA-2048 throughout | 0.76 (0.59–1.36) | 36.7 (35.3–57.7) | 17.1 (16.6–17.3) | 0.40 | 261 (187–290) |
| `www.google.com`, P-256 under RSA-2048 under RSA-4096 | 1.07 (0.61–1.63) | 86.5 (83.3–97.9) | 0.89 | 0.38 | 153 (137–161) |
| `github.com`, P-256 under P-256 under P-384 | 0.57 (0.54–0.89) | 3.26 (3.09–8.42) | 0.90 | 0.29 | 10.4 (9.1–16.9) |

An RSA-2048 verification takes about 17 ms and an RSA-4096 one about 67, and ECDSA on P-256 about 0.9.

After #47, on the same day at a load average of 27 to 41, with other sessions building, `live_check` made seven connections to each host again:

| Host, chain | Key exchange | Chain | CertificateVerify | Key schedule | Handshake, network included |
|---|---|---|---|---|---|
| `api.turso.tech`, RSA-2048 throughout | 0.51 (0.47–0.64) | 1.16 (1.04–2.03) | 0.61 (0.55–0.65) | 0.34 | 151 (132–152) |
| `www.google.com`, P-256 under RSA-2048 under RSA-4096 | 0.48 (0.45–0.60) | 2.57 (2.12–4.14) | 0.92 (0.79–4.93) | 0.32 | 63 (59–68) |
| `github.com`, P-256 under P-256 under P-384 | 0.51 (0.46–0.57) | 4.06 (3.38–8.11) | 1.17 (0.85–3.13) | 0.29 | 10.5 (9.4–14.3) |

An RSA-2048 verification now takes about 0.6 ms, from Turso's CertificateVerify, and Turso's chain of two of them about 1.2, some 30 times faster than before; GitHub's figures, which #47 doesn't touch, are slower than before by the machine's load.
Before `ClientSecrets::generate` stopped computing a P-256 public key on every connection, the key exchange took 1.47 to 1.71 ms against Turso, over five connections, and 1.47 to 3.57 against the other two; the multiplication was about 0.9 ms of it.


## gzip: kera-gzip

Measured on 20 December 2026 for #51, on the same machine, shared with other builds: the load average was 35 to 46.
`bazel run //kera-gzip/check -- OUT_DIR FILE...` compressed each file five times and gave the fastest in CPU time; `check_o3` is the same with `o3 = True`.
zlib 1.3.1 was timed through Python's `zlib.compress`, the fastest of 20 calls in `time.process_time`, and its sizes have gzip's 18 bytes of header and trailer in place of zlib's 6.

| `htmx.min.js`, 50,917 bytes | Bytes | CPU time |
|---|---|---|
| `kera-gzip`, dev build | 16,377 | 4.7, 5.1, 5.0 ms |
| `kera-gzip`, O3 | 16,377 | 4.4, 7.7, 4.1 ms |
| zlib level 1 | 19,259 | 1.2 ms |
| zlib level 6 | 16,387 | 3.2 ms |
| zlib level 9 | 16,355 | 3.9 ms |
| GNU `gzip -6 -n` | 16,350 | |

The two builds ran in turn, dev first; so `kera-gzip` compresses at about 11 MB a second of CPU time, in about one and a half times zlib's time at the same level, and the O3 build was no faster than the machine's noise.
Over 385 files, 17,463,511 bytes of source, executables and random bytes, it wrote 6,965,632 bytes against GNU gzip's 6,973,310.

## gzip CRC table: kera-gzip (#85)

Measured on 21 December 2026 for #85, on the same machine, while three other sessions built and proved.
`check_o3` and `check` were built at the commit before the change and after it, with the `check` of #85, which gives one call's CPU time of `gzip` and of `crc32` alone, each the fastest of five runs of as many calls as take 20 ms; the two builds ran in turns, before and after, and the load average was read before each.
The inputs are the first 1,536 and 65,536 bytes of `notes/decisions/*.md` at `aa80f0a`, in name order, one after another, which compress to 804 and 24,191 bytes, and `gunzip -c` gave both back.
Each cell is the median of the runs, with the fastest and the slowest.

| Build, load average | `gzip`, 1.5 KB | `crc32`, 1.5 KB | `gzip`, 64 KB | `crc32`, 64 KB |
|---|---|---|---|---|
| O3 before, 6.9 to 8.3, 12 runs | 33.5 µs (31.8 to 44.0) | 6.17 µs (5.87 to 6.82) | 5.60 ms (5.32 to 6.61) | 234 µs (222 to 291) |
| O3 after | 35.5 µs (31.2 to 38.6) | 5.32 µs (4.98 to 6.29) | 5.41 ms (5.15 to 7.06) | 232 µs (210 to 289) |
| O3 before, 21 to 25, 12 runs | 42.9 µs (31.8 to 63.6) | 8.00 µs (6.04 to 9.13) | 7.05 ms (5.63 to 7.52) | 288 µs (224 to 311) |
| O3 after | 42.2 µs (32.3 to 51.3) | 6.38 µs (5.09 to 6.95) | 7.01 ms (5.29 to 8.34) | 287 µs (232 to 304) |
| Dev before, 20 to 23, 10 runs | 64.2 µs (61.9 to 85.6) | 9.89 µs (9.12 to 11.64) | 7.75 ms (7.14 to 22.34) | 296 µs (278 to 306) |
| Dev after | 61.2 µs (57.9 to 76.2) | 6.74 µs (5.64 to 7.23) | 7.86 ms (7.26 to 14.96) | 291 µs (270 to 297) |

So the table cost about 0.9 µs a call at O3 and 3 µs in a dev build, which `crc32` of 1.5 KB shows in 33 of the 34 pairs; `gzip`'s own spread on the loaded machine is wider than that, and at 64 KB the saving is a few parts in ten thousand.
`crc32` itself takes about 3.5 ns a byte at O3, a sixth of a 1.5 KB `gzip`.

## gzip filter: keratine-gzip

Measured on 20 December 2026 for #53, on the same machine, shared with other builds and proofs: the load average was 38 to 42.
The bodies are `example-todo`'s, with the filter on, fetched without `Accept-Encoding` after adding todos through the API: its page and `GET /api/todos` with 3, 100 and 1,000 todos, each title about 60 characters.
`kera-gzip` was timed with `bazel-bin/kera-gzip/check/check` (a dev build, as the example is), three runs, and zlib 1.3.1 as in the section above; every file that `check` wrote went back through `gunzip -c` to the bytes it came from.

| Body | Bytes | `kera-gzip` | Its CPU time | zlib level 6 | zlib level 1 |
|---|---|---|---|---|---|
| Page, 3 todos | 4,360 | 1,821 | 0.25 to 0.28 ms | 1,822 in 0.07 ms | 1,919 in 0.05 ms |
| Page, 100 todos | 19,002 | 2,238 | 0.48 to 0.53 ms | 2,238 in 0.23 ms | 2,359 in 0.11 ms |
| Page, 1,000 todos | 155,803 | 5,245 | 2.28 to 2.51 ms | 5,245 in 1.23 ms | 5,385 in 0.61 ms |
| JSON, 100 todos | 11,826 | 1,006 | 0.27 to 0.32 ms | 1,006 in 0.11 ms | 1,042 in 0.06 ms |
| JSON, 1,000 todos | 121,628 | 9,496 | 3.49 to 4.46 ms | 9,498 in 1.44 ms | 10,363 in 0.53 ms |

Through the server, `GET /` with a thousand todos was sent by a Python client on kept-alive connections, alternating runs without and with `Accept-Encoding: gzip`, and the request log gave the server's time for each request, the filter's included.

| Client | Without gzip | With gzip |
|---|---|---|
| 1 connection, 200 requests, three runs | 251 to 370/s; server's p50 0.85 to 1.36 ms | 107 to 180/s; server's p50 3.08 to 4.14 ms |
| 8 connections, 100 requests each, three runs | 506 to 1,377/s; server's p50 0.88 to 1.52 ms | 477 to 500/s; server's p50 4.51 to 9.25 ms |

Every one of the 7,200 requests returned 200.
So one connection's request takes about 2.3 ms more with gzip, which is the compression's CPU time, and sends 5 KB in place of 156 KB; over loopback the bytes cost nothing, so the table shows only the cost, and over a network to a browser the 150 KB saved weigh more than 2 ms on any link slower than about 500 Mbit/s.
`kera-gzip` writes zlib's bytes within two, in about twice zlib's time at the same level on these bodies, and three to four times on a body of a few kilobytes, where a cost of about 0.2 ms a call, whatever the size, outweighs the matching; the times above put it there, and no profile has said yet where it goes.

## HTTP/2 with prior knowledge against HTTP/1.1 (#36)

Measured on 20 December 2026 on the same 8-core machine, with `example-todo` built by `bazel build //example-todo:todo` (a dev build, not O3) with its default 32 workers, `http2` on, and SQLite in a fresh file holding two todos.
The client was `bazel run //keratine-core/bench:load -- 127.0.0.1:8080 PATH 10 50 STREAMS`, which runs 10 seconds over HTTP/1.1 with 50 kept-alive connections, each sending its requests one after another, and then 10 seconds over HTTP/2 with prior knowledge on 50 connections, each with `STREAMS` requests open at once, with `kera-h2`'s client.
The load average was 6 when the runs began and 22 when they ended, from other builds on the machine.

| Request | HTTP/1.1, 50 connections | HTTP/2, 50 connections of 1 stream | HTTP/2, 50 connections of 10 streams |
|---|---|---|---|
| `GET /health` | 103,491/s and 98,880/s, p50 0.17 ms, p99 9.3 and 9.9 ms | 88,693/s, p50 0.21 ms, p99 10.3 ms | 90,278/s, p50 0.33 ms, p99 87 ms |
| `GET /api/todos` | 65,149/s and 73,098/s, p50 0.29 ms, p99 9.3 and 7.6 ms | 65,411/s, p50 0.33 ms, p99 8.7 ms | 65,739/s, p50 0.46 ms, p99 113 ms |

Every one of the 6.5 million requests got a 200, and the server logged no error.
HTTP/1.1 ran first in each pair, so its two figures are its runs beside the one-stream and the ten-stream ones.

For a request that the server answers in a fraction of a millisecond, HTTP/2 is about as fast as HTTP/1.1, and a little slower with one stream: each response is HPACK-encoded and framed, and the connection's lock is taken to answer it.
Ten streams on a connection keep the rate, and the p99 rises to about 100 ms: 500 requests are open at once against 32 workers, and those queued as jobs wait for a worker, where over HTTP/1.1 only 50 can be in hand at a time.
#60 made the connections take turns for the workers, which brought it to about 15 ms ("Turns between HTTP/2 connections (#60)" below).
HTTP/2 pays where requests take time: a proxy that puts many clients on a few connections gets their requests handled at once, which over HTTP/1.1 it would need a connection for each; `keratine-core`'s `answers_several_streams_of_one_connection_at_once` answers four handlers of 300 ms on one connection in under 900 ms.

h2load wasn't installed; the load tool above uses the client of #29 instead.

## A head checked before its body (#140)

Measured on 23 December 2026 from 09:09 to 09:11, on the 8-core machine, while other sessions built and proved their own branches: the load average was between 27 and 58.
Before is `example-todo` at `5d84eab`, and after asks `Http1Rules` about each HTTP/2 head as it comes ("The caller refuses a head before its body (#140)" in `decisions/http2-server.md`); both were built by `bazel build --config=release //example-todo:todo`.
The client was `keratine-core/bench:load` at O3 with `/health 4 50 10` and four fields added to each request by `-H`: 4 seconds over HTTP/1.1, then 4 over HTTP/2 on 50 connections of 10 streams.
Each run started a new server on processors 0 to 3, with the client on 4 and 5, and the two took turns, before, after, after and before, three times.

| Build | HTTP/2 x10, mean of six runs | Range | Server's processor time a request over both protocols, user and in all |
|---|---|---|---|
| before | 69,773/s | 60,090 to 88,334/s | 12.4 and 26.4 µs |
| after | 69,771/s | 56,680 to 83,905/s | 12.4 and 26.8 µs |

The two are the same within what one build moved from run to run, and none of the 5.7 million requests failed.
The check alone, a million times over on a head of six fields and an `:authority` in a dev build at a load average of 45, took 191 to 592 ns a head.

## Turns between HTTP/2 connections (#60)

Measured on 20 December 2026 on the same 8-core machine, with `example-todo` at `614c54b` built by `bazel build //example-todo:todo` (a dev build, not O3), before and after #60's change to how workers take HTTP/2 jobs ("Turns between connections (#60)" in `decisions/http2-server.md`), with nothing else different between the two programs.
Each ran with its default 32 workers, `http2` on, its request log written through `Async`, and SQLite in a fresh file holding two todos.
The client was `bazel run //keratine-core/bench:load -- 127.0.0.1:PORT PATH 10 50 STREAMS` from `614c54b`, as in #36's runs above; before and after took turns, three times at 10 streams and twice at 1.
The load average was 18 when the runs began and between 21 and 31 during them, from other builds on the machine, and HTTP/1.1 in the same runs went from 61,219/s to 83,276/s on `/api/todos`, so a rate here moves by a fifth or more from run to run.

| Request | Before, 50 connections of 10 streams | After, 50 connections of 10 streams |
|---|---|---|
| `GET /health` | 93,136/s, 94,782/s and 98,221/s; p50 0.31, 0.30 and 0.30 ms; p99 78.0, 74.4 and 71.5 ms | 88,804/s, 75,606/s and 85,317/s; p50 5.28, 6.16 and 5.51 ms; p99 15.4, 18.0 and 15.6 ms |
| `GET /api/todos` | 34,709/s, 69,797/s and 63,910/s; p50 0.71, 0.42 and 0.46 ms; p99 281, 106 and 111 ms | 64,689/s, 30,722/s and 61,230/s; p50 7.55, 14.55 and 7.88 ms; p99 14.3, 44.7 and 16.3 ms |

| Request | Before, 50 connections of 1 stream | After, 50 connections of 1 stream |
|---|---|---|
| `GET /health` | 102,612/s and 99,313/s; p99 4.83 and 5.49 ms | 100,780/s and 98,829/s; p99 6.27 and 5.73 ms |
| `GET /api/todos` | 72,361/s and 70,489/s; p99 9.05 and 9.10 ms | 69,204/s and 66,636/s; p99 9.07 and 9.43 ms |

Every one of the 18,987,221 requests got a 200, HTTP/1.1's included, and neither server logged an error.

With 10 streams the p99 fell from 70 to 280 ms to 14 to 45 ms, a fifth or less of what it was, and the p50 rose from about 0.3 ms to between 5 and 15 ms.
Both are what turns do: 500 requests are open at once, so by Little's law their mean wait is 500 divided by the rate, about 5.5 ms at 90,000/s, before as after.
Before, the request that a worker had just read ran at once and the queued ones waited behind every fresh one, so half the requests took 0.3 ms and the last hundredth up to 280 ms; now each waits for its turn, so the p50 is near that mean and the p99 a few times it.
The rate on `/health` was 8% lower after, 85,317/s against 94,782/s in the middle runs, which is within the noise above but in all three pairs, and may be the ring's lock taken once more for each request; on `/api/todos` the two are within the noise.
With one stream on each connection a request never waits for another of its connection's, so the two are the same.

## HTTP/2 answers written outside the connection's lock (#69)

Measured on 21 December 2026 from 05:20 to 05:24, on the 8-core machine of "Release and dev builds of the server (#57)" below, after a reboot, while another session measured its own server: the load average was 14 to 35 through the runs.
The two programs were `example-todo` built by `bazel build --config=release //example-todo:todo` at `c099fa7` (before) and with #69's change on it (after); the client was `keratine-core/bench:load` built with `--config=release`, the same binary for both, with `/health 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on a fresh SQLite file, the server and the client both pinned to processors 0 to 5 (`taskset -c 0-5`), after waiting for a second in which the rest of the machine used under one and a half processors; the builds took turns, before, after, after, before, three rounds.
The server's processor time for each request is from `/proc/PID/stat`, read as each protocol's load ended.

| Round | Before, HTTP/2 x10 | After, HTTP/2 x10 |
|---|---|---|
| 1 | 79,086/s, p99 15.84 ms; 112,435/s, p99 9.69 ms | 120,219/s, p99 9.77 ms; 125,202/s, p99 9.15 ms |
| 2 | 110,858/s, p99 9.98 ms; 126,447/s, p99 8.66 ms | 140,292/s, p99 7.74 ms; 132,117/s, p99 9.03 ms |
| 3 | 112,397/s, p99 10.88 ms; 125,474/s, p99 8.93 ms | 141,454/s, p99 7.93 ms; 141,101/s, p99 7.84 ms |
| Mean | 111,116/s; 31.3 to 32.9 µs of the server's processor a request | 133,398/s; 28.2 to 29.0 µs a request |

Every after answered more than both befores of its round, 20% more on the mean, with the p99 a little shorter, and the server spent 12% less processor time on each HTTP/2 request.
HTTP/1.1, which the change doesn't touch, was the same in both: a mean of 165,051/s before and 162,548/s after, 19.0 to 21.2 µs a request.
Every one of the 17.2 million requests got a 200, and no server logged an error.

An earlier set, from 05:01 to 05:04 on the same day, before the reboot, compared the change on `9892b1d` with `9892b1d` the same way at a load average of 37 to 54, while another session's load ran beside it in some runs: over HTTP/2 the runs whose HTTP/1.1 kept above 180,000/s answered 187,734 to 209,519/s before, a mean of 203,801/s, and 221,263 to 229,580/s after, a mean of 225,482/s, with the p99 at 5.47 to 6.14 ms before and 4.96 to 5.15 ms after; the server spent 19.1 to 20.9 µs on each HTTP/2 request before and 15.4 to 17.7 µs after.

Rattle's tracer, as #57 took it, on the server on processors 0 to 3 and the client on 4 and 5, 3 seconds a protocol, with each lock wait charged to the function it sat in ("Answers written outside the connection's lock (#69)" in `decisions/http2-server.md` says how), four traces of each build in turn from 05:25 at a load average of 3 to 35:

| | Before | After |
|---|---|---|
| Waits in `answer`, the connection's lock | 600, 2,259, 942 and 824 ms | 3,566, 1,040, 2,646 and 239 ms |
| Waits in `H2Conn::armed`, the connection's lock | 583, 993, 662 and 633 ms | 146, 95, 118 and 47 ms |
| Waits for the ring's lock | 16.4, 15.5, 16.6 and 16.1 s | 15.3, 16.9, 14.8 and 16.8 s |
| All waits | 18.7, 19.8, 19.0 and 18.2 s | 20.1, 18.9, 18.7 and 17.8 s |
| `answer`'s time a call | 24.6, 30.3, 25.2 and 24.7 µs | 34.3, 23.9, 30.6 and 21.7 µs |
| Writes to the socket | one an answer | 334,439 for 335,561 answers, and the like |
| `epoll_ctl` to arm a connection again, both protocols | 731,795 to 749,133 | 372,373 to 411,236 |

Traced, the two answered about the same, 111,854 to 124,186/s over HTTP/2, the probes on the new functions costing what the change saved.
So the lock waits that the traces see are the ring's, before and after, and the connection's are a fifth or less of them; the gain is the system calls that no longer run under the lock, and the `epoll_ctl` that an answer no longer makes.

## The ring's lock taken once a job (#93)

Measured on 21 December 2026 from 09:48 to 10:47, on the 8-core machine of "Release and dev builds of the server (#57)" below, while other sessions built and measured beside it: the load average was 16 to 60 through the runs, and in 19 of the 32 runs the rest of the machine didn't fall under two busy processors within 120 s of waiting.
The two programs were `example-todo` built by `bazel build --config=release //example-todo:todo` at `5b93e42` (before) and with #93's change on it (after); the client was `keratine-core/bench:load` built with `--config=release` at `5b93e42`, the same binary for both, with `/health 5 50 10`, and the runs were made as in "HTTP/2 answers written outside the connection's lock (#69)" above: a new server for each run, both pinned to processors 0 to 5, the builds taking turns before, after, after, before, six rounds.

Rattle's tracer first, as #69 took it, on the server on processors 0 to 3 and the client on 4 and 5, 3 seconds a protocol, each lock wait charged to the function it sat in; the ring's are those in `take_or_refuse`, `serve` and the workers' own loop, where O3 inlined `take_turn`, `job_done`, `take_job` and `take_waiting_job`, and, after the change, those in `enqueue` and `next_job`, which O3 no longer inlined, though `enqueue`'s are for a connection's queue's lock.
Four traces of each build in turn, from 09:48:

| | Before | After |
|---|---|---|
| Load average at the start | 18.1, 21.5, 18.6 and 35.4 | 31.0, 21.9, 59.0 and 45.1 |
| HTTP/2 rate, traced | 123,816, 64,748, 96,228 and 52,224/s | 78,132, 72,273, 53,210 and 118,803/s |
| Waits for the ring's lock | 16.9, 8.0, 11.4 and 15.3 s | 3.4, 2.3, 2.0 and 3.3 s |
| The same for each HTTP/2 request | 46, 41, 39 and 98 µs | 15, 10, 13 and 9 µs |
| Waits in `answer`, the connection's lock | 0.5, 6.5, 0.3 and 0.9 s | 5.7, 9.5, 2.1 and 7.0 s |
| All waits | 18.4, 20.6, 12.3 and 17.9 s | 12.1, 14.9, 7.0 and 12.8 s |
| The ring's share of them | 92%, 39%, 93% and 86% | 29%, 15%, 29% and 26% |

So the ring's waits fell to about a fifth of what they were, 2.8 s a trace against 12.9 s on the mean, and each trace after had fewer than half of the least of the befores; some moved to the connection's lock in `answer`, which workers that no longer queue at the ring reach sooner, and the waits together fell by about a third on the mean, 11.7 s against 17.3 s.
In the after build O3 inlined the workers' loop into its thread's closure, so its phase is `thread` where it was `worker`, and its waits are counted under that name.

Untraced, the rate over HTTP/2, with its p99 and the server's processor time for each request from `/proc/PID/stat`:

| Round | Before | After |
|---|---|---|
| 1 | 56,775/s, p99 26.46 ms, 22.8 µs; 56,385/s, p99 24.92 ms, 30.4 µs | 67,649/s, p99 18.93 ms, 28.7 µs; 104,437/s, p99 12.54 ms, 26.5 µs |
| 2 | 49,398/s, p99 31.40 ms, 32.3 µs; 95,127/s, p99 18.69 ms, 27.3 µs | 71,696/s, p99 19.44 ms, 26.7 µs; 105,288/s, p99 12.19 ms, 27.5 µs |
| 3 | 141,146/s, p99 7.79 ms, 28.3 µs; 112,376/s, p99 11.77 ms, 25.5 µs | 115,679/s, p99 11.35 ms, 27.5 µs; 77,696/s, p99 17.64 ms, 25.1 µs |
| 4 | 73,051/s, p99 19.34 ms, 26.3 µs; 137,667/s, p99 8.04 ms, 28.7 µs | 137,664/s, p99 8.20 ms, 26.3 µs; 140,373/s, p99 7.85 ms, 28.1 µs |
| 5 | 139,074/s, p99 8.00 ms, 28.9 µs; 97,404/s, p99 14.56 ms, 24.7 µs | 143,500/s, p99 7.49 ms, 27.5 µs; 142,863/s, p99 7.23 ms, 28.2 µs |
| 6 | 43,371/s, p99 32.92 ms, 34.2 µs; 77,820/s, p99 18.82 ms, 28.6 µs | 39,533/s, p99 37.21 ms, 32.8 µs; 47,715/s, p99 31.13 ms, 30.8 µs |
| Mean | 89,966/s; 28.2 µs a request | 99,508/s; 28.0 µs a request |

The after runs answered 11% more on the mean, but HTTP/1.1 in the same runs, which the change doesn't touch, answered 12% more too, 136,293/s against 121,564/s, so the difference is the machine's other work.
In the quiet minutes from 10:36:52 to 10:38:10, the end of round 4 and the start of round 5, the befores answered 137,667 and 139,074/s with a p99 of 8.04 and 8.00 ms and the afters 137,664 to 143,500/s with a p99 of 7.23 to 8.20 ms, and the server's processor time for each request was the same in both, about 28 µs.
So taking the ring once a job, with no system call under it, took away most of its waits without changing the rate: the waits were sleeps that other runnable workers filled, not processor time.
Every one of the 30.2 million requests, traced and untraced, HTTP/1.1's included, got a 200, and no server logged an error.

## HTTPS: handshakes and kept-alive requests (#39)

Measured on 20 December 2026 on the same 8-core machine, with `example-todo` built by `bazel build //example-todo:todo` (a dev build, not O3) with its default 32 workers, SQLite in a fresh file, and `--cert` and `--key` for the P-256 certificate that `keratine-tls/README.md` makes.
The client was `bazel run //keratine-tls/bench:load -- ca.pem 127.0.0.1:18080 localhost:18443 /health 10 50`: 10 seconds each, with 50 threads, in cleartext on kept-alive connections, then over TLS 1.3 on kept-alive connections, then over TLS with a new connection, and so a full handshake, for each request, all with `kera-tls`'s client on the same machine.
The machine was shared with other sessions' builds: the load average was 25 when the first run began, 36 between the runs and 45 at the end, so the figures are a floor and vary by a tenth between the two runs.

| `GET /health` | First run | Second run |
|---|---|---|
| Cleartext, kept alive | 67,304/s, p50 0.20 ms, p99 15.3 ms | 71,783/s, p50 0.19 ms, p99 13.5 ms |
| TLS 1.3, kept alive | 45,996/s, p50 0.30 ms, p99 21.8 ms | 40,642/s, p50 0.33 ms, p99 25.5 ms |
| TLS 1.3, a handshake each | 1,391/s, p50 32.0 ms, p99 119.6 ms | 1,585/s, p50 27.2 ms, p99 119.3 ms |

Every request got a 200.
Over kept-alive connections TLS costs about a third of the rate, for a request that the server answers in a fraction of a millisecond: each request and response is a record, sealed and opened with AES-128-GCM, and the 50 client threads do the same work on the same cores.
A handshake each is about 1,500 a second, with the client's key exchange, ECDSA verification and chain check on the same cores as the server's.

The server's own cost of a handshake: `openssl s_time -connect 127.0.0.1:18443 -new -time 10` made 2,238 handshakes, one at a time, while the server's process took 4.61 seconds of CPU time by `/proc/PID/stat`, so about 2.1 ms of one core each in this dev build, for the X25519 exchange, the P-256 signature of CertificateVerify, the key schedule and the records.
That is about 480 handshakes a second on one core, and what a flood of handshakes can take of the machine: `notes/decisions/https.md` ("HTTPS: TLS from a crate beside the server (#39)") says what bounds it.

## HTTPS over HTTP/2 (#95)

Measured on 21 December 2026 from 09:34 to 09:39, on the 8-core machine of "Release and dev builds of the server (#57)" below, which was shared with other sessions' builds and load tests the whole time: the load average was between 33 and 50 through the runs, so a rate moved by up to two and a half times from one run to the next, and the server's processor time for each request is the steadier measure.
The server was `example-todo` at `d2f9aa5` built by `bazel build --config=release //example-todo:todo`, with `--cert` and `--key` for the P-256 certificate that `keratine-tls/README.md` makes; each run started a new one with its defaults on processors 0 to 3 (`taskset -c 0-3`, so 16 workers in 4 shards), `http2` on in cleartext and `h2` offered by ALPN over TLS, its request log on, and SQLite in a fresh directory on `/dev/shm`.
The clients were `keratine-tls/bench:load` and `keratine-core/bench:load`, both built with `--config=release`, on processors 4 to 7, with `/health 5 50 10`: 5 seconds a protocol, on 50 kept-alive connections, and over HTTP/2 with 10 streams open on each.
The TLS bench ran HTTP/1.1 in cleartext and over TLS 1.3, then HTTP/2 in cleartext with prior knowledge and over TLS 1.3 with `h2` chosen by ALPN, then a handshake for each request; the cleartext bench ran HTTP/1.1 and HTTP/2; the two took turns, six runs each.
Each cell gives the rate, the p99, and the server's processor time for each request, user and system together, from `/proc/PID/stat` read as each protocol's line was printed; the load average is the one-minute figure through the run.

| Run at | Bench | HTTP/1.1, cleartext | HTTP/1.1, TLS 1.3 | HTTP/2 x10, cleartext | HTTP/2 x10, TLS 1.3 | A handshake each | Load average |
|---|---|---|---|---|---|---|---|
| 09:34:11 | core | 93,578/s, p99 5.98 ms, 17.8 µs | | 70,851/s, p99 19.25 ms, 18.8 µs | | | 33 to 38 |
| 09:34:25 | tls | 92,382/s, p99 6.02 ms, 17.4 µs | 62,580/s, p99 7.45 ms, 26.4 µs | 75,792/s, p99 17.35 ms, 18.8 µs | 47,589/s, p99 27.58 ms, 28.3 µs | 1,708/s | 38 to 46 |
| 09:34:55 | tls | 105,799/s, p99 5.26 ms, 17.5 µs | 66,357/s, p99 7.01 ms, 26.9 µs | 68,867/s, p99 20.30 ms, 18.7 µs | 50,344/s, p99 27.44 ms, 28.0 µs | 2,013/s | 44 to 50 |
| 09:35:24 | core | 90,181/s, p99 5.71 ms, 18.7 µs | | 85,600/s, p99 15.03 ms, 19.1 µs | | | 48 to 50 |
| 09:35:38 | core | 112,551/s, p99 3.87 ms, 19.1 µs | | 105,552/s, p99 12.56 ms, 18.9 µs | | | 48 to 50 |
| 09:35:52 | tls | 104,945/s, p99 5.27 ms, 18.0 µs | 72,879/s, p99 5.86 ms, 26.8 µs | 126,021/s, p99 9.57 ms, 18.9 µs | 80,954/s, p99 18.95 ms, 28.1 µs | 3,112/s | 45 to 48 |
| 09:36:48 | tls | 93,336/s, p99 5.74 ms, 17.8 µs | 59,188/s, p99 7.35 ms, 27.6 µs | 64,185/s, p99 21.44 ms, 19.4 µs | 33,278/s, p99 37.84 ms, 29.4 µs | 1,354/s | 34 to 49 |
| 09:37:18 | core | 99,729/s, p99 5.57 ms, 17.7 µs | | 112,662/s, p99 13.91 ms, 19.2 µs | | | 48 to 49 |
| 09:37:31 | core | 146,458/s, p99 3.46 ms, 18.0 µs | | 102,778/s, p99 12.82 ms, 18.2 µs | | | 42 to 45 |
| 09:37:45 | tls | 106,362/s, p99 4.94 ms, 17.0 µs | 78,528/s, p99 5.53 ms, 25.8 µs | 92,499/s, p99 15.67 ms, 17.9 µs | 58,103/s, p99 25.92 ms, 27.9 µs | 2,283/s | 40 to 46 |
| 09:38:14 | tls | 114,177/s, p99 3.83 ms, 20.2 µs | 96,192/s, p99 3.89 ms, 28.4 µs | 137,556/s, p99 9.85 ms, 19.4 µs | 81,393/s, p99 15.30 ms, 26.9 µs | 2,912/s | 44 to 47 |
| 09:38:43 | core | 118,083/s, p99 4.14 ms, 18.5 µs | | 136,195/s, p99 8.89 ms, 19.1 µs | | | 46 to 50 |

Over HTTP/2 with 10 streams on 50 connections, HTTPS answered a mean of 58,610/s over the six runs, from 33,278 to 81,393/s, with the p50 at 5.2 to 13.6 ms and the p99 at 15.3 to 37.8 ms; HTTP/2 in cleartext answered a mean of 94,153/s in the same runs and 102,273/s in the cleartext bench's, so HTTPS kept 52 to 73% of cleartext's rate in each run, 62% on the mean.
Over HTTP/1.1 the same runs kept 71% of cleartext's rate over TLS, a mean of 72,621/s against 102,834/s, and a handshake for each request gave a mean of 2,230/s.
Every one of the 16,284,532 requests got a 200, every TLS connection of the HTTP/2 runs chose `h2`, since the bench counts one that doesn't as failed, and no server wrote an error; in the run at 09:34:55 the request log's `Async` queue filled and dropped 788 records, as its policy is.

The server's own cost is steadier than the rates: 26.9 to 29.4 µs a request over HTTP/2 and TLS, against 17.9 to 19.4 µs over HTTP/2 in cleartext and 25.8 to 28.4 µs over HTTP/1.1 and TLS, so TLS adds about 9 µs a request whichever protocol it carries, for the records that it opens and seals, and HTTP/2 over TLS costs the server about what HTTP/1.1 over TLS does.
A handshake and its request took 946 to 1,011 µs of the server's processor at O3, about half of the 2.1 ms that #39's dev build took for a handshake.
The client took 31 to 42 µs of its own processor time a request over HTTP/2 and TLS in the second three TLS runs, against 20 to 23 µs in cleartext, so at 81,000/s it used about two and a half of its four processors and the server about two and a quarter of its four; with the machine's other work on all eight, neither side's processors were its own, and the rates are a floor.

## Batches on a libSQL server

Measured on 20 December 2026 for #50, on the same machine, shared with other builds, against `sqld` 0.24.33 in a container on the loopback, over plain HTTP, by `bazel run //keratine-libsql:live_check`.

| Rows of `INSERT … VALUES (?, ?)` | Time |
|---|---|
| 200, one `execute` each | 0.85 to 1.0 s |
| 2,500, `execute_many`, outside a transaction | 3.4 to 4.6 s |
| 2,500, `execute_many`, in one transaction | 76 to 88 ms |

`execute_many` sent a thousand rows as the steps of one Hrana `batch`, as it still does in a transaction (#225), and outside a transaction each step commits by itself, which is where its time goes: the same rows took a fortieth of it in a transaction, so a job that writes many rows runs its batch in one.

## Request logging from a thread of its own (#58)

Measured on 20 December 2026 on the same 8-core machine, shared with other sessions' builds, with `example-todo` built at O3 by a `rattle_binary` with `o3 = True` beside `todo`, kept out of the repository, and its default 32 workers, SQLite in a fresh file holding three todos.
The client was `bazel run //keratine-core/bench:load -- 127.0.0.1:PORT /api/todos 5 50 1`: 5 seconds over HTTP/1.1, then 5 over HTTP/2 with one stream, on 50 kept-alive connections.
Each run started a new server, with its standard error sent to a file; the three ways ran in turn, and the turn twice.
The load average was 14 when the first run began and 24 when the last did.

| `GET /api/todos` | HTTP/1.1, first | HTTP/1.1, second | HTTP/2, first | HTTP/2, second |
|---|---|---|---|---|
| `log_requests`, console and file written by the worker | 78,638/s | 79,401/s | 73,530/s | 73,516/s |
| `log_requests`, console and file each through `Async` | 91,039/s | 91,359/s | 81,832/s | 81,766/s |
| No request log, `TODO_LOG=warn`, the `Async` build | 103,114/s | 103,479/s | 92,128/s | 92,015/s |

Every request got a 200, and with `Async` every one has its line in the file and on standard error: no record was dropped at the default 8,192.
The p50 of HTTP/1.1 was 0.27 ms written by the worker, 0.22 ms through `Async` and 0.19 to 0.20 ms with no request log, and the p99 was 7.3 to 8.3 ms in every run.
Written by the worker, the request log cost about a quarter of the rate, as #58 measured; through `Async` it costs about an eighth.
What is left is the copy of each record into each queue, and the writers' own work, two lines a request laid out and written at about 180,000 lines a second, on cores that the workers and the client already fill.

## The request log's wakes (#70)

Measured on 21 December 2026 from 03:53 to 03:58 on the same 8-core machine as #57's runs, with other sessions' builds running throughout: the load average was 22 when the first run began and 65 when the last ended, and processors 6 and 7 were left to another session.
The two programs were `example-todo` built by `bazel build --config=release //example-todo:todo` at `175b939` (before) and with this change (after), and the client `keratine-core/bench:load` built the same way, with `/health 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults, its request log on and written through `Async` to standard error, sent to a file, and to its rolling file, both on a `tmpfs`; before and after took turns, the order turned round each round, four rounds a layout.
Every request got a 200.

With the server on processors 0 to 3 (16 workers) and the client on 4 and 5, from 03:55 with the load average at 28 to 60:

| `GET /health` | Before | After |
|---|---|---|
| HTTP/1.1 | 115,235, 105,772, 106,866 and 101,107/s; mean 107,245/s | 114,541, 105,552, 109,889 and 100,428/s; mean 107,603/s |
| HTTP/2 x10 | 142,530, 152,424, 176,749 and 138,468/s; mean 152,543/s | 167,797, 149,073, 170,473 and 143,101/s; mean 157,611/s |
| The server's processor time a request | 21.3 to 21.8 µs; mean 21.4 µs | 17.8 to 18.4 µs; mean 18.1 µs |

No record was dropped in these runs, and HTTP/1.1's rate was the client's, on its two processors, in both.

With the server and the client both on processors 0 to 5 (24 workers), from 03:56 with the load average at 54 to 56:

| `GET /health` | Before | After |
|---|---|---|
| HTTP/1.1 | 172,987, 227,393, 191,675 and 209,137/s; mean 200,298/s | 193,441, 226,562, 210,649 and 213,566/s; mean 211,055/s |
| HTTP/2 x10 | 118,223, 137,725, 149,720 and 161,497/s; mean 141,791/s | 161,422, 177,907, 157,742 and 160,190/s; mean 164,315/s |
| The server's processor time a request | 18.9 to 21.4 µs; mean 20.1 µs | 17.8 to 19.4 µs; mean 18.4 µs |

Here the writers shared their processors with the client and the workers, and both programs dropped records in three of four runs, up to 114,185 before and 114,987 after, as `WhenFull::DropBelow(Level::Warn)` does where the writer can't keep up.

Rattle's tracer, with a zone on each function of `kera_log` and `keratine::server`, as #57 took it, on the server on 0 to 3 and the client on 4 and 5, 3 seconds a protocol, two runs each in turn from 03:54 with the load average at 22 to 32:

| Traced, `GET /health` | Before | After |
|---|---|---|
| Requests | 604,459 and 732,321 | 803,434 and 786,072 |
| `Logger::log_with` a request | 8.0 and 5.8 µs | 2.5 and 1.8 µs |
| `Async::append`, two a request, in all | 4,507 and 3,906 ms | 1,735 and 1,126 ms |
| Futex wakes (`_wake`) of the whole server | 371,876 and 461,854 | 46,282 and 32,466 |
| `write` calls, the writers' | 352,889 and 431,103 | 1,186 and 1,167 |

So the server's futex wakes, its own included, came to one for each 35 to 48 appends at most, from about one in three, and the writers made one `write` for each 1,350 records, one each 10 ms, from one for each 3.4.
`log_with` took a third of its time before, measured beside it, and under half of #57's 5.1 µs on a quiet machine.

`perf record -F 999 --call-graph lbr`, as #57 took it, on the same layout, two runs each:

| Share of the server's samples, `GET /health` | Before | After |
|---|---|---|
| Under the workers' `Logger::log_with` | 9.2% and 7.5% | 3.2% and 3.4% |
| The writers' thread, `kera_log::asynchronous::run` | 15.9% and 12.3% | 5.7% and 5.3% |

Before, a third of `log_with`'s samples were in the kernel, where the wakes are spent, and `to_string` on each of the record's texts went through the formatter; after, its samples are the copy, its allocations and the queue's lock, 10 to 12% of them spinning for it.
`notes/decisions/logging.md` ("When the writer wakes, and how long a record waits (#70)") has the design.

## The request log's queues (#82)

Measured on 21 December 2026 from 10:01 to 10:14 on the same 8-core machine, with three other sessions' builds and load runs throughout: the load average was 26 when the first run began and between 26 and 66 in every run, so every figure below is from a busy machine.
Four programs, each `example-todo` built by `bazel build --config=release //example-todo:todo`: at `19e573d` (before), with this change (queues), and each of the two with a scratch appender in `main.rs` that hands a record to the console and the file in turn, under one `Async` (one `Async`).
The client was `keratine-core/bench:load` built the same way, with `/health 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
The server ran on processors 0 to 3 (16 workers) and the client on 4 and 5; each run started a new server with its defaults, its request log written through `Async` to standard error, sent to a file, and to its rolling file, both on a `tmpfs`, and the programs took turns, the order turned round each round.
Every request got a 200, and no untraced run dropped a record.
The server's processor time a request is its `utime` and `stime` over the load, from `/proc/PID/stat`, over the requests.

Six rounds of the four, from 10:01 to 10:05:

| `GET /health` | Before | Queues | One `Async` | Queues and one `Async` |
|---|---|---|---|---|
| HTTP/1.1, mean of 6 | 68,086/s | 65,717/s | 69,444/s | 67,556/s |
| HTTP/1.1, range | 41,688 to 81,820/s | 60,051 to 75,456/s | 55,710 to 79,107/s | 57,196 to 77,619/s |
| HTTP/2 x10, mean of 6 | 86,641/s | 86,976/s | 101,724/s | 97,567/s |
| HTTP/2 x10, range | 63,779 to 111,795/s | 67,247 to 126,383/s | 61,010 to 126,797/s | 64,846 to 120,152/s |
| The server's processor time a request | 18.4 to 23.6 µs; mean 20.6 µs | 19.5 to 26.7 µs; mean 22.7 µs | 18.6 to 26.6 µs; mean 23.1 µs | 17.8 to 25.3 µs; mean 21.6 µs |

Eight rounds of before and queues, from 10:10 to 10:13, with the load average at 33 to 64:

| `GET /health` | Before | Queues |
|---|---|---|
| HTTP/1.1, mean of 8 | 70,318/s | 67,183/s |
| HTTP/1.1, range | 46,564 to 82,880/s | 51,013 to 83,447/s |
| HTTP/2 x10, mean of 8 | 90,294/s | 83,326/s |
| HTTP/2 x10, range | 68,271 to 111,847/s | 61,516 to 103,891/s |
| The server's processor time a request | 19.0 to 22.4 µs; mean 20.19 µs | 19.5 to 21.0 µs; mean 20.17 µs |

The rates' spread between runs of one program, a third or more, is far larger than any difference between the programs, and the processor time a request is the same, so on `/health` the queues, one `Async` and both changed nothing that this machine could show.

Rattle's tracer, with a zone on each function of `kera_log`, on the same layout, 3 seconds a protocol, the programs taking turns, from 10:05 to 10:14 with the load average at 42 to 64; `log_with` and `Async::append` are their zones' total time, which counts the time a thread waited or was descheduled inside them, over the requests:

| Traced, `GET /health` | Before | Queues | One `Async` | Queues and one `Async` |
|---|---|---|---|---|
| `Logger::log_with` a request, runs taking turns | 6.34, 5.86, 2.73, 7.68, 11.98 and 6.54 µs | 1.79, 1.67, 1.68, 1.66, 1.80 and 1.94 µs | 3.98, 5.88 and 3.15 µs | 1.11, 1.14 and 1.16 µs |
| `Async::append`, both, a request | 5.45, 5.16, 2.00, 6.88, 11.09 and 5.62 µs | 0.88, 0.91, 0.98, 0.89, 0.98 and 1.12 µs | 3.26, 5.20 and 2.53 µs | 0.44, 0.53 and 0.41 µs |

One traced run with the queues dropped 1,302 records, where the traced writers, slowed by their probes, shared four processors with 16 workers at a load average of 54; no other run dropped any.

Then four shorter runs, 1 second a protocol, before and queues in turn from 10:08 to 10:09 with the load average at 32 to 36, each with `tracer json` and a script that charged each `os::lock::contend` zone to the `Async::append` zone around it on its thread, as #69 charged them:

| Traced, `GET /health` | Before | Queues |
|---|---|---|
| `Logger::log_with` a request | 3.16 and 5.90 µs | 1.60 and 1.64 µs |
| Lock waits inside `Async::append` | 678 waits, 194 ms; 397 waits, 505 ms | 30 waits, 1.3 ms; 16 waits, 0.2 ms |
| The same, a request | 1.53 and 4.36 µs | 0.009 and 0.002 µs |

Before, the waits were few and long, 0.3 to 1.3 ms each: a worker descheduled while it held an `Async`'s one lock, on a machine this busy, held up every worker that logged.
With a queue for each thread, `log_with` took 1.6 to 1.9 µs a request in every traced run, against 2.7 to 12.0 µs before, and one `Async` over both appenders took it to about 1.1 µs; over the shared queue, one `Async` changed nothing beyond the noise, as #58 found.
`notes/decisions/logging.md` ("A queue for each thread that logs (#82)") has the design, and why one `Async` over both is left for a change of its own.

## Text copied with `String::from` in place of `to_string` (#83)

Measured on 21 December 2026 from 10:53 to 10:58 on the same 8-core machine, with other sessions' builds and load runs throughout: the load average was between 58 and 160 in every run, so every time below is from a very busy machine.
Two programs, each `example-todo` built by `bazel build --config=release //example-todo:todo`: at `fce8196` (before), and with every `to_string()` on a `&str` in `keratine-core`, `kera-log`, `kera-json`, `keratine-db`, the drivers and `keratine-otel` made a `String::from` (after).
The client was `keratine-core/bench:load` built the same way, with `/health 5 50 10` and six fields that a browser sends (`User-Agent`, `Accept`, `Accept-Language`, `Cookie`, `Referer` and `Cache-Control`) added with `-H`, since each field of a request is copied into its `Headers` with two such calls.
The server ran on processors 0 to 3 (16 workers) and the client on 4 and 5, each run with a new server with its defaults and its request log on a `tmpfs`, the two programs taking turns, the order turned round each round; every request got a 200.

Rattle's tracer, with a zone on each function of `keratine::headers` and a `count` probe on every copy of `Formatter::pad` and of `alloc::vec::buffer::resize_or_abort`, which a growing buffer calls, 3 seconds a protocol, four runs of each in turn from 10:53 to 10:55 with the load average at 69 to 150:

| Traced, `GET /health` with six fields | Before | After |
|---|---|---|
| `Formatter::pad` calls a request | 47.02 to 47.09 | 21.50 to 21.90 |
| `resize_or_abort` calls a request | 93.07 to 93.66 | 67.20 to 69.32 |
| `Headers::set`, three a request, a call | 2.00, 0.39, 0.24 and 0.35 µs | 0.20, 0.10, 0.11 and 0.16 µs |
| `Headers::add` a call | 1.74, 0.32, 0.24 and 0.24 µs | 0.27, 0.06, 0.07 and 0.07 µs |
| The server's processor time a request | 32.5, 25.6, 27.6 and 26.8 µs | 27.8, 24.6, 25.5 and 24.5 µs |

The counts don't depend on the machine's load: the same program gave the same count a request in every run, to within the mix of HTTP/1.1 and HTTP/2, so 25 calls of the formatter and about 25 growths of a buffer are gone from each request.
At O3 the machine code of `Headers::add` had three calls of `Formatter::pad` before and has two of the allocator after, with the copy inlined, which made it 1,074 bytes from 479.
The times of a call fell to between a fifth and a half, but its runs spread as far, and the remaining 21.5 calls of `pad` a request come from `format!` and other `Display` types, which this change didn't touch.

Untraced, 5 seconds a protocol, six rounds of the two from 10:55 to 10:58 with the load average at 58 to 160:

| `GET /health` with six fields | Before | After |
|---|---|---|
| HTTP/1.1, mean of 6 | 37,641/s | 32,210/s |
| HTTP/1.1, range | 15,062 to 77,995/s | 22,558 to 45,311/s |
| HTTP/2 x10, mean of 6 | 28,344/s | 29,660/s |
| HTTP/2 x10, range | 14,940 to 44,782/s | 13,795 to 42,578/s |
| The server's processor time a request | 22.2 to 27.0 µs; mean 24.6 µs | 22.8 to 25.1 µs; mean 23.9 µs |

On a machine this busy the rates spread by a factor of five between runs of one program, and the processor time a request by a fifth, so the 0.7 µs between the means is inside the noise; what this run shows is the formatter's calls gone, not a rate.

## Workers past the core count, and shards (#59)

Measured on 20 December 2026 on the same 8-core machine, shared with other sessions' builds, with `example-todo` built by `bazel build //example-todo:todo` (a dev build, not O3): before, at `8c36a96`, with one `epoll` set and one table for every worker, and after, with the shards of "Shards of workers, and how many (#59)" in `decisions/workers.md`; nothing else differed.
Each run started a new server with `--workers N`, its request log on and written to files through `Async`, and three todos, in a fresh SQLite file or in MySQL 8.4 in Docker on the loopback (`skills/live-check/scripts/servers.sh up mysql`, the table dropped before each run), with the default pool of 10 connections.
The client was `keratine-core/bench:load` with `PATH 5 50 1`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 with one stream on each.
Before and after took turns at each count, and twice, the second time in the other order, from 19:30 to 19:41; the load average was 15 when the runs began, and between 20 and 55 during them, so a rate moves by a quarter or more from run to run, and the two runs in a cell are the two rounds.

`GET /health`, HTTP/1.1:

| Workers | Before | After |
|---|---|---|
| 8 | 185,780/s and 174,480/s; p99 1.62 and 1.81 ms | 192,369/s and 210,807/s; p99 1.68 and 1.62 ms |
| 16 | 193,878/s and 136,682/s; p99 2.15 and 3.18 ms | 209,311/s and 203,023/s; p99 2.38 and 2.45 ms |
| 32 | 207,951/s and 148,697/s; p99 1.78 and 2.90 ms | 243,731/s and 165,229/s; p99 1.06 and 2.58 ms |
| 64 | 98,805/s and 72,455/s; p99 4.41 and 7.31 ms | 286,816/s and 192,802/s; p99 0.87 and 2.08 ms |
| 128 | 98,595/s and 72,498/s; p99 4.76 and 7.46 ms | 223,715/s and 172,296/s; p99 1.63 and 2.14 ms |

`GET /api/todos` on SQLite, HTTP/1.1:

| Workers | Before | After |
|---|---|---|
| 8 | 110,088/s and 111,314/s; p99 2.32 and 2.30 ms | 126,505/s and 106,652/s; p99 2.04 and 2.77 ms |
| 16 | 113,338/s and 106,379/s; p99 3.40 and 3.80 ms | 122,637/s and 115,778/s; p99 3.16 and 3.45 ms |
| 32 | 141,663/s and 84,266/s; p99 5.34 and 9.67 ms | 124,826/s and 99,203/s; p99 3.69 and 4.38 ms |
| 64 | 73,235/s and 56,804/s; p99 6.84 and 9.34 ms | 110,960/s and 101,627/s; p99 5.52 and 5.76 ms |
| 128 | 77,612/s and 60,608/s; p99 5.78 and 7.86 ms | 101,690/s and 75,585/s; p99 6.72 and 9.05 ms |

`GET /api/todos` on MySQL, whose handlers wait on the database, HTTP/1.1:

| Workers | Before | After |
|---|---|---|
| 8 | 37,283/s and 29,768/s; p99 3.30 and 4.41 ms | 32,850/s and 32,824/s; p99 2.82 and 2.77 ms |
| 16 | 30,692/s and 20,110/s; p99 3.85 and 6.55 ms | 35,234/s and 35,025/s; p99 2.87 and 3.12 ms |
| 32 | 39,779/s and 28,442/s; p99 3.45 and 5.19 ms | 42,763/s and 27,368/s; p99 3.12 and 5.46 ms |
| 64 | 35,142/s and 23,845/s; p99 6.23 and 10.77 ms | 26,419/s and 27,991/s; p99 8.38 and 6.50 ms |
| 128 | 28,019/s and 25,146/s; p99 9.23 and 10.58 ms | 31,322/s and 30,096/s; p99 5.76 and 6.05 ms |

Every one of the 55.4 million requests got a 200, HTTP/2's included, and no server logged an error.
HTTP/2 with one stream went the same way: `/health` at 64 workers ran at 125,381/s and 96,051/s before and 153,555/s and 129,454/s after.

Before, `/health` at 64 and 128 workers ran at half the rate of 32 or fewer, with a p99 two to four times as long; after, 64 and 128 workers answered as many as 32, or more, at every count.
`/api/todos` on SQLite fell by a third or more past 32 workers before, and after stayed within the noise of 32 at 64, and a little under it at 128.
On MySQL the rate is bounded by the pool's 10 connections and the round trips to Docker, so every count ran at 25,000 to 43,000/s before and after; the p99 at 128 workers fell from about 10 ms to about 6.

Three more alternating runs of the build after, at 19:43, with the load average from 13 to 36, compared 32 and 64 workers on `/api/todos` alone: 169,231/s, 167,766/s and 148,262/s at 32 against 150,772/s, 124,581/s and 122,247/s at 64 on SQLite, and 47,973/s, 41,453/s and 46,058/s against 39,722/s, 36,748/s and 43,549/s on MySQL.
So with the default pool, 64 workers answered up to a fifth fewer than 32 where every request takes a connection from the pool: 50 requests in hand wait for 10 connections, and with 64 workers all 50 can be in hand at once.
A scratch build with the pool's size from an environment variable, not kept, ran the two in turn twice more at 19:50, with the load average from 14 to 47:

| `GET /api/todos` | 32 workers, pool of 10 | 32 workers, pool of 64 | 64 workers, pool of 10 | 64 workers, pool of 64 |
|---|---|---|---|---|
| SQLite | 121,760/s and 138,306/s | 143,886/s and 125,205/s | 133,003/s and 116,269/s | 157,837/s and 123,846/s |
| MySQL | 37,469/s and 34,050/s | 46,938/s and 41,614/s | 35,552/s and 33,801/s | 48,167/s and 41,609/s |

With a pool as large as the workers, 64 workers answered as many as 32 on both databases, so what is left past the cores is the wait for the pool's connections, in `keratine-db`, not the server's.

How the contention was found, with counters in a scratch build of each server, not kept, since `perf` isn't allowed on the machine (`perf_event_paranoid` is 4): each lock of a table was tried first with `try_lock`, and a failure counted, then taken; how long each was held was timed with `Instant`; and each worker's `epoll_wait` was timed, as a sleep when it took more than 20 µs.
`/proc/PID/task/*/status` gave the voluntary context switches of the server's threads, over the 10 seconds of each run.
`/health`, 50 connections, at a load average of 20 to 38, in turn, twice each:

| | Before, 32 workers | Before, 64 workers | After, 32 workers | After, 64 workers |
|---|---|---|---|---|
| HTTP/1.1 | 186,055/s and 195,461/s | 84,131/s and 97,302/s | 199,454/s and 230,113/s | 225,443/s and 272,629/s |
| Table locks that found it taken | 21% and 25% | 33% and 38% | 1.2% and 1.3% | 0.7% and 1.0% |
| Time a table's lock was held, on average | 0.76 and 0.77 µs | 1.86 and 1.87 µs | 0.98 and 0.95 µs | 0.65 and 0.68 µs |
| Waits on a set that slept | 1.1% and 1.0% | 45% and 47% | 16% and 16% | 37% and 39% |
| Voluntary context switches | 370,850 and 400,079 | 1,699,891 and 1,915,867 | 530,776 and 595,162 | 1,122,895 and 1,400,661 |

Earlier the same evening, at a load average of 9 to 21, the server before the change answered `/health` at 116,046/s with 40 workers, 96,009/s with 48 and 52,028/s with 56, against 50 connections; 64 workers answered 124,851/s against 100 connections and 48,953/s against 25, where 16 workers answered 113,477/s against 25; with the request log off, 16 workers answered 133,242/s and 132,439/s against 25 connections, and 64 answered 59,035/s and 55,664/s.
So the fall came where the workers outnumbered the requests in hand, not where they passed the cores, and the request log had no part in it.

The number of shards, with `KERATINE_SHARDS` read by a scratch build, not kept, at a load average of 21 to 69: at 64 workers, one shard answered `/health` at 91,476/s, two at 129,602/s, four at 194,219/s and eight at 222,632/s; at 128 workers, eight at 198,948/s and 205,641/s, sixteen at 221,367/s and thirty-two at 220,314/s.
So one shard for each processor, the default, takes nearly all of the gain.

## The pool's size, and its handoff (#66)

Measured on 20 December 2026 on the same 8-core machine as #59, shared with other sessions' builds, with `example-todo` built by `bazel build //example-todo:todo`, `/api/todos` loaded as in "Workers past the core count, and shards (#59)": `keratine-core/bench:load` with `PATH 5 50 1`, three todos in a fresh SQLite file or in MySQL 8.4 in Docker on the loopback (a database of its own, the table dropped before each run), the request log on, and the HTTP/1.1 rate counted.

How the pool's time went, with counters in a scratch build of `keratine-db`, not kept, whose pool's size came from an environment variable, from 20:33 to 20:41 at a load average of 12 to 54; each cell is three runs, taken in turn with the other sizes:

| Pool of 10 | SQLite, 32 workers | SQLite, 64 workers | MySQL, 32 workers | MySQL, 64 workers |
|---|---|---|---|---|
| Rate | 167,557, 91,058 and 91,373/s | 160,538, 91,025 and 92,046/s | 28,113, 28,805 and 29,793/s | 28,244, 28,353 and 28,065/s |
| `acquire`s that waited | 8 to 10% | 7 to 10% | 56% | 62% |
| How long one waited, on average | 0.40 to 0.63 ms | 0.62 to 0.90 ms | 1.22 to 1.30 ms | 2.03 to 2.05 ms |
| Woken callers that found no connection | 29% | 24% | 44% | 38% |
| Connections out, on average | 5.5 to 5.7 | 5.1 to 5.4 | 9.1 | 9.0 |
| How long one was out, on average | 37 to 70 µs | 39 to 66 µs | 325 to 340 µs | 340 to 342 µs |
| Returns that found a caller waiting | 79% | 76 to 79% | 100% | 100% |
| How long such a return rested before a caller took it | 25 to 44 µs | 33 to 51 µs | 21 to 22 µs | 26 µs |
| Locks of the pool that found it taken | 5 to 6% | 5% | 3% | 3% |

The rate at other sizes, in the same runs:

| `GET /api/todos` | Pool of 10 | Pool of 16 | Pool of 32 |
|---|---|---|---|
| SQLite, 32 workers | 167,557, 91,058 and 91,373/s | 169,528, 96,856 and 95,226/s | 163,342, 99,908 and 95,515/s |
| SQLite, 64 workers | 160,538, 91,025 and 92,046/s | 149,896, 99,315 and 94,984/s | 139,383, 95,729 and 95,002/s |
| MySQL, 32 workers | 28,113, 28,805 and 29,793/s; p99 4.45 to 5.05 ms | 32,119, 30,883 and 31,682/s | 36,237, 36,313 and 36,045/s; p99 3.05 to 3.20 ms |
| MySQL, 64 workers | 28,244, 28,353 and 28,065/s | 30,293, 31,163 and 30,795/s | 30,141, 34,516 and 34,083/s |

With a pool of 32, a MySQL connection was out 780 µs on average, against 340 with 10, and 26 of the 32 were out; with 64 workers, 9 to 14% of `acquire`s still waited.
Two handoffs were tried in the same build: a queue that gave each returned connection to the longest waiter ran SQLite at 116,080/s against 152,847/s with 32 workers and at 28,617/s against 73,614/s with 64, one run each at 20:26 and 20:27 at a load average of 21 to 47, with every `acquire` waiting; yielding the processor four times before sleeping ran SQLite at 176,649, 98,044 and 98,131/s with 32 workers and 160,816, 98,852 and 101,383/s with 64, with a p99 of 6.5 to 9.5 ms against 4.3 to 6.5 at 64, and MySQL at 28,782, 29,032 and 30,232/s and 28,143, 28,070 and 27,698/s.

Before, at `a237a67`, with the pool of 10, and after, with `PoolConfig::default()` at 32 connections on these 8 processors and `example-todo` passing its workers as the pool's size, so 32 or 64; nothing else differed.
Before and after took turns at each count, the order turned around each round, and 32 and 64 workers ran next to each other, from 20:50 to 21:08; the load average was 1.3 when the runs began and 37 to 84 for most of them, so a rate moved by half or more from run to run, and a cell gives the mean and median of its runs:

| `GET /api/todos`, HTTP/1.1 | Before, 32 workers | Before, 64 workers | After, 32 workers | After, 64 workers |
|---|---|---|---|---|
| SQLite, 10 runs each | mean 88,922/s, median 87,395/s; p99 5.47 ms | mean 100,731/s, median 97,562/s; p99 6.39 ms | mean 88,765/s, median 94,768/s; p99 5.74 ms | mean 102,451/s, median 90,480/s; p99 6.72 ms |
| MySQL, 6 runs before and 16 after | mean 24,534/s, median 18,536/s; p99 12.32 ms | mean 21,829/s, median 22,084/s; p99 13.20 ms | mean 36,614/s, median 33,669/s; p99 5.59 ms | mean 38,093/s, median 36,104/s; p99 7.43 ms |

The p99 is the median of the runs'.
Every one of the 47.4 million requests got a 200, HTTP/2's included, and no server logged an error.

On MySQL every run after answered more than the run before it in the same round at the same count, 12 of 12, by 18 to 220%, and the median p99 fell from 12.3 to 5.6 ms at 32 workers and from 13.2 to 7.4 at 64.
With the pool of 10, 64 workers answered more than 32 in 1 of 6 rounds; after, in 9 of 16, with a mean 4% higher and a median 7% higher, and a p99 a third longer, since all 50 requests in hand are in MySQL at once.
On SQLite the pool was never the bound, and the change made no difference beyond the noise: before and after alike, 64 workers answered at least as many as 32, in 8 and 7 rounds of 10.

## The pool past 16 processors, and a handoff to the woken (#78)

Measured on 21 December 2026 from 10:48 to 11:03 on the same 8-core machine as #66, with `example-todo` built by `bazel build --config=release //example-todo:todo` from `fce8196` with a scratch `keratine-db`, not kept, whose pool's size and handoff came from environment variables and which counted as #66's did.
No machine with 32 processors was at hand, and `docker run --cpus 32` can't give more than the host has, so the server ran with the workers that the default gives on 32 processors, `--workers 128`, on these 8: the runs measure the queue at the pool when the workers outnumber its connections, not a 32-processor machine, whose server would also have 32 shards where this one had 8, and whose database might have processors of its own.
`/api/todos` was loaded with `keratine-core/bench:load` with `PATH 5 200 1`, 200 kept-alive connections so that every worker had a request, for 5 seconds over HTTP/1.1 and then 5 over HTTP/2 with one stream on each, three todos in a table dropped before each run, the request log on.
MySQL 8.4.11 was `servers.sh`'s container, in a database of its own, whose `max_connections` is 151; PostgreSQL 17.12 was a container of its own started with `-c max_connections=300`, since a pool of 128 doesn't fit the default 100.
Three servers took turns, the order turned each round, eight rounds on each database: the pool of 64 that `PoolConfig::default()` gives on 16 processors or more, with the handoff as it is; the same pool where a caller that comes in takes a resting connection only if one is left over the callers that `notify_one` has woken for one and that haven't run yet ("promised" below); and a pool of 128, one connection for each worker, as `example-todo` sizes it.
The load average was 25 to 36 before the runs and 58 to 160 during them, the runs' own 128 workers and 200 client threads included, so the figures are from a machine whose processors were all taken.

| `GET /api/todos`, 128 workers | Pool of 64 | Pool of 64, promised | Pool of 128 |
|---|---|---|---|
| MySQL, HTTP/1.1 | mean 27,676/s, median 27,567/s; p99 49.0 ms | mean 22,178/s, median 22,932/s; p99 46.2 ms | mean 26,460/s, median 26,447/s; p99 32.1 ms |
| MySQL, HTTP/2 x1 | mean 26,323/s, median 26,166/s; p99 49.3 ms | mean 20,940/s, median 21,173/s; p99 46.5 ms | mean 25,192/s, median 25,402/s; p99 34.4 ms |
| PostgreSQL, HTTP/1.1 | mean 27,631/s, median 27,927/s; p99 57.0 ms | mean 25,644/s, median 25,956/s; p99 51.4 ms | mean 30,110/s, median 29,976/s; p99 37.7 ms |
| PostgreSQL, HTTP/2 x1 | mean 26,008/s, median 25,592/s; p99 49.2 ms | mean 24,578/s, median 24,203/s; p99 50.0 ms | mean 27,521/s, median 28,248/s; p99 38.8 ms |
| `acquire`s that waited | 27 to 34%; 24 to 29% | 83 to 95%; 85 to 96% | none |
| How long one waited, on average | 4.5 to 7.6 ms; 5.1 to 6.8 ms | 3.0 to 4.9 ms; 3.0 to 3.6 ms | |
| Wakes that found no connection | 60 to 65%; 59 to 62% | 0 to 1%; 0 to 1% | |
| How long a connection was out, on average | 1.75 to 2.41 ms; 1.68 to 2.20 ms | 1.54 to 2.02 ms; 1.22 to 1.43 ms | 3.16 to 3.86 ms; 2.56 to 3.00 ms |
| The server's processor time a request | 79.7 µs; 86.0 µs | 87.2 µs; 86.8 µs | 81.1 µs; 81.9 µs |

The p99 is the median of the runs'; where a cell has two figures, the first is MySQL's and the second PostgreSQL's, a range over the eight runs, or the median of the server's user and system time from `/proc/PID/stat` over the requests of both protocols.
Every one of the 12.4 million requests got a 200, and no server logged an error.

- **Promised connections lost on both databases.**
  On MySQL they answered 20% fewer requests over each protocol, fewer in 7 of 8 rounds over HTTP/1.1 and in 8 of 8 over HTTP/2; on PostgreSQL 7% and 5% fewer, in 6 of 8 rounds each.
  Nearly every `acquire` waited, since a caller that came while anyone was woken for a connection waited too, and a connection given back rested until the woken worker got a processor, among 128 on 8; a wake almost never came to nothing, and a wait was shorter, but the p99 was 6% and 10% shorter at most, over HTTP/1.1, and no shorter over HTTP/2 on PostgreSQL.
- **A pool of 128 answered no more on MySQL, and 6 to 9% more on PostgreSQL.**
  On MySQL it answered 4% fewer, fewer in 6 of 8 rounds over HTTP/1.1 and 7 of 8 over HTTP/2; on PostgreSQL 9% and 6% more, in 7 and 5 rounds of 8.
  With every worker holding a connection, each was out 3.2 to 3.9 ms on MySQL against 1.8 to 2.4, since the queries that had waited at the pool waited in the database or for a processor instead; what it gained on both was a p99 a fifth to a third shorter.
- **A pool of 128 against PostgreSQL's default `max_connections` fails requests.**
  The same server with a pool of 128, against `servers.sh`'s PostgreSQL, whose limit is the default 100 with 3 kept for superusers, ran twice at 11:02 and 11:03: the load counted 587 and 619 requests that failed, and the server's log held 120 and 277 answers of 500 with `sorry, too many clients already`, PostgreSQL's 53300, from opening a connection past the limit.

## Limits on connections, bodies and waiting requests (#63)

Measured on 20 December 2026 on the same 8-core machine, shared with other sessions' builds, with `example-todo` built by `bazel build //example-todo:todo` (a dev build, not O3): without the limits, at `4db1b48`, and with them at their defaults ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`), which on this machine are 523,264 connections, 7.6 GiB of bodies and 4,096 waiting HTTP/2 requests, so every limit was on and far from its threshold; nothing else differed.
Each run started a new server with its default 32 workers, `http2` on, its request log written through `Async`, and two todos in a fresh SQLite file.
The client was `keratine-core/bench:load` with `PATH 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each, so the HTTP/2 runs kept about 470 requests waiting for the workers, each one counted against `max_queued_requests`.
The two servers took turns, the second round in the other order, with 30 seconds between servers, from 21:21 to 21:24; the load average was between 12 and 20 when each began, much of it the client's own.

| Request | Without the limits | With the limits |
|---|---|---|
| `GET /health`, HTTP/1.1 | 424,398/s and 423,312/s; p99 0.87 and 0.86 ms | 419,179/s and 419,814/s; p99 0.95 and 0.90 ms |
| `GET /health`, HTTP/2 x10 | 303,859/s and 302,365/s; p99 5.46 and 5.44 ms | 299,954/s and 300,849/s; p99 5.57 and 5.45 ms |
| `GET /api/todos`, HTTP/1.1 | 197,198/s and 197,962/s; p99 2.37 and 2.30 ms | 188,883/s and 197,053/s; p99 2.32 and 2.37 ms |
| `GET /api/todos`, HTTP/2 x10 | 137,031/s and 135,861/s; p99 6.22 and 6.06 ms | 135,497/s and 134,051/s; p99 6.10 and 6.25 ms |

No request failed and neither server logged an error.
The rates with the limits were 1% lower on `/health` in each pair, which is within the noise of these runs but in the same direction each time, and the same within the noise on `/api/todos`; the check before each accept doesn't show here, since the connections are kept alive, and a GET takes no room for a body.

Earlier rounds the same evening, at 21:04 and 21:19 with no pause between servers, and at a load average of 45 to 80 in the first, moved by half or more from run to run, the order of the runs mattering more than the build: the first server to run, with the machine cooler, was the faster, whichever it was.

## Waking the poller for a held shard (#68)

Measured on 21 December 2026 from 04:58 to 05:02 on the same 8-core machine, shared with other sessions' builds and load runs, with `example-todo` built by `bazel build --config=release //example-todo:todo` (O3): before, at `9892b1d`, and after, with the wake of "How help starts (#68)" in `decisions/workers.md`; nothing else differed.
Each run started a new server with `--workers 32`, which made 6 shards on the six processors that `taskset -c 0-5` gave it, its request log on and written through `Async`, and three todos in a fresh SQLite file on `/dev/shm`.
The client was `keratine-core/bench:load` built with `--config=release`, on the same six processors, with `PATH 5 50 1`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 with one stream on each, as in #59.
Before and after took turns, after first and the order turned round each round, four rounds; the load average was 13 when the runs began and 28 to 57 for most of them, so a rate moved by half or more from run to run, and each cell lists the four runs in the order they ran.
The processor time is the server's user and system time from `/proc/PID/stat` over a path's 10 seconds, divided by its requests, and the poller's wakes are its thread's voluntary context switches over the same 10 seconds.

| | Before | After |
|---|---|---|
| `GET /health`, HTTP/1.1 | 317,001, 299,013, 163,791 and 349,670/s | 366,276, 158,672, 145,986 and 174,392/s |
| `GET /health`, HTTP/2 x1 | 185,999, 183,911, 113,245 and 204,866/s | 201,833, 111,223, 126,064 and 125,591/s |
| `GET /health`, processor time a request | 14.1, 14.3, 14.8 and 12.8 µs; mean 14.0 | 12.9, 15.5, 15.2 and 14.4 µs; mean 14.5 |
| `GET /health`, the poller's wakes | 10 to 17/s | 65 to 73/s |
| `GET /api/todos`, HTTP/1.1 | 145,665, 68,955, 101,846 and 177,606/s | 152,741, 94,318, 78,000 and 177,152/s |
| `GET /api/todos`, HTTP/2 x1 | 151,175, 78,183, 147,428 and 155,684/s | 149,059, 56,586, 74,833 and 151,214/s |
| `GET /api/todos`, processor time a request | 28.2, 26.6, 26.2 and 25.5 µs; mean 26.6 | 27.9, 24.5, 24.4 and 26.2 µs; mean 25.8 |
| `GET /api/todos`, the poller's wakes | 24 to 36/s | 67 to 70/s |

Every one of the 25.9 million requests got a 200, and no server logged an error.
The rates followed the machine's load more than the build, the slowest of each build's runs coming at a load average of 28 to 56; the best run of each build was within 5% of the other's, and the processor time for each request differed by less than its spread within each build.
#59's figures at 32 workers, from a dev build on all eight processors, were 243,731/s and 165,229/s on `/health` and 124,826/s and 99,203/s on `/api/todos`; these, at O3 on six processors that the client shared, fall in the same range on both sides.

`perf record -N --call-graph lbr -F 999` over 3 seconds of `/health` on HTTP/1.1, with each sample's address looked up with `nm` since `perf`'s own names come from another build with the same build id, gave the poller's thread 1 of 8,614 samples of the server before and 15 of 9,185 after; 7 of the 15 were spinning in `os::lock::contend`, on the shards' table locks that each wake takes twice, and 6 in the kernel.
A first version, which stopped looking at the first look that found no shard held, woke the poller 77 to 105 times a second under the same load and gave it 28 of 13,741 samples, 21 of them spinning; going on looking for 250 ms after a shard was last held brought it to the figures above.

## The poller's deadlines read without a lock (#91)

Measured on 21 December 2026 from 12:22 to 12:25 on the same 8-core machine, shared with other sessions: the load average was 29 when the runs began and 33 to 49 through them.
The two programs were `example-todo` built by `bazel build --config=release //example-todo:todo` (O3): before, at `b04971c`, and after, with the earliest deadline of each shard in an atomic, as "A wake that takes no lock (#91)" in `decisions/workers.md` says; nothing else differed.
The runs were made as in "Waking the poller for a held shard (#68)" above: a new server for each run with `--workers 32`, 6 shards on the six processors that `taskset -c 0-5` gave it, its request log on, and three todos in a fresh SQLite file on `/dev/shm`, and `keratine-core/bench:load` built with `--config=release` on the same processors with `/health 5 50 1`, 5 seconds over HTTP/1.1 on 50 kept-alive connections and 5 over HTTP/2 with one stream on each.
Before and after took turns, after first and the order turned round each round, six rounds, each run waiting until no other session's `load` ran.
`perf` isn't allowed on the machine now (`perf_event_paranoid` is 4), so the poller's cost is its thread's processor time over the 10 seconds from the first field of `/proc/PID/task/TID/schedstat`, in nanoseconds, and its wakes its voluntary context switches; the poller is the fourth thread by id, whose switches rose by 4 a second in the 2 idle seconds before each run, as its sleep of 250 ms does.
The server's processor time is its user and system time from `/proc/PID/stat` over the 10 seconds, divided by the requests of both protocols.

| | Before | After |
|---|---|---|
| `GET /health`, HTTP/1.1 | 142,995, 172,844, 178,096, 172,155, 166,435 and 174,524/s | 172,530, 177,214, 180,678, 175,195, 188,877 and 187,342/s |
| `GET /health`, HTTP/2 x1 | 144,328, 142,015, 137,829, 135,335, 135,855 and 139,321/s | 144,851, 140,782, 143,619, 141,074, 139,671 and 138,860/s |
| The server's processor time a request | 21.9, 21.6, 21.5, 22.5, 22.8 and 21.7 µs; mean 22.0 | 21.6, 21.6, 21.4, 21.8, 21.3 and 20.8 µs; mean 21.4 |
| The poller's processor time in 10 s | 16.4, 22.8, 20.5, 24.0, 31.3 and 24.4 ms; mean 23.2 | 6.2, 11.4, 8.7, 10.2, 9.7 and 6.0 ms; mean 8.7 |
| The poller's wakes | 67.3 to 71.6/s; mean 69.5 | 55.8 to 57.8/s; mean 56.6 |
| The poller's time a wake | 24 to 44 µs | 11 to 20 µs |
| Load average at the start | 33.2, 37.3, 40.8, 40.6, 41.8 and 42.1 | 28.8, 36.4, 39.5, 43.4, 41.9 and 45.3 |

The client counted no failure in any of the 18.9 million requests, and every server exited with status 0 at its SIGTERM.
The poller's processor time fell to about three eighths, every run after below every run before, and it went to sleep about 13 times a second fewer, which fits the waits for a table lock that slept rather than spun, now gone.
The rates and the server's processor time for each request differ by less than their spread within each build: HTTP/1.1 answered 7% more on the mean after, but the before runs ranged from 142,995 to 178,096/s, and HTTP/2 answered the same; the poller's 1.5 ms a second saved is under a thousandth of the six processors' time, too little to show in a rate.

## Release and dev builds of the server (#57)

Measured on 21 December 2026 from 03:12 to 03:21, on the same 8-core machine, an Intel Core Ultra 7 258V whose processors 0 to 3 run at up to 4.8 GHz and 4 to 7 at up to 3.7 GHz, with no other session's build running: the load average was 1.5 at 03:02, before the first runs of the evening, and rose to between 4 and 25 during them, from the runs' own threads; `/proc/stat` less the server's and the client's own time gave the rest of the machine 0 to 20 s of the 82 s of processor time in each 10-second run.
The two programs were `example-todo` at `49938c9` built by `bazel build //example-todo:todo` (the dev build) and `bazel build --config=release //example-todo:todo` (O3, "A release build: `--config=release` (#57)" in `decisions/building.md`); nothing else differed.
The client was `keratine-core/bench:load` built with `--config=release`, the same binary for both, with `PATH 5 50 10`: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each; `POST` sent `'{"title":"load"}'` as its `BODY`, which each answer took as a new todo.
Each run started a new server with its defaults, `http2` on and its request log on and written through `Async`, and two todos in a fresh SQLite file on a `tmpfs`; dev and O3 took turns, the order turned round each round, three rounds.
In the pinned runs, `taskset -c 0-3` put the server on the four fast processors, where it took 16 workers in 4 shards and a pool of 16, since `available_parallelism` counts the processors it may run on, and `taskset -c 4-7` put the client on the others; in the unpinned runs both had all eight, and the server its defaults of 32 workers in 8 shards.

Pinned, the rate of each of the three rounds, and their mean:

| Request | Dev build | O3 build | O3 against dev |
|---|---|---|---|
| `GET /health`, HTTP/1.1 | 256,217, 222,730 and 239,376/s; mean 239,441/s; p99 0.77 to 1.47 ms | 248,328, 241,125 and 247,775/s; mean 245,743/s; p99 0.48 to 0.93 ms | +3% |
| `GET /health`, HTTP/2 x10 | 226,152, 220,579 and 224,575/s; mean 223,769/s; p99 6.41 to 6.75 ms | 289,598, 254,766 and 293,304/s; mean 279,223/s; p99 5.06 to 5.70 ms | +25% |
| `GET /api/todos`, HTTP/1.1 | 156,611, 152,657 and 189,967/s; mean 166,412/s; p99 3.18 to 3.72 ms | 192,981, 200,834 and 222,648/s; mean 205,488/s; p99 2.79 to 3.13 ms | +23% |
| `GET /api/todos`, HTTP/2 x10 | 137,214, 129,869 and 158,368/s; mean 141,817/s; p99 7.45 to 8.70 ms | 171,146, 171,845 and 201,721/s; mean 181,571/s; p99 6.39 to 7.30 ms | +28% |
| `POST /api/todos`, HTTP/1.1 | 22,192, 22,821 and 20,485/s; mean 21,833/s; p99 about 20 ms | 22,957, 32,873 and 22,532/s; mean 26,121/s; p99 about 19 ms | +5% by the median |
| `POST /api/todos`, HTTP/2 x10 | 17,593, 18,521 and 18,957/s; mean 18,357/s; p99 45.5 to 49.4 ms | 19,722, 19,897 and 19,732/s; mean 19,784/s; p99 43.0 to 44.3 ms | +8% |

Unpinned, the means of three rounds: `/health` 273,789/s against 306,522/s over HTTP/1.1 (+12%) and 191,786/s against 247,043/s over HTTP/2 (+29%); `/api/todos` 154,748/s against 181,584/s (+17%) and 121,704/s against 144,974/s (+19%); `POST` 14,913/s against 16,778/s (+13%) and 11,862/s against 12,628/s (+6%), dev first in each pair.
Every one of the 51.7 million requests got a 200 or, for a `POST`, a 201, and no server logged an error; in 6 of the 12 unpinned runs of `GET`s the request log's queue of 8,192 filled, and `Async` dropped up to 33,250 records of a run, as its policy is, where the writer shared all eight processors with 50 client threads and 32 workers.

The server's processor time for each request, from `/proc/PID/stat` over the run, the same in each round to within a tenth:

| Pinned | Dev build, user and system | O3 build, user and system |
|---|---|---|
| `GET /health` | 8.8 and 7.4 µs | 6.1 and 8.0 µs |
| `GET /api/todos` | 16.1 and 7.5 µs | 11.7 and 7.4 µs |
| `POST /api/todos` | 46 and 27 µs | 32 and 26 µs |

So O3 takes a quarter to a third off the server's own code, and nothing off the kernel's, which is more than half of what `/health` costs at O3: a `read`, a `sendto`, an `epoll_wait` and an `epoll_ctl` for each request over HTTP/1.1, and wakeups.
Where the server's four processors were saturated by both builds, as on `/health` over HTTP/1.1, the rate stayed; where its own code was the larger part, as on `/api/todos` and HTTP/2, the rate rose by a quarter.
`POST` gained least: each one writes to SQLite, whose single writer the 16 workers wait for in SQLite's busy handler, which sleeps for milliseconds at a time, so the rate is about 20,000/s and the p99 about 20 ms in both builds.

### Where the time goes, at O3

`perf` wasn't allowed on the machine when the runs began (`perf_event_paranoid` was 4), and `valgrind` wasn't installed, so the first profile came from Rattle's tracer (`tools/tracer/README.md` in Rattle's checkout), which copies an executable with a probe at the entry and exit of each function a list names, and times every call with the processor's clock, with no privilege:

```sh
bazel build @rattle//tools/tracer
tracer instrument todo traced /dev/shm/k57-trace server.txt   # server.txt: `zone keratine::server::serve` and the like
taskset -c 0-3 ./traced --port 18571 --db todo.db & ...           # then the load, then SIGTERM
tracer report /dev/shm/k57-trace 60
```

The list had a zone for each function of the server, `keratine`'s routing, responses and HTTP/2, `kera-h2`, `kera-hpack`, `kera-log`'s appenders, `keratine-db`, the SQLite driver and `example-todo`'s handlers; system calls, waits and contended locks are in every trace.
A probe misses what O3 inlined, so `take_turn`, `job_done` and other small functions have no row, and their time is their caller's.
With about 140 events a request, the traced server ran `/health` at 230,489/s over HTTP/1.1, against about 246,000/s untraced, so the probes cost about a tenth.

`GET /health`, 3 seconds over HTTP/1.1 and 3 over HTTP/2 x10, the server on processors 0 to 3 and the client on 4 to 7, at 03:22 with the load average at 6, 1,332,888 requests; the top rows by a function's own time, without the waits in `epoll_wait` and on condition variables:

| Zone | Calls | Own time | Per request |
|---|---|---|---|
| `sendto`, one for each response | 1,332,938 | 10,318 ms | 7.7 µs |
| `read` of the workers | 1,006,157 | about 1,830 ms | 1.4 µs |
| `os::lock::contend`, spinning before it sleeps | 169,608 | 1,400 ms, and 32,903 ms with the sleeps | |
| futex wakes (`_wake`) | 555,761 | 3,857 ms | 2.9 µs |
| `epoll_ctl` to arm a connection again | 1,650,847 | 1,478 ms | 1.1 µs |
| `kera_log`'s `Pattern::format`, two a request, in the writer thread | 2,665,782 | 1,102 ms | 0.8 µs |
| `Async::append`, two a request | 2,665,782 | 895 ms, and 6,387 ms with what it calls | 4.8 µs in all |
| `write_response`, HTTP/1.1 | 691,468 | 797 ms | 1.2 µs |
| `keratine::date::http_date_now` | 1,332,888 | 650 ms | 0.49 µs |
| `PathPattern::matches`, 8 a request | 10,663,104 | 561 ms | 0.42 µs |
| `clock_gettime`, 6 a request | 8,312,558 | 440 ms | 0.33 µs |

The workers' processor time was 18,781 ms, 14.1 µs a request with the probes.
What stood out:

- **The request log takes about a third of a worker's time on `/health`.**
  `Logger::log_with` took 5.1 µs a request in all, most of it in `Async::append`: a record is copied for each of the two appenders and queued, and a queue that was empty wakes the writer with a futex, which happened for one append in five, at about 7 µs a wake, since the writer keeps up and finds the queue empty again; the writer thread then formats and writes each record.
- **Over HTTP/2, the workers wait for the connection's lock.**
  `keratine::h2::answer` took 31,958 ms over 641,420 answers, 50 µs each, of which about 20 s, what is left after its callees, is waiting for `conn.state`'s lock: `answer` takes it to hand the response to `kera-h2` and then writes the frames to the socket with a `sendto` before letting it go, so with 10 streams a connection, the workers that answer its streams take turns at it.
  The ring of #60 is taken in `take_turn` and `job_done`, which O3 inlined into `take_or_refuse` and `serve`, so the tracer can't separate its waits; `perf` below shows it spinning about as much as the connection's lock.
  So for the question #60 left, both locks are in the way over HTTP/2 at O3, and the longer waits are on the connection's; no O3 build of the code before #60 was measured here; #88 measured one ("The O3 server again, by address (#88)" below).
- **The `Date` header is 0.49 µs a response**, about 3% of `/health`'s cost, and not worth caching for itself.

`GET /api/todos`, at 03:24 with the client on processors 4 and 5 (another session's build had 6 and 7 from then), 838,474 requests: SQLite's `sqlite3_step` took 14,512 ms over 2,515,481 calls, 17 µs a request, and `sqlite3_prepare` 2,706 ms, 3.2 µs a request, since the SQLite driver prepares each statement anew; together they are over half of `App::handle`'s 28,319 ms, and they are C, built with `-O2` in either build, which is why `/api/todos` gains no more than it does.
`kera_json`'s `write` took 740 ms over 9,223,224 calls, 0.9 µs a request.

`POST /api/todos`, the same way, 119,916 requests: `sqlite3_step` took 91,373 ms of the workers' 96,420 busy, while they ran on a processor for 7,267 ms of it, so the workers spend a `POST` asleep in SQLite's busy handler, waiting for the one writer.

`GET /static/style.css`, 1,497 bytes, 3,000 times with `Accept-Encoding: gzip` and 3,000 without, one after another by `curl` over one connection: `keratine_static`'s `serve_path` took 1.7 µs a call, copy and all, and `kera_gzip::gzip` 79 µs a call at O3, so a compressed static file costs about fifteen times what serving it does; `curl` took 1.67 s for the 3,000 compressed and 0.36 s for the others.

### The same, with `perf`

At 03:28, the machine's `perf_event_paranoid` was set to 1, and `perf` 7.0.14 sampled the O3 server at 999 Hz with `perf record -F 999 --call-graph lbr -p PID`, the server on processors 0 to 3 and the client on 4 and 5, 3 seconds a protocol as above.
Rattle's functions resolved by name from the executable's symbols, and SQLite's too; the kernel's didn't, since `kptr_restrict` is 1, so its samples are a share without names.
`-g`, by frame pointers, gave callers that were garbage, since Rattle's code keeps no frame pointer, and `--call-graph dwarf` gave none past the sampled function; `lbr`, the processor's record of the last branches, gave whole user-space chains, with a kernel sample charged to the function that made the system call.

| Share of the server's samples | `GET /health` | `GET /api/todos` |
|---|---|---|
| The kernel | 60% | 46% |
| `os::lock::contend`, spinning | 6.3% | 2.9% |
| The allocator, every function of `heap::` | 6.3% | 6.0% |
| Under the workers' `Logger::log_with` | 9.5% | 6.6% |
| The log writer's thread, `kera_log::asynchronous::run` | 14.5% | 8.9% |
| Under `write_response`, mostly its `sendto` | 16.4% | 13.8% |
| Under `ksq_prepare` (`sqlite3RunParser`, `yy_reduce` and more) | | 12.1% |
| Under `ksq_step` | | 8.3% |
| Under `http_date_now` | 1.8% | 1.4% |
| Under `PathPattern::matches` | 1.2% | 1.4% |
| `kera_hpack`'s `Encoder::find` | 1.7% | 1.1% |

By caller, the spinning in `os::lock::contend` on `/health` was 1.35% under `take_or_refuse` and 1.21% directly under `h2::serve`, where the ring's `take_turn` and `job_done` are inlined, 1.24% under `answer`, the connection's lock, 0.72% under `H2Conn::armed` and 0.58% under `unpark`.
So `perf` agrees with the tracer where both see: the request log takes about a quarter of the server's processor on `/health`, preparing SQLite's statement costs more than running it, and the `Date` header and the router are a percent or two.
These shares came from `perf report`'s names, which #73 later found can come from another executable with the same build ID; #88 sampled the server of `main` again and named each sample by its address, and its table, with these beside it, is in "The O3 server again, by address (#88)" below.

What the profile showed to matter became issues: #69, the HTTP/2 connection's lock held across each answer's write; #70, the request log's wakeups; #71, a statement cache for SQLite; #72, SQLite's writers sleeping in its busy handler; #73, static files compressed on every request.
The `Date` header, the router and `keratine-static`'s copy of a small file were measured and dismissed.
While the runs filled the user's quota on `/tmp`, servers died with `SIGILL` when stopped, from an `eprintln!` that failed, which is #74.

## The O3 server again, by address (#88)

Measured on 21 December 2026 from 12:21 to 14:06, on the 8-core machine of "Release and dev builds of the server (#57)" above, with `example-todo` built by `bazel build --config=release //example-todo:todo` at `b04971c`, which has #69, #70, #71, #72, #73, #82, #84, #85 and #93 since #57's runs.
The client was `keratine-core/bench:load` built the same way, with `PATH 5 50 10` unless a part says otherwise: 5 seconds over HTTP/1.1 on 50 kept-alive connections, then 5 over HTTP/2 on 50 connections of 10 streams each.
Each run started a new server with its defaults on processors 0 to 3 (16 workers in 4 shards), its request log on and written through `Async`, and two todos in a fresh SQLite file, with the client on processors 4 and 5, or 4 to 6 for the profile.
Before each run a script waited, up to a minute, for a second in which the rest of the machine used under one and a half processors; before 82 of the 86 runs it used under half of one, and the other four waited out their minute while other sessions' builds ran.
The builds compared took turns, A, B, B, A, each round; the load average, which counts the runs' own 20 threads, was 2.6 to 50.
The server's processor time for each request is its `utime` and `stime` from `/proc/PID/stat` over each protocol's load, over its requests.
Every one of the 61.3 million requests, traced, sampled and untraced, got a 200 or, for a `POST`, a 201, and no server logged an error or exited with other than 0.

### The profile, named by address

`perf` wasn't allowed (`perf_event_paranoid` was 4), so the profile is from a short Python sampler that `ptrace` allows, since `ptrace_scope` 1 lets a process trace its own children: it starts the server, seizes each of its threads, and 100 times a second stops each thread that `/proc` says is runnable with `PTRACE_INTERRUPT`, reads its registers and up to 64 KiB of its stack, and lets it go.
A sample counts only if the thread was on a processor when it was stopped: its `run_delay` in `/proc/PID/task/TID/schedstat`, read just before the stop and just after, didn't grow, so it hadn't waited in a run queue, and it wasn't in a system call that the stop itself broke (`EINTR` or a restart code in `rax`), so it hadn't been asleep.
Of 49,418 stops over six runs, 7,779 were of a thread on a processor; most of the others were of workers waiting for one, 16 workers for 4 processors.
The sampler cost nothing that the runs could see: the sampled runs answered 103,769 to 109,369/s over HTTP/1.1 and 191,727 to 193,988/s over HTTP/2 on `/health`, and two untraced runs between them 93,072 and 97,934/s and 177,251 and 178,279/s.
Each sample's address, less the executable's base from `/proc/PID/maps`, is named by `nm -n -S` of the same file, and its callers are the words of its stack that point just after a call to the function below them, read from the file's bytes: Rattle's code keeps no frame pointer, and the executable's `.eh_frame` describes only the C code in `.text`, not `.rattle.text`.
Where no word above calls the function below, as for a closure, a trait object or a tail call, the nearest indirect call among the next eight words is taken, and in SQLite's C any call; a chain that finds none stops there, so an "Under" row below is a floor, short by up to 4% of `/health`'s samples and 24% of `/api/todos`'s, most of those in SQLite.
The sampler over-counts the kernel, since a thread that a wake has just put on a processor is still in `epoll_wait` or `futex`: its samples were 65% in the kernel on `/health` where `/proc/PID/stat` says 52%, and 59% on `/api/todos` where it says 44%.
So each share below weighs the samples in the kernel and those in user space by the processor time that `/proc/PID/stat` gives each, and is a share of the server's processor time over both protocols, three runs of each path pooled; #57's are its `perf` shares.

| Share of the server's processor time | `GET /health`, #57 | `GET /health`, #88 | `GET /api/todos`, #57 | `GET /api/todos`, #88 |
|---|---|---|---|---|
| The kernel | 60% | 52% | 46% | 44% |
| `os::lock::contend`, spinning | 6.3% | 8.5% | 2.9% | 6.8% |
| The allocator, every function of `heap::` | 6.3% | 7.7% | 6.0% | 7.4% |
| Under the workers' `Logger::log_with` | 9.5% | 2.9% | 6.6% | 2.9% |
| The log writer's thread, `kera_log::asynchronous::run` | 14.5% | 4.0% | 8.9% | 3.7% |
| Under `write_response`, mostly its `sendto` | 16.4% | 7.2% | 13.8% | 11.4% |
| Under `ksq_prepare` | | | 12.1% | none |
| Under `ksq_step` | | | 8.3% | 12.0% |
| Under `http_date_now` | 1.8% | 2.6% | 1.4% | 1.5% |
| Under `PathPattern::matches` | 1.2% | 2.0% | 1.4% | 2.2% |
| `kera_hpack`'s `Encoder::find` | 1.7% | 5.1% | 1.1% | 2.2% |

The mix of the two protocols moved too: HTTP/2 answered about 1.8 requests for each of HTTP/1.1's on `/health` here, against 1.14 in #57's pinned runs, since this client had three slow processors where #57's had four, so a row that belongs to one protocol moves with it.
By protocol, `/health` spent 64% of its processor time in the kernel over HTTP/1.1 and 44% over HTTP/2; `write_response` took 24% of HTTP/1.1's time, and `Encoder::find` 6.8% and the spinning 10.6% of HTTP/2's.

What moved, and why:

- **The request log fell from about a quarter of `/health` to about 7%**, 2.9% in the workers and 4.0% in the writer's thread, as #70 and #82 meant it to; the tracer below gives `log_with` 1.25 to 1.29 µs a request, against #57's 5.1, and 15,280 futex wakes in a trace where #57's had 555,761.
- **`ksq_prepare` is gone from `/api/todos`**, from 12.1%, since #71 and #84 keep each connection's statements; `prepare_one`, which finds the kept one, is 0.9% of the samples, and `ksq_step` rose to 12% as the rest shrank.
- **SQLite's own locks show**: 6.1% of `/api/todos`'s samples were in `futex` and 4.8% in `fcntl`, called from SQLite's lock on its WAL's shared memory (`unixShmLock`, `walTryBeginRead`), which #57's table had no row for; the pool's `give_back` made 3.4% more `futex` calls, a wake for each connection handed back.
- **The spinning grew**, most of it in `keratine::h2::answer` for the connection's lock (2.6% of `/health`'s samples) and in `take_or_refuse` for the ring (1.4%), and on `/api/todos` 0.9% in `Database::connection` for the pool's lock.
- **HTTP/2's own work is a larger part**, since it ran more of the time: `Encoder::find` from 1.7% to 5.1%, and HPACK in all 5.7%.
- **The `Date` header and the router stay at about 2% each**, as #57 found.

So #57's shares stand where nothing since has changed the code, the kernel's half, the allocator's 6 to 8%, and the `Date` header's and the router's percent or two, and so do those of the parts that #70, #71 and #73 took away, whose gains each matched what its share predicted; no row of #57's reads as another executable's name.
Every build of `main` here, dev, O3 and `whole_program`, carries the GNU build ID `a5fc0131…`, and both builds of #60's code below carry `faf2c063…`, so `perf`'s names still need `nm` beside them.

Rattle's tracer, as #57 took it, with a zone on each function of `keratine::server` and `keratine::h2` and on the request path's larger functions, two traces of each path, 3 seconds a protocol, the client on processors 4 to 6; traced, the server answered 92,117 and 92,699/s over HTTP/1.1 and 164,860 and 165,281/s over HTTP/2 on `/health`, within a tenth of untraced.

| `GET /health`, a trace of 772,193 requests | Calls | Total | A request |
|---|---|---|---|
| `sendto` | 768,656 | 8,719 ms | 11.3 µs |
| `Logger::log_with` | 772,201 | 998 ms | 1.29 µs |
| `http_date_now` | 772,196 | 529 ms | 0.69 µs |
| `epoll_ctl` to arm a connection again | 524,266 | 787 ms | 1.02 µs |
| futex wakes (`_wake`) | 15,280 | 921 ms | |
| Lock waits in `keratine::h2::answer`, the connection's lock | 10,255 | 12,606 ms | |
| Lock waits in `take_or_refuse`, the ring's | 15,735 | 2,465 ms | |

The waits are charged to the zone they sat in, as #69's were; since #93, most are for the connection's lock in `answer`, where before they were for the ring.
On `/api/todos`, `SqliteConnection::query` took 32 µs of a worker's time a call, its waits and SQLite's own included, and `prepare_one` 0.34 µs, and the futex wakes were 654,434 for 641,822 requests, about one a request, where on `/health` they were one in fifty.
A first list, with a zone on every function of `keratine::`, `kera_h2::`, `kera_hpack::` and `kera_log::`, 191 events a request, traced HTTP/2 at 51,832/s and charged 17 s of lock waits to a 6-second run, so a trace's waits depend on the probes inside the locks.

### #60's turns at O3

`example-todo` at `19335f1` and at `8c36a96`, which is #60's change and nothing else in the code, each with `o3 = True` on its binary, since `--config=release` came later; the same client, `/health 5 50 10`, four rounds from 13:48 to 13:51, the rest of the machine under a third of a processor before each run:

| `GET /health` | Before #60 | #60 |
|---|---|---|
| HTTP/2 x10 | 130,221, 130,246, 130,531, 130,287, 129,659, 131,016, 129,984 and 129,402/s; mean 130,168/s | 102,296, 102,023, 102,122, 103,449, 103,934, 101,693, 100,989 and 102,288/s; mean 102,349/s |
| HTTP/2 x10, p50 and p99 | 4.15 to 4.26 ms; 11.98 to 12.82 ms | 4.63 to 4.81 ms; 9.68 to 9.87 ms |
| HTTP/2, processor time a request | 16.5 µs user, 13.4 µs system | 19.6 µs user, 17.1 µs system |
| HTTP/1.1 | mean 61,830/s; 14.7 µs user, 27.2 µs system | mean 61,662/s; 14.7 µs user, 27.4 µs system |

So at O3, #60's turns by themselves cost 21% of the rate on `/health` over HTTP/2 and 6.8 µs, 23%, of the server's processor time for each HTTP/2 request, every run of the one apart from every run of the other; they took the p99 from 12.5 to 9.8 ms, and HTTP/1.1, which they don't touch and which ran at the client's rate, was the same in both.
That is the code of 20 December: #69 and #93 have since taken the writes out of the connection's lock and the ring's lock once a job, so what the turns cost on `main` is not measured here.

### MySQL and PostgreSQL at O3

The dev and the O3 build of `b04971c`, each with `--db` on a container of `skills/live-check/scripts/servers.sh`, MySQL 8.4 and PostgreSQL 17, both pinned to processors 6 and 7 for the runs, the table dropped before each run and the pool at its default of a connection for each of the 16 workers; `GET /api/todos` and then `POST`, two rounds each, from 13:51 to 13:57:

| Request | Dev build | O3 build | Processor time a request, user and system, dev; O3 |
|---|---|---|---|
| `GET /api/todos`, MySQL, HTTP/1.1 | 28,992 to 29,809/s, mean 29,440/s | 29,401 to 29,866/s, mean 29,616/s | 23.6 and 21.0 µs; 15.2 and 20.6 µs |
| `GET /api/todos`, MySQL, HTTP/2 x10 | 29,419 to 30,059/s, mean 29,731/s | 27,474 to 28,062/s, mean 27,744/s | 30.0 and 19.7 µs; 18.1 and 19.9 µs |
| `GET /api/todos`, PostgreSQL, HTTP/1.1 | 39,761 to 40,290/s, mean 39,946/s | 40,423 to 41,190/s, mean 40,830/s | 24.1 and 20.6 µs; 15.1 and 20.5 µs |
| `GET /api/todos`, PostgreSQL, HTTP/2 x10 | 39,945 to 40,680/s, mean 40,340/s | 41,968 to 42,862/s, mean 42,339/s | 29.2 and 19.5 µs; 17.3 and 18.9 µs |
| `POST /api/todos`, MySQL, HTTP/1.1 | 2,923 to 3,412/s, mean 3,209/s | 3,281 to 3,421/s, mean 3,378/s | 42.2 and 59.6 µs; 27.1 and 60.6 µs |
| `POST /api/todos`, MySQL, HTTP/2 x10 | 2,411 to 2,935/s, mean 2,778/s | 2,804 to 3,165/s, mean 3,006/s | 57.8 and 58.9 µs; 34.0 and 60.3 µs |
| `POST /api/todos`, PostgreSQL, HTTP/1.1 | 7,147 to 7,695/s, mean 7,443/s | 6,378 to 7,410/s, mean 7,095/s | 45.0 and 54.5 µs; 29.6 and 54.5 µs |
| `POST /api/todos`, PostgreSQL, HTTP/2 x10 | 6,670 to 8,027/s, mean 7,448/s | 6,577 to 7,914/s, mean 7,334/s | 54.8 and 52.7 µs; 33.0 and 53.7 µs |

O3 took a third to two fifths off the server's user time for each request on both databases, as on SQLite, and nothing off its system time, which the drivers' socket calls fill.
The client of these runs counted the answers that came after its 5 seconds too (#202), up to 500 over HTTP/2, so the `POST`s' rates over HTTP/2 may be too high by up to 100/s, 4% on MySQL and 1.5% on PostgreSQL, in both builds alike.
The rates are the databases', on their two processors, and moved by under a tenth between the builds; the `POST`s' ranges overlap, and so do the `GET`s' over HTTP/1.1.
Over HTTP/2 the O3 build answered 7% fewer `GET`s on MySQL in all four of its runs, and 5% more on PostgreSQL, each outside both builds' spread; these runs don't say why, and the O3 server did less for each request on both.
So a server on MySQL or PostgreSQL gains from O3 in the processor it leaves free, not in its rate, which the database sets.

### `whole_program`

The O3 build beside the same with `whole_program = True` on `todo`, selected on `//:release_build` as `o3` is, since it needs `o3`, kept out of the repository; `/health` and then `/api/todos`, three rounds each, from 12:32 to 12:43:

| Request | O3 | O3 and `whole_program` |
|---|---|---|
| `GET /health`, HTTP/1.1 | mean 70,420/s; 8.5 µs user, 15.5 µs system | mean 71,799/s; 8.4 µs user, 14.5 µs system |
| `GET /health`, HTTP/2 x10 | 88,289 to 169,958/s, mean 145,012/s; 10.2 and 9.9 µs | 88,775 to 168,476/s, mean 133,265/s; 10.2 and 9.5 µs |
| `GET /api/todos`, HTTP/1.1 | mean 62,535/s; 16.1 and 19.9 µs | mean 62,635/s; 16.1 and 19.8 µs |
| `GET /api/todos`, HTTP/2 x10 | mean 130,712/s; 16.8 and 12.5 µs | mean 130,617/s; 16.9 and 12.5 µs |

The server's user time for each request was the same in both builds to within a tenth of a microsecond, and the rates within the runs' noise: `/api/todos` ran within 2% of the same rate in all twelve runs, the client's, and `/health`'s HTTP/2 fell to 88,000 to 117,000/s in five runs, two of O3 and three of `whole_program`, while other sessions' builds ran.
`whole_program` made `.rattle.text` 12% smaller, 2.29 MiB against 2.61 MiB, and its verdict, after the O3 build, took 25 s.
`notes/decisions/building.md` ("A release build: `--config=release` (#57)") has what follows from it.

## Static files sent as the build's gzip copies (#73)

Measured on 21 December 2026 from 04:05 to 04:13, on the same 8-core machine, with the server and every client pinned to processors 0 to 5 (`taskset -c 0-5`), since 6 and 7 were another session's; other sessions' builds ran throughout, and the load average was 33 to 52 in the first set of runs and 18 to 45 in the second, which counts the runs' own threads.
The two programs were `example-todo` built by `bazel build --config=release //example-todo:todo` at `bbf0f1b` (before) and with this change (after), where `todo_static` has `gzip = True`; the client was `keratine-core/bench:load` built with `--config=release`, the same binary for both, with `-H 'Accept-Encoding: gzip'` for the compressed runs.
Each run started a new server with its defaults, on a fresh SQLite file in `/dev/shm`, and the builds took turns, before, after, after, before.
Both send `GET /static/style.css`, 1,497 bytes, to a client that takes gzip as 667 bytes, the same bytes: the filter's `kera_gzip::gzip` before, the build's copy after, whose `ETag` is the copy's own strong tag where before it was the file's made weak.

3,000 requests by `curl` over one connection, `"$url?[1-3000]"`, the plain and the compressed in turn, three times each in each of four servers, in the second set; the server's processor time is the sum of `/proc/PID/task/*/schedstat` over the 3,000:

| Build | Plain, 6 runs | gzip, 6 runs | gzip against plain | Server's time a request, plain and gzip |
|---|---|---|---|---|
| Before | 135 to 187 ms, mean 158 ms | 231 to 269 ms, mean 247 ms | +56% | 24.0 and 54.8 µs |
| After | 135 to 146 ms, mean 142 ms | 145 to 163 ms, mean 152 ms | +7% | 23.2 and 23.8 µs |

So the 3,000 compressed requests now take within a tenth of the plain ones, where they took half again as long, and the server spends the same time on either; the 31 µs that compressing took a request before is gone.
In the first set, at a load average near 50, the same runs gave the same order with more noise: before, 4,887 ms for the 6 plain batches together and 8,147 ms for the 6 compressed (+67%); after, 5,839 and 6,893 ms (+18%); the server's time a request was 49 and 117 µs before, 56 and 62 µs after.

The load, 5 seconds over HTTP/1.1 on 50 kept-alive connections and then 5 over HTTP/2 on 50 connections of 10 streams, in requests a second, second set first:

| Run | Plain, HTTP/1.1 and HTTP/2 x10 | gzip, HTTP/1.1 and HTTP/2 x10 |
|---|---|---|
| Before, 1 | 194,435 and 145,132 | 79,750 and 64,639 |
| After, 1 | 192,749 and 139,622 | 182,369 and 137,945 |
| After, 2 | 175,529 and 147,938 | 196,802 and 147,397 |
| Before, 2 | 200,850 and 149,043 | 83,524 and 70,381 |
| First set, before | 131,853 and 72,242; 152,425 and 61,562 | 50,864 and 24,214; 49,354 and 16,825 |
| First set, after | 105,632 and 67,285; 133,880 and 74,654 | 134,974 and 48,833; 165,487 and 99,942 |

Every one of the 18.5 million requests of the load got a 200.
So a compressed stylesheet went from about 40% of the plain rate to the plain rate, within the runs' noise, over both protocols.

`perf record -F 999 --call-graph lbr` of each server for 4 seconds of compressed load found 49.9% of the samples before in functions of `kera_gzip::`, and none after.
Those shares come from the samples' addresses looked up in `nm -n -S` of each executable, not from `perf report`'s names: both executables, and one that another session had profiled, carry the same GNU build ID (`faf2c063…`), and `perf report` named a sample at `keratine_gzip::filter`'s address in the after build as `kera_gzip::deflate_into`, and gave `kera_gzip` 0.45% of the after profile and 37.7% of the before one.

## Chunks of one byte (#117)

Measured on 22 December 2026 on the same 8-core machine, with `keratine-core/stop:serve` as `bazel build` makes it, without optimization, at `c62c346` (before) and with this change (after); a server of 2 workers was started for each run.
The machine was busy, with three other sessions building and a load average of 30 to 38, so the processor time is what to compare, the sum of `/proc/PID/task/*/schedstat` over the request, and it still spreads by a third.
A Python client sent one `POST` with a chunked body, which the server reads whole before it answers 405, or `GET`s one after another without waiting, each answered 404; the builds took turns, three rounds.

| On the wire | Before | After |
|---|---|---|
| 2 MiB in chunks of 1 byte, 349,525 of them | 0.48, 0.52, 0.60 s | 0.019, 0.014, 0.015 s |
| 4 MiB in chunks of 1 byte | 0.80, 1.10, 1.12 s | 0.038, 0.038, 0.029 s |
| 2 MiB in chunks of 4 KiB | 5, 5, 5 ms | 6, 5, 3 ms |
| 2 MiB of requests of 31 bytes sent ahead | 0.73, 0.84, 0.78 s | 0.64, 0.70, 0.57 s |

Both grow with the bytes, since the inbox holds at most the 64 KiB of a turn's reads when small chunks fill it; what is gone is the copy of what follows, up to 64 KiB for each chunk, about 35 times the rest of the work.
A MiB of such chunks from one connection now costs about 8 ms of a processor, where it cost 250.
In one inbox that holds a MiB of them at once, as a caller of `keratine::wire` could have, 175,000 chunks took 8 seconds before.

## Slow readers over HTTP/1.1 (#101)

Measured on 22 December 2026 on the same 8-core machine, with `example-todo` at `--config=release`, before #117 and #101 and after both.

**`/health` while two clients read slowly.**
The server had `--workers 2` and four todos whose titles are 8 MB each, so that `/api/todos` answers 32 MB; two `curl --limit-rate 600K` asked for it, and 2 seconds later three `curl -m 5` asked for `/health`, one after another.

| | Before | After |
|---|---|---|
| Cleartext | none in 5 s, then 5.0 s, once the slow clients had been stopped, then 0.7 ms | 0.5, 0.7, 0.7 ms |
| TLS | none in 5 s, twice, then 20 ms, once they had been stopped | 15, 10, 15 ms |

The slow clients got 7.4 MB each in 12 seconds in every run, and a client that read at full speed got the same bytes, by SHA-256, before and after, over both.

**The rate of `/health`.**
`keratine-core/bench:load` with 50 kept-alive connections over HTTP/1.1, nine rounds of 4 or 5 seconds in which the two builds took turns, four with the old one first and five that alternated which went first.
The machine was very busy, with three other sessions building and a load average of 19 to 60, so the rounds spread by a third.

| | Before | After |
|---|---|---|
| Requests per second, mean of nine | 156,000 (127,000 to 177,000) | 162,000 (130,000 to 184,000) |
| Processor time a request, mean of five | 43.4 µs (40.3 to 45.9) | 44.3 µs (37.7 to 50.2) |

The difference is within the noise, which would hide one of a few percent.

## Responses that slow clients leave waiting (#122)

Measured on 22 December 2026 on the same 8-core machine, between two other sessions' builds, before #122 (`58b6bb5`) and after it.
The server was a scratch program over `keratine-core`, built at O3 without proofs, with 8 workers, `http2` on and the other settings at their defaults, whose `/large` answers 10 MiB and `/health` `ok`.

**The memory that slow clients hold.**
A Python client opened sockets with a receive buffer of 4 KiB, asked each for `/large`, 1 GB in all, and for 20 or 30 seconds took 2 KiB from each five times a second; over HTTP/2 it gave each stream 500 bytes of window a second, or, with wide windows, opened them to 2^31 - 1 and read its sockets as over HTTP/1.1.
Beside them, from 8 seconds before, one client read `/large` at 300 KB/s, and `/health` was asked for on a new connection five times a second.
Resident memory is the process's `VmRSS`, and the group's peak its `memory.peak`, which counts the sockets' buffers too; the containers were `ubuntu:24.04` under `docker run --memory` with `--memory-swap` the same.

| Clients | Memory | | Resident, held | Resident, peak | Group's peak | Cut | The steady client | Slowest `/health` |
|---|---|---|---|---|---|---|---|---|
| 100 over HTTP/1.1 | the machine's 30 GiB | before | 1,031 MB | 1,031 MB | | none | whole, in 35 s | 159 ms |
| 100 over HTTP/1.1 | 512 MiB | before | | 497 MB | | | cut at 4.5 MB: the OOM killer ended the server, exit 137 | |
| 100 over HTTP/1.1 | 512 MiB | after | 141 MB | 254 MB | 276 MiB | 88 | whole, in 35 s | 65 ms |
| 100 over HTTP/1.1 | 256 MiB | after | 81 MB | 191 MB | 213 MiB | 94 | whole, in 35 s | 98 ms |
| 2 over HTTP/2, 50 streams each | the machine's | before | 1,012 MB | 1,012 MB | | none | whole, in 35 s | 5 ms |
| 2 over HTTP/2, 50 streams each | 512 MiB | after | 141 MB | 193 MB | 209 MiB | 88 | whole, in 35 s | 3 ms |
| 2 over HTTP/2 with wide windows, 50 each | the machine's | before | 1,074 MB | 1,074 MB | | none | whole, in 35 s | 83 ms |
| 20 over HTTP/2 with wide windows, 5 each | 512 MiB | after | 121 MB | 261 MB | 297 MiB | 20 connections | whole, in 35 s | 96 ms |

The limit is 128 MiB in 512 MiB and 64 MiB in 256 MiB, and the largest response is held besides: 13 of 10 MiB and 7, where 141 MB and 81 MB were resident.
The peaks are of the moment in which all the clients ask at once, with up to 8 answers being made.

**What it costs a response that doesn't wait.**
`example-todo`'s `/health` from the release build of each commit, pinned to four cores, and the release build of `keratine-core/bench:load` on the other four: a second over HTTP/1.1 on 50 connections and a second over HTTP/2 with 10 streams on each, the builds in turn, in three sets of 9, 20 and 14 runs of each.
The third set has a build of #122 beside it in which the counting and the cutting return at once.

| Median, requests per second | Before | After | After, counting nothing |
|---|---|---|---|
| HTTP/1.1, 9 runs | 162,999 | 162,629 | |
| HTTP/1.1, 20 runs | 161,230 | 162,426 | |
| HTTP/1.1, 14 runs | 161,818 | 161,043 | 158,694 |
| HTTP/2, 9 runs | 203,893 | 200,378 | |
| HTTP/2, 20 runs | 203,232 | 201,593 | |
| HTTP/2, 14 runs | 203,824 | 201,185 | 201,411 |

HTTP/1.1 shows no difference.
HTTP/2 is about 1% slower in each set, where the same binary under two names differed by 0.4% in the first; the server's processor time was 21.2 to 21.3 µs a request before and 21.3 to 21.4 after.
Counting and cutting aren't what costs it, since the build without them is as slow; what is left is the rest of the change, such as the unsent bytes in pieces and how the code is laid out, and which of them it is wasn't found: the machine doesn't let a user count instructions.

## Finding an upsert in an INSERT (#110)

Measured on 22 December 2026 on the same 8-core machine, with other sessions' builds at a load average of 26, by a scratch program built at O3 that ran `INSERT INTO todo (title, done) VALUES (?, ?)` on one connection, 2,000 at a time and each way in turn, 200 times; the table has the best of the 200 in each of three runs, in nanoseconds a statement.

| Database | `execute` | `insert`, which looks for `DO UPDATE` | `query` with `RETURNING id` | The look alone |
|---|---|---|---|---|
| In memory | 1,020 to 1,191 | 1,282 to 1,436 | 2,136 to 2,729 | 173 to 212 |
| A file in `/dev/shm`, in WAL mode | 6,099 to 6,242 | 6,575 to 7,657 | 7,106 to 7,783 | 170 to 178 |

So the look costs a plain INSERT about 0.2 µs, 3% of one to a file in memory, and less of one to a disk.

## Asking whether a table has a rowid (#120)

Measured on 22 December 2026 on the same 8-core machine, with other sessions' builds at a load average of 9 to 18, by a scratch program built at O3 that ran `INSERT INTO todo (title, done) VALUES (?, ?)` on one connection as #110's did, and the same into a `WITHOUT ROWID` table with an `id` of its own, 2,000 at a time and each way in turn, 150 times in memory and 60 times to a file.
Before is the driver that took the last insert id for both, and after asks SQLite, at a kept statement's first `insert`, whether its table has a rowid; the two took turns, and the table has the best of the times in each of three runs, in nanoseconds a statement.

| Database | | `execute` | `insert` | `WITHOUT ROWID`: `execute` | `insert` |
|---|---|---|---|---|---|
| In memory | before | 840 to 908 | 1,066 to 1,145 | 1,038 to 1,111 | 1,300 to 1,415, a wrong id |
| | after | 802 to 859 | 1,026 to 1,091 | 990 to 1,060 | 6,562 to 6,967 |
| A file in `/dev/shm`, in WAL mode | before | 5,051 to 5,336 | 5,304 to 5,616 | 5,388 to 5,659 | 5,765 to 6,003, a wrong id |
| | after | 5,045 to 5,233 | 5,309 to 5,488 | 5,362 to 5,602 | 12,812 to 13,417 |

So a plain INSERT costs what it did, and is 0.2 to 0.3 µs over `execute`, as #110 left it.
One into a `WITHOUT ROWID` table costs 5 to 8 µs more, since SQLite is asked, and refuses, each time, before the INSERT that returns the key runs.

## Static files with no copy in the response (#159)

Measured on 24 December 2026 from 09:01 to 09:03 on the same 8-core machine, before #159 (`7a95972`) and after it.
Another session was building and proving all the while, with two of the prover's processes taking about three processors between them at the start, and the load average was 27 to 38, which counts the runs' own threads.
The server was a scratch program over `keratine-static`, built at O3 without proofs, with `http2` on and the other settings at their defaults, which read its files at the start and served them as `StaticFiles` serves what a build embeds: `example-todo`'s `style.css`, 1,497 bytes, and 60,000 and 1,048,576 random bytes.
A proved program couldn't embed the last then, since Rattle has no proof of a byte string of over 65,536 bytes, which is why there is one in between; since #173 `embedded_files` writes such a file in pieces.
The client was the release build of `keratine-core/bench:load`, on processors 4 to 7 with the server on 0 to 3, a second over HTTP/1.1 and a second over HTTP/2: 50 connections of 10 streams for the stylesheet, 16 of 4 for the 60,000 bytes and 8 of 4 for the MiB.
Each of six rounds started a new server for each file and each build, in turn, in the other order every second round, and a copy of the "before" program under another name ran beside the two, to show the noise.
The processor time is the server's, the sum of `/proc/PID/task/*/schedstat` over the requests; every request got a 200, and `curl` got the same bytes from both.

| Processor time a request, median of six (lowest to highest) | Before | Before, again | After |
|---|---|---|---|
| 1,497 bytes, HTTP/1.1 | 15.9 µs (14.8 to 16.8) | 15.8 µs (15.5 to 16.9) | 15.9 µs (15.7 to 16.9) |
| 1,497 bytes, HTTP/2 | 16.1 µs (15.5 to 16.8) | 16.2 µs (15.7 to 16.5) | 16.2 µs (15.6 to 16.7) |
| 60,000 bytes, HTTP/1.1 | 38.2 µs (36.0 to 39.3) | 37.9 µs (36.6 to 41.7) | 34.5 µs (32.7 to 36.9) |
| 60,000 bytes, HTTP/2 | 40.7 µs (38.7 to 42.5) | 40.2 µs (36.8 to 41.6) | 37.4 µs (35.9 to 39.7) |
| 1 MiB, HTTP/1.1 | 597 µs (570 to 614) | 598 µs (572 to 618) | 340 µs (328 to 354) |
| 1 MiB, HTTP/2 | 747 µs (727 to 767) | 741 µs (735 to 765) | 522 µs (500 to 559) |

So the MiB costs the server 43% less over HTTP/1.1, where both copies are gone, and 30% less over HTTP/2, where the one into the frames is left, and no run of one build came near the other's.
The 60,000 bytes cost about 9% and 8% less, which is more than the copy of "before" differed, though single runs overlap.
The stylesheet shows no difference: copying 1.5 KB is nothing beside the rest of a request.

The rates can't tell the builds apart on so busy a machine: only the MiB's medians are higher after, and their runs overlap:

| Requests per second, median of six (lowest to highest) | Before | Before, again | After |
|---|---|---|---|
| 1,497 bytes, HTTP/1.1 | 118,290 (110,026 to 162,467) | 129,706 (100,164 to 144,689) | 122,118 (108,363 to 137,846) |
| 1,497 bytes, HTTP/2 | 117,344 (106,027 to 129,590) | 113,789 (85,353 to 127,995) | 118,192 (90,169 to 157,744) |
| 60,000 bytes, HTTP/1.1 | 44,436 (29,359 to 60,145) | 42,692 (31,965 to 44,320) | 40,744 (29,627 to 44,068) |
| 60,000 bytes, HTTP/2 | 48,622 (34,300 to 61,737) | 41,414 (31,464 to 45,337) | 46,136 (34,883 to 57,170) |
| 1 MiB, HTTP/1.1 | 2,775 (1,799 to 4,563) | 2,358 (2,088 to 3,837) | 3,206 (2,573 to 5,642) |
| 1 MiB, HTTP/2 | 2,670 (2,000 to 3,705) | 2,444 (2,038 to 3,140) | 3,652 (2,444 to 4,391) |

How much of the body is copied behind the head over HTTP/1.1, up to 64 KiB with it, was tried at 16 KiB too, at 08:22 at a load average of 28 to 35: in five rounds of 2 seconds with the 60,000 bytes, whose rest then takes a second write, the server took 44.9 µs a request (38.7 to 46.4), against 41.3 µs (37.8 to 42.1) with 64 KiB, so 64 KiB stayed.

## Splitting a multipart form (#182)

`Request::multipart` on what `curl -F` sent for a text and a file of 9,000,000 random bytes, in a scratch server at O3, timed in the handler with `Instant`, on 25 December 2026 on the 8-core laptop at a load average of about 30, ten requests to each build, in two turns of five:

| | Median (lowest to highest) |
|---|---|
| The search calls `begins` at every byte | 34.6 ms (12.6 to 61.6) |
| It compares the first byte before it calls | 7.6 ms (3.5 to 11.8) |

The second is what `kera-multipart` does, about 0.8 ns a byte there; almost no byte of a file is the CR that a delimiter starts with.
A dev build of the first took 46 ms for the same file from Chrome.

## A 1 GiB upload, taken as it comes (#188)

Measured on 25 December 2026 on the 8-core laptop, a Core Ultra 7 258V with Linux 7.0, at a load average of 8 to 30, with `example-stream` at `--config=release`.
`curl` 8.18.0 sent a file of 1,073,741,824 random bytes with `-T` to `/sha256`, whose sink hashes each piece with `kera-sha`, over HTTP/1.1 with its `Content-Length`, over HTTP/1.1 with `-H 'Transfer-Encoding: chunked'`, and with `--http2-prior-knowledge`.
Each run had a server of its own, whose peak is its `VmHWM`; it held 1.3 to 1.5 MB before the request.
Every answer was `sha256sum`'s hash of the file.

| Three runs of each | Peak resident memory | Rate | The server's processor time |
|---|---|---|---|
| HTTP/1.1, with a length | 2.3, 2.4 and 2.4 MB | 143, 143 and 152 MB/s | 7.7, 7.7 and 7.4 s |
| HTTP/1.1, in chunks | 4.2, 5.4 and 6.1 MB | 139, 141 and 136 MB/s | 7.9, 7.9 and 8.0 s |
| HTTP/2 | 3.7, 3.5 and 3.7 MB | 120, 131 and 120 MB/s | 9.7, 9.5 and 9.5 s |

The sink is what the rate waits for: one worker at a time hashes, at about 150 MB a second.
A body in memory would have taken the gigabyte.

A hundred uploads at once of 400,000 bytes, each held to 40 KB a second by `--limit-rate`, half over each protocol, on the default 32 workers: `GET /` beside them took 0.4 to 0.6 ms, each upload ended after some ten seconds with the right hash, and the server's peak was 8.5 MB.

## A 1 GiB file in a form, taken as it comes (#192)

Measured on 25 December 2026 on the same laptop, at a load average of 4 to 15, with `example-stream` at `--config=release`.
`curl` 8.18.0 sent a form of a text and a file of 1,073,741,824 random bytes with `-F` to `/form-sha256`, and the file by itself with `-T` to `/sha256` in turn with them.
Each run had a server of its own, whose peak is its `VmHWM`; it held 1.3 to 1.5 MB before the request.
Every answer was `sha256sum`'s hash of the file.

| Three runs of each | Peak resident memory | Time | The server's processor time |
|---|---|---|---|
| The form, HTTP/1.1 with a length | 2.8, 3.0 and 2.7 MB | 7.2, 7.0 and 7.1 s | 7.6, 7.4 and 7.5 s |
| The form, HTTP/1.1 in chunks | 5.9, 6.2 and 5.2 MB | 7.1, 7.1 and 7.2 s | 7.5, 7.5 and 7.6 s |
| The form, HTTP/2 | 5.5, 5.5 and 7.1 MB | 7.1, 7.0 and 7.1 s | 9.4, 9.2 and 9.2 s |
| The file by itself, HTTP/1.1 with a length | 2.2, 2.2 and 2.4 MB | 6.7, 6.7 and 6.6 s | 7.0, 7.1 and 7.1 s |

So the form costs about 0.4 s of processor time a gigabyte beside the file by itself, for one copy of each piece and the search for the delimiter, and less than 1 MB.

Chrome 159, headless, sent the same file and a second one of nine bytes named `고양이 "1".txt` from the page at `/`: the page that answered had both hashes and both names, and the server's peak was 3.3 MB.
`max_body_bytes` was its default, 10 MiB.

## An upload from far away (#196)

Measured on 25 December 2026 on the 8-core laptop, a Core Ultra 7 258V with Linux 7.0, at a load average of 2 to 11, with `example-stream` at `--config=release`: before, at `6279c0e`, and after, with the window that grows ("A request's body as it comes (#188)", "A window that grows (#196)", in `decisions/requests.md`).
`tools/far/run.sh BINARY 100 32 2`, twice for each binary in turn, sent 32 MiB of random bytes with curl 8.5.0 to `/sha256`, between two containers whose own interfaces `tc netem` delays by 50 ms each way, with nothing else to bound the line.
The time has the connection's opening in it, and every answer was `sha256sum`'s hash.

| Round trip of 100 ms, four runs of each | Before | After |
|---|---|---|
| HTTP/1.1 | 13.7, 10.0, 13.7 and 8.5 MB/s | 13.8, 13.2, 14.3 and 14.3 MB/s |
| HTTP/2 | 637, 641, 636 and 641 KB/s | 18.2, 18.3, 18.3 and 19.0 MB/s |

Before, HTTP/2 moved one window of 65,535 bytes a round trip, as calculated.
Nothing changed over HTTP/1.1, whose rate is the kernel's and curl's; in a few of the runs below it took two to six times as long as in the others, which #200 looked into ("What holds some uploads from far away back (#200)" below).

How large the window may grow, and the connection's, with 64 MiB, five runs of each at a round trip of 100 ms, from a build that read both sizes from its environment:

| The stream's window grows to | HTTP/2 | The server's peak memory after the first upload, and after the fifth |
|---|---|---|
| 1 MiB | 9.3 to 9.4 MB/s | 5.0 and 14.1 MB |
| 2 MiB | 16.2 to 16.6 MB/s | 5.9 and 20.5 MB |
| 4 MiB | 22.9 to 25.3 MB/s | 7.9 and 27.4 MB |

HTTP/1.1 beside them had 18 to 20 MB/s in most runs, so 4 MiB is the first that isn't slower.
The peak rose from one upload to the next because each thread's heap keeps what it once allocated, which #199 confirmed and ended ("Memory over many uploads (#199)" below).

Four uploads of 32 MiB at once, on one HTTP/2 connection, had 5.2 and 5.4 MB/s together with a connection's window of 1 MiB, and 26.4 and 28.1 MB/s with 16 MiB; on four connections over HTTP/1.1 they had 51 to 58 MB/s, since each has a congestion window of its own.

With no delay, `tools/far/run.sh BINARY 0 1024 1`, twice for each in turn, gave 87 to 88 MB/s over HTTP/2 before and 167 and 179 MB/s after, against 162 to 170 MB/s over HTTP/1.1: at a window of 64 KiB the sink waited for each round trip even there.
The server's peak was 4.4 and 3.8 MB before, and 10.3 and 5.9 MB after.

## A body taken whole from far away (#198)

Measured on 25 December 2026 on the same laptop, with nothing built beside it, with `example-stream` at `--config=release`, whose `/whole-sha256` hashes a body that the server has taken whole: before, `f4f52c4` with that route added, and after, with the window that grows with what has come ("A whole body's window (#198)" in `decisions/requests.md`).
`TARGET=/whole-sha256 tools/far/run.sh BINARY 100 10 RUNS` sent 10 MiB of random bytes, the default `max_body_bytes`, with curl 8.5.0, over each protocol in turn, and every answer was `sha256sum`'s hash.
The time has the connection's opening in it.

| Round trip of 100 ms, 10 MiB | Before, 5 runs | After, 17 runs |
|---|---|---|
| HTTP/1.1 | 1.4 to 1.7 s, and one of 6.4 | 1.5 to 7.2 s, 3.0 in the middle |
| HTTP/2 | 22.8 to 22.9 s, 456 to 459 KB/s | 1.40 to 1.61 s, 6.5 to 7.5 MB/s, in 14; the others 2.0, 2.2 and 5.1 s |

Before was slower than the 640 KB/s that one window of 65,535 bytes a round trip gives, probably since a whole body's window went back a half at a time, and so less than all of it in each round trip.
That wasn't looked into.
Nothing changed over HTTP/1.1, whose spread is the kernel's ("What holds some uploads from far away back (#200)" below).
The server's peak memory was 21 MB after the first pair of runs and 25 MB after the fifth, before and after.

Four bodies at once, with `AT_ONCE=4`, on one connection over HTTP/2 and on four over HTTP/1.1:

| Round trip of 100 ms | Before | After |
|---|---|---|
| 4 of 5 MiB, HTTP/2 | 21.8, 21.9 and 22.2 s | 2.4, 2.4 and 2.5 s |
| 4 of 5 MiB, HTTP/1.1 | 1.3 to 1.6 s | 1.3 to 1.4 s |
| 4 of 10 MiB, HTTP/2 | one of the four got a 408 after `body_timeout`, 60 s | 3.1, 3.1, 3.5 and 4.2 s |
| 4 of 10 MiB, HTTP/1.1 | 1.7 s | 1.4 to 1.7 s |

With no delay (`run.sh BINARY 0 10 5`, twice for each binary in turn) 10 MiB over HTTP/2 took 85 to 112 ms before and 84 to 102 ms after, and over HTTP/1.1 63 to 102 ms.

How the window opens, 10 MiB over HTTP/2 at 100 ms, from builds that differ in the rule alone:

| The window lets the client send | Times |
|---|---|
| The whole rest, told with the head | 1.4 to 9.7 s, 13 of 18 over 2 s; six more were cut off unfinished after a minute |
| The whole rest, and 32 KiB more after each 32 KiB, which it can't use | 1.4 to 1.5 s in five runs, and 2.2 |
| 64 KiB and as much as has come | 1.4 to 1.6 s in 24 of 26 runs, and 2.6 and 3.7 |
| 64 KiB and twice as much as has come | 1.4 to 1.6 s in six runs |
| 64 KiB and four times as much as has come | 1.4 to 1.9 s in 20 of 26 runs, and 2.1 to 6.1 |

In the slow runs of the first, `ss -ti` in the client's container said `rwnd_limited` for up to 96% of the time: the server's kernel advertised a TCP window of 59 to 117 KB for seconds, where in the fast ones it grew to 13 MB and more; `tc -s qdisc` had dropped nothing.
So HTTP/2's window no longer held the client back, but Linux's receive buffer, which didn't grow; #200 found the same in the slow runs over HTTP/1.1, against nginx too ("What holds some uploads from far away back (#200)" below).

## Memory over many uploads (#199)

Measured on 25 December 2026 on the same laptop, which was in use beside it at a load average of 1 to 20, with `example-stream` at `--config=release`: before, `d91a282` with an argument for the workers added, and after, with the buffers of an upload's pieces kept for the next ("The memory that stays after an upload (#199)" in `decisions/requests.md`).
`tools/far/memory.sh BINARY default 200 64 100` sent 64 MiB over HTTP/2, two hundred times one after the other, at a round trip of 100 ms, and read the server's `VmRSS` after each; `tools/far/memory.sh BINARY 1 100 64 100` did so a hundred times with one worker.
Every answer was `sha256sum`'s hash, and `VmHWM` was the same as `VmRSS` in every row.

| After so many uploads | 32 workers, the default, before | After | 1 worker, before | After |
|---|---|---|---|---|
| 0 | 1.4 MB | 1.4 MB | 1.2 MB | 1.2 MB |
| 1 | 6.6 MB | 4.0 MB | 1.8 MB | 1.8 MB |
| 5 | 25.4 MB | 5.7 MB | 1.9 MB | 1.8 MB |
| 10 | 41.1 MB | 7.1 MB | 1.9 MB | 1.9 MB |
| 20 | 59.4 MB | 8.2 MB | 1.9 MB | 1.9 MB |
| 40 | 73.4 MB | 9.7 MB | 1.9 MB | 2.0 MB |
| 60 | 81.7 MB | 10.6 MB | 1.9 MB | 2.0 MB |
| 100 | 89.6 MB | 11.5 MB | 2.0 MB | 2.0 MB |
| 140 | 93.5 MB | 12.2 MB | | |
| 200 | 101.0 MB | 13.0 MB | | |
| 5 s idle | 101.0 MB | 13.0 MB | 2.0 MB | 2.0 MB |

It rose more and more slowly and hadn't quite levelled off after 200, before or after: the last hundred added 11.4 MB before and 1.5 MB after.
The column for one worker after, and the runs below but for those of sixteen at once in the second table, are from a build that kept at most 64 buffers in place of an eighth of `max_buffered_bytes`; two hundred uploads there came to 14.1 MB.
With no delay it was 39.0 MB after 100 before, on 32 workers, and 2.1 MB on one.
Four uploads of 32 MiB at once (`AT_ONCE=4`) took it to 77.7 MB after 20 turns before and 9.4 MB after, and sixteen of 10 MiB to 59.1 and 7.8 MB after 10.
The rate didn't change: `tools/far/run.sh BINARY 0 512 1`, three times for each in turn, gave 156 to 167 MB/s before and 154 to 169 after.

What is allocated, from scratch builds whose global allocator counts it, with curl on the loopback, no delay and 32 workers; "trimmed" is after each worker had called `std::alloc::release_kept`:

| One at a time, but where it says so | Allocated and not freed, between requests | Resident after 1, 10 and 100 | Trimmed |
|---|---|---|---|
| 64 MiB to `/sha256` over HTTP/2, before | 31 KB, after 20 and after 300 | 4.6, 21.7 and 33.7 MB, and 40.0 after 300 | 8.3 MB |
| The same, after | 0.6 MB, the buffers kept | 3.0, 6.3 and 11.9 MB, and 12.2 after 200 | 7.0 MB |
| 64 MiB to `/sha256` over HTTP/1.1 | 31 KB | 2.2, 4.3 and 8.3 MB | 4.7 MB |
| 16 at once of 10 MiB to `/sha256` over HTTP/2, before | 1.1 MB, connections being closed | 46.1 and 85.6 MB, and 101.5 after 50 | 9.0 MB |
| The same, after | 28 MB, the buffers kept | 31.4, 42.2 and 48.5 MB | 47.5 MB |
| 10 MiB to `/whole-sha256` over HTTP/2 | 31 KB | 12.6, 25.7 and 35.9 MB | 5.9 MB |
| 8 at once of 10 MiB to `/whole-sha256` over HTTP/1.1 | 31 KB | 25.6, 48.7 and 49.2 MB, 110.3 at most | 4.8 MB |
| A response of 10 MiB over HTTP/2 | 40 KB | 22.5, 23.4 and 25.0 MB | 4.9 MB |
| A response of 10 MiB over HTTP/1.1 | 31 KB | 12.3, 13.2 and 14.1 MB | 4.3 MB |
| 8 at once of them over HTTP/1.1 | 31 KB | 23.4, 24.8 and 26.3 MB, 87.6 at most | 4.3 MB |

So nothing leaks in any of them: what is allocated comes back to the same, and what stays resident is what the allocator keeps.

## Requests that wait for a worker past `head_timeout` (#201)

Measured on 25 December 2026 on the 8-core laptop of #193, at `--config=release`, with the server on processors 0 to 3 and the client on 4 to 7: a handler that sleeps 100 ms, 32 workers and 1,000 kept-alive connections, one run of 15 s of each, and the load average below 1 before them.
"Before" is `b3e89aa`; the table counts requests, since the rates that `bench:load` printed then were a fifth too high, such as 385/s for 5,778 requests that took over 18 seconds ("What the load tools divide by (#202)" below).

| | Requests | p50 | p99 | Failed | Peak memory |
|---|---|---|---|---|---|
| HTTP/1.1, before | 5,309 | 1,103 ms | 3,212 ms | 468 | 4.4 MB |
| HTTP/1.1, after | 5,778 | 1,103 ms | 17,864 ms | 0 | 4.3 MB |
| HTTP/2, one stream each, before | 5,314 | 1,103 ms | 3,213 ms | 470 | |
| HTTP/2, one stream each, after | 5,781 | 1,103 ms | 17,864 ms | 0 | |
| HTTP/1.1, after, 82 s | 26,828 | 1,103 ms | 24,983 ms | 324, with 503 | |
| HTTP/1.1, after, the server on processor 0 alone, so in 1 shard and not 4 | 5,800 | 3,113 ms | 3,212 ms | 0 | |

- **Those that failed are answered,** late, once the load ends or a worker comes to them.
- **They are late because the shards share unevenly.**
  1,000 connections at 320 requests a second take 3.1 s for a turn each, which is what one shard gives all of them; with four, most have a turn in 1.1 s and the rest wait for as long as the load lasts.

The server was a scratch program with one route, `thread::sleep` and `ServerConfig { workers: 32, http2: true, .. }`, and the client `taskset -c 4-7 load 127.0.0.1:18080 /plain 15 1000 1`.

## What the load tools divide by (#202)

`keratine-core/bench:load` and `keratine-tls/bench:load` send nothing new once their seconds are over, but each connection waits for the answers it is owed, and those count as requests.
Until #202 the rate was all of them over the planned seconds, so it was too high by up to the open requests divided by the seconds: nothing that shows for `/health`, and a fifth for a handler that sleeps 100 ms on 32 workers with 1,000 connections and 15 seconds.
The TLS tool was worse, since each connection's seconds began when its own handshake was done, and on a held server a handshake waits for a worker, so those connections went on after the others had stopped; this is read from the code, and one clock for all took the 578/s below to 316/s.

**Chosen: the answers that came within the seconds, over the seconds, on one clock for all connections,** which starts once every one is open.
A line whose last answer came more than a hundredth late says so and gives the other rate too, all answers over the time to the last:

```
HTTP/1.1: 5768 requests, 318/s, p50 1103.32 ms, p99 17898.65 ms, 0 failed; 1000 of the requests ended after the 15 s and aren't in that rate: the last at 18.16 s, which with them makes 318/s
```

- **That other rate alone, as #193's branch had it, was rejected,** since after the seconds nobody sends more, and one late answer stretches the time.
  With 1,000 connections and a handshake for each request it said 235/s, the last answer at 22.7 s, where 289/s came within the 15.
  In the other runs below the two are within 3% of each other or one request a second.
- **A rate that counts whole waits is coarse when they are few.**
  A handler of 1 s in a run of 10 s gave 29/s and 30/s where 32 workers can give 32, so run for 50 times the wait or longer.
- **`failed` says how many of them were answered with a wrong status,** such as the 503s of a server held for over 70 seconds (#201), and the rest had no answer.
  Over HTTP/1.1 either ends its connection.

Measured on 25 December 2026 on the 8-core laptop of #193, at `--config=release`, with the server on processors 0 to 3, so in 4 shards, and the client on 4 to 7, one run of each, and no build beside them:

| Workers, wait, connections, seconds | Workers / wait | Printed before | Printed now | All to the last answer |
|---|---|---|---|---|
| 32, 100 ms, 1,000, 15 s, HTTP/1.1 | 320/s | 385/s | 318/s | 318/s at 18.16 s |
| The same, HTTP/2 with one stream each | 320/s | 385/s | 318/s | 318/s at 18.16 s |
| The same, HTTP/1.1, the server on processor 0 alone, so in 1 shard | 320/s | | 318/s | 317/s at 18.17 s |
| 20, 250 ms, 200, 10 s, HTTP/1.1 | 80/s | | 78/s | 78/s at 12.52 s |
| 32, 100 ms, 100, 8 s, HTTP/2 with 10 streams each | 320/s | | 316/s | 314/s at 11.24 s |
| TLS tool: 32, 100 ms, 200, 8 s, HTTP/1.1 in cleartext | 320/s | 341/s | 316/s | 316/s at 8.63 s |
| The same, HTTP/1.1 over TLS | 320/s | 578/s | 316/s | 316/s at 8.63 s |
| The same, HTTP/2 in cleartext, 4 streams each | 320/s | 417/s | 316/s | 315/s at 10.58 s |
| The same, HTTP/2 over TLS, 4 streams each | 320/s | 455/s | 316/s | 314/s at 10.61 s |
| The same, a handshake for each request | 320/s | 340/s | 312/s | 305/s at 8.84 s |

What is missing to 320 is mostly the first and last wait, which the seconds cut: 149 whole waits fit in 15 s, and 79 in 8 s.

The TLS tool waits 10 seconds for an answer, so with 1,000 connections to that server it counted 500 as failed over HTTP/1.1, in cleartext and over TLS, where `keratine-core/bench:load`, which waits for as long as it takes, counted none; its rate was 317/s in both.

`/health` with 50 connections, and 10 streams over HTTP/2, before and after taking turns, six runs of each, 3 s a protocol with the first tool and 2 s with the TLS one; none of the 29.5 million requests failed:

| Median, requests per second (lowest to highest) | Before | After |
|---|---|---|
| HTTP/1.1 | 163,597 (138,032 to 166,109) | 164,470 (163,177 to 165,374) |
| HTTP/2 x10 | 216,757 (214,563 to 226,227) | 217,032 (211,670 to 221,408) |
| TLS tool: HTTP/1.1, cleartext, kept alive | 169,625 (167,780 to 173,280) | 166,882 (165,252 to 171,437) |
| TLS tool: HTTP/1.1, TLS 1.3, kept alive | 118,357 (109,738 to 121,638) | 120,224 (119,192 to 121,408) |
| TLS tool: HTTP/2 x10, cleartext | 225,612 (220,924 to 225,914) | 224,225 (219,730 to 225,590) |
| TLS tool: HTTP/2 x10, TLS 1.3 | 145,458 (140,367 to 148,471) | 145,485 (145,176 to 145,700) |
| TLS tool: HTTP/1.1, TLS 1.3, a handshake each | 3,399 (3,350 to 3,550) | 3,360 (3,331 to 3,382) |

The medians are within 2% of each other, and the ranges overlap in every row.

## `/health` beside async handlers (#205)

Measured on 26 December 2026 on the 8-core laptop of #193, on mains power with its `low-power` profile, before and after the routes took `async fn` handlers.
Each run started a new `example-todo`, built with `--config=release`, with `TODO_LOG=warn` and its other defaults, on processors 0 to 3, and `bench:load` ran on 4 to 7 with 50 connections, and 10 streams on each over HTTP/2.
Before, `8544e52`, and after took turns, the order turned round each round.
None of the 33.8 million requests failed.

| | Before | After | After against before, by round |
|---|---|---|---|
| HTTP/1.1 alone, 12 rounds of 4 s: processor time a request | 17.9 µs (16.8 to 20.3) | 17.7 µs (16.3 to 20.4) | -1.8%, standard error 1.1% |
| The same, requests per second | 146,469 (106,728 to 168,250) | 143,517 (83,309 to 167,438) | -2.9%, standard error 2.1% |
| HTTP/1.1 and then HTTP/2, 18 rounds of 3 s each: processor time a request of both | 17.2 µs (16.0 to 20.4) | 17.6 µs (16.1 to 19.3) | +1.2%, standard error 1.0% |

- **No cost was seen**, and one over about 3% of the processor time is ruled out, where #193 couldn't rule out a tenth.
- **The rates say less.**
  A browser of another session's took one to five processors meanwhile, and in the last ten rounds over both protocols all rates fell to about a third, before and after alike, which the processor time a request hardly shows.

## SQLite in an async handler (#212)

Measured on 26 December 2026 on the 8-core laptop of #193, on mains power with its `low-power` profile, from 08:42 to 09:04, while other sessions built and ran browsers.
`bazel run --config=release //keratine-sqlite/bench:ways -- DIR 15 200` measures three ways for an async handler to run a statement: `plain`, a `Database` called on the worker; `turn`, the driver's async half, which runs SQLite on the worker and awaits its locks; and `thread`, an `AsyncDatabase` each of whose connections is a thread that runs the plain driver.
The program is server, clients and database in one process, so its processor time a request has the clients' in it.
The file was in WAL mode with SQLite's default sync, on an ext4 file system on an NVMe disk, and all three shared it and the turn to write.
Each part took 15 rounds of 200 ms for each way, the order moved by one each round, about ten seconds a part.
It ran three times; the table has the medians of the second, the quietest, with the quartiles in brackets, and the load average of each part as it began and ended.

| Part, load average | | `plain` | `turn` | `thread` |
|---|---|---|---|---|
| A read by key, `block_on` in a loop, 11 to 17 | µs a read | 5.9 (4.3 to 10.9) | 5.6 (4.4 to 8.2) | 50.9 (22.7 to 68.1) |
| | processor time | 3.5 µs (3.2 to 3.6) | 3.2 µs (3.1 to 3.5) | 15.5 µs (13.6 to 19.7) |
| The same over HTTP/1.1, 32 connections, 32 workers, 17 to 25 | requests a second | 26,085 (16,879 to 32,270) | 21,113 (18,849 to 33,667) | 11,213 (8,612 to 14,244) |
| | processor time | 49.8 µs (46.4 to 56.1) | 49.8 µs (43.6 to 54.9) | 101.9 µs (92.3 to 106.0) |
| | p50 | 210 µs (125 to 318) | 230 µs (105 to 344) | 1,134 µs (992 to 1,722) |
| Four writes behind a transaction of 200 ms that shares the turn, 2 workers, 25 to 28 | `/health` answered meanwhile | 0 (0 to 0) | 42 (25 to 61) | 37 (24 to 49) |
| | the slowest `/health` | 202 ms (199 to 212) | 13.5 ms (8.6 to 22.3) | 8.2 ms (6.0 to 16.7) |
| | the last write, after the lock's end | 18.1 ms (10.2 to 30.8) | 19.3 ms (15.1 to 23.1) | 24.2 ms (14.3 to 42.1) |
| The same behind one that doesn't, as another process, 28 to 32 | `/health` answered meanwhile | 0 (0 to 0) | 37 (30 to 51) | 34 (20 to 52) |
| | the slowest `/health` | 234 ms (228 to 253) | 10.5 ms (7.1 to 14.9) | 15.8 ms (9.2 to 22.1) |
| | the last write, after the lock's end | 45.7 ms (40.1 to 67.5) | 50.2 ms (41.5 to 63.1) | 52.2 ms (35.3 to 62.5) |
| 8 clients write row after row, 2 workers, 32 to 35 | writes a second | 226 (177 to 289) | 223 (164 to 298) | 294 (218 to 330) |
| | `/health` p50 | 21.4 ms (18.8 to 30.2) | 1.3 ms (0.9 to 2.6) | 0.9 ms (0.4 to 1.5) |
| | `/health` p99 | 40.0 ms (33.7 to 70.4) | 16.2 ms (14.8 to 18.5) | 12.0 ms (7.1 to 20.5) |
| 64 clients, 32 workers, 35 to 42 | writes a second | 219 (173 to 250) | 235 (200 to 262) | 225 (167 to 294) |
| | `/health` p50 | 18.5 ms (11.1 to 89.3) | 0.2 ms (0.2 to 0.3) | 0.2 ms (0.1 to 0.3) |
| | `/health` p99 | 69.5 ms (55.1 to 101.9) | 11.4 ms (7.1 to 16.7) | 9.2 ms (5.2 to 13.8) |

The other two runs, at a load average of 49 to 62 and of 42 to 65, had the same order wherever the ways are several times apart:

| | `plain` | `turn` | `thread` |
|---|---|---|---|
| A read by key: processor time | 4.8 and 4.2 µs | 4.7 and 4.0 µs | 22.0 and 20.7 µs |
| Over HTTP/1.1: processor time | 61.4 and 72.2 µs | 69.7 and 68.2 µs | 132.5 and 141.4 µs |
| Behind a transaction that shares the turn: the slowest `/health` | 208 and 224 ms | 10.0 and 19.9 ms | 14.5 and 22.1 ms |
| Behind another process's: the slowest `/health` | 233 and 259 ms | 13.9 and 19.2 ms | 10.1 and 24.9 ms |
| 8 writers, 2 workers: writes a second | 287 and 163 | 302 and 95 | 299 and 189 |
| 8 writers, 2 workers: `/health` p99 | 54.5 and 63.6 ms | 16.0 and 24.1 ms | 10.1 and 16.1 ms |
| 64 writers, 32 workers: `/health` p99 | 66.6 and 161.0 ms | 10.9 and 10.9 ms | 9.0 and 14.1 ms |

- **`turn` costs a read what `plain` does**, and `thread` four to five times as much processor time by itself and twice as much over HTTP, in each run.
- **`plain` answered nothing while its workers waited for a lock**, in every round of every run, and the other two went on.
- **Whether `turn` writes as many rows as the others isn't settled.**
  With 8 writers on 2 workers it was level twice and wrote 95 a second against 163 and 189 in the third run, whose quartiles (66 to 119 against 107 to 315 and 127 to 251) hardly overlap `plain`'s; the disk's sync, which other builds shared, sets that rate.
- `/health`'s p99 beside writers was a little shorter with `thread` in five of the six pairs with `turn`, since a commit's sync holds a worker there.

## A form larger than the client's memory, sent as it is made (#221)

Measured on 27 December 2026 on the 8-core laptop, a Core Ultra 7 258V with Linux 7.0, at a load average of 7, with `example-stream` and `//keratine-client:upload` at `--config=release`.
The client sent a form of a text and a file of 67,108,864 random bytes to `/form-sha256`, in a control group of its own that lets it have 16 MiB and no swap (`systemd-run --user --scope -p MemoryMax=16M -p MemorySwapMax=0`).
Its peak is its `VmHWM`, which it prints.
Every answer was `sha256sum`'s hash of the file.

| One run of each | HTTP/1.1, in cleartext | HTTP/2, over TLS |
|---|---|---|
| By a thread, with a length | 1.2 MB | 4.1 MB |
| By a thread, without one | 1.3 MB | 4.1 MB |
| By a future, with a length | 1.3 MB | 2.2 MB |
| By a future, without one | 1.4 MB | 4.2 MB |

The one server that took all eight stood at 11.3 MB at its highest.
How fast they went wasn't looked at.

## Workers for handlers that wait (#203)

Measured on 27 December 2026 from 21:26 to 21:41 on the 8-core laptop of #193, on mains power with its `balanced` profile and no build beside it, at `--config=release`, over HTTP/1.1.
Each run started a new `//keratine-core/bench:waiting`, which has no request log, and loaded it with `//keratine-core/bench:load`; the numbers of workers took turns, in another order each round.
None of the 173 million requests failed, and everything else on the machine took under a tenth of a processor in most runs, and 0.8 of one at most.
Cells are the median, and the lowest and highest.

`/wait?ms=100`, a handler that sleeps for 100 ms, with 1,000 connections for 10 s, four runs each, the server on processors 0 to 3, so in 4 shards at every count, and the client on 4 to 7:

| Workers | Workers / wait | Requests/s | p50 | p99 | Processor time a request |
|---|---|---|---|---|---|
| 32 | 320/s | 317 (317 to 317) | 1,104 ms | 13.0 s (12.9 to 13.1) | 95 µs (79 to 101) |
| 128 | 1,280/s | 1,267 (1,267 to 1,267) | 300 ms | 10.6 s (10.5 to 10.6) | 59 µs (54 to 64) |
| 256 | 2,560/s | 2,534 (2,534 to 2,534) | 200 ms | 3.7 s (3.7 to 4.3) | 48 µs (46 to 52) |
| 1,024 | 10,000/s, by the connections | 9,900 (9,818 to 9,900) | 100 ms | 110 ms (107 to 123) | 69 µs (67 to 79) |
| 32, on processor 0 alone, so in 1 shard, two runs | 320/s | 317 and 317 | 3,113 ms | 3.2 s | 67 µs |
| 256, the same | 2,560/s | 2,534 and 2,534 | 400 ms | 0.40 s | 42 µs |

`/health`, a handler that answers at once, for 8 s; the last column is the mean, over the rounds, of a run against the round's run with 32 workers, with its standard error:

| | Workers | Requests/s | p99 | Processor time a request | Rate and processor time against 32 workers |
|---|---|---|---|---|---|
| 50 connections, 4 shards, the client on processors of its own, 6 runs | 32 | 321,438 (314,748 to 364,941) | 1.10 ms | 12.1 µs | |
| | 128 | 313,315 (281,139 to 363,026) | 0.81 ms | 12.7 µs | -3% ± 4, +8% ± 5 |
| | 256 | 317,054 (299,365 to 374,950) | 0.22 ms | 12.6 µs | 0% ± 5, +5% ± 6 |
| | 1,024 | 299,770 (278,450 to 388,585) | 0.14 ms | 13.3 µs | -2% ± 8, +10% ± 10 |
| 50 connections, 8 shards, server and client on all 8 processors, 6 runs | 32 | 423,762 (384,664 to 463,226) | 0.48 ms | 9.9 µs | |
| | 128 | 452,990 (363,625 to 485,897) | 0.25 ms | 10.5 µs | +5% ± 3, +7% ± 2 |
| | 256 | 420,984 (370,561 to 463,473) | 0.33 ms | 11.2 µs | 0% ± 2, +12% ± 1 |
| | 1,024 | 368,354 (347,317 to 465,858) | 0.67 ms | 13.1 µs | -9% ± 5, +27% ± 6 |
| 500 connections, 4 shards, the client on processors of its own, 4 runs | 32 | 208,092 (194,357 to 222,102) | 4.1 ms | 15.0 µs | |
| | 128 | 210,816 (196,880 to 222,570) | 8.2 ms | 17.1 µs | +1% ± 0.3, +14% ± 2 |
| | 256 | 215,298 (200,590 to 230,104) | 24.6 ms | 17.4 µs | +3% ± 0.1, +16% ± 2 |
| | 1,024 | 284,719 (273,620 to 298,725) | 1.6 ms | 14.0 µs | +37% ± 3, -7% ± 2 |

Resident memory, medians, with handlers that hold nothing, which was the peak too:

| Workers | Before any request | After `/wait` | After `/health`, 50 connections, 4 shards |
|---|---|---|---|
| 32 | 1.2 MiB | 4.5 MiB | 3.4 MiB |
| 128 | 2.0 MiB | 11.3 MiB | 9.8 MiB |
| 256 | 3.0 MiB | 20.3 MiB | 18.3 MiB |
| 1,024 | 9.3 MiB | 74.5 MiB | 69.5 MiB |

- **A waiting handler's rate is workers / wait,** until the workers pass the connections.
- **`/health` loses no rate that shows up to 256 workers,** and takes 5 to 16% more processor time a request.
  With 1,024 it lost 9% where server and client share all processors, and 27% more processor time went to each request.
- **With more connections than workers it gains.**
  At 500 connections 1,024 workers answered 37% more than 32; that wasn't looked into.
- **Each worker that has served holds about 72 KiB,** from 32 to 1,024 workers.
- **On battery these were other numbers.**
  The same program had about half the rates on `/health` two days before, and seemed to lose a fifth with 1,024 workers.

**How the shards of a held server share.**
`tools/workers/shards.py` counts the answers of each shard where all 32 workers are held, with 1,000 connections, 250 in each of 4 shards:

| | Answers of each shard | Connections of each shard with no answer at all |
|---|---|---|
| 15 s, three runs | 3,531 to 3,532, 1,192 to 1,194, 24 and 24 | 0, 0, 226 and 226 |
| 40 s | 9,443, 3,185, 56 and 56 | 0, 0, 194 and 194 |

So the first shard gets 74% of the answers and the last two 1% together, which is where the long p99 at 4 shards comes from, here and in the first table; since #235 they share evenly ("The shards of a held server share its workers (#235)" below).

To repeat it, with `WAITING` and `LOAD` the paths of the two programs under `bazel-bin/keratine-core/bench`:

```sh
bazel build --config=release //keratine-core/bench:waiting //keratine-core/bench:load
tools/workers/measure.py '/wait?ms=100' 10 1000 0-3 4-7 LOAD 'WAITING 18203 {}' 32 128 256 1024
tools/workers/measure.py /health 8 50 0-7 0-7 LOAD 'WAITING 18203 {}' 1024 256 128 32
taskset -c 0-3 WAITING 18203 32 & taskset -c 4-7 tools/workers/shards.py 18203 1000 15 4
```

## The TLS client as a state machine (#206)

Measured on 27 December 2026 at about 22:00 on the 8-core laptop of #193, on mains power with its `balanced` profile and no build beside it, at `--config=release`: before, `47cd7f0`, and after, `0d3db93`, which made `kera-tls`'s client a `ClientConnection` under `TlsStream`.
`//keratine-tls/bench:load`, whose client is the one that changed, was built at each, and the two took turns, the order turned round each round, against one `example-todo` of `98fe61d` with a P-256 certificate and its CA; the server ran on processors 0 to 3 and the client on 4 to 7.
Each run was 1 s for each way, and no request failed.
Cells are the median and the range, and the last column is the mean over the rounds with its standard error.

| | | Before | After | After against before, by round |
|---|---|---|---|---|
| A handshake for each request, one connection at a time, 12 rounds | client's processor time | 642 µs (620 to 658) | 633 µs (614 to 640) | -1.4% ± 0.5% |
| | p50 of the whole request | 0.94 ms (0.93 to 0.95) | 0.93 ms (0.92 to 0.94) | -0.6% ± 0.2% |
| A handshake for each request, 50 at once, 8 rounds | client's processor time | 760 µs (581 to 812) | 725 µs (570 to 789) | -6.3% ± 2.3% |
| | requests a second | 5,224 (4,886 to 6,870) | 5,500 (5,056 to 6,995) | +7.7% ± 3.1% |
| Kept alive over TLS, one connection, 12 rounds | client's processor time | 12.7 µs (12.1 to 13.6) | 12.7 µs (12.2 to 13.6) | +0.4% ± 1.4% |
| Kept alive over TLS, 50 connections, 8 rounds | client's processor time | 21.5 µs (16.2 to 22.8) | 20.9 µs (16.1 to 22.6) | -2.0% ± 0.9% |

`//kera-tls:live_check` of each made 14 connections to each of two hosts, seven at a time in the order before, after, after, before; medians in ms, and the range:

| Host | | Key exchange | Chain | CertificateVerify | Key schedule | Handshake, network included |
|---|---|---|---|---|---|---|
| `www.google.com` | before | 0.77 (0.56–1.05) | 4.20 (2.47–5.79) | 1.37 (0.91–1.97) | 0.45 | 63.6 (56.2–79.4) |
| | after | 0.86 (0.58–1.13) | 4.44 (2.52–6.67) | 1.42 (0.89–1.97) | 0.48 | 64.0 (56.8–74.4) |
| `github.com` | before | 0.60 (0.43–0.76) | 4.29 (2.02–5.17) | 1.08 (0.44–1.29) | 0.33 | 10.8 (6.4–12.0) |
| | after | 0.52 (0.47–0.73) | 3.26 (2.82–4.63) | 0.96 (0.65–1.17) | 0.31 | 9.4 (8.2–11.3) |

- **A handshake is no slower**, nor is what follows it.
  With one connection at a time, where the noise is least, it takes about a hundredth less.
- The gain with 50 at once is larger than its noise, but the ranges overlap over nearly their whole length, so no figure is claimed for it.
- Against real hosts the two differ by less than either does from one connection to the next.
||||||| parent of 1784d65 (Find that Linux's receive buffer holds the slow uploads from far away back, against nginx too)

## What holds some uploads from far away back (#200)

Measured on 27 December 2026 from 21:58 to 22:04 on the 8-core laptop of #193, Linux 7.0, on mains power, with no build beside it and `example-stream` of `98fe61d` at `--config=release`.
The containers, `tc netem` and curl are those of `tools/far/run.sh`, at a round trip of 100 ms over HTTP/1.1, 24 runs of each row one after the other, and `ss -tinm` read both ends of the connection every 50 ms.
nginx of Ubuntu 24.04 took the same PUT in the same container, with `dav_methods PUT`.
The time is curl's `time_total`, in seconds.

| Upload | Server | `tcp_rmem`'s default | Fastest | Quartiles | Slowest | The client waited for the server's TCP window, in the fastest and the slowest run |
|---|---|---|---|---|---|---|
| 32 MiB to `/sha256` | Keratine | 128 KiB, Linux's | 2.21 | 2.21, 2.22, 2.32 | 2.63 and 3.02 | 20% and 38% of the time |
| 10 MiB to `/whole-sha256` | Keratine | 128 KiB | 1.33 | 1.35, 1.43, 1.53 | 1.64 and 1.84 | 8% and 66% |
| 10 MiB | nginx | 128 KiB | 1.31 | 1.41, 1.42, 1.51 | 4.74 and 6.62 | 16% and 92% |
| 10 MiB to `/whole-sha256` | Keratine, beside eight busy loops | 128 KiB | 1.38 | 1.48, 1.53, 2.05 | 2.87 and 3.65 | 8% and 86% |
| 10 MiB to `/whole-sha256` | Keratine | 16 MiB | 1.33 | 1.34, 1.34, 1.34 | 1.35 and 1.45 | none, in all 24 |
| 10 MiB | nginx | 16 MiB | 1.31 | 1.31, 1.31, 1.31 | 1.34 and 1.41 | none, in all 24 |

- **Linux's receive buffer holds the slow ones back, not Keratine.**
  A connection begins with a buffer of `tcp_rmem`'s default, 128 KiB, and a window of about 64 KiB, and the kernel makes both larger as the program reads (`tcp_moderate_rcvbuf`, tcp(7)).
  In most runs that begins after two or three round trips, and in the slow ones later: in the one of 3.02 s the window stayed at 54 to 117 KiB for the first 1.3 s, 0.9 s longer than in one of 2.21 s, and then grew as fast as there.
- **nginx has them too, and slower ones,** 2 of 24 at 3.6 and 5 times the fastest, so it isn't how Keratine reads.
  While the window stayed small in the slow run of 3.02 s, no byte waited in the server's socket to be read, so no worker was late.
- **With a buffer that starts at 16 MiB there are none,** for either server, and the client never waited for the window.
- **Nothing was lost.**
  No segment was sent again and `tc -s qdisc` counted no drop, so `netem` dropped nothing; whether its way of holding packets back makes the kernel's growth stall more often than a real line does wasn't tried.
- **A loaded machine makes them common,** 7 of 24 over 2 s beside eight busy loops, which is why #196's runs, at a load average of 2 to 11, had so many.
- Why the kernel's growth stalls in one run and not in the next, on the same machine, wasn't looked into further.

To repeat it, `WATCH=1` prints the share of the time and the largest window beside each upload, and `RMEM` sets the server's `tcp_rmem`:

```sh
WATCH=1 TARGET=/whole-sha256 tools/far/run.sh bazel-bin/example-stream/stream 100 10 24
WATCH=1 TARGET=/whole-sha256 RMEM='4096 16777216 33554432' tools/far/run.sh bazel-bin/example-stream/stream 100 10 24
```

## Async handlers with a database (#213)

Measured on 27 December 2026 from 22:07 to 22:36 on the 8-core laptop of #193, on mains power with its `balanced` profile and no build beside it, at `--config=release`, over HTTP/1.1 and with no request log.
`//keratine-db/bench:handlers` has each handler as a plain one, over a `Database` and `Client::get`, and as an `async fn`, over an `AsyncDatabase` and `Client::get_async`, and `//keratine-core/bench:load` loaded a new server for each run.
The server ran on processors 0 to 3, so in 4 shards, and the client, the databases in Docker and the service that `call` asks on 4 to 7.
The databases were PostgreSQL 17 with `max_connections=2200`, MySQL 8.4 and libSQL's server.
The settings took turns in three rounds, the second in the opposite order, each run 6 s after 3 s that weren't counted; no request failed.
Cells are the median, and the lowest and highest.

A query of 100 ms, `pg_sleep(0.1)`, over PostgreSQL, 1,000 connections:

| Handler | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| Plain, 32 workers, a pool of 32 | 309 (309 to 309) | 1.1 s | 9.1 s | 108 (98 to 112) µs | 35 | 10 MiB |
| Plain, 32 workers, a pool of 256 | 309 (309 to 309) | 1.1 s | 9.1 s | 105 (102 to 112) µs | 35 | 10 MiB |
| Plain, 256 workers, a pool of 32 | 309 (309 to 309) | 1.4 s | 8.9 s | 133 (126 to 137) µs | 259 | 29 MiB |
| Plain, 256 workers, a pool of 256 | 2,475 (2,475 to 2,494) | 184 ms | 6.3 s | 71 (57 to 74) µs | 259 | 35 MiB |
| Plain, 1,024 workers, a pool of 256 | 2,475 (2,475 to 2,484) | 404 ms | 1.0 s | 94 (67 to 107) µs | 1,027 | 98 MiB |
| Plain, 1,024 workers, a pool of 1,000 | 9,684 (9,683 to 9,688) | 102 ms | 117 ms | 70 (69 to 72) µs | 1,027 | 117 MiB |
| Async, 32 workers, a pool of 32 | 309 (309 to 309) | 3.4 s | 3.8 s | 161 (154 to 165) µs | 35 | 15 MiB |
| Async, 32 workers, a pool of 256 | 2,475 (2,475 to 2,475) | 423 ms | 509 ms | 120 (119 to 121) µs | 35 | 23 MiB |
| Async, 32 workers, a pool of 1,000 | 9,682 (9,682 to 9,684) | 102 ms | 114 ms | 83 (80 to 83) µs | 35 | 35 MiB |

A query by key over PostgreSQL, 1,000 connections; PostgreSQL itself took about four processors in these runs:

| Handler | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| Plain, 32 workers, a pool of 32 | 78,875 (60,205 to 79,022) | 12.6 ms | 13.8 ms | 13 (13 to 23) µs | 35 | 10 MiB |
| Plain, 256 workers, a pool of 32 | 76,283 (61,566 to 76,701) | 12.8 ms | 22.5 ms | 21 (21 to 31) µs | 259 | 30 MiB |
| Plain, 256 workers, a pool of 256 | 48,892 (48,273 to 53,364) | 20.2 ms | 27.1 ms | 28 (22 to 28) µs | 259 | 35 MiB |
| Plain, 1,024 workers, a pool of 32 | 58,003 (56,472 to 76,770) | 14.7 ms | 93.3 ms | 47 (25 to 50) µs | 1,027 | 96 MiB |
| Async, 32 workers, a pool of 32 | 54,767 (48,308 to 55,246) | 1.1 ms | 44.0 ms | 50 (49 to 56) µs | 35 | 17 MiB |
| Async, 32 workers, a pool of 256 | 49,903 (42,734 to 50,002) | 6.1 ms | 64.5 ms | 54 (54 to 61) µs | 35 | 23 MiB |

The same, 50 connections:

| Handler | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| Plain, 32 workers, a pool of 32 | 77,533 (67,546 to 77,752) | 0.6 ms | 1.2 ms | 19 (19 to 22) µs | 35 | 9 MiB |
| Async, 32 workers, a pool of 32 | 60,448 (53,510 to 60,777) | 0.7 ms | 2.3 ms | 44 (44 to 49) µs | 35 | 11 MiB |

A request to a service that answers after 100 ms, 1,000 connections:

| Handler | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| Plain, 32 workers | 315 (315 to 315) | 1.1 s | 9.1 s | 173 (145 to 180) µs | 35 | 10 MiB |
| Plain, 256 workers | 2,475 (2,475 to 2,511) | 189 ms | 6.3 s | 85 (80 to 88) µs | 259 | 32 MiB |
| Plain, 1,024 workers | 9,732 (9,725 to 9,734) | 101 ms | 115 ms | 118 (118 to 120) µs | 1,027 | 108 MiB |
| Async, 32 workers | 9,727 (9,721 to 9,730) | 101 ms | 116 ms | 119 (117 to 120) µs | 35 | 29 MiB |

The same, 4,000 connections:

| Handler | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| Plain, 1,024 workers | 9,971 (9,955 to 9,975) | 135 ms | 6.3 s | 104 (102 to 106) µs | 1,027 | 111 MiB |
| Async, 32 workers | 38,703 (38,495 to 38,731) | 101 ms | 151 ms | 62 (62 to 63) µs | 35 | 59 MiB |

The other databases, and a result of 100,000 rows read by `query_each`, 32 workers and a pool of 32, three runs of 4 s each:

| Database, handler and connections | Requests/s | p50 | p99 | Processor time a request | Threads | Peak memory |
|---|---|---|---|---|---|---|
| libSQL, a query by key, plain, 50 | 3,822 (3,815 to 3,830) | 12.7 ms | 21.9 ms | 28 (28 to 31) µs | 35 | 14 MiB |
| libSQL, a query by key, async, 50 | 3,864 (3,819 to 3,885) | 12.6 ms | 21.4 ms | 42 (42 to 44) µs | 35 | 18 MiB |
| MySQL, a query by key, plain, 1,000 | 61,880 (60,992 to 79,328) | 16.6 ms | 18.4 ms | 23 (15 to 24) µs | 35 | 10 MiB |
| MySQL, a query by key, async, 1,000 | 48,903 (47,176 to 49,071) | 1.3 ms | 52.0 ms | 56 (55 to 57) µs | 35 | 16 MiB |
| MySQL, a query by key, plain, 50 | 71,692 (69,520 to 93,853) | 0.7 ms | 1.4 ms | 20 (12 to 21) µs | 35 | 9 MiB |
| MySQL, a query by key, async, 50 | 56,197 (54,366 to 60,916) | 0.8 ms | 2.5 ms | 47 (43 to 49) µs | 35 | 11 MiB |
| MySQL, 100,000 rows, plain, 8 | 148 (146 to 177) | 54.7 ms | 82.9 ms | 26,717 (22,287 to 27,254) µs | 35 | 13 MiB |
| MySQL, 100,000 rows, async, 8 | 143 (139 to 143) | 55.5 ms | 78.2 ms | 26,983 (26,948 to 27,748) µs | 35 | 20 MiB |
| PostgreSQL, 100,000 rows, plain, 8 | 238 (204 to 258) | 34.7 ms | 50.0 ms | 9,667 (8,992 to 11,667) µs | 35 | 9 MiB |
| PostgreSQL, 100,000 rows, async, 8 | 216 (210 to 218) | 37.6 ms | 49.7 ms | 11,911 (11,850 to 12,193) µs | 35 | 10 MiB |

**On a server of one worker**, `handlers check URL` sends four requests at once, each of which takes 300 ms in the database, over a pool of 4, and asks for `/health` every 2 ms meanwhile:

| Database | `/plain/slow`: all four, and the slowest `/health` | `/async/slow` | `/plain/transaction` | `/async/transaction` |
|---|---|---|---|---|
| PostgreSQL 17 | 1,206 ms, 1,183 ms | 303 ms, under 1 ms | 1,212 ms, 1,190 ms | 304 ms, under 1 ms |
| MySQL 8.4 | 1,204 ms, 1,182 ms | 302 ms, under 1 ms | 1,216 ms, 1,193 ms | 305 ms, under 1 ms |
| MariaDB 11 | 1,205 ms, 1,182 ms | 302 ms, under 1 ms | 1,216 ms, 1,193 ms | 305 ms, under 1 ms |
| libSQL | 1,153 ms, 1,130 ms | 325 ms, under 1 ms | 1,118 ms, 1,095 ms | 1,152 ms, under 1 ms |
| SQLite | 1,203 ms, 1,180 ms | 301 ms, under 1 ms | 1,203 ms, 1,180 ms | 1,203 ms, under 1 ms |

libSQL and SQLite have one writer at a time, so their transactions follow each other.
SQLite works on the thread that asks, so what takes the 300 ms there is a timer, in the transaction that the others wait for.

It then leaves in the middle of a transaction, a third of the way into its slow statement:

| Database | The connection closed after | The next writer of the row done after, with a statement of 300 ms, and of 3 s |
|---|---|---|
| PostgreSQL 17 | 1 ms | 203 ms and 2,003 ms |
| MySQL 8.4 | 1 ms | 204 ms and 2,005 ms |
| MariaDB 11 | 1 ms | 201 ms and 2,003 ms |
| libSQL | 1 ms | 180 ms and 505 ms |
| SQLite | 1 ms | 1 ms and 1 ms |

**Before the first part of #193 and after the last,** `example-todo` of `85625e0` and of `98fe61d`, 50 connections, 8 rounds of 4 s in turns; the last column is the mean over the rounds with its standard error:

| | | Before | After | After against before |
|---|---|---|---|---|
| `/health` | requests a second | 260,554 (252,081 to 309,302) | 259,033 (257,398 to 308,798) | -1.0% ± 1.4% |
| | processor time a request | 14.6 µs (12.3 to 15.1) | 14.8 µs (12.5 to 14.9) | +1.8% ± 1.5% |
| `/api/todos` over PostgreSQL | requests a second | 75,028 (73,647 to 88,058) | 75,794 (73,931 to 87,273) | +0.2% ± 0.4% |
| | processor time a request | 21.1 µs (18.3 to 21.7) | 21.2 µs (18.8 to 22.0) | +1.7% ± 0.4% |
| `/api/todos` over MySQL | requests a second | 62,416 (60,573 to 71,944) | 62,130 (58,625 to 72,000) | -1.0% ± 0.6% |
| | processor time a request | 23.0 µs (20.1 to 23.8) | 23.4 µs (20.3 to 24.2) | +2.0% ± 0.5% |

What follows from all of it is in `decisions/async.md` ("What async handlers gain, with a database and without (#213)").

To repeat it, with `HANDLERS` and `LOAD` the paths of the two programs and `URL` a scratch database, whose tables `kera_bench_row` and `kera_bench_counter` it makes again:

```sh
bazel build --config=release //keratine-db/bench:handlers //keratine-core/bench:load
docker run -d -e POSTGRES_USER=kera -e POSTGRES_PASSWORD=kerapw -e POSTGRES_DB=keratine -p 127.0.0.1:5434:5432 postgres:17 -c max_connections=2200
HANDLERS check URL
taskset -c 4-7 HANDLERS service 18214 &
WARM=3 tools/workers/measure.py '/async/call?ms=100' 6 1000 0-3 4-7 LOAD 'HANDLERS serve 18203 {} URL http://127.0.0.1:18214' '32 4' '1024 4'
```

## Writes that are stuck (#233)

Measured on 27 December 2026 from 23:03 to 23:08 on the 8-core laptop of #193, while the load average fell from 50 to 1 as other sessions' tests ended.
A program built at O3 with no proof, not kept, had one future for each of N connections on the loopback, each in the middle of `kera_async::TcpStream::write_all` to a peer that reads nothing, with buffers of 4 KiB on both ends, and polled each on one thread when its waker said so.
The processor time is that of all threads of the program, from `/proc/self/task/*/schedstat`, over 10 s that began 2 s after the writes, and each cell has six runs, or three without a limit.

| Stuck | Limit | Tries a second | Processor time a second | A try |
|---|---|---|---|---|
| 1,000 | None | 0 | 0.03 ms | |
| 1,000 | 30 s | 1,000 | 19 to 36 ms | 19 to 36 µs |
| 10,000 | 30 s | 10,000 | 93 to 108 ms | 9 to 11 µs |

A try is a timer that ends, a wake of the reactor's thread and one of the polling thread, a `sendto` that finds no room, and two `epoll_ctl`; with ten times as many the wakes are shared.

## The shards of a held server share its workers (#235)

Measured on 27 December 2026 from 22:54 to 23:57 on the 8-core laptop of #193, on mains power with its `balanced` profile, at `--config=release`: before, `8577020`, and after, the same with #235's change.
Each run started a new `//keratine-core/bench:waiting` with 32 workers on processors 0 to 3, so in 4 shards, with the client on 4 to 7; the two took turns.
Other work ran beside most of it, so each table says how much.

`tools/workers/shards.py`, 1,000 connections that ask for `/wait?ms=100`, 250 in each shard; everything else took about 1.5 processors, which a server that sleeps doesn't feel:

| | Answers of each shard | Connections of each shard with no answer at all |
|---|---|---|
| Before, 15 s, four runs | 3,529 to 3,534, 1,192 to 1,195, 24 and 24 | 0, 0, 226 and 226 |
| After, 15 s, four runs | 1,192 to 1,194 each | 0 |
| Before, 40 s | 9,466, 3,194, 56 and 56 | 0, 0, 194 and 194 |
| After, 40 s | 3,192, 3,192, 3,194 and 3,192 | 0 |

The same load by `measure.py`, 10 s, three runs each, none of whose requests failed:

| | Requests/s | p50 | p99 |
|---|---|---|---|
| Before | 317 | 1.10 s | 13.0 s (12.9 to 13.0) |
| After | 317 | 3.11 s | 3.21 s (3.21 to 3.21) |

The middle one waits longer, since the first shard's connections no longer have three quarters of the workers; 1,000 connections at 317 a second is a turn every 3.2 s.

`/health`, 12 runs of 5 s each, the order turned round each round; the last column is the mean over the rounds of a run after against the round's run before, with its standard error, and other work took from none to 2 processors:

| | | Before | After | After against before |
|---|---|---|---|---|
| 50 connections, 4 shards | requests a second | 264,500 (189,500 to 330,200) | 247,600 (195,500 to 329,300) | -2.4% ± 2.7 |
| | processor time a request | 12.4 µs | 12.5 µs | +0.1% ± 2.9 |
| 500 connections, 4 shards | requests a second | 201,800 (183,500 to 225,100) | 207,400 (185,100 to 218,700) | +0.7% ± 1.1 |
| | processor time a request | 14.7 µs | 14.6 µs | -0.2% ± 1.9 |
| 50 connections, 8 shards, server and client on all 8 processors | requests a second | 376,200 (335,500 to 430,100) | 385,000 (346,300 to 430,500) | +2.6% ± 1.4 |
| | processor time a request | 10.8 µs | 10.5 µs | -2.4% ± 1.2 |

In the two rounds at 50 connections and 4 shards where everything else took under a tenth of a processor, it was 330,041 and 328,045 before, and 329,268 and 325,940 after.
So `/health` is no slower within the noise.

250 connections that ask for `/wait?ms=100` beside 48 that ask for `/health`, from a script that isn't kept, six runs of 10 s each; the slow handlers alone would take every worker:

| | `/wait`: requests/s, p50 | `/health`: requests/s, p50 | The longest that a connection had waited at the end |
|---|---|---|---|
| Both spread over the shards, before | 317, 0.30 s | 77 to 85, 0.20 s | 10 s, so with no answer, in five runs, and 3 s in one |
| After | 317, 0.80 s | 66 to 67, 0.70 s | 0.9 s |
| The 250 on one shard and the 48 on the others, before | 314 to 317, 0.80 s | 2,300 (1,265 to 2,722), p99 0.10 s | 0.8 s |
| After | 317 to 318, 0.80 s | 960 (884 to 1,969), p99 0.10 s | 0.8 s |

The last pair moved with the machine's other work, and most in the runs before.
