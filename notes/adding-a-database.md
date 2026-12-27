# Adding a database

This note is for whoever adds a fourth database to Keratine, such as Oracle, SQL Server or DB2.
It says what a driver is, what each method has to do so that an application moves to the new database by changing its URL alone, and what the SQLite, MySQL and PostgreSQL drivers already decided, so that a new one doesn't decide it again differently.
Oracle is the running example, since it is the database most often asked for and differs from the other three in the most places.

`notes/decisions/drivers.md`, `sqlite.md` and `network-drivers.md` have the reasons behind the three drivers; this note is the checklist that follows from them.

## What a driver is

A driver is a crate of its own, `keratine-<database>`, whose crate name is `keratine_<database>`, as `keratine-oracle` and `keratine_oracle`.
It depends on `keratine-db` and on `kera-*` crates, never on `keratine-core`, and nothing in `keratine-db` knows it exists.
It implements three traits of `keratine_db`, and for `async fn`s two more ([The async half](#the-async-half)):

| Trait | What implements it | What it does |
|---|---|---|
| `Connection` | `OracleConnection` | Runs statements on one open connection |
| `Connect` | `OracleOptions` | Opens connections for a pool, and names what they are to |
| `Driver` | `OracleDriver` | Reads a URL of its schemes into an `OracleOptions` |

An application then adds it beside the others, and changes nothing else:

```rust
let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver).with(OracleDriver);
let db = drivers.open(&url, PoolConfig::default())?;   // oracle://user:password@db.local:1521/FREEPDB1
```

The crate's layout follows `keratine-postgres`:

```text
keratine-oracle/
  BUILD.bazel        rattle_library, rattle_test, and rattle_binary for live_check
  README.md          the live runs that passed, with the commands that start each server
  live/main.rs       live_check: the driver against a real server
  src/lib.rs         what it supports, in the crate's doc comment
  src/options.rs     OracleOptions, from_url, Connect, and OracleDriver
  src/connection.rs  OracleConnection and its Connection impl
  src/sql.rs         placeholders, and the other text the driver reads or writes
  src/tests.rs       unit tests
```

## First decision: the protocol in Rattle, or a C library

The three drivers took two roads, and `notes/decisions/drivers.md` ("SQLite through C, MySQL in Rattle") and `notes/decisions/network-drivers.md` ("PostgreSQL in Rattle") explain each.

- **The protocol in Rattle,** as MySQL and PostgreSQL: the code that reads what the server sends is inside what Rattle proves, the binary needs no foreign code, and its verdict assumes nothing.
  This is the default, and a protocol whose client side is small and documented should take it.
- **A C library through a shim,** as SQLite: only when there is no protocol, or writing it is out of proportion.
  A new dependency on C needs its reason in `notes/decisions/drivers.md`, and every program that links the driver names it in `axioms` and its C library in `cc_deps`, as `example-todo` does for SQLite.

For Oracle the choice is hard either way:

- Oracle's wire protocol (TNS, with TTC on top) is not publicly specified.
  Open-source clients that speak it without Oracle's libraries exist, and are the reference for one in Rattle: python-oracledb's thin mode, node-oracledb's thin mode, and go-ora.
  Their login alone (O5LOGON, with the verifier types of 11g and 12c, which use PBKDF2 that `kera-sha` already has) is more work than MySQL's whole driver, and a server's upgrade can change what it sends.
- ODPI-C, Oracle's open-source C layer, would make the Rattle side as thin as SQLite's, but it loads Oracle Instant Client at run time, a closed binary that can't be built from source as SQLite's amalgamation is.
  The verdict would then assume all of Instant Client, and every machine that runs the program needs it installed.

Write down which was chosen and why in `notes/decisions/drivers.md` before the code, as "SQLite through C, MySQL in Rattle" does.
If it is C, keep to the shim's rules in `AGENTS.md`: handles as integers, text as slices, no raw pointer on the Rattle side, and one module (`ffi.rs`) that holds every foreign function.

## The contract of each method

Each rule below is what the three drivers already do; a driver that breaks one makes an application's code depend on the database again.

### Placeholders: `?` everywhere

The application writes `?` for every parameter on every database.
A database that numbers or names its parameters gets them rewritten by the driver: PostgreSQL's driver writes `$1`, `$2`, … (`keratine-postgres/src/sql.rs`), and Oracle's would write `:1`, `:2`, ….
The rewriting skips whatever the database's lexer would: for Oracle, strings in `'…'` with `''` inside, the alternative quoting `q'[…]'` (and its other delimiters), identifiers in `"…"`, and comments `--` and `/* … */`.
`??` stands for a `?` that stays, as in PostgreSQL's driver and in JDBC.
If the SQL has no `?`, it goes as it is, so SQL written in the database's own style still works, and the server counts its parameters.

### Statements: one per call, and no value in SQL text

- `execute` and `query` run exactly one statement, and a second one in the same text is refused, by the server or by the driver.
  This is what makes SQL built by concatenation unable to stack a second statement.
  `execute` returns how many rows the statement changed, and nothing else: a generated key is `insert`'s to return.
- A parameter is never written into SQL text: it is bound, as MySQL's prepared statements and PostgreSQL's Bind do.
  MySQL's `rewrite_batched_statements` keeps that rule, and the feature of Connector/J that breaks it (joining UPDATEs with `;`) was left out for that reason.
- `execute_batch` runs a script of several statements with no parameters, as a schema file is.
  Oracle runs one statement per call, so its driver splits the script itself, outside strings and comments; a PL/SQL block (`BEGIN … END;`, `CREATE PROCEDURE …`) holds `;` inside it, so take the SQL*Plus convention of a line with `/` alone to end one, and say so in the driver's docs.
- Each connection keeps its prepared statements by their SQL text, up to `statement_cache` (64 by default), in a `HashMap` with a `RandomState`, since the SQL text may come from input.
  On a kept statement that the server has lost, prepare again and run once more, but only where the failure changed nothing.
  Oracle's own statement cache (OCI's, or the cursor ids that TTC reuses) plays this part.

### Values

`keratine_db::Value` has five variants, and every driver maps its types onto them the same way, so that `row.get::<T>` reads the same column the same way everywhere:

| Database type | `Value` | Why |
|---|---|---|
| Integers | `Int` | |
| Floating point | `Float` | |
| A boolean | `Int` 1 or 0 | SQLite and MySQL keep one so, and `row.get::<bool>` reads it |
| NUMERIC, DECIMAL, dates, times, intervals, UUIDs, JSON | `Text` | No precision is lost to a float or a time zone |
| Bytes (BLOB, bytea, RAW) | `Blob` | |
| Text (CHAR, VARCHAR, CLOB) | `Text` | |
| NULL | `Null` | |

For Oracle:

- `NUMBER` with a scale of 0 and a value that fits an `i64` becomes `Int`, and any other `NUMBER` becomes `Text`, as MySQL's BIGINT UNSIGNED above `i64::MAX` does; `BINARY_FLOAT` and `BINARY_DOUBLE` become `Float`.
- `DATE` (which has a time), `TIMESTAMP` and its zoned forms become `Text`, in a form such as `2026-03-09 14:05:06.123456` that the other drivers give, whatever the session's `NLS_DATE_FORMAT` says.
- `BOOLEAN` (23ai and later) becomes `Int` 1 or 0, and a parameter `Int` 1 or 0 has to bind to a `NUMBER(1)` column as well as to a `BOOLEAN` one.
- `CLOB` and `NCLOB` become `Text` and `BLOB` becomes `Blob`, read whole; a LOB that a driver streams is a feature for later, not a different type.
- Oracle stores an empty string as NULL. The driver can't hide that, so say it in the crate's docs, since `params![""]` reads back as `None`.

Parameters go the other way: an `Int` has to bind where the column is a number, a boolean or text, as PostgreSQL's driver gets by sending every parameter as text with no type and letting the server infer it.

### Errors

Every failure is a `DbError` whose `ErrorKind` the application can act on:

| `ErrorKind` | SQLite | MySQL | PostgreSQL | Oracle |
|---|---|---|---|---|
| `UniqueViolation` | 2067, 1555 | 1062, 1586 | SQLSTATE 23505 | ORA-00001 |
| `ForeignKeyViolation` | 787 | 1216, 1217, 1451, 1452 | 23503 | ORA-02291, ORA-02292 |
| `Concurrency` | SQLITE_BUSY, SQLITE_LOCKED | 1213, 1205, 3572, MariaDB's 1020 | 40001, 40P01, 55P03 | ORA-00060 (deadlock), ORA-08177 (can't serialize), ORA-00054 (`NOWAIT`) |
| `Connection` | can't open, I/O | 1045 (login), 2006, 2013 (lost) and others | class 08, 28, 57P, FATAL | ORA-01017 (login), ORA-03113, ORA-03114, ORA-12xxx |
| `Statement` | the rest | the rest | the rest | the rest |
| `Usage` | a URL that can't be read | a URL or an option that can't be read | the same | the same |

Use `DbError::from_database(kind, code, sql_state, message)` for a database with numeric codes, as Oracle's `ORA-` numbers are, and `DbError::with_sql_state` for one with SQLSTATE alone, as PostgreSQL.
A `Connection` error marks the pooled connection broken, and the pool closes it instead of handing it out again, so a failure that leaves the connection out of step with the server has to be a `Connection` error.
Every later call of the caller that holds it is refused before it reaches the driver, so a driver needs no guard of its own against a late reply.
A right that the role lacks is a `Statement` error, and only a refused login a `Connection` one; if the server ends the transaction or the session over it, the driver has to know that ("A right that is missing (#197)" in `decisions/drivers.md`).
`Concurrency` is for a transaction that lost to another one, a deadlock's victim, a serialization failure or a lock that wasn't free in time, which an application runs again; it must leave the connection in step with the server, or it is a `Connection` error.
`Usage` is for what the program asked wrongly before any server saw it, such as a URL's option with a bad value, so that an application that retries `Connection` errors doesn't retry a typo.
A method that reads input from the server returns `Err` on anything malformed: a panic aborts the whole process (`AGENTS.md`).

### The new row's key: `insert`

`insert(sql, params, key)` returns the key that the database generated, so the same code gets the new row's id everywhere.
The trait has no default for it, since each database has its own source: SQLite and MySQL report the id with the INSERT's reply, and their drivers return it.
SQLite's says nothing of a row that an upsert updated, nor of one in a `WITHOUT ROWID` table, so for `ON CONFLICT … DO UPDATE` and for such a table its drivers append `RETURNING key` as well (#110, #120); find out what a new database reports there.
PostgreSQL has nothing of the kind, so its driver appends `RETURNING key`.
A key that is no integer should be refused before the row is written, since outside a transaction it is committed by the time that the driver reads it: PostgreSQL's driver returns `key & -1::bigint`, which exists for integers alone, and SQLite's a `CASE` that fails (#128).
Oracle neither; its driver appends `RETURNING key INTO :n` with an output bind, which is how Oracle's JDBC driver returns generated keys.
Of an INSERT of several rows, a driver gives the id that its database has at hand, the first row's or the last one's; say which in the trait's comment and the skill file, and check it live (#127).
`key` is the column's name as the application wrote it; write a plain name unquoted, so that the database folds its case as it folded the table's (Oracle folds to upper case).

### Transactions

`transaction` calls `Connection::begin(options)`, then `commit` or `rollback`, and for a transaction inside another `savepoint`, then `release_savepoint` or `rollback_to_savepoint`.
The defaults send standard SQL through `execute_batch`: `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT name`, `RELEASE SAVEPOINT name` and `ROLLBACK TO SAVEPOINT name; RELEASE SAVEPOINT name`.
The pool tells observers of each as a statement, in those words, whatever the driver sends.

- **`begin` is the one that every driver writes,** since `TransactionOptions` has an isolation level and read-only, and no SQL for them is common: PostgreSQL takes them in `BEGIN`, MySQL in `SET TRANSACTION` before `START TRANSACTION READ ONLY`, and SQLite has one level and `PRAGMA query_only`.
  The default refuses options with a `Usage` error, so a driver without its own `begin` never runs a transaction at a level that wasn't asked for.
  A level that the database lacks becomes the next stronger one; Oracle has `READ COMMITTED` and `SERIALIZABLE`, so `REPEATABLE READ` becomes `SERIALIZABLE`, and `READ UNCOMMITTED` becomes `READ COMMITTED`.
- **Oracle starts a transaction by itself** with the first change, and `BEGIN` alone is the start of a PL/SQL block there, so its `begin` sends `SET TRANSACTION ISOLATION LEVEL …` or `SET TRANSACTION READ ONLY` when options ask, and nothing otherwise.
  It has `SAVEPOINT` and `ROLLBACK TO SAVEPOINT` but no `RELEASE`, so `release_savepoint` does nothing and `rollback_to_savepoint` sends the rollback alone.
- **Override the rest where the protocol has a cheaper way,** as the MySQL driver sends each as one COM_QUERY, since its `execute_batch` turns multi-statements on and off around a script.
- **`commit` has to fail if nothing was committed.**
  PostgreSQL answers the `COMMIT` of a transaction that an error aborted with `ROLLBACK` and no error, and its driver turns that into one.

- **`in_transaction` says whether a transaction is open,** whoever opened it, from what the server last said, so that it costs no round trip where the last reply said it.
  The pool rolls back what a script or a statement of the application's left open before it hands the connection to anyone else, and refuses the statements of a `transaction` that the database has ended by itself; the default, `None`, says that the driver can't tell, and the connection goes back as it is.
  OCI has it as the attribute `OCI_ATTR_TRANSACTION_IN_PROGRESS`, and TTC in the end-of-call status.

Outside `transaction`, every statement commits by itself on every database, which for Oracle means the driver commits after each statement (OCI's `OCI_COMMIT_ON_SUCCESS`, or TTC's auto-commit flag).

### A lock by name: `lock` and `unlock`

`with_lock(name, limit, work)` of a pooled connection calls `Connection::lock` until it says that the connection has the lock, and `unlock` afterwards; `keratine-migrate` runs each schema change under one, so a driver without them can't migrate.
The defaults refuse with a `Usage` error, so a driver compiles without them.

- The lock belongs to the session, and the database lets it go when the session ends, however it ends; `unlock` fails if the session no longer had it, and the pool then closes the connection.
- Ask without waiting and return `Lock::Busy`: the pool waits and asks again, so that `read_timeout` bounds each question.
- It has to outlive a `COMMIT` where the database's schema changes commit, as MySQL's and Oracle's do.
- Make the name fit: MySQL's is the whole server's and 64 characters at most, PostgreSQL's a `bigint`, so both drivers send a digest, and MySQL's has the database in it.
- A database with one writer and no such lock opens its write transaction instead and returns `Lock::HeldByTransaction`, as SQLite's and libSQL's drivers do; the pool commits it.
- For Oracle: `DBMS_LOCK.REQUEST` with a handle from `ALLOCATE_UNIQUE`, `timeout => 0` and `release_on_commit => FALSE`, which needs a grant on `DBMS_LOCK`; its answer 1 is `Busy`.

`notes/decisions/drivers.md` ("A lock by name (#184)") has the reasons.

### Large results: `query_each` and `Fetch`

`query_each(sql, params, fetch, each)` hands each row to a callback and keeps none.
`Fetch::Stream` has the server send the whole result and the driver read it a row at a time; `Fetch::Cursor(n)` asks for `n` rows at a time; `Fetch::Configured` is `Cursor(n)` if the URL has `fetch_size=n`, and `Stream` without it.
The application sets it on a `Database` or a connection, `db.with_fetch(Fetch::Cursor(1000))`, and the pool passes it to the driver with each `query_each`.
An error from the callback stops the reading, and the driver reads and drops what the server still sends, or closes the cursor, so the connection stays in step; check that with a callback that stops after 250 rows, as both live checks do.
Oracle fetches in arrays anyway (the prefetch and array size of OCI, or the row count of a TTC fetch), so `Cursor(n)` is that size, and `Stream` a size the driver picks, such as 100.
The trait's default reads every row first, so a driver can start without it and the application's code still runs.

### Batches: `execute_many`

`execute_many(sql, batch)` runs one statement for each list of parameters and returns the rows changed in all.
Each driver uses what its protocol has to save round trips:

- MySQL rewrites an INSERT into statements of many rows with `rewrite_batched_statements=true`, and runs others a row at a time.
- PostgreSQL pipelines Bind and Execute under one Sync, a thousand rows for each round trip, and rewrites INSERTs too with `rewrite_batched_inserts=true`.
- Oracle has array DML: one execution binds an array for each parameter (OCI's iterations, TTC's bind arrays), which is the fastest of all and needs no rewriting.

Say in the docs whether a batch that fails part way keeps the rows before the error: PostgreSQL's doesn't outside a transaction, MySQL's and SQLite's do, and Oracle's array DML keeps them unless the driver rolls back, so an application that needs all or nothing runs the batch in `transaction`.

### The rest of `Connection` and `Connect`

- `is_alive` is the cheapest round trip that runs nothing: MySQL's COM_PING, PostgreSQL's Sync alone, Oracle's ping (OCI's `OCIPing`, or the TTC ping).
  The pool calls it only for a connection that has rested longer than `PoolConfig::validation_interval`, and gives it a limit, which the driver sets on its socket for the check alone.
- `Connect::connect_within` is `connect` with no more time than a limit, for a caller that has just found a connection dead; a driver that waits for a server lowers its own timeout to it.
- A driver that speaks its protocol over TCP puts a `keratine_db_wire::Wire` under it, for the plain half and the async one, over TCP or TLS, and tells it with `set_limit` which `keratine_db::Limit` is in force: `connect_timeout`, what was left of `acquire_timeout`, the check's, or `read_timeout`; a read or a write that fails then gives the error that names the limit (#162).
  After a failed write the driver sends nothing more, not even its goodbye, since a part of a statement may have gone out (#163).
- `Connect::target` names the database as OpenTelemetry's semantic conventions do, with `system` as their `db.system.name` (`oracle.db` for Oracle), `namespace` as the database or service name, and the host and port; never the password.
  `keratine-otel` needs no change for a new database.
- `Connect::connection_limit` caps the pool when more connections make no sense, as SQLite's in-memory database caps it at one; a server database leaves it `None`.

### URLs and options

- The URL is `scheme://user:password@host:port/database?option=value&…`, and `keratine_db::DbUrl::parse` takes it apart, with percent-decoding and IPv6 hosts in brackets; a driver with a parser of its own starts with `keratine_db::split_options`.
  Oracle's would be `oracle://user:password@host:1521/service_name`.
- Options are in snake_case, as the other drivers' are, and keep the names they already have where they mean the same: `statement_cache`, `fetch_size`, and TLS options in the database's own words where it has them (`sslmode` for PostgreSQL); an unknown option, one with no `=` (`DbUrl::valueless_option`) and a bad value are `Usage` errors that name the option, and an unknown one's never its value, which may be a secret.
  No message quotes another part of the URL, and the first wrong option in the URL's order is the one named, since an unescaped password or token is cut into pieces that look like a port or an option ("One URL picks the database" in `notes/decisions/drivers.md`, #160); copy the test `no_part_of_a_secret_is_in_an_error_or_in_debug`.
- An option that only TLS uses, such as a CA's file, is an error where TLS is off, in a URL and in `open` (#161).
- A CA's file is a `kera_tls::CaFile` in the options, which each login over TLS gives to `keratine_db_wire::anchors_of` for its `TlsConfig`: it reads the file once, and again when it has changed (#218); copy the tests `many_logins_over_tls_read_the_ca_file_once` and `the_next_login_sees_a_ca_file_that_was_replaced`.
- TLS is off by default, as MySQL's is, and every mode that uses it checks the server's chain, as `kera-tls` does with rustls-webpki, and, unless it is turned off, the host name; there is no mode that encrypts without checking (see "MySQL details" in `notes/decisions/network-drivers.md`).
  `kera-tls` speaks TLS 1.3 only, which Oracle's TCPS supports from 23ai; Oracle's own network encryption (not TLS) would be a new piece of work.
- The `Debug` of the options leaves out the password.
- A password goes in clear only over TLS; a login that proves the password without sending it, as SCRAM does, is preferred, and one that is broken, as md5 is in PostgreSQL, is refused.

### Text that reaches the protocol

Anything that the protocol reads as a C string, such as SQL, a statement's name or a login parameter, is checked for a NUL first, since the rest would otherwise be read as the message's next fields (`keratine-postgres/src/message.rs`).
A length that the server sends is bounded before it sizes anything, and a count that it sends doesn't size a vector before the items arrive.

## The async half

A driver may have a second half for an `AsyncDatabase`, whose statements are futures that hold no thread while they wait ("`keratine-db`'s async half (#207)" in `notes/decisions/async.md`).
It is optional: a driver without it is refused by `Drivers::open_async` with a `Usage` error, and works in a `Database` as before.
A database that runs in the process, as SQLite, has no socket to wait for, and its statements run on the thread that polls; what its half waits for is another writer's lock, up to its busy timeout.
`keratine-sqlite/src/async_connection.rs` does that by trying each call of the plain half with no patience, and again once the lock may be free ("SQLite's async half: only its locks are waited for (#212)" in `notes/decisions/async-drivers.md`).

| Trait | What implements it | What it does |
|---|---|---|
| `AsyncConnection` | `AsyncOracleConnection` | Runs statements on one open connection, each as a boxed future (`Waiting`) |
| `AsyncConnect` | `OracleOptions`, which implements `Connect` too | `connect_async(&reactor)`; `target` and `connection_limit` are `Connect`'s |
| `Driver::async_connector` | `OracleDriver` | The same URL and options, as an `AsyncConnect` |

Everything above holds for it: the placeholders, the values, the errors and their kinds, `insert`'s key, the transactions' SQL and the URL's options.
**Write what a connection sends and reads once, as `async fn`s over a `keratine_db_wire::Wire`, for both halves**, as `keratine-postgres/src/session.rs` and `keratine-mysql/src/session.rs` do.
A `Wire` that was connected with a reactor waits there, and one that was connected without blocks inside the poll, so `Connection`'s methods are `now(self.session.query(sql, params))` and `AsyncConnection`'s `Box::pin(self.session.query(sql, params))`.
It has TCP and TLS, the limits and their messages, and the goodbye, so a driver in Rattle needs neither a socket nor `kera_tls::ClientConnection` itself.
The shared part waits for nothing but its `Wire`, or the plain half's `now` gives an error.
"The PostgreSQL driver's async half (#208)" in `notes/decisions/async-drivers.md` says why, and "The MySQL driver's async half (#209)" there what a protocol whose errors don't say the transaction's status adds.
What differs:

- **A method never blocks its thread.**
  Sockets are `kera_async::TcpStream`s on the reactor that `connect_async` is given, names are looked up with `Reactor::look_up`, and TLS is `kera_tls::ClientConnection` over them; a `Wire` is all of it.
  A result that comes faster than it is read gives the thread back as well, by `TcpStream::read`; what reads by `try_read` keeps a `kera_async::Budget`.
- **A future may be dropped at any of its waits, and the driver has nothing to undo.**
  The pool marks a connection as broken before each call and clears the mark when the call is done, so after a call that was dropped it calls no method again and drops the connection.
  A driver may therefore keep half a message in its buffer over a wait, and needs no state that tells how far it got.
- **Dropping the connection closes the socket at once.**
  `Drop` can't wait, so a goodbye that the protocol has, as MySQL's COM_QUIT and PostgreSQL's Terminate, goes out by one `try_write` whose error is ignored, and only if no write was dropped or failed: a part of a message may have gone out before it.
  `Wire::goodbye` keeps to that; a driver without it needs a flag, set as each write begins and cleared as it ends.
  The server rolls an open transaction back when it sees the end of the connection, which a server that is running a statement may do only once that is done.
  Where the session isn't the socket, as libSQL's stream over HTTP, a drop may tell the server nothing, and the server's own limit ends the transaction: find out how long that takes, and have the driver end it if that is long, as libSQL's does ("A dropped transaction is ended by a thread (#216)" in `decisions/async-drivers.md`).
- **Dropping the future of `connect_async` closes what it has opened**, which a `TcpStream` in a local variable does by itself.
- **`in_transaction` answers from what the server last said, and is no future**, since the pool asks when a connection is dropped.
  Only `Some(false)` lets the connection go back to the pool, so a driver that never says it logs in again for every caller.
  `None` is for a reply that didn't say, as MySQL's error; the pool then calls `ask_in_transaction`, once, where it can wait: at once after a failed call outside a transaction, and before the next statement inside one.
  After that `in_transaction` has to know.
- **`ping` has no limit to keep**, and `connect_async` has only the driver's own `connect_timeout`: the pool drops either future when its time is up.
  So there is no twin of `connect_within`, and nothing to set on the socket and to restore.
- **`read_timeout` means the same**: the driver gives it to each wait as a `kera_async::Limit` of that name, and an error of a wait that ran out is a `Connection` error with that message (`kera_async::ran_out` tells it from the kernel's).
- **`lock` asks and doesn't wait**, and says `Lock::Busy`; the pool sleeps on the reactor and asks again.
- **`query_each` calls `each` between two waits.**
  It is no future, so a slow one holds the thread; an error from it is handled as in the plain half.

Its checks are the plain half's, run over both, and one more: a query and a transaction dropped at each wait, by polling the future a number of times by hand, after which the pool holds no connection with an open transaction or an unread reply.
`keratine-db/src/async_tests.rs` does it over a driver made for tests, which is a short example of the traits as well.
`keratine-db/testing` has what a driver's own checks need: `Half` and `Db`, over which one check runs with either half, and `drop_at`; `live/main.rs` and `src/tests.rs` of `keratine-postgres` and `keratine-mysql` use them.

## What the application still writes per database

Keratine doesn't rewrite SQL that the databases spell differently, and an application branches on `db.target().system` for it, or has `keratine-migrate` do so for a table's definition, as `example-todo` does with `Migration::on`:

```rust
match db.target().system.as_str() {
    "mysql" => "… id BIGINT AUTO_INCREMENT PRIMARY KEY …",
    "postgresql" => "… id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY …",
    "oracle.db" => "… id NUMBER(19) GENERATED ALWAYS AS IDENTITY PRIMARY KEY …",
    _ => "… id INTEGER PRIMARY KEY AUTOINCREMENT …",
}
```

For Oracle, also: `CREATE TABLE IF NOT EXISTS` only from 23ai, `FETCH FIRST n ROWS ONLY` in place of `LIMIT n`, no `BOOLEAN` before 23ai, and the empty string that is NULL.

## Tests and checks

- **Unit tests** in `src/tests.rs`, which need no server: placeholder rewriting with every kind of quote and comment, values from each type, the error mapping, the URL and its options, messages built byte for byte, and the parser on cut and malformed input.
  `keratine-postgres/src/tests.rs` is the model.
- **A live check**, `live/main.rs`, run with `bazel run //keratine-oracle:live_check -- URL`: every kind of value written and read back, a unique violation, a rollback, a nested transaction undone with the outer one kept, an isolation level seen by what another connection's commit shows, a change refused in a read-only transaction, a deadlock between two connections whose victim gets `Concurrency`, the statement cache counted by the server's own statistics, `insert`, `query_each` streamed and with a fetch size, a callback that stops early, and `execute_many` with a batch that fails part way.
  `keratine-postgres/live/main.rs` and `keratine-mysql/live/main.rs` are the models; record each run that passed, with the commands that start the server, in the crate's `README.md`, as `keratine-mysql/README.md` does.
  For Oracle, `docker run -d -p 127.0.0.1:1521:1521 -e ORACLE_PASSWORD=… gvenzl/oracle-free` starts a server.
- **Migrations on it:** the driver goes into `keratine-migrate/live/main.rs`, whose check has four programs migrate at once, a script fail halfway, and a session die with the lock.
  `Migrations::pending` tells a table that isn't there by its SQLSTATE, `42P01` or `42S02`, or by SQLite's catalog, so a database that says it another way, as Oracle's ORA-00942 does, which is also what a role without the right to read gets, needs a way of its own in `keratine-migrate/src/history.rs`.
- **The example on the new database:** `bazel run //example-todo:todo -- --db oracle://…`, after adding the table's definition for it.
- **`bazel test //...`** passes, which also proves the new crate memory safe.
  For a fast loop before that, `rattle build --unproved` compiles a program in seconds (`skills/rattle-coding/SKILL.md`, "The build loop").

## Proofs

The driver starts in Rattle's Rust dialect, as `.rs` files, and Rattle proves it memory safe with no contracts.
The reader of what the server sends is where contracts pay, as MySQL's `frame.rt`, `fields.rt`, `rows.rt` and `replies.rt` show: that it takes exactly one message, never reads past it, and refuses what is malformed.
Move it to `.rt` once the driver works, and read Rattle's own skill before writing a contract.

## Where else to write it down

- `README.md`: the table of databases under "Modules", "A database", and "Status", which names the servers that the drivers were checked against.
- `notes/status.md`: what was proved and which live runs passed.
- `AGENTS.md`: the line under "Design Principles" that names the drivers, and the `live_check` command under "Building".
- `notes/decisions/drivers.md`: the road taken in "First decision", and in `notes/decisions/network-drivers.md` anything that differs from the three drivers.
- `example-todo/src/schema.rs`: the table's definition for the new database, and `example-todo/BUILD.bazel` and `src/main.rs`: the driver in `Drivers`.
