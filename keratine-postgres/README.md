# keratine-postgres

A `keratine_db` driver for PostgreSQL, written in Rattle with no C library, with a plain half for a `Database` and an async one for an `AsyncDatabase`.
`src/lib.rs` says what it supports, and "PostgreSQL in Rattle" in `notes/decisions/network-drivers.md` and "Large results and batches" in `notes/decisions/drivers.md` say why.

## Checking it against a live server

`live_check` runs everything below twice, by plain calls and by futures, each through its own pool.
It creates a table, writes every kind of value, reads it back, checks a unique violation, a rollback, stacked statements and the statement cache, and drops the table.
Then it checks transactions: a nested one that fails, and one marked to roll back, undone to their savepoints with the outer one committed; `READ COMMITTED` seeing another connection's commit where `REPEATABLE READ` doesn't; a change refused in a read-only transaction (SQLSTATE 25006); and the `COMMIT` of a transaction that an error aborted, which is an error (25P02).
It sets two connections against each other and checks that the one that loses gets `ErrorKind::Concurrency`: a deadlock (40P01), a row changed since it was read at `REPEATABLE READ` (40001), and `FOR UPDATE NOWAIT` on a locked row (55P03); the deadlock's victim passes when it runs again (#30, passed on 20 December 2026 against PostgreSQL 17.12).
It leaves transactions open on a pool of one, by a script that fails before its `COMMIT`, a `BEGIN` alone and a script without a `COMMIT`, and checks after each that the next caller's row is seen by another connection, on the same session (#96, passed on 22 December 2026 against PostgreSQL 17.12, where the first of them failed with 25P02 without the rollback on return).
It calls `insert` with SQL that ends in a line comment, a block comment, and a `;` before each, and checks the id and the number of rows (#118, passed on 22 December 2026 against PostgreSQL 17.12, where a line comment gave "the INSERT added no row" with the row added before).
It calls `insert` with SQL that has a `RETURNING` of its own, alone, before a comment, with the key or `*` in it already, and with a `WITH` in front that has one too, and with SQL that has the word in a string, a name or a comment, and checks the id and the number of rows (#126, passed on 22 December 2026 against PostgreSQL 17.12, where the first gave a syntax error, 42601, before).
It calls `insert` with a key of each integer type and of a domain over `BIGINT`, and with keys that are `UUID`, `TEXT` and `NUMERIC`, in a plain INSERT and an upsert, which the server refuses with no row added or changed (#128, passed on 22 December 2026 against PostgreSQL 17.12).
It runs `COPY … FROM STDIN` into a table and into a view, and `COPY … TO STDOUT`, by `execute`, `query`, `query_each`, `execute_many` and `execute_batch`, in a transaction and outside one, and checks the error, the transaction status, and that the next two statements on the connection get their own rows (#112, passed on 22 December 2026 against PostgreSQL 17.12, where `execute`, `query` and a streamed `query_each` into the table waited until their read timeout before).
It gives up two UPDATEs with `read_timeout=1` in the URL, each waiting for a row that another transaction holds, and checks that both callers get `ErrorKind::Connection` after about a second, that the server still runs the one on its own once the row is free, and that the one in a transaction is rolled back with what its transaction wrote before (#150, passed on 24 December 2026 against PostgreSQL 17.12).
It times 2,000 statements through a pool of one, with the pool's check at every use and after a rest only.
Then it checks the options for large volumes: `execute_many` pipelined and with `rewrite_batched_inserts`, an upsert, a batch that fails part way and changes nothing, `query_each` streamed and with fetch sizes of 1000 and 7, a callback that stops early, and a fetch size and a batch inside a transaction.
Two connections ask for one lock by name, and the second gets it only once the first has let it go, whatever rolled back meanwhile.
At the end it drops the futures of a query and of a transaction at each of their waits in turn, on a pool of one, and checks that the pool keeps no such connection, that the next statement gets its own row, that the server has no transaction open afterwards, and that only transactions which had come to their COMMIT were committed.
It prints `all checks passed`, or the error and exits with 1.

```sh
docker run -d --name keratine-postgres -e POSTGRES_USER=kera -e POSTGRES_PASSWORD=kerapw -e POSTGRES_DB=keratine \
    -p 127.0.0.1:5433:5432 postgres:17
bazel run //keratine-postgres:live_check -- postgres://kera:kerapw@127.0.0.1:5433/keratine
```

It passed against PostgreSQL 17.12 on 20 December 2026, over plain TCP with SCRAM-SHA-256, PostgreSQL's default, and again that day with the checks of transactions (#27), and with one of their statements written with `:name`s (#31), and again after `kera-tls` came to keep a stream usable on `WouldBlock` (#45).
It passed again against PostgreSQL 17.12 on 20 December 2026, after the pool's default size came to follow the processors (#66).
It passed again against PostgreSQL 17.12 on 21 December 2026, after the driver came to copy its text with `String::from` in place of `to_string()` (#83).
It passed again against PostgreSQL 17.12 on 24 December 2026, after unknown options in the URL came to be refused (#149).
It passed once more that day, after a URL's secrets came to be kept out of errors (#160) and `sslrootcert` with no `sslmode` to be refused (#161).
It passed again that day, after a wait that runs out came to name its limit (#162): the two UPDATEs get `the PostgreSQL server sent nothing for 1 s (read_timeout), and may still finish the statement`.
It passed once more that day, after `read_timeout` came to bound a write too (#163), with a parameter of 8 MiB that goes out under `read_timeout=1`.
It passed again against PostgreSQL 17.12 on 25 December 2026, after the driver got its lock by name (#184), which `keratine-migrate`'s own live check covers.
`read_timeout` holds each wait of a statement for the server, to read and to write, and `connect_timeout` each wait of a login; that a server which takes no more bytes is given up in time is checked by the crate's tests, against a server that reads nothing.
It passed over TLS 1.3 for the first time on 25 December 2026, against PostgreSQL 17.12 with `ssl=on`, `hostssl` alone in `pg_hba.conf`, and a P-256 certificate for `localhost` and `127.0.0.1`, made as `kera-tls/README.md` says, after `kera-tls`'s client became a state machine (#206); the plain run passed again that day too.

It passed over both halves on 26 December 2026, against PostgreSQL 17.12, when the driver got its async one (#208), in plain TCP and over TLS 1.3, by each row that passes in the table below, and by `password` in `pg_hba.conf`, where the password goes in clear over TLS.
It passed again over both halves on 27 December 2026, against PostgreSQL 17.12 in plain TCP, after the blocking socket moved from `keratine-db` into `keratine-db-wire` (#219).
It passed over both halves that day against the same server, in plain TCP, after a future's reads came to have a budget (#215).
It passed once more over both halves that day, against PostgreSQL 17.12 with `hostssl` alone, over TLS 1.3 with `sslmode=verify-full` and `prefer`, after the CA's file came to be read once and again when it changes (#218); another CA's file and the system bundle were refused as `UnknownIssuer`, and a file that doesn't exist with `cannot read the certificates to trust`.
The check of a deadlock came to have each transaction wait until the other holds its row, since over TLS one was done before the other had logged in.
It passed again over both halves that day, against PostgreSQL 17.12 in plain TCP, after the message that names a limit came to be made in one place for both (#223).
It passed once more over both halves that day, against PostgreSQL 17.12 in plain TCP, and over TLS 1.3 with `hostssl` alone and `sslmode=verify-full`, after the CA's file moved to `kera_tls::CaFile` (#229); another CA's file, the system bundle, a file that doesn't exist and plain TCP were refused as before.
It passed once more over both halves on 27 December 2026, against PostgreSQL 17.12 in plain TCP, after a server that takes a statement a little at a time came not to be given up (#233).

| Path | URL's query | Result |
|---|---|---|
| Each mode | `sslmode=prefer`, `require`, `verify-ca` or `verify-full`, with `sslrootcert=ca.pem` | passes; the server's log has `TLSv1.3`, `TLS_AES_256_GCM_SHA384` |
| The host as an address | `sslmode=verify-full&sslrootcert=ca.pem` at `127.0.0.1` | passes |
| No TLS | none | refused: no pg_hba.conf entry, no encryption |
| System bundle | `sslmode=verify-full` | refused: `UnknownIssuer` |
| Wrong password | `sslmode=verify-full&sslrootcert=ca.pem` | refused: password authentication failed |
| A server without TLS | `sslmode=verify-full&sslrootcert=ca.pem` | refused: TLS is required, and the server doesn't offer it |
| A server without TLS | `sslmode=prefer` | passes, in plain TCP |
