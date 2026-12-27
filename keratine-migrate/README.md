# keratine-migrate

Runs a list of numbered SQL scripts against a `keratine_db::Database`, each once and in order, and writes them down in the table `keratine_migration`.
`src/lib.rs` shows how a program uses it, `plugins/keratine-web/skills/keratine-web/references/database.md` ("Migrations") says how to write scripts and what to do during a rollout, and `notes/decisions/migrations.md` says why it is built this way.

It has no driver among its dependencies.
Its tests run on SQLite, in memory and in files, and have six pools of the same file migrate at once.

`Migrations::run` runs what hasn't run, and `Migrations::pending` says what that is and changes nothing.

## Checking it against a live server

`live_check` asks what is pending on a database with nothing, with a script missing and up to date; on PostgreSQL it asks as a role that may only read too, and as one that may not, which is an error and not taken for a new database.
The role that may only read calls `run` there too: refused where the table is to be made, and where a script is pending, with an error that names `INSERT INTO keratine_migration`, and given an empty list where the schema is up to date.
It makes the roles `migrate_reader` and `migrate_nobody` there and drops them, so its own role has to be allowed to.
Given a second URL, of the same database with a role or a token that may only read, it has that one call `run` and `pending` too, which was tried on libSQL alone; what it wants to see is `Kept::Nothing`, an error of kind `Statement`, and a pool that goes on after it.
Then it runs a list from nothing, again, with a step added, and with a script that was changed, which is refused.
A script then fails halfway: on MySQL what ran before the failure stays, the next run is refused, and it goes on once the part is undone by hand; on PostgreSQL and libSQL nothing stays.
Four pools, as four programs, run the same six scripts at once, and each script runs once between them.
Then it checks the lock alone: a second connection that waits no longer than it was told, a lock that is free once its connection is back in the pool, and one that is free once its session was killed; on libSQL, the server gives the lock to the one that waits after five seconds, and the first holder is told and has lost its rows.
Last, a script runs outside a transaction, `CREATE INDEX CONCURRENTLY` on PostgreSQL and a plain one on MySQL: four pools run it at once, while an older transaction holds it up for a second, and it runs once; then a unique one fails over two rows that are alike, the next run is refused, and it runs once the part is undone by hand, which on PostgreSQL is an invalid index.
On libSQL such a list is refused, and nothing of it runs.
It prints `all checks passed`, or the error and exits with 1.
It drops `keratine_migration` and its own `migrate_*` tables, so point it at a scratch database.

```sh
skills/live-check/scripts/servers.sh up mysql mariadb postgres libsql
bazel run //keratine-migrate:live_check -- 'mysql://kera:kerapw@127.0.0.1:3307/keratine?allow_public_key_retrieval=true'
bazel run //keratine-migrate:live_check -- mysql://kera:kerapw@127.0.0.1:3309/keratine
bazel run //keratine-migrate:live_check -- postgres://kera:kerapw@127.0.0.1:5433/keratine
bazel run //keratine-migrate:live_check -- http://127.0.0.1:8099
```

A libSQL server that asks for a token takes the public key that its tokens are signed with, and `"a": "ro"` is a token that may only read:

```sh
openssl genpkey -algorithm ed25519 -out key.pem
b64() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
token() {
    printf '%s.%s' "$(printf '{"alg":"EdDSA"}' | b64)" "$(printf '{"a":"%s"}' "$1" | b64)" > signed
    echo "$(cat signed).$(openssl pkeyutl -sign -rawin -inkey key.pem -in signed | b64)"
}
docker run -d --name keratine-libsql-auth -e SQLD_AUTH_JWT_KEY="$(openssl pkey -in key.pem -pubout)" \
    -p 127.0.0.1:8098:8080 ghcr.io/tursodatabase/libsql-server:latest
bazel run //keratine-migrate:live_check -- "http://127.0.0.1:8098?authToken=$(token rw)" "http://127.0.0.1:8098?authToken=$(token ro)"
```

It passed on 25 December 2026 against MySQL 8.4.11, MariaDB 11.8.10, PostgreSQL 17.12 and `sqld` 0.24.33 (ebdb7b6d, 2026-12-16), each over plain TCP or HTTP on the loopback.
On MySQL, MariaDB and PostgreSQL one of the four pools ran all six scripts and the others none; on `sqld` they shared them, as 1 and 5, 2 and 6, 3, and 4, since the lock is let go after each script and the server gives it to another that waits.
On PostgreSQL the index was made by one of the four, 1.0 s after they started, and the others, which found nothing left to run, ended within 0.15 s after it.
On `sqld` the connection that waited got the lock after 5.0 s, and the first holder's error was `Transaction timed out (TRANSACTION_TIMEOUT)`.

Apart from the live check, a user with `SELECT` on `keratine_migration` alone called `run` that day on the same MySQL and MariaDB, and a token with read access (`"a": "ro"`) on the same `sqld`: each got an empty list on a schema that was up to date, and an error with a script pending.
It passed again that day against the same four servers, and against `sqld` with the two tokens above, whose reader got `migration 2 (add due) failed, and nothing of it was kept: INSERT INTO keratine_migration: the libSQL server refused this with 403: …` where it had been told that this isn't known (#197).
It passed once more that day against the same four, with MySQL over TLS 1.3, and against PostgreSQL 17.12 over TLS 1.3 with `sslmode=verify-full` too, after `kera-tls`'s client became a state machine (#206).
It passed again on 27 December 2026 against MySQL 8.4.11, MariaDB 11.8.10 and PostgreSQL 17.12 in plain TCP, after the blocking socket moved from `keratine-db` into `keratine-db-wire` (#219).
It passed once more that day against MySQL 8.4.11 and PostgreSQL 17.12, over TLS 1.3 with their CAs' files, after such a file came to be read once and again when it changes (#218).
It passed against MySQL 8.4.11, MariaDB 11.8.10 and PostgreSQL 17.12 in plain TCP again that day, after the message that names a limit came to be made in one place for both halves of the drivers (#223).

`example-todo` started that day over a `todo` table that the version before had made, with a row in it, on SQLite, MySQL and PostgreSQL: it wrote its first migration down, kept the row, and at the second start ran nothing.

What has not been checked: Turso, a proxy such as PgBouncer or ProxySQL in front of the server, and a cluster with several primaries, where MySQL's lock is one server's.

## Left out

- **Undoing a migration**, and making one from the difference of two schemas.
- **A script outside a transaction on SQLite and libSQL**, such as `VACUUM`, since their lock is the write transaction; `run` refuses it.
- **Another name for the table**, for two applications that share one database.
