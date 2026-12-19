# keratine-postgres

A `keratine_db` driver for PostgreSQL, written in Rattle with no C library.
`src/lib.rs` says what it supports, and "PostgreSQL in Rattle" and "Large results and batches" in `notes/decisions.md` say why.

## Checking it against a live server

`live_check` creates a table, writes every kind of value, reads it back, checks a unique violation, a rollback, stacked statements and the statement cache, and drops the table.
Then it checks the options for large volumes: `execute_many` pipelined and with `rewrite_batched_inserts`, an upsert, a batch that fails part way and changes nothing, `query_each` streamed and with fetch sizes of 1000 and 7, a callback that stops early, and a fetch size and a batch inside a transaction.
It prints `ok`, or the error and exits with 1.

```sh
docker run -d --name keratine-postgres -e POSTGRES_USER=kera -e POSTGRES_PASSWORD=kerapw -e POSTGRES_DB=keratine \
    -p 127.0.0.1:5433:5432 postgres:17
bazel run //keratine-postgres:live_check -- postgres://kera:kerapw@127.0.0.1:5433/keratine
```

It passed against PostgreSQL 17.12 on 20 December 2026, over plain TCP with SCRAM-SHA-256, PostgreSQL's default.
TLS (`sslmode`) has not been checked against a live server yet.
