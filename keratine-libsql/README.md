# keratine-libsql

A `keratine_db` driver for libSQL servers, Turso's and `sqld`, that speaks Hrana over HTTP (`POST /v3/pipeline`, in JSON) through `keratine-client`, written in Rattle with no C.
`src/lib.rs` says what it supports, and "libSQL over HTTP" in `notes/decisions/network-drivers.md` says why.
It came from til, which wrote it as `til_libsql` to move from Go to Keratine and has served its production database with it since 20 December 2026.

It needs a server that speaks Hrana 3, as `sqld` 0.24.33 does; one that has no `/v3/pipeline` answers 404, and the first statement fails with a `Connection` error that says so.

## Checking it against a live server

`live_check` creates two tables, writes every kind of value, reads it back, and checks a unique and a foreign key violation, bad SQL, parameters that don't match, a second statement refused, and `insert` refused for what is not an INSERT.
It inserts behind comments, and has upserts that update return the updated row's id after an insert into another table.
It inserts into a `WITHOUT ROWID` table, on its own and in a transaction after an insert into another table, and gets the new row's key, or an error with no row written where the key is no integer; and into an FTS5 table, which has a rowid.
Then it checks transactions: a commit, a rollback, a nested one that fails, undone to its savepoint with the outer one committed, a script inside one, one that fails before its own `COMMIT` and leaves nothing, and a read-only one refused before it starts.
In three more, an `INSERT OR ROLLBACK` fails, on its own, in `execute_many` and inside a savepoint, and the closure swallows its error and goes on: the next statement is refused, `transaction` returns an error, and none of the rows is there.
One rests for 12 seconds, past the server's limit for a stream (`STREAM_EXPIRED`), and its next statements and its commit fail with `Connection`, with none of its rows kept.
It sets two connections against each other: one holds the write lock in a transaction while the other's statement waits, the server ends the first after about five seconds and runs the second, and the first gets `ErrorKind::Concurrency`, loses its changes, and passes when it runs again.
It gives up two INSERTs that compute for seconds with a `read_timeout` of one, by itself and in a transaction, and checks what each error says, that the transaction left nothing, and that the same INSERT passes with the wait that the URL gives.
With a `read_timeout` of two seconds it runs a batch whose first hundred rows would take the server longer than that, and one of 1,500 quick rows in a transaction.
Then it times `execute_many` of 2,500 rows on its own and in a transaction, and 200 statements one at a time, and checks that a batch that fails part way keeps the rows before the error, in its first request and in a later one, whose error says how many, and none in a transaction, `query_each`, and a callback that stops early.
All of this runs twice, over the calls that block and over the futures of the async half, each awaited at once behind the same `Database`.
Then an `AsyncDatabase` runs a transaction that commits, one that rolls back, a savepoint, a lock, and forty queries at once on one thread, and a transaction is dropped at its first wait, at its second, and so on: none of its rows is there unless its COMMIT had gone out, and the next writers, whose times it prints, have to be done within a second, though the server would let the dropped one hold the lock for five.
The same holds after a transaction that is dropped in the middle of a statement that runs for seconds.
It prints `all checks passed`, or the error and exits with 1.

```sh
skills/live-check/scripts/servers.sh up libsql     # or: docker run -d --name keratine-libsql -p 127.0.0.1:8099:8080 ghcr.io/tursodatabase/libsql-server:latest
bazel run //keratine-libsql:live_check -- http://127.0.0.1:8099
bazel run //example-todo:todo -- --db http://127.0.0.1:8099 --port 8090
```

It passed against `sqld` 0.24.33 (ebdb7b6d, 2026-12-16), from `ghcr.io/tursodatabase/libsql-server:latest`, on 20 December 2026, over plain HTTP, with no token and again with one, which a server without authentication ignores; the same URL with a token and a host other than this machine was refused before connecting.
It passed again against the same `sqld` 0.24.33 on 21 December 2026, over plain HTTP with no token, after the driver came to copy its text with `String::from` in place of `to_string()` (#83).
It passed on 22 December 2026 against the same `sqld` 0.24.33, over plain HTTP with no token, with the comments of #109 and the upserts of #110, which returned 0 before.
It passed again that day against the same server with the `WITHOUT ROWID` tables of #120, for which `insert` returned 0 before, and another table's id in a transaction.
It passed once more that day against the same server over `/v3/pipeline`, with the `INSERT OR ROLLBACK`s of #125, after which the driver ran the closure's next statement before.
It passed that day too with upserts whose key is a text column or no column, which add and change no row (#128).
It passed on 24 December 2026 against the same `sqld` 0.24.33, over plain HTTP with no token, after unknown options in the URL came to be refused; `?tls_cs=…` was refused by its name before connecting (#149).
It passed again that day against the same server, after a URL's secrets came to be kept out of errors (#160) and `tls_ca` over `http://` to be refused (#161).
It passed on 25 December 2026 against the same server, after the driver got its lock by name (#184), which `keratine-migrate`'s own live check covers.
It passed again that day against the same `sqld`, with no token, and with one that may read and write on a server that asks for a token, after a 403 came to be a `Statement` error (#197).
It passed once more that day, over plain HTTP with no token, after `kera-tls`'s client became a state machine (#206); no `sqld` over TLS was at hand.
It passed on 26 December 2026 against the same `sqld` 0.24.33, over plain HTTP with no token, over the calls that block and over the futures (#211), with a transaction dropped at each of its five waits.
It passed twice on 27 December 2026 against the same `sqld` 0.24.33, over plain HTTP with no token, with the rollback of dropped transactions (#216): the next two writers took 6 to 46 ms after a drop at each of the five waits, and 527 and 547 ms after one in a slow statement.
A run before those two failed at the batch of 2,500 rows over the futures, with a response that took more than the client's 20 s, while other builds loaded the disk; the same batch took 7.6 and 24.8 s in the two that passed.
It passed again that day against the same server, after the requests of a batch outside a transaction came to be sized by the time that the last one took (#225): at a load average of up to 131 on 8 processors the 2,500 rows took 55.5 s by calls that block and 6.9 s by futures, none of which outlasted the client's wait.
It passed once more that day against the same server, over plain HTTP with no token, after an answer that doesn't come was told from a server that isn't there (#227).
It passed that day too with `?read_timeout=60` and without it, after that option came (#228): the INSERT that a `read_timeout` of one second gave up took 4.7 to 7.9 s where it was waited for, and `keratine-migrate`'s live check passed with the option in its URL.
It passed over TLS for the first time that day, against the same `sqld` behind a small TLS 1.3 proxy on the loopback, with a CA made for the run in `tls_ca`, after the driver came to follow that file (#229): 13 handshakes for the whole check. With another CA's file every statement was refused with `cannot reach the libSQL server at https://localhost:18099: TLS: the server's certificate: UnknownIssuer`, and a file that doesn't exist with the URL; plain HTTP passed again too.
It passed again that day against the same `sqld` 0.24.33, over plain HTTP with no token, after a call that blocks came to give up a request that the server stops taking at the wait's end and not after three (#230).
It passed that day as well with `?read_timeout=30` and without it, after the first request of a batch came to be sized by the wait (#231).
It passed once more that day against the same `sqld` 0.24.33, over plain HTTP with no token, after a future of the client came to go on with a request that the server takes slowly (#233).
With `?read_timeout=2` in the URL it can't pass: one of its statements waits about five seconds for a write lock that the server then takes from another transaction, so give it a wait of ten seconds or more; the short waits are those that it sets itself.
On the second server of 25 December a token that may only read got `the libSQL server refused this with 403: Authorization forbidden: …` for the check's first write, and an expired one `the libSQL server answered 401 Unauthorized: …`.
`execute_many` took 2,500 rows in 3.4 to 4.6 s on its own, since each step commits by itself, and in 76 to 88 ms in a transaction; 200 statements one at a time took 0.85 to 1.0 s.
The example served its API on the same server that day: a todo added, changed, listed by `done`, deleted, and the page rendered.

What has not been checked here against a live server: Turso over `libsql://` or `https://` with a token, and a server that names a `base_url` for a stream.

## Left out

- **`query_each` as a stream or a cursor.**
  It reads the whole result, as `/v3/pipeline` sends it, up to the client's 16 MiB for a body; `/v3/cursor` would let `Fetch::Cursor` mean something.
- **Read-only transactions.**
  `sqld` takes `BEGIN TRANSACTION READONLY` and still runs the changes inside it, and refuses `PRAGMA query_only`, so `begin` refuses them with a `Usage` error rather than run one that isn't.
- **WebSocket.**
  `wss://` and `ws://` URLs are read as `https://` and `http://`.
- **An end for a transaction whose program ends with it.**
  A transaction whose future was dropped is rolled back by a thread of the driver's, which a program that exits right after takes with it; the server then ends the transaction by its own limits ("A dropped transaction is ended by a thread (#216)" in `notes/decisions/async-drivers.md`).
It passed once more that day against the same `sqld`, over plain HTTP with no token, after a future's reads came to have a budget (#215).
- **Contracts.**
  The crate is proved memory safe with no contracts; the reader of the server's JSON (`src/wire.rs`) is where one would go.
