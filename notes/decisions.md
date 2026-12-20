# Decisions

## Rattle's Rust dialect first, contracts where they pay

Every crate starts as `.rs` files in Rattle's Rust dialect.
The dialect turns overflow and out-of-bounds indexing into run-time checks, and Rattle proves the result memory safe with no contracts and no handwritten proofs.
Contracts cost proofs, and a web framework is mostly plumbing whose spec would restate its code.
They go where a precise claim says something a reader can't see at a glance: the HTTP request parser (that it consumes exactly one request, and never reads past the buffer it was given), percent decoding, and the MySQL packet reader ("What is proved about MySQL").

## Results instead of panics

Rattle has no unwinding, so a panic aborts the process.
In a server that means one bad request kills every request in flight.
So every method that reads request input returns a `Result`: `path_param`, `param_i64`, `body_json`, `body_as`.
`HttpError` converts from any `std::error::Error` with `?`, as a 500 whose message is logged and not sent.
The only `assert!`s are in route registration, which runs at startup, where failing fast is right.

## Standalone `kera-*` crates

SHA, RSA, JSON and, later, TLS are general, and a program that isn't a web app should be able to take them alone.
They depend on nothing but std and each other, and they are named `kera-*` instead of `keratine-*` to say that they are not part of the framework.

## SQLite through C, MySQL in Rattle

SQLite is a storage engine, not a protocol, so the only way to use it is its C library, linked from the amalgamation.
A C shim passes handles as integers and copies text into Rattle slices, so the Rattle side has no raw pointers, and the trusted surface is the shim plus SQLite itself.
A verified program lists `keratine_sqlite` in its `axioms`, and `example-todo` does.
Its `rattle_test` lists `todo` as well: the test harness is a crate of its own, and Rattle's rules want every crate that brings C, through an `extern` block or `cc_deps`, named in the axioms.

The axioms say that each C function is safe at any arguments, which is stronger than what the shim gives: a handle has to be one that SQLite made and that is still open, used by one thread at a time.
Checking every handle against a table in C was rejected, since it would add a lock and global state to a shim meant to do one SQLite call each, to guard calls that only one private module makes.
Writing the handle's life into `requires` clauses was rejected for now: `ffi.rs` is in the dialect, which takes no contracts, and a verdict with axioms refuses an import whose header has a type with ghost parameters, which such a clause would need.

MySQL is a network protocol, and its client side is small: a handshake, two authentication plugins, the text protocol and prepared statements.
Written in Rattle, the code that parses what a server sends is inside what Rattle proves.
Wrapping libmysqlclient was rejected: it brings OpenSSL, zlib and zstd, a CMake build, GPL licensing, and global and thread-local state that Rattle's FFI contracts can't describe.

## MySQL details

- Parameters always go through server-side prepared statements, so a parameter never becomes SQL text.
  Each connection keeps the statements it prepared, by their SQL text, so a statement used again skips COM_STMT_PREPARE and its round trip.
  It keeps at most `statement_cache` of them (64 by default), and no more than the server's `max_prepared_stmt_count`, which it reads when it connects; the one used longest ago is closed to make room, and all are closed when the connection is dropped.
  The map's hasher has a random key, since an application may build SQL from input and a fixed seed would let a client fill one bucket.
  If the server says a kept statement is gone (error 1243, or 1615 to prepare again), the driver prepares it again and retries, which is safe because the execution failed; if the server is full (1461), it closes every statement it keeps and tries once more.
  `statement_cache=0` closes each statement after its one use, as the driver did before.
- Multi-statements are off for the connection, and `execute_batch` turns them on for its one call with `COM_SET_OPTION`.
  Stacked queries are then impossible in `query` and `execute`, even with SQL built by concatenation.
- `caching_sha2_password`'s full authentication needs TLS or the server's RSA key.
  Over TLS the password goes as it is, NUL-terminated, inside the encrypted connection, as MySQL's own client sends it.
  Without TLS, the key comes from `server_public_key`, or from the server when `allow_public_key_retrieval` is set, which trusts the network, as Connector/J's option of the same name does.
- TLS is off by default, as it was before it existed, and `tls=preferred` or `tls=required` turns it on.
  MySQL's default is preferred, but its generated certificates name no host, so a default that checks certificates would break every container, and one that doesn't would protect nothing.
  Both modes check the chain, against `tls_ca` or the system's bundle, and the host name unless `tls_verify_host=false`; there is no mode that encrypts without checking, as MySQL's `REQUIRED` does, since anyone on the path could then read the password.
  `preferred` uses TLS if the server's greeting offers it; once SSLRequest is sent, a failed handshake fails the connection, with no fallback to plain TCP.
- DECIMAL, dates and times come back as text, so no precision is lost to a float or a time zone.
  A BIGINT UNSIGNED above `i64::MAX` comes back as text too.

## One URL picks the database

Moving an application from SQLite to MySQL or PostgreSQL should change its configuration, not its code, as a JDBC URL does in Java.
Three things kept that from being true, and each now has one answer for every driver.

- **Which driver.**
  `keratine_db::Drivers` holds the drivers that a program names in code, `Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver)`, and `open(url, config)` hands the URL to the one whose scheme it starts with: `sqlite:`, `mysql://` (or `mariadb://`), `postgres://` (or `postgresql://`).
  It is a lookup at run time, which the design principles otherwise avoid, but of a different kind than reflection: what can run is still only what the code registered, and the URL picks among those as a request's path picks among routes.
  A crate that depended on every driver and matched on the scheme itself was rejected: it would link SQLite's C into every program, even one that only talks to PostgreSQL, and make every verdict conditional.
  JDBC's global registry, filled by static initializers, was rejected for the same reason that Keratine has no DI container: a program builds what it uses by calling constructors.
  `DbUrl` takes apart `scheme://user:password@host:port/database?options` for any driver that wants it; the MySQL driver keeps its own parser, which predates it and reads the same URLs.
  `Connect::connection_limit` lets a connector cap its pool, so `sqlite::memory:` gets one connection whichever way it is opened.
- **Placeholders.**
  The application writes `?` on every database, and the PostgreSQL driver numbers them as `$1`, `$2`, … as PostgreSQL's JDBC driver does.
  It skips strings (with E'…' escapes), quoted identifiers, both kinds of comment and dollar quotes, and takes `??` for PostgreSQL's `?` operators, as JDBC does.
  SQL with no `?` goes as it is, so SQL written with `$1` still works, and the server counts its parameters.
- **The new row's key.**
  SQLite and MySQL report the last insert id with every INSERT; PostgreSQL has nothing like it, and `lastval()` was rejected because it fails, and aborts the transaction, in a session that used no sequence.
  `insert(sql, params, key)` returns the key on every database: the SQLite and MySQL drivers take the id that the INSERT's reply reports, and the PostgreSQL driver appends `RETURNING key`, as JDBC's generated keys do on PostgreSQL.
  The column is named by the caller, since PostgreSQL can't say which column is the key, and a plain name goes unquoted, so that PostgreSQL folds its case as it folded the table's.

What still differs is SQL that the databases spell differently, such as a table's definition (`AUTOINCREMENT`, `AUTO_INCREMENT`, `GENERATED ALWAYS AS IDENTITY`).
That is the application's to write, by `db.target().system`, as `example-todo` does for its one table; a dialect layer that rewrote DDL was rejected as a query builder in disguise.

## Large results and batches

Batch jobs read results larger than memory and write rows by the hundred thousand, and Connector/J has options for both: `setFetchSize(Integer.MIN_VALUE)` to stream, `useCursorFetch` with a fetch size to read from a server-side cursor, and `rewriteBatchedStatements` to send an INSERT batch as one statement of many rows.
`keratine_db` takes them as two methods that every driver has, so a job that uses them runs on each database unchanged.

- **`query_each(sql, params, each)`** hands each row to a callback as it is read and keeps none, and returns how many there were.
  A callback rather than an iterator, since the rows borrow the connection, and a callback can't run another statement on it while the result is open, which is what MySQL's protocol requires; a `Row` that the caller wants to keep it copies.
  An error from the callback stops the reading: the driver reads and drops what the server still sends, or closes the cursor, so the connection stays in step, and returns that error.
  `Fetch` says how rows come: `Stream`, the whole result at once and read a row at a time (Connector/J's `Integer.MIN_VALUE`); `Cursor(n)`, at most `n` rows for each request; or `Configured`, the default, which is `Cursor` if the URL has `fetch_size=N` and `Stream` without it.
  It is a setting of the `Database` or the connection, `db.with_fetch(Fetch::Cursor(1000))`, as the fetch size is of a `JdbcTemplate` ("keratine-db as a whole").
  The driver's default reads every row first, so a driver that can't stream still runs the same code.
- **MySQL's cursor** is COM_STMT_EXECUTE with `CURSOR_TYPE_READ_ONLY`, then COM_STMT_FETCH for `n` rows until the server says it sent the last; it needs a prepared statement, so a query with no parameters is prepared too, and kept as any other.
  The server keeps the rows in a temporary table, as the article on Connector/J's options notes, which costs the server and frees the client; streaming costs the client nothing either, but holds the server's locks and the connection until the last row is read.
  A callback that stops early closes the cursor with COM_STMT_RESET.
  Connector/J also needs `useCursorFetch=true` beside the fetch size; here `fetch_size` alone says it, since a fetch size means nothing without a cursor.
- **PostgreSQL's fetch size** is Execute with a row limit, which stops with PortalSuspended, followed by Flush in place of Sync, so that the unnamed portal stays open for the next Execute.
  PostgreSQL's JDBC driver honours a fetch size only inside a transaction, since its Sync ends the implicit one; with Flush it works outside one too.
  Without a fetch size the server sends everything, and the driver still hands over one row at a time.
- **`execute_many(sql, batch)`** runs one statement for each list of parameters, as `addBatch` and `executeBatch` do, and returns the rows changed in all.
  On MySQL with `rewrite_batched_statements=true`, an INSERT or REPLACE of one row becomes statements of many rows, `VALUES (?, ?), (?, ?), …`, each as large as `max_allowed_packet` and the 65,535 parameters of a prepared statement allow, read from the server on the first batch.
  The rows stay parameters of a server-side prepared statement, as they do with Connector/J's `useServerPrepStmts=true`, so no value becomes SQL text.
  A tail such as `ON DUPLICATE KEY UPDATE b = VALUES(b)` is kept; a `?` or `LAST_INSERT_ID` in it, INSERT … SELECT, and SQL that already has several rows are not rewritten.
  Connector/J also joins other statements, such as UPDATE, with `;` into one multi-statement query, which needs the parameters written into SQL text; that was rejected, so they run a row at a time, one round trip each, on a kept prepared statement.
  Pipelining them without waiting for each answer was rejected too: after an error, the statements already sent would still run, outside a transaction too.
- **PostgreSQL's batch** needs no rewriting to save round trips: after one Parse, Bind and Execute for each row go together, a thousand rows for each round trip with Flush between, and one Sync at the end, as PostgreSQL's JDBC driver batches.
  `rewrite_batched_inserts=true`, after the JDBC driver's `reWriteBatchedInserts`, also sends an INSERT's rows as statements of many rows, so that the server runs one statement for many rows: 20,000 rows took 0.13 s rewritten against 0.33 s pipelined.
  As in the JDBC driver, a statement takes 128 rows at most, in sizes that are powers of two (128, 64, …, 1), so that a connection keeps at most eight statements for one INSERT, and 32,767 parameters at most.
  The statements of different sizes go in the same pipeline under the same Sync, so a rewritten batch is all or nothing as well.
  A tail such as `ON CONFLICT (id) DO UPDATE SET name = excluded.name`, or `RETURNING`, is kept; a `?` in it, INSERT … SELECT, `DEFAULT VALUES`, a statement after a `WITH`, and SQL that already has several rows are not rewritten.
  After an error the server skips everything up to the Sync, and everything before it rolls back, so outside a transaction a batch is all or nothing; MySQL's and SQLite's batches keep the rows before the error unless a transaction rolls them back, so a job that needs all or nothing runs its batch in `transaction`.
- **Spring Batch's caveats for PostgreSQL** (its "Database Tips and Tricks" appendix) don't carry over as they are.
  With the JDBC driver, a fetch size streams only on a connection that is not in auto-commit mode, and otherwise the whole result is read into memory; here `query_each` never keeps the rows, and a fetch size works in auto-commit too, by Flush.
  A reader that locks its rows (`SELECT … FOR UPDATE SKIP LOCKED`) and a writer on another connection wait on each other there; here the callback of `query_each` can't run a statement on the connection that holds the locks, so the pattern is to lock a chunk and change it in one transaction, `SELECT … FOR UPDATE SKIP LOCKED LIMIT n` with `query` and the updates on the same `Transaction`, until the query finds no row.
  PostgreSQL aborts a transaction at any error, so a statement that failed in `transaction` can't be retried in it; a statement that may fail goes in a transaction of its own inside, `tx.transaction(…)`, which is a savepoint that the failure rolls back to ("keratine-db as a whole").
- `useServerPrepStmts` and `cachePrepStmts` need no option here: the MySQL driver always prepares statements with parameters on the server and keeps them by their SQL text (`statement_cache`), and the PostgreSQL driver keeps its parsed statements the same way.

Measured on one machine against containers, with every statement in its own autocommit transaction:

| | MySQL 8.4 | MariaDB 11 | PostgreSQL 17 |
|---|---|---|---|
| INSERT, a row at a time | 2,000 rows in 9.5 s | 2,000 rows in 6.6 s | |
| INSERT, `execute_many` | 98,000 rows in 2.0 s, rewritten into 5 statements | 98,000 rows in 1.2 s | 20,000 rows in 0.23 s, and 0.13 s rewritten |
| `query_each`, streamed | 100,001 rows in 0.38 s | 100,001 rows in 0.17 s | 20,000 rows in 0.025 s |
| `query_each`, `Cursor(1000)` | 100,001 rows in 0.30 s, 101 fetches | 100,001 rows in 0.19 s | 20,000 rows in 0.044 s |

## PostgreSQL in Rattle

Like MySQL, PostgreSQL is a network protocol whose client side is small, so `keratine-postgres` speaks protocol 3.0 itself, with no libpq.
libpq would have brought OpenSSL and Kerberos, global state that Rattle's FFI contracts can't describe, and a second crate whose verdict assumes C.

- Every `execute` and `query` goes over the extended protocol, Parse, Bind, Describe, Execute and Sync in one write and one round trip, so a parameter never becomes SQL text and a call runs one statement: Parse refuses a second one.
  `execute_batch` uses the simple protocol, which runs a script.
- Each connection keeps up to `statement_cache` statements parsed under names of its own (`keratine_1`, …), by their SQL text, as the MySQL driver keeps its prepared statements; the one used longest ago is closed to make room, and its Close rides in the next round's write.
  A kept statement that the server lost (SQLSTATE 26000, after `DISCARD ALL`) or that no longer fits its table (0A000, "cached plan must not change result type") is parsed again and run once more, but only outside a transaction, since inside one the error has already aborted it.
- Parameters go as text with no type, and the server reads each as the type its place wants.
  So `params![true]`, which is `Int(1)`, binds to a BOOLEAN column, and the SQL that works on SQLite and MySQL works here.
  Sending typed parameters (int8 for an `Int`) was rejected for that reason: `done = $1` with an int8 is an error on a BOOLEAN column.
  A blob goes in binary, as the raw bytes of a bytea.
- Results come in text: integers to `Int`, floats to `Float`, booleans to `Int` 1 or 0, bytea to `Blob`, and the rest, NUMERIC and dates included, to `Text`, as MySQL's DECIMAL and dates do.
- Authentication is SCRAM-SHA-256, PostgreSQL's default since 14, which proves the client knows the password without sending it, and has the server prove that it knows it too; a server that sends AuthenticationOk without that proof, once SCRAM started, is refused.
  PBKDF2 went into `kera-sha` and base64 encoding beside the decoding in `kera-rsa`, since both are general.
  The iteration count comes from the server, so it is capped at a million rounds.
  A password in clear is sent only over TLS, and md5 is refused: PostgreSQL deprecates it, and a server that asks for it can be asked to use SCRAM.
  The password is not normalized by SASLprep, so a password that SASLprep would change, which takes non-ASCII characters, fails to log in.
- `sslmode` takes libpq's names, but every mode that uses TLS checks the server's chain, for the reason given for MySQL; `prefer` and `require` check the host name too, so `require` is libpq's `verify-full`, and `verify-ca` skips the host.
  Bytes that arrive between the server's `S` and the TLS handshake are refused, since they didn't come through TLS (CVE-2021-23222 in libpq).
- A NUL in SQL, a statement's name or a startup parameter is refused before anything is sent, since the protocol's C strings would end there and the rest would be read as the message's next fields.
- The message reader is dialect code; like MySQL's, it is the candidate for `.rt` contracts that say it never reads past a message.

## Named parameters

`Database` and `PooledConnection` take SQL with `:name` placeholders when the parameters are a `NamedParams`, as Spring's `NamedParameterJdbcTemplate` takes a map, and `named_params! { id: 7, done: true }` builds one.
The methods are the ones that take `?` placeholders, `execute`, `query`, `query_one`, `query_map`, `insert`, `query_each` and `execute_many`: each takes any `Params`, which `&[Value]` and `&NamedParams` both are.
`keratine-db` turns the SQL into the `?` form before a driver sees it, so `Connection` is unchanged and every driver has named parameters with no code of its own.
SQLite could bind `:name` itself, but MySQL and PostgreSQL bind by position, and one form keeps the three alike; the PostgreSQL driver then numbers the `?`s as `$1`, `$2`, … as it does for any SQL.

- **The parameters say the form, and no type does (#31).**
  A `_named` twin of each method was rejected first: it doubled every type's methods.
  Then came a type of its own, as in Spring: `NamedDatabase` from `db.named()`, and a `NamedConnection` from `tx.named()`, each with the whole list of methods again.
  Spring needs the second class because of Java: `update(String, Object...)` can't tell a `Map` of names from an argument, and a transaction's connection is bound to its thread, so there is no second type for a connection at all.
  Here the connection is held, so `NamedDatabase` needed `NamedConnection` as its mirror, and the two forms at two levels made four lists.
  A trait says it once: `Params::bind(sql, run)` calls `run` with the SQL in its `?` form and the values in order, and `&NamedParams` expands the SQL first where `&[Value]` hands it on.
  Spring's own newer `JdbcClient` takes both kinds of parameters in one client as well.
  One transaction runs both forms, statement by statement, since the form is each call's own.
  The price is a type parameter in each method's signature, `execute<P: Params>`, and that an empty `&[]` has to say its element type.
  SQL written with `:name`s and given a `&[Value]` goes to the driver as it is, as it did before when the wrong type was asked: the database refuses it, or SQLite binds its own names by position.
- **A batch has a trait of its own.**
  `execute_many` takes a `BatchParams`: a list of values for each run, or a `NamedParams` for each.
- **The parser follows Spring's.**
  A name is a `:` followed by an ASCII letter or `_`, then letters, digits and `_`; nothing inside `'...'`, `"..."`, `` `...` `` or a `--` or `/* */` comment is one, and `::` stays, as PostgreSQL's cast.
  A `\` escapes no quote, which is right for SQLite and standard SQL but not for MySQL's default mode, so `'it\'s :x'` is misread there; a doubled quote, `'it''s'`, works in both.
  MySQL's `#` comments are not skipped either, as Spring doesn't, since `#` means nothing in SQLite.
- **Mistakes fail before anything runs.**
  A name with no value, a `?` beside names, and an empty list each return a `DbError` of kind `Usage`, and no statement is sent or observed.
  `IN ()` is not SQL, and expanding an empty list to `NULL` was rejected, since `x NOT IN (NULL)` matches no row where the caller meant every row.
  A value that the SQL doesn't name is ignored, as Spring ignores it, so one `NamedParams` can serve several statements.
- **A list is one `?` per element.**
  `list(ids)` makes `IN (:ids)` into `IN (?, ?, ?)`; a `Value` gained no list variant, since a list is only a way to write the SQL and never a column's value.
  Each length is another SQL text, so the MySQL driver's statement cache keeps one statement per length used.
  `execute_many` with a `NamedParams` for each run refuses a batch whose lists differ in length, since its runs would then be different statements.
- **Observers see the SQL as written.**
  A statement's span shows its `:name`s, so the same query with lists of different lengths is one statement in a viewer, and the names say more than `?`s do.
- **Names are found by a scan of a `Vec`.**
  A statement has a few parameters, so a map would cost more than it saves, and the application, not a client, picks the names.
  The SQL is parsed again at each call, which is linear in its length; Spring keeps an LRU cache of parsed SQL, and one can come here if a profile shows the parse.

## keratine-db as a whole (#27)

`keratine-db` grew a step at a time: the pool and transactions, observers, `insert`, `query_each` and `execute_many`, drivers picked by URL, named parameters.
Each step had followed one of Spring's templates, so the review of the whole set its types beside `JdbcTemplate`, `NamedParameterJdbcTemplate` and `TransactionTemplate`, and changed what didn't line up.

| Spring | keratine-db |
|---|---|
| `JdbcTemplate`, over a `DataSource` | `Database`, over the pool |
| `NamedParameterJdbcTemplate`, over a `JdbcTemplate` | the same `Database`, given a `NamedParams` (#31) |
| the connection that a transaction binds to its thread | `PooledConnection`, which the code holds |
| `TransactionTemplate::execute(callback)` | `transaction(closure)`, on a `Database` or on a connection |
| `TransactionDefinition`: isolation level, read-only | `TransactionOptions`, given to `transaction_with` |
| `TransactionStatus`: rollback-only, savepoints | `Transaction`: `set_rollback_only`, and `transaction` again for a savepoint |
| `JdbcTemplate::setFetchSize` | `Database::with_fetch` and `PooledConnection::set_fetch` |
| `update` returns a count, and a `KeyHolder` takes the key | `execute` returns a count, and `insert` returns the key |
| `InvalidDataAccessApiUsageException` | `ErrorKind::Usage` |

### The transaction is held, not found

A `JdbcTemplate` asks for its connection at each call, and inside a transaction it is given the one bound to the thread.
That is why one template serves inside and outside a transaction, and why Spring needs no type for a statement in one.
Here the closure of `transaction` gets the transaction and runs its statements on it, as before, and a thread-local was rejected for three reasons.

- A `query_each` callback could run a statement on the connection whose result is still open, which MySQL's protocol can't do.
  With `&mut` on the connection that doesn't compile; with a connection found at run time it would be an error in the middle of a result, or a panic, which aborts the process.
- A statement on another thread, or on a `Database` that a function was handed, would be outside the transaction without a word in the code that says so.
- Nothing else in Keratine is found at run time ("No reflection and no lookup by name" in `AGENTS.md`), and what `keratine-otel` keeps in a thread-local only describes a request and decides nothing.

A statement run on the `Database` from inside the closure takes another connection and commits by itself, which is what `PROPAGATION_REQUIRES_NEW` asks for by a name; on a pool of one it waits for the connection that the transaction holds until `acquire_timeout`.

### Two lists of the same methods, and no trait for them

`execute`, `query`, `query_one`, `query_map`, `insert`, `query_each` and `execute_many` stood in six places: `Database`, `PooledConnection`, `Transaction`, `NamedDatabase`, `NamedTransaction`, and a `_named` twin of each on `PooledConnection`, private to the crate.
They now stand in two: `Database`, the pool, shared by cloning, whose methods take `&self`, and `PooledConnection`, one connection for one thread, whose methods take `&mut self`.

- **`Transaction` has no list.**
  It dereferences to its `PooledConnection`, as the `Transaction` of `rusqlite` and of `sqlx` does to its connection, so `tx.execute(…)` is the connection's method, and what a connection gains a transaction has.
  Its own methods are `TransactionStatus`'s: `set_rollback_only` and `is_rollback_only`.
- **The named types are gone (#31).**
  #27 left four lists, with `NamedDatabase` beside `Database` and `NamedConnection` beside `PooledConnection`; the form of the placeholders is now said by the parameters, through the `Params` trait ("Named parameters").
- **A connection's methods are one line each:** bind the parameters, and call one of five private `run_*` methods with both texts, the SQL to run and the SQL that the application wrote, which is what the observer sees.
- **The pool's list is one line a method:** take a connection, call its method of the same name, give it back.

A trait for the list, as `JdbcOperations` is, was weighed and rejected.

- The two levels differ in their receiver, and one trait has one, which is what sets this apart from `Params`, whose two kinds differ only in what they hand on.
  A `Database` is shared, so its methods take `&self`; a connection belongs to one caller, and `&mut self` is what keeps a `query_each` callback off it.
  `sqlx` has such a trait, `Executor`, implemented for `&Pool` and `&mut Connection` with `self` by value; its cost is that a statement takes its executor as an argument, and a transaction has to be borrowed again by hand at each call, `&mut *tx`.
  Giving a connection `&self` methods needs a cell inside, which makes the exclusive use a failure at run time.
- A trait's methods need an import at each call site, which Java's don't, and `query_map` and `query_each` are generic, so the trait couldn't be a `dyn` one whole.
- Java has the interface for proxies and mocks.
  Keratine has no proxies, and a test stands in for a database one level down, with a `Connect` of its own, as the tests of `keratine-db` and `keratine-otel` do.

What the trait would have given an application, a function that runs inside a transaction or outside, the two types give: a function that takes `&mut PooledConnection` takes a `&mut Transaction` too, by deref, and one that takes `&mut Transaction` says that it must run in one, as `PROPAGATION_MANDATORY` does.
A macro that writes the pool's list from the connection's was rejected: seven one-line methods are easier to read, and to find, than the macro that would make them.

### One file a type, and one way to the driver

`pool.rs` held the pool, `Database`, `PooledConnection`, `Transaction` and the named twins.
It is now `pool.rs` (the connections, their count, and who waits), `database.rs`, `pooled.rs`, `transaction.rs`, `params.rs` for the two traits of parameters, and `named.rs` for `NamedParams` and the parser.
The five `run_*` methods each repeated the steps around a call of the driver: read the clock, call, tell the observer, mark the connection broken after a connection error.
`PooledConnection::observed` does these now for every call that reaches a driver, the transaction's own included.

### Transactions go through the driver

`BEGIN`, `COMMIT` and `ROLLBACK` were strings sent by `execute_batch`.
They are methods of `Connection` now, `begin(options)`, `commit` and `rollback`, as they are of a JDBC connection, with `savepoint`, `rollback_to_savepoint` and `release_savepoint`; the defaults send standard SQL.

- **Options have no SQL in common,** so each driver starts a transaction its own way.
  PostgreSQL takes `BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY`; MySQL takes `SET TRANSACTION ISOLATION LEVEL …`, which holds for the next transaction alone, and then `START TRANSACTION READ ONLY`; SQLite runs every transaction as serializable, so each level is met, and a read-only one turns `PRAGMA query_only` on until it ends.
  A level that a database lacks becomes the next stronger one, as the SQL standard allows.
  The trait's default refuses options with a `Usage` error, so a driver that hasn't written its `begin` fails loudly instead of running at another level.
- **On MySQL, starting and ending a transaction costs a third of the round trips.**
  Its `execute_batch` turns multi-statements on and off around the script, so `BEGIN` and `COMMIT` took three round trips each; as methods they are one COM_QUERY each.
  The live check counts, by the session's status, one `Com_begin`, one `Com_commit` and no `Com_set_option` for a transaction.
- **A transaction inside another is a savepoint,** Spring's `PROPAGATION_NESTED`: `tx.transaction(…)` sends `SAVEPOINT keratine_1`, and an `Err` from its closure rolls back to it and leaves the outer transaction to go on, if the outer closure handles that error.
  This is what PostgreSQL needs for a statement that may fail inside a transaction, since any error aborts the whole.
  Explicit `savepoint` and `rollback_to` methods on `Transaction` were rejected: a savepoint that the code forgets to release or roll back is a leak, and a closure can't forget.
  The name is the pool's, made from the depth, so no text of the application's is spliced into SQL; rolling back also releases the savepoint, so a loop of failures doesn't pile them up.
  A nested transaction takes no options, since a savepoint has the isolation of its transaction.
- **A savepoint that can't be ended poisons its transaction.**
  If the rollback to it fails, or its release, what the inner closure did is still there while its caller was told that it failed, and an outer closure that swallowed the error would commit it; so the outer `COMMIT` becomes a `ROLLBACK` and an error, as Spring's `UnexpectedRollbackException` is.
- **PostgreSQL's silent rollback is an error.**
  The server answers the `COMMIT` of a transaction that an error aborted with `ROLLBACK` and no error, so a closure that swallowed a failed statement was told that its changes were kept.
  The driver now returns SQLSTATE 25P02 from that `commit`, as PostgreSQL's JDBC driver does (`raiseExceptionOnSilentRollback`).
- **`transaction` on a connection.**
  `PooledConnection::transaction` is where the work is done, and `Database::transaction` takes a connection and calls it, so a caller that holds a connection can start one.
- **`set_rollback_only`** rolls back a transaction whose closure returns `Ok`, for a dry run or a test that leaves nothing behind.
  An `Err` already rolls back, with an error type of the caller's, so nothing else of `TransactionStatus` was needed.
- **No timeout.**
  `TransactionDefinition` has one, which Spring turns into each statement's query timeout; the drivers have no statement timeout yet, and a transaction's can come with it.
- **Observers see `StatementKind::Transaction`,** with the SQL that standard SQL would use, such as `BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY`, whatever the driver sent.
  They were `Batch` before, which was true of how they were sent and not of what they were.

Checked on 20 December 2026 against MySQL 8.4, MariaDB 11 and PostgreSQL 17 by the live checks: a failed and a marked inner transaction undone with the outer one committed, `READ COMMITTED` seeing another connection's commit where `REPEATABLE READ` doesn't, and a change refused in a read-only transaction (MySQL's 1792, PostgreSQL's 25006).
`keratine-sqlite`'s tests check the same on SQLite, with SQLITE_READONLY for the refused change.

### One answer for each question

- **The new row's key is `insert`'s alone.**
  `execute` returned an `Executed` with `rows_affected` and `last_insert_id`, and `insert` returned the key too.
  The field was `None` on PostgreSQL, so code that read it ran on two databases of three, which is what `insert` had been added to end.
  `execute` now returns the count, a `u64`, as `JdbcTemplate::update` returns an `int`, and `Connection::insert` has no default: each driver says where its key comes from.
- **The fetch is a setting, not an argument.**
  `query_each_with(sql, params, fetch, each)` stood beside `query_each` on three types, and the named types had no way to say it.
  As Spring's fetch size is a property of the template, `db.with_fetch(Fetch::Cursor(1000))` is a `Database` over the same pool whose `query_each` fetches that way, in its transactions too, and `connection.set_fetch` sets it for a connection that the caller holds.
  One `query_each` with a `Fetch` argument at every call was the other way; it was rejected because most calls would say `Fetch::Configured`, and a batch job picks its fetch for the job, not for a statement.

### A kind for the caller's own mistakes

A `:name` with no value was an `ErrorKind::Statement`, as a database's refusal is, and a URL that no driver reads was a `Connection` error, which an application may take as worth trying again.
`ErrorKind::Usage`, after Spring's `InvalidDataAccessApiUsageException`, is for what the program asked wrongly and no database saw: mistakes in named SQL, a batch whose lists differ, a URL or an option that can't be read, options on a nested transaction or for a driver without them.
An application treats it as a bug or a bad configuration: it never retries it, and it never comes from a request's input unless the application built SQL from that input.

### A kind for a transaction that lost to another (#30)

With isolation levels came the failures that they cause: a database refuses a transaction that it can't order with another one, and each says so with a code of its own, which reached the application as `ErrorKind::Statement`, as a syntax error does.
`ErrorKind::Concurrency`, after Spring's `ConcurrencyFailureException`, is the one kind for them, and `DbError::is_concurrency_failure` asks for it.
It says that nothing is wrong with the statement and that the whole transaction, run again, may pass.

| | Deadlock's victim | Can't be ordered | A lock that isn't free |
|---|---|---|---|
| PostgreSQL | 40P01 | 40001 | 55P03, for `NOWAIT` and `lock_timeout` |
| MySQL | 1213 | | 1205, the lock wait timeout, and 3572, `NOWAIT` |
| MariaDB | 1213 | 1020, "record has changed since last read" | 1205 |
| SQLite | | 517, SQLITE_BUSY_SNAPSHOT | SQLITE_BUSY and SQLITE_LOCKED, by the low byte of the code |

- **One kind, not three.**
  Spring has `CannotAcquireLockException`, `DeadlockLoserDataAccessException` and others below the one; an application does the same with each, so the columns above stay in `code()` and `sql_state()` for whoever wants them.
- **Not `Connection`.**
  A connection error is worth another try as well, but the pool closes the connection that reports one, and these leave the connection in step with the server.
- **The whole transaction is what runs again.**
  A deadlock's victim and a serialization failure have already lost their transaction; after MySQL's lock wait timeout only the statement is undone and the transaction is still open.
  Either way the closure returns the error, `transaction` rolls back, and the application starts over, so the two cases need no telling apart.
- **`keratine-db` has no `transaction` that retries.**
  The closure's error type is the caller's, so `transaction` can't see whether an `E` is a concurrency failure without asking every `E` for a way back to its `DbError`.
  How often to try and how long to wait between is a policy, and whether the closure may run twice, with what it does outside the database, only the application knows.
  Spring leaves the loop out of `TransactionTemplate` too, to `spring-retry`; here it is a `loop` around `transaction`, which `README.md` shows.
- **SQLite's busy timeout comes first.**
  A statement waits `busy_timeout`, five seconds by default, before SQLITE_BUSY, so the kind shows only after that; SQLITE_BUSY_SNAPSHOT, a transaction that read before another wrote and then writes, comes at once, since no waiting cures it.

Checked on 20 December 2026 by the live checks, each with two connections: on PostgreSQL 17 a deadlock (40P01), a row changed since it was read at `REPEATABLE READ` (40001) and `FOR UPDATE NOWAIT` on a locked row (55P03); on MySQL 8.4 and MariaDB 11.8 a deadlock (1213) and a lock wait of one second that ran out (1205).
The row changed since it was read is where the two differ: MySQL let the later update through, and MariaDB, whose `innodb_snapshot_isolation` is on by default, refused it with 1020.
In each deadlock one transaction passed and the other got the kind, and the one that lost passed when it ran again.
`keratine-sqlite`'s tests hold the write lock on one connection and see SQLITE_BUSY on another, and SQLITE_BUSY_SNAPSHOT after a read that another connection's write made stale.

### Rows and values

- **`Row::get` still scans the columns at each call.**
  Reading the last of twelve columns, by a name in another case, took 49 ns, against 9 ns for `get_at`; making a row of four values took 74 ns, and a round trip to a server on the same machine 50,000 ns or more.
  A map from names to indices, shared by a result's rows, was rejected: it has to fold case and hash at each call too, and for a dozen names that costs more than the scan.
  Where the scan could ever show, `get_at` skips it.
- **Integers convert both ways.**
  A parameter could be an `i64`, `i32` or `u32`, and a column read as `i64` or `i32`, so a count couldn't be read as a `usize`, and a `u32` that went in couldn't come out.
  `i8`, `i16`, `i32`, `u8`, `u16` and `u32` go in as they are, and a column reads as any of those, or as `u64` or `usize`, if its value fits; a value that doesn't is a `Conversion` error that names the value and the type.
  A `u64` or `usize` has no `From`: one above `i64::MAX` has no `Int` to become, and a conversion that could fail is the caller's to write, with `i64::try_from`.
  `f32` is left out both ways, since a `DOUBLE` doesn't fit it; DECIMAL and dates stay text ("MySQL details").
- **`get_at` names its column in a conversion error,** as `get` did.

### The pool checked a connection at every use

The review found one thing that the issue hadn't listed.
The pool asked the driver `is_alive` each time it handed out a resting connection, and that is a round trip, COM_PING or a Sync, so every statement outside a transaction cost two.
`PoolConfig::validation_interval`, half a second by default as HikariCP's is, skips the check for a connection that came back less than that ago.
A connection that dies inside the interval fails its statement with a `Connection` error and is closed, as one that dies during a statement always was.

2,000 statements through a pool of one, on 20 December 2026, against containers on the same machine:

| | MySQL 8.4 | MariaDB 11 | PostgreSQL 17 |
|---|---|---|---|
| checked at every use | 282 ms | 251 ms | 289 ms |
| checked after a rest | 96 ms | 109 ms | 149 ms |

### Kept as they were

- **`Value` has five variants,** with no boolean and no date: a boolean is an `Int` on all three databases, and a date type would bring a calendar ("Times in `example-todo`").
- **`query_one` gives the first row** and says nothing of a second, where `queryForObject` throws; whether more than one row is a mistake is the query's to say, with `LIMIT 1` or a unique key.
- **`NamedParams::expand` copies the values** into the list that a driver takes, at each call; a statement has a few, and the copy is small beside the statement.
- **The pool never closes a connection for being idle or old.**
  A server that closes one first is found by the check, after the rest that made the server close it.

## The server

Worker threads wait on every connection at once with `epoll`, and a poller thread accepts connections and closes those whose time is up.
A connection that waits for bytes, whether it is new, kept alive between requests, or halfway through a head or a body, is parked in a table and holds no thread.
Its socket is in an `epoll` set that reports it once and then not until it is armed again (`EPOLLONESHOT`), and all the workers wait on that set.
The worker that gets the event reads what has come, and `wire.rt` and `head.rt` take what they can from the bytes, as before.
If that makes a whole request, the same worker runs the app and writes the response; either way it then closes the connection or parks it again, arming its event itself.
So `workers` bounds requests being read, handled and answered, not connections, and `notes/load.md` measured a server with four workers answering `/health` in a fraction of a millisecond while a thousand clients held connections open without sending.

The first server gave each worker a connection to serve in turn, which was the simplest model with no readiness I/O.
A client that stalled held a worker, so as many stalled clients as there were workers stopped the server for `head_timeout`, and kept-alive connections used up workers while they idled.

The timeouts bound the whole of each part, not each read, and the poller keeps them now.
The head has `head_timeout` (10 seconds) to arrive in all, the body `body_timeout` (60 seconds), and a request that runs out gets a 408; an idle kept-alive connection gets `idle_timeout` more and is closed without a word.
The first version had only a timeout per read, of 30 seconds: a byte every 29 seconds would have held a worker for days.
The poller sleeps until the earliest deadline it knows of, at most a quarter of a second, and looks through the table only when one has passed.
A worker that parks a connection doesn't wake it, so a deadline can be kept up to a quarter of a second late.

How the pieces fit:

- **Sockets don't block, and what can't wait doesn't.**
  The poller writes only a 408, and that and the other refusals (a 400, a 413, `100 Continue`) go in one write or not at all.
  A client that hasn't read its earlier responses can fill its socket's buffer, and then a `100 Continue` that doesn't fit closes the connection instead of waiting.
- **A worker writes in blocking mode only when it has to.**
  A response that fits in the socket's buffer goes in one write; a larger one turns blocking on for the rest, within `write_timeout`, and off again.
- **A worker serves requests that a client sent ahead.**
  After a response, the bytes already read may hold the next request whole, and the worker serves it without parking, since `epoll` reports only bytes that are still in the socket.
- **A token can't reach the wrong connection.**
  A slot's token carries its generation, so an event for a connection that has gone finds nothing.
  The event is armed with the table's lock held, so no thread can take the connection before it is in its slot, and only the holder of the lock closes a parked one.
- **Accept failing doesn't spin.**
  When the process runs out of descriptors, accept fails while connections wait in the backlog, and a level-triggered listener would wake the poller over and over; it stops listening for 50 ms instead.
- **`stop`** raises an `eventfd` that stays readable, so every thread wakes; the parked connections are closed, and requests being handled finish with `Connection: close`.

Options weighed:

- **`epoll` from Rattle's std, in the dialect.**
  Taken.
  `std::os::linux` has `epoll_create1`, `epoll_ctl_add`, `epoll_ctl_mod`, `epoll_wait` and `eventfd2` as plain functions over byte buffers, with contracts, and `TcpStream` has `set_nonblocking` and `as_raw_fd`.
  `keratine-core/src/poll.rs` wraps them in about 150 lines, whose only `unsafe` hands each new descriptor to an `OwnedFd`, and the build proved the calls' `requires` (the command's number in `may_pass`, the buffer's size) with no proof written.
  So keratine-core stays proved with no axioms, and nothing new calls C.
- **A small C shim over `epoll`.**
  Rejected: std had what was needed, and a shim would have added axioms to the verdict of every program that serves HTTP, and a C file to a crate that had none.
- **Waiting for an `epoll` wrapper in Rattle's std, with types for events and interest.**
  Not needed to fix the problem; `poll.rs` is private to keratine-core and small enough to give way to one.
- **A poller that reads every connection and queues whole requests for the workers.**
  Tried first, and rejected: each request crossed threads twice, and `/health` with kept-alive clients ran about a quarter slower than on the old server.
  Workers that wait on the set themselves read and answer in one thread, as the old server did.
- **A thread per connection.**
  Rejected: a thousand stalled clients would be a thousand threads, each with its stack, and a flood would make more.
- **Writing responses from the event loop too, so that a worker never holds a connection.**
  Rejected for now: a response would have to be written in pieces as the socket takes them, for a gain only against clients that don't read, which `write_timeout` already bounds.
  A worker that holds a connection while writing is the one remaining way a slow client holds a thread.
- **An `async` runtime.**
  Rejected: Rattle has none, and handlers that are plain functions are simpler to write and to prove.

What remains: a parked connection's buffered bytes count against nothing but its own limits, so a thousand clients that each send most of a 10 MiB body hold up to 10 GiB between them.
`max_body_bytes` is the knob, and a proxy in front, which buffers to disk, is the remedy for large uploads from many clients.
Nor is there a limit on connections but the process's descriptors; when they run out, new connections wait in the backlog.

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, and a missing `Host` in HTTP/1.1.

## Observers, and OpenTelemetry in a crate of its own

A developer who writes a handler wants to see what it did: how long each request took, which SQL it ran, and how often, so that an N+1 is found before it ships.
OpenTelemetry is the common form for that, and a viewer such as Spider Sense, a collector and UI in one jar, already reads it.

A JVM gets traces from an agent that rewrites bytecode as classes load, so the application changes nothing.
Rattle has no such moment: a program is compiled and proved ahead of time, and Keratine looks nothing up by name at run time.
So a Keratine application is traced only where it hands something a tracer, and that is two calls in `main`.

`keratine-core` and `keratine-db` know nothing of OpenTelemetry.
Each offers an observer trait instead, `RequestObserver` with `App::observe` and `StatementObserver` with `Database::observed`, which costs an empty `Vec` or a `None` when nothing observes.
`keratine-otel` is the one crate that knows both tiers, and it implements both traits on one `Otel`, so neither tier depends on the other, as before.
`kera-otlp` has what isn't Keratine's: ids, W3C trace context, spans, the OTLP JSON encoding and the exporter, over std and `kera-json` alone.

- **The router names the route.**
  A span is named after the route's pattern, such as `GET /api/todos/{id}`, since a name per path would make a viewer group every id apart; so `Router::find` now returns the pattern with the handler.
  A request that no route took, a 404 or a `before` filter's answer, is named after its method alone, as the conventions say.
- **The current span lives in a thread-local.**
  The server serves a request on one thread from its first byte to its last, so the request's span is in a thread-local from `started` to `finished`, and a statement's observer reads it there for its parent.
  Passing it through `Request` was rejected, since `Database` is called from code that holds no request, as a repository is.
  `RequestObserver`'s documentation states the thread rule, since a server that one day serves requests on readiness I/O would break it.
- **Statements are observed in the pool.**
  `PooledConnection` times every call that reaches the driver, in one method, so a transaction's `BEGIN`, `COMMIT` and savepoints are spans too, of `StatementKind::Transaction`.
  Wrapping a driver's `Connection` was rejected, as it would need every driver's options type to name the wrapper; a driver now only says what it connects to, in `Connect::target`.
  The SQL goes into `db.query.text` with its `?` or `:name` placeholders; the parameters never leave the process.
- **The exporter never blocks a request.**
  A span goes into a bounded queue, and a thread of its own sends batches every half second, or at 512 spans, over a new connection each.
  Past 4,096 waiting spans it drops them and counts them, and a collector that isn't running is said once on standard error, not once a batch.
- **JSON, not protobuf.**
  OTLP/HTTP takes either, `kera-json` already writes JSON, and a protobuf encoder would be a new crate for no gain on a developer's machine.
  Ids are hex, as OTLP's JSON form says, and 64-bit numbers are strings, as protobuf's JSON mapping says.
- **Ids come from SplitMix64.**
  A trace id names a trace and guards nothing, so it needs to be unlikely to collide, not unpredictable; one seed from `/dev/urandom` and an atomic counter make ids without a system call or a lock.
- **A refused request is observed too.**
  A request that the server answers before it is whole, a 400, 408, 413, 431 or 501, never reaches `App::handle`, so the server tells the observers itself, through `RequestObserver::refused`, before it sends the error.
  It carries the method and target when the head was read, and `keratine-otel` makes it a server span of its own trace, named `HTTP` with the method `_OTHER` when the head couldn't be read.
  A connection that closes between requests, or idles out, is not a request and is not reported.
- **Sampling follows the caller.**
  A request whose `traceparent` says unsampled sends nothing, and every other request is traced, which is right for development; a ratio sampler can come when a production deployment needs one.
- **Configuration is OpenTelemetry's.**
  `Otel::from_env` reads `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_SERVICE_NAME` and `OTEL_SDK_DISABLED`, and gives `None` without an endpoint, so an application that is not asked to trace doesn't.
- **A remote collector is reached over TLS 1.3.**
  An `https://` endpoint goes through `kera-tls`, with the chain checked against the system's bundle, or the PEM file that `OTEL_EXPORTER_OTLP_CERTIFICATE` names, and the certificate against the endpoint's host, as the MySQL driver checks its server.
  The certificates are read at the first batch, not at startup, so a missing bundle is said by the exporter once, as a collector that is down is, and doesn't stop the application.
  `bazel run //kera-otlp:live_check -- URL [CA_FILE]` posts one span; on 20 December 2026 it was taken by a local TLS 1.3 server with a private P-256 CA, by host name and by IP address, and refused with the system's bundle alone.

Checked on 20 December 2026 against Spider Sense 0.1.0 standalone, which reads OTLP/JSON: `example-todo --otel http://localhost:4000` showed each route as an endpoint, each statement with the routes that ran it, a caller's `traceparent` joined, and a request's queries as children of its span.
A scratch program that ran one `SELECT` 20 times a request was named by `findings` as an N+1, with its traces.

- **Metrics are what spans don't show.**
  A pool that is full shows as requests that wait with no slow statement, so `Database::observed` shows the observer the pool, through a `PoolView` that holds no connection, and `keratine-otel` sends `db.client.connection.count` by state, `.max` and `.pending_requests`, as OpenTelemetry's conventions name them.
  Beside them go `http.server.request.duration` and `db.client.operation.duration`, histograms with the conventions' bounds, so that a viewer that keeps no spans still has latency.
  Sums and histograms are cumulative from the start of the process, so a batch that is lost loses no count, and they go every 5 seconds from a thread of their own to `/v1/metrics` beside `/v1/traces`, or where `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` says.
  On 20 December 2026, six requests at once over a pool of two, with Spider Sense standalone reading, were named by `findings` as `pool-exhausted`, with 2 of 2 connections used and 4 callers waiting.

- **Logs go beside traces.**
  An `Otel` is a `kera_log::Appender`, which sends each record to `/v1/logs` as an OTLP log record, and a `kera_log::Context`, which adds `trace_id` and `span_id` to a record made while a request is served, so a file's pattern prints them with `%X{trace_id}` (#20).
  A record carries the trace and span of the request on its thread, from the thread-local that the spans use, as its own `traceId` and `spanId`, not as attributes.
  Records are grouped into one instrumentation scope per logger name, since Spider Sense reads the scope as the logger, and the logger's thread goes as `thread.name`.
  A 5xx's record carries `exception.type` and `exception.message`, through `Logger::log_with`; Rattle has no stack walking, so there is no `exception.stacktrace`.
  The endpoint is `/v1/logs` beside `/v1/traces`, or `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, and `OTEL_LOGS_EXPORTER=none` sends none; the console and the file still get every record.
- **A request's own line is in its trace.**
  `log_requests` writes the line before the observers hear that the request ended, so the thread-local still holds its span, and a file's line and the collector's record both carry its trace id.
  On 20 December 2026, `example-todo --otel http://localhost:4000` against Spider Sense 1.0.0 standalone, with its table renamed under it to force a 500, showed the 5xx's record under `keratine.app` with the trace and span of the request, `exception.type` and `exception.message`, and its request line under `keratine.requests` in the same trace; the trace's page listed the record beside its two spans, and standard error printed the same message as before.
- **One batcher for spans and records.**
  `Exporter` and `LogExporter` are the same queue and thread over a different encoder, so both drop past `max_queue` rather than block the thread that made them.
  Their own failures go to standard error with `eprintln!`, never to a logger, so that a collector that is down can't feed its failure back into the logs it fails to take.

## Logging: `kera-log`, a logger passed as a value

Keratine and its applications wrote with `eprintln!`: no level, no logger name, no file and no rotation.
`kera-log` is the logging crate, std alone, with what Logback gives a JVM application as the bar.

- **A logger is a value, not a global.**
  The application builds it in `main` and passes it on, as it does a `Database`, and `App::logger` takes it for Keratine's own messages.
  Three shapes were weighed on 20 December 2026 (#20): a value, macros over a global logger installed once, as Rust's `log` crate does, and Keratine's own messages alone.
  A global was rejected because AGENTS.md wants no global state and no lookup at run time, and because a test that wants a logger of its own would share one with every other test in the process; a value costs a parameter, and a test builds one with an appender that keeps its lines.
- **Levels are read once per named logger.**
  `log.named("todo.repository")` takes the level of the longest name that is the logger's own or an ancestor's, as Logback's `<logger name=...>` does, so `enabled` is one comparison and a record that is off is never formatted: the macros check it before `format!`.
  Levels are fixed when the logger is built; changing them at run time, as Logback's JMX does, is not offered, since it would need a lock or an atomic per logger for a feature that a development server rarely needs.
  The spec string, such as `info,todo.repository=debug`, is RUST_LOG's form; the application decides where it comes from, and `example-todo` reads `TODO_LOG`.
- **Appenders are the root's.**
  Every logger writes to every appender of the logger it was named from; Logback's per-logger appenders and additivity were left out, as a small application has one console and one file.
- **A failing appender never panics.**
  A panic aborts the process, so an appender returns its failure, and the logger says it once on standard error, drops records while it lasts, and says when the appender works again.
  `RollingFile` closes its file after a failure and opens it again at the next record, so a directory made again or a disk with room works again; a file deleted while open is still written, unseen, as Logback's is, until the next roll.
- **Rolling is by size, by day, or both, in UTC.**
  Rattle's std has no calendar or time zone, so days are UTC, computed from the records' own times with the same calendar arithmetic as `keratine-core`'s `Date` header, copied since a `kera-*` crate depends on no `keratine-*` one.
  An archive is named by the day its records began and an index within that day, as `todo.2026-12-20.0.log`, and the next index is read from the directory, so archives of an earlier run are counted and, with `keep` or `keep_days`, deleted with the rest.
  A file left by an earlier run counts as begun on the day it was last changed, so a daily file rolls at the first record of a later day even across a restart.
  Rolling happens on the thread that logs, under the appender's lock; an asynchronous appender and compressed archives are out of scope.
- **Patterns are Logback's, parsed once.**
  `Pattern::parse` refuses an unknown conversion word, so a typo shows at startup and not as a blank column.
  `%d` takes Logback's letters (`yyyy`, `MM`, `dd`, `HH`, `mm`, `ss`, `SSS`, quoted text and `X` for the zone, always `Z`), and `%logger{n}` shortens names as Logback does.
- **The console's default prints what Keratine printed before.**
  `Logger::console` writes `%msg%n`, and Keratine's messages keep their text, `keratine:` included, so an application that sets no logger sees the same lines; a file pattern with `%logger` shows the name beside it.
- **The server names its threads.**
  `keratine-poller` and `keratine-worker-N`, through the dialect's `thread::Builder`, so `%thread` tells them apart; a thread with no name prints as `thread-N` from its id.
  If Linux refuses one of them, the threads already started are stopped and `start` returns the error, where `thread::spawn` would have panicked.
- **No appender keeps records in memory.**
  One would grow without bound in a server, so the crates' tests each define their own, and only `Console` and `RollingFile` are public.
- **Context fields are a trait.**
  A `Context` adds key-values to every record, which `%X{key}` prints; `keratine-otel`'s `Otel` is one, adding the trace and span ids that it keeps in a thread-local (#20).
- **A call can add attributes to its own record.**
  `Logger::log_with(level, message, &[("exception.type", "HttpError")])` gives an appender key-values for that record alone, which patterns don't print and OpenTelemetry's appender sends as attributes.
  They are `&str` pairs, not typed values, as a record is plain text everywhere else in `kera-log`.

## What is proved about HTTP

Everything that looks at a request's bytes or writes a response's head is plain Rattle with contracts, in `keratine-core/src/wire.rt`, `head.rt` and `percent.rt`, and the build proves each contract against the definitions in `keratine-core/specs/`.
`server.rs` and `poll.rs` stay in the dialect and only move bytes between the socket and those functions.
Every function there is `#[total]`: it ends and never panics, whatever the bytes, so no request can abort the server through the parser.

What each contract says, in the words of `specs/`:

- **A head is framed at its first empty line.**
  `Inbox::take_head` returns `Some(head)` only if the bytes it held were `head` followed by what it keeps, and `head` ends in CR LF CR LF with no CR LF CR LF earlier (`IsHead`).
  It returns `None` only if there is no CR LF CR LF in what it holds, and then it keeps everything.
  The search starts where the last one stopped, which the ghost invariant `Clear` makes sound, so a head that arrives a byte at a time is still searched in linear time.
- **A body takes exactly its bytes.**
  `Inbox::take` returns exactly `count` bytes from the front, or nothing.
- **A chunked body is the chunks' data.**
  Each `Data` step took a size line, the data and a CR LF, and nothing else, and the body grew by exactly that data (`ChunkLine`).
  The size line has one to fifteen hexadecimal digits whose value is the data's length, then nothing or an extension after `;`, and no CR, LF or NUL but its CR LF.
  The `Last` step took a size line of 0 and a trailer section: lines with no CR, LF or NUL, then an empty line (`Section`).
  Every other step took nothing, and the body never grows past its limit.
- **An accepted head has no ambiguity.**
  If `parse_head` accepts a head, no LF in it is followed by a space or a tab (`unfolded`), the method is a token, the target starts with `/`, every field's name is a token and its value has no CR, LF or NUL (`AllFields`).
  Every `Content-Length` field gives the same decimal length, and that is the length that `parse_head` returns (`OneLength`); there is no length unless there is such a field.
  No accepted head has both `Content-Length` and `Transfer-Encoding` (`lengths_and_codings`), a chunked one has no length, and an HTTP/1.1 one has a `Host`.
- **No value can add a header to a response.**
  `head_bytes` writes a status line and fields as lines that are not empty and have no CR, LF or NUL, each ended by CR LF, and then an empty line (`Section`).
  A line that has one is left out, so a header value taken from a request can't end its line early, add a header, or end the head and start a body.
- **Percent decoding undoes percent encoding.**
  `percent_encode` and `percent_decode` each return what their twin in `specs/Percent.antt` gives, and `round_trip`'s contract is that decoding what `percent_encode` wrote gives back the text, with or without `+` as a space.

What these claims assume:

- They are about the bytes that the functions are given.
  That `server.rs` passes them what the socket delivered, in order, and serves the request that `parse_head` returned, is plain dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `parse_head` doesn't claim that it accepts every valid head, only what an accepted one is like; tests check that it accepts the usual ones.
  Nor does it claim anything of `Connection` or `Expect`, which only decide whether to keep the connection open or to send `100 Continue`.
- The strings turn into Rust `String`s in `server.rs`, which refuses a name, a value or a target that isn't UTF-8.
- Rattle's own trust base applies: its prover, AnTT, the backend and the library's contracts, as `rattle/docs/THREAT_MODEL.md` describes.

Rejected: proving the request parser equal to a twin of the whole grammar, as `zlib` does for DEFLATE.
The claims above are the ones that stop smuggling and injection, and each is short enough to read in one place; a twin of RFC 9112 would be longer than the parser, and a reader would have to trust it instead.

## What is proved about MySQL

Everything that looks at the bytes a MySQL server sends is plain Rattle with contracts, in `keratine-mysql/src/frame.rt`, `fields.rt`, `rows.rt` and `replies.rt`, and the build proves each contract against the definitions in `keratine-mysql/specs/`.
`packet.rs` stays in the dialect and only moves bytes between the socket (or TLS) and an `Inbox`, and `connection.rs` decides what to send and turns the values that `rows.rt` splits out into `Value`s.
Every function in those four modules is `#[total]`: it ends and never panics, whatever the bytes, so no server and nothing on the network between can abort the program there.
This matters most when TLS is off, since then anyone on the path can write those bytes.

What each contract says, in the words of `specs/`:

- **A packet is its frames, and nothing more.**
  `Inbox::take_packet` returns a payload only if the bytes it held were `bytes` followed by what it keeps, and `bytes` are frames numbered from the sequence number it was given, each a 3-byte length, that number and exactly that many bytes, where every frame but the last carries 0xffffff bytes and the last fewer, and the payload is their bodies joined (`Packet`).
  It moves the sequence number past those frames, counting modulo 256.
  When it returns nothing, or refuses a frame that has another number, it keeps every byte and the number as they were.
  `frame::frame`, which frames what the driver sends, gives exactly such bytes for its payload, so a payload of 0xffffff bytes is followed by an empty frame.
- **A field takes exactly its bytes.**
  Each read of `Reader`, whose contracts see it as the bytes not yet read, takes a front of what is left and leaves the rest: `take` takes `count` bytes or refuses, and nothing is read past the end of the payload.
  A 2-, 3-, 4- or 8-byte integer is that many bytes, the lowest first (`Int`).
  A length-encoded integer is one byte below 0xfb, or 0xfc, 0xfd or 0xfe and then two, three or eight bytes (`LenInt`); 0xfb is NULL where a text row allows it, and 0xff is refused.
  A length-encoded string is such an integer and then exactly that many bytes (`LenBytes`); a length past the end of the payload is refused.
- **A row has one value per column, or is refused.**
  `text_row` returns exactly as many cells as the result has columns, and the payload is exactly those cells one after another, each 0xfb for NULL or a length-encoded string, with nothing left over (`TextRow`).
  `binary_row` returns one cell per column type, and the payload is 0x00, a NULL bitmap of `(columns + 9) / 8` bytes, and then exactly the values that aren't NULL, each as its column's type says: the fixed size of the integer and float types, a length byte and that many bytes for dates and times, or a length-encoded string (`BinaryValues`).
  A row with a byte too many or too few is refused, where the old reader ignored what was left.

What these claims assume:

- They are about the bytes that the functions are given.
  That `packet.rs` passes `Inbox` what the transport delivered, in order, and hands each payload to the parser that the protocol's state calls for, is dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `binary_row` doesn't claim which cells are NULL: that a cell is `None` exactly when its bit in the bitmap is set is tested, not proved.
  Nor do the contracts say anything of the values' meaning: turning a cell into an integer, a float, a date's text or a string is `connection.rs`, in the dialect, from cells whose sizes the contracts fixed.
- `replies.rt` (the greeting, OK, ERR, EOF, column definitions, the reply to COM_STMT_PREPARE and a switch of plugin) claims only that it is total; each field it reads is read through `Reader`, so the field claims above hold for it.
- None of this makes a server honest: a server, or anyone on a network without TLS, can still send wrong values in well-formed packets.
- Rattle's own trust base applies, as for HTTP.

Rejected: reading a packet with `read_exact` on the socket and the framing beside the IO, as before, which left the length, the sequence number and the continuation to dialect code that no contract stated.
A take that returns nothing until a whole packet has arrived lets the framing be a pure function of the bytes; `packet.rs` reads at least 16 KiB at a time, and more when more is waiting, so a packet of many frames isn't taken apart again for every read.

## What is proved about JSON

`Request::body_json` hands any client's bytes to `kera-json`, so its parser is held to what the HTTP parser is.
`kera-json/src/parse.rt` and `write.rt` are plain Rattle, and the build proves their contracts against the twins in `kera-json/specs/Parse.antt` and `Write.antt`.
`value.rs`, which has `Json::parse`, `to_compact`, `to_pretty`, the accessors and the `Clone`, `PartialEq` and `Debug` impls, stays in the dialect and calls them, with no `requires` for it to meet.

What the contracts say:

- **The parser ends and never panics.**
  Every function in `parse.rt` is `#[total]`, whatever the bytes.
  Arrays and objects nest at most 128 levels: `array` and `object` fail at depth 128, and `value`'s contract is stated against the twin `value (128 - depth)`, whose argument is how many more levels it allows, so the bound is part of what is proved, not a comment.
- **What an accepted text is.**
  `parse` returns `Ok(json)` exactly when the twin `parse` gives `json`, and an error exactly when it gives nothing.
  The twin is RFC 8259's grammar written as functions on bytes: whitespace is space, tab, CR and LF; one value, then nothing but whitespace to the end of the text; `true`, `false` and `null`; strings whose control characters are escaped, whose escapes are the RFC's, whose `\u` escapes pair surrogates and refuse a lone one, and whose decoded bytes are UTF-8; numbers with an optional minus, an integer part with no leading zero, and an optional fraction and exponent; arrays and objects with commas between their items.
  An object keeps its fields in order, duplicate names included.
- **What `write` writes.**
  `write` appends what its twin gives: compact, or each item on a line of its own indented two spaces a level.
  A string escapes `"`, `\`, the control characters, and U+2028 and U+2029, which end a line in JavaScript.
- **Writing and parsing back gives the value.**
  `text`, which `to_compact` and `to_pretty` call, has the contract `reads_back`: if the value is `Readable 128`, the twin `parse` of the text is the value.
  `Readable` asks for at most 128 levels of arrays and objects, strings and names that are UTF-8, integers that fit in an `i64`, and no floats.
  Every Rust `String` is UTF-8 and every `i64` fits, but the twin's values are unbounded lists and integers, so the contract states those as premises instead of reading them from the code's range facts.
  A build with the writer's `\n` escape changed to `\r`, in the code and its twin alike, fails this proof, so it is not vacuous; changing the depth check from `>=` to `>`, or accepting text after the value, fails the parser's.

What is claimed about numbers, whose text and `f64` don't map one to one:

- A numeral with no fraction and no exponent is an `Int` if its value fits in an `i64`, from -9223372036854775808 to 9223372036854775807 (`integer` and `signed` in `specs/Parse.antt`).
- Any other numeral, one with a fraction or an exponent or one too large for an `i64`, is a `Float` whose value is `float_of binary64` of the numeral: Rattle's spec of `str::parse::<f64>`, the nearest `f64` with ties to even.
  So `1.0` is a float and `1` an integer, many numerals give the same float, and one too large for an `f64`, such as `1e400`, gives an infinity.
- An `Int` is written in decimal, so it reads back as the same `Int`; that is in `reads_back`.
- A finite `Float` is written as the shortest digits that read back as it, which is what `f64`'s `Display` gives (`float_digits` in Rattle's specs, with no exponent), followed by `.0` if they have no point, so that it reads back as a float and not as an integer.
  NaN and the infinities have no JSON text and are written as `null`, as JavaScript does, so they read back as `Null`.
- What is not proved is that a finite float reads back as itself.
  The writer's half and the parser's half are each proved against their twins, so the gap is a statement about Rattle's specs alone: that `float_of binary64` of `float_text x` is `x`.
  Rattle proves `reads_back` for `Display`'s digits themselves; what is missing is that the twin's grammar accepts those digits, which needs the shape of `float_digits`, and that `.0` leaves `float_of`'s rounding unchanged, which needs `round` to depend only on the ratio it is given.
  `Readable` leaves floats out instead of assuming either.

What these claims assume:

- `reads_back` is about the twin's values, which the code's `Json` values are; that `PartialEq` on `Json` is that equality is dialect code that a reader checks.
- The error that `parse` returns names a `Problem` and a byte position, and the contracts say nothing of which one.
- Rattle's own trust base applies, as for HTTP.

Rejected: a parser written against a twin of RFC 8259's ABNF instead of these functions.
The functions are the grammar, a short read each, and stating the parser against them kept the proofs to one lemma for each branch of the code.

## TLS: the primitives, then `kera-x509` and `kera-tls`

A TLS 1.3 client, for MySQL on an untrusted network and for outgoing HTTPS.
Its primitives are crates of their own, so that a program takes only what it needs, and issue #8 has the plan.
The first phase, the primitives:

- `kera-sha` has SHA-384 and SHA-512 (one compression function), HMAC-SHA-384, and HKDF-Extract and HKDF-Expand over SHA-256 and SHA-384.
- `kera-aead` has AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, each a key type with `seal` and `open`.
- `kera-ecc` has X25519, ECDH on P-256, and ECDSA P-256 verification; ECDSA P-384 verification came later, for `kera-x509` (see below).
- `kera-rsa` verifies RSASSA-PSS and RSASSA-PKCS1-v1_5 signatures with SHA-256 and SHA-384.

The second phase is `kera-x509` for certificates and `kera-tls` for the handshake, the key schedule and the record layer, and TLS in the MySQL driver.
HKDF-Expand-Label belongs to `kera-tls`, since its label format is TLS's own.

Each crate is tested against the vectors of its specification (FIPS 180-4 and 197, the GCM specification, RFC 4231, 5869, 7748 and 8439) and against Wycheproof cases copied into the tests as hexadecimal constants, with the file and the tcId, since a test can't fetch them and Rattle has no `include_bytes!`.
Every crate is proved memory safe, with no module left out.

`seal` returns a `Result`, where the plan had a plain `Vec`, because a plaintext longer than one nonce may cover would wrap the block counter, and a panic would abort the process.
`open` checks the tag before it decrypts, and returns no plaintext when the tag is wrong.

The ciphers and X25519 handle secrets, so they have to run in constant time, which Rattle can't prove; that is a tested goal, not a claim.
AES uses no table: it is bitsliced, and its S-box is a circuit of logic gates on whole words, as "AES-GCM's speed" below says.
GHASH multiplies 64-bit halves with integer multiplications whose carries can't reach the bits that are kept, Poly1305 uses fixed 26-bit limbs and picks its last reduction by a mask, X25519 is a Montgomery ladder with swaps by masks over 51-bit limbs, and tags are compared by OR-ing the XOR of every byte.
Rust's dialect checks every `+` and `*` for overflow, and each check is a conditional jump on the operands, which here are secret.
Such a jump never fires, but it is still a branch on a secret, so the limb arithmetic of Poly1305 and of X25519's field uses `wrapping_*`, with comments that bound each sum.
The check was by reading the disassembly of the test harnesses that `bazel test` builds, function by function, with `nm` for the addresses and `objdump -d` for the code; `tools/constant-time.sh` now makes that listing, as "Constant time and wiping" below says.
In `poly1305::block`, `chacha20::quarter_round`, `field25519`'s operations, `conditional_swap` and the ladder, the only conditional jumps left are the stack check, loop counters, and bounds and index arithmetic over public counts.
The u128 product, `core::ops::mul::impl-Mul-for-u128::mul`, does all three of its partial products whatever the values, and `wrapping_mul` on `u128` compiles inline with no check.
That holds for this compiler and these builds; another optimizer could change it, so the check has to be repeated when the compiler changes.
A test of timing was left out, since on a shared machine it would fail at random or prove nothing.

#### AES-GCM's speed

The first AES computed its S-box as x^254 in GF(2^8), eight bytes at a time, and GHASH multiplied bit by bit; in the test harness AES-128-GCM sealed about 1.7 MB a second against ChaCha20-Poly1305's 44, so `kera-tls` preferred ChaCha20.
Now AES is bitsliced as BearSSL's `aes_ct64` is: four blocks spread over eight `u64`s so that word `i` holds bit `i` of every byte, the S-box as Boyar and Peralta's circuit of 113 XORs, ANDs and NOTs, and ShiftRows and MixColumns as shifts and rotations (`kera-aead/src/bitsliced.rs`).
The key stream runs the same rounds on `Simd<u64, 4>`, sixteen blocks for the work of four, and interleaves the nonce once per message, so that only the counter is spread into each batch.
GHASH is BearSSL's `ghash_ctmul64`: each operand split into four parts whose bits are four apart, so that an integer `imul` gives a carry-less product, Karatsuba's three products for each half of the 128-bit product, the high half from bit-reversed operands, and four blocks multiplied by H^4 to H and summed before one reduction.
The byte-wise AES of the first version stays for the key expansion and as the tests' reference: the bitsliced rounds are checked against it on random blocks for both key sizes, the sixteen-block path against the four-block one across a wrap of the counter, and GHASH against the bit-by-bit product, besides every vector of the specifications and Wycheproof.

Its constant time was checked as the rest was, with `tools/constant-time.sh` on the test harness and by hand on the O3 benchmark: `sub_bytes`, `sub_bytes_wide`, `mix_round`, `mix_round_wide`, `ortho`, `products` and `reduce` have no jump but the stack check and no indexed access, and the functions around them jump and index only on loop counters, lengths and the round number.

`kera-aead/bench` measures it, as `notes/load.md` records: in a build like the test harness's AES-128-GCM seals about 1.45 times as fast as ChaCha20-Poly1305, and 25 to 38 times as fast as before; with `o3 = True` the two are even, within a few percent either way.
Rattle's dev build compiles each small function as a call and keeps vectors in pairs of 128-bit registers, so ShiftRows and the rotations are written out in macros, which made the dev build about 40% faster.
At O3 the rounds take a little under half the time, by the difference between AES-128 and AES-256, and GHASH most of the rest; its 96 multiplications a block bound it.

Rejected:
- `asm fn` with AES-NI and PCLMULQDQ, which would be fastest: Rattle's assembly logic has neither (its README says "There is no AES, SHA or ADX", and its mnemonics have no carry-less multiplication), and a program with foreign code can't have an `asm fn` anyway, as "Constant time and wiping" says.
- AES with byte shuffles (`swizzle_dyn`, which can compile to `pshufb`), not tried: each table's constants would have to be derived and checked, and the bitsliced circuit, which the tests check against the byte-wise AES, already reached the goal.
- The bitsliced rounds on `u64` alone: in a dev build they did about as well, 1.35 to 1.5 times ChaCha20-Poly1305, but at O3 only about 0.55 times, against even with the vectors.
- Fixslicing (Adomnicai and Peyrin, 2020), which would drop ShiftRows from three rounds in four: about a tenth faster, for round keys and MixColumns in four variants that would need their own derivation and tests.
- Tables, which leak through the cache.

ECDSA verification and the RSA signatures work on public values only, the key, the hash and the signature, so they branch freely.
ECDSA reads uncompressed SEC1 points, checks that they lie on the curve, and reads DER signatures strictly: shortest lengths, positive minimal integers, nothing left over.
P-256 and P-384 share one implementation over a field of `L` 64-bit limbs, by const generics: Montgomery arithmetic in `montgomery.rs`, and the Jacobian formulas and Shamir's trick in `ecdsa.rs`, with four limbs for P-256 and six for P-384, so that each curve adds only its constants and its key type.
Rejected: a copy of the P-256 code with six limbs, which would have doubled the code that a reader checks for the same formulas.
PKCS #1 v1.5 builds the one encoding a message has and compares it whole, so it refuses a DigestInfo without its NULL, which Wycheproof calls acceptable.
PSS takes the salt as long as the hash, as TLS 1.3 requires.

### Constant time and wiping

Every function that touches a secret has had its machine code read, in the test harnesses: SHA-1, SHA-256, SHA-384 and SHA-512 with their block buffers and padding, HMAC and HKDF, the AEADs, X25519 and P-256 ECDH, and `kera-tls`'s key schedule, key exchange and record protection.
`tools/constant-time.sh` lists their conditional jumps, calls and indexed accesses, `tools/constant-time.txt` is the listing as it was last read, and `tools/README.md` says how to read it and how to run the check again after a compiler change, so that only what changed has to be read.
In SHA-2, HMAC and HKDF, which use wrapping arithmetic, the only conditional jumps are the stack check, loop counters, overflow and bounds checks of public indices (multiplications such as `i * 4`, unrolled with a constant `i`, that the compiler didn't fold), the lengths of keys and messages, and the allocator's paths on a buffer's size.
Their only indexed accesses are the message schedule and the round constants by the round's counter, and the allocator's tables by size class, so nothing there had to change.
In `kera-tls`, the key schedule branches on the hash's kind, on lengths and on `Result`s; removing a record's padding branches on the plaintext's last bytes, as RFC 8446 (5.4) allows.

Rattle's std has no volatile write, and an optimizer may drop a store that nothing reads again, which is what a wipe before a value dies is.
`kera-wipe`'s `wipe`, `wipe_u32` and `wipe_u64` store zeros through the slice they are given, in a function marked `#[inline(never)]`, and then pass the slice to `black_box`.
Rattle's optimizer works within a function and removes assignments that nothing needs, but not calls, and inside `wipe` the stores through its parameter are what its caller sees, so they stay; the caller sees only a call, so what follows it can't make them dead.
In the harnesses every `Drop` that wipes calls `kera_wipe::wipe`, whose machine code is the loop of stores, and `tools/constant-time.sh` lists both, so a compiler that inlined it or dropped the stores would show in the diff.
That rests on how this compiler optimizes, not on the language's semantics, in which the stores are dead.
It is a crate of its own because `kera-sha`, `kera-aead`, `kera-ecc` and `kera-tls` all need it, and a wipe is no part of any of them.

Rejected: an `asm fn` for the wipe, which is what the issue asked to try.
It works: a loop of `mov` of zero, with the contract that every element is zero afterwards, proved against the code for elements of any size by a proof adapted from Rattle's `tests/programs/assembly`, is never inlined, and showed in every `Drop` as a call to its `asm-code`.
But Rattle refuses a verdict for a program that has both an `asm fn` and foreign code: `example-todo`, which links SQLite and reaches `kera-sha` and `kera-tls` through the MySQL driver, failed with "a proved program with foreign code can't have `kera_wipe::wipe`, since it is an `asm fn`".
A wipe in the crypto crates would cost every application that uses SQLite its verdict, so the plain function was taken; when Rattle allows `asm fn`s beside foreign code, the `asm fn` is the better wipe.

What is wiped:

- In `kera-sha`, the state and the block buffer of every hasher, the message schedule after each block, HMAC's outer pad and the pads and key copy that `new` makes, and HKDF-Expand's intermediate blocks.
- In `kera-aead`, AES's round keys and the words of their expansion, GHASH's key H, ChaCha20-Poly1305's key, the first block of ChaCha20 that gives the one-time key, and Poly1305's one-time key and block buffer.
- In `kera-ecc`, the clamped copy of an X25519 scalar and the limbs of a P-256 scalar, after the ladder.
- In `kera-tls`, the X25519 and P-256 scalars in `ClientSecrets`, the shared secret, every secret of the key schedule from the early secret to the application traffic secrets, kept in a `Secret` that wipes itself, the traffic keys and IVs as they are expanded, and each direction's IV.

What isn't:

- Copies that a move leaves behind: moving a value copies its bytes, and only the place where it is dropped is wiped, so `Sha256::finish(self)` leaves a copy of the hasher in its caller's frame.
  A `Vec` moves only its pointer, which is why `Secret` holds one.
- Registers and stack slots of the computations, such as the ladders' points, the AES and ChaCha20 states, GHASH's accumulator, and values returned by value, such as a digest or the shared secret before `kera-tls` wraps it.
  Later calls reuse that stack, but nothing clears it on purpose.
- What a caller holds: a key passed to `Aes128Gcm::new` or `hmac_sha256` is the caller's to wipe, and plaintexts aren't wiped.
- Memory that a `Vec` gave back as it grew; the secrets are made at their full length, so theirs don't grow.

### `kera-x509`

`kera-x509` reads a certificate's DER into what server authentication needs: names as their encoded bytes, validity as Unix seconds, the key (RSA, P-256 or P-384), basicConstraints, keyUsage, extKeyUsage and subjectAltName's dNSNames and iPAddresses.
It knows RSA PKCS #1 v1.5 and RSASSA-PSS with SHA-256 or SHA-384, and ECDSA with SHA-256 or SHA-384 by a P-256 or P-384 key, since X.509's ECDSA identifiers name the hash and the curve is the key's; any other algorithm or key, such as P-521 or Ed25519, is read and then refused when a signature by it is checked, so a bundle's anchors with other keys are kept and do no harm.
The DER reader is strict: one-byte tags, definite lengths in their shortest form, nothing left over, and a certificate of at most 64 KiB.
The parser doesn't recurse; the path search recurses at most eight intermediates deep, takes at most 16 certificates from a server, and checks at most 64 signatures, so a server that sends many certificates with the same names can't make it slow.

The search goes from the leaf through any intermediate whose subject is the issuer wanted, so the order the server sends and an extra or cross-signed certificate don't matter, and it stops at the first anchor whose subject matches and whose key verifies.
Each certificate on the path has to be within its dates and have no critical extension that the crate doesn't read; each intermediate has to be a CA by basicConstraints, have keyCertSign if it has keyUsage, and allow the intermediates below it by its pathLenConstraint.
An anchor is a name and a key, as RFC 5280 treats it: its dates and its own signature aren't checked, but one that says it isn't a CA signs nothing.
A leaf that is itself an anchor, byte for byte, is trusted as it is, which is how a test or a private server pins one self-signed certificate.

Host names follow RFC 6125: a dNSName matches exactly, ignoring ASCII case and a trailing dot, or by a wildcard that is the whole leftmost label and stands for one label, with at least two labels after it.
An IP address matches only an iPAddress, and the subject's common name is never used.
Rejected: the common-name fallback, which RFC 6125 discourages and browsers dropped, and which would let `MySQL_Server_..._Certificate` look like a host name.
Names are compared as bytes, not by RFC 5280's normalization, since issuers encode a child's issuer name by copying their own subject, and normalization brings Unicode case folding into the trusted path.
Revocation (CRL and OCSP) was left out: it needs network fetches during a handshake, and a client that ignores a fetch that fails, as most do, gains little; nameConstraints and certificate policies were left out too, so an intermediate with critical nameConstraints is refused rather than half-checked.

Many public chains need a P-384 key: `github.com`, `example.com` and `www.rfc-editor.org` failed with "an issuer's key is of an unsupported kind", while `www.google.com`, whose chain is RSA up to a P-256 leaf, passed.
So `kera-ecc` gained ECDSA P-384 verification (issue #9), and all four now pass the live check.
A P-384 signature still fits DER's short length form: its SEQUENCE holds at most 2 + 49 + 2 + 49 = 102 bytes, and DER forbids the long form below 128, so the reader stays as strict as for P-256 and refuses Wycheproof's long-form cases; only P-521 would need the long form.
P-384 is tested against 60 cases of Wycheproof's `ecdsa_secp384r1_sha384_test.json`, up to three of each kind by result and flags and the cases about lengths in the long form, overflowing lengths, padded integers and non-minimal tags.
All 504 of that file's cases passed once in a scratch program, which isn't kept, since the tests can't read the file.
P-384 ECDH as a key-exchange group was left out: no server met so far asks for it, and a constant-time six-limb field would need its own reading of the disassembly.

The tests use a small PKI made with OpenSSL 3.5 for them (an RSA root with a GeneralizedTime notAfter, a P-256 intermediate signed with RSA-PSS and a path length of 0, leaves signed with ECDSA SHA-256 and SHA-384), pasted in as PEM constants with the script in a comment, and RFC 8448's self-signed RSA certificate.
A second PKI, made the same way, has a P-384 root and intermediate that sign with SHA-384, a P-256 leaf that the intermediate signs with SHA-384, a P-384 leaf that it signs with SHA-256, and a self-signed P-521 root whose key is read as unsupported.
They cover the good chains and each refusal: expired and not yet valid, wrong host, a changed signature and a changed name, an intermediate that isn't a CA, an unknown algorithm (ECDSA with SHA-512), a path too long for pathLenConstraint, a missing intermediate or anchor, and every truncation of a certificate's DER.

### `kera-tls`

`kera-tls` is a TLS 1.3 client over any `Read + Write`: `connect(stream, &config)` runs the handshake and gives a `TlsStream`, which reads and writes application data.
It offers TLS_AES_128_GCM_SHA256, TLS_CHACHA20_POLY1305_SHA256 and TLS_AES_256_GCM_SHA384, in that order, since RFC 8446 makes the first mandatory and `kera-aead` seals it at least as fast as ChaCha20 ("AES-GCM's speed"); the groups X25519 and secp256r1, with a share for X25519 only; and the signature schemes ecdsa_secp256r1_sha256, ecdsa_secp384r1_sha384, rsa_pss_rsae_sha256 and rsa_pss_rsae_sha384, plus rsa_pkcs1_sha256 and rsa_pkcs1_sha384, which RFC 8446 lets a client list for certificates and which CertificateVerify may not use.
A TLS 1.3 ECDSA scheme names the curve as well as the hash, so a CertificateVerify whose scheme's curve isn't the leaf key's is refused with illegal_parameter, even where the signature would verify as X.509's ECDSA does.
It sends server_name for a DNS name and never for an address, and uses middlebox compatibility mode: a random 32-byte session id and a ChangeCipherSpec before its second flight.

ALPN (RFC 7301) is offered when `TlsConfig::alpn_protocols` names protocols, and `TlsStream::alpn_protocol` gives the server's choice.
The names are checked before the ClientHello is built, each 1 to 255 bytes, and a configuration that breaks that fails with internal_error before anything but the alert is sent, since a builder that returned a `Result` would burden every caller for a mistake in code.
EncryptedExtensions' answer has to name exactly one protocol, of those offered: an answer to an offer that wasn't made is unsupported_extension, a protocol that wasn't offered illegal_parameter, and a list of any other length or an empty name decode_error.
A server may choose none, and then the stream has `None`; deciding whether to go on is the caller's, as RFC 7301 leaves it.
EncryptedExtensions now refuses an extension that comes twice, with illegal_parameter, as ServerHello already did; the others are still checked for form and ignored, since a server that used server_name sends it back empty.
`TlsStream::buffered` says how much decrypted data hasn't been read, so that a caller that keeps the connection can tell that the server sent more than a response.
The tests check the extension in the ClientHello, names that can't be sent, and each answer and refusal of `read_encrypted_extensions`; the trace replays offer nothing, since RFC 8448's handshake has no ALPN.
On 20 December 2026, `live_check` offered `http/1.1` to `www.google.com` and `github.com`, and both chose it.

A HelloRetryRequest may ask for secp256r1's share, for a cookie, or both; one that asks for a group that wasn't offered, or for X25519 again, is refused with illegal_parameter.
Sending only an X25519 share costs a round trip with a server that wants P-256, and MySQL 8.4 is one: its OpenSSL setup offers P-256 and not X25519, and refuses a client that offers only X25519 with handshake_failure.
Sending both shares at once was rejected for now, since it would add a P-256 scalar multiplication to every connection, including the many to servers that take X25519, to save a round trip on a connection that a pool keeps.
So `kera-ecc` gained ECDH on P-256 in this phase: field arithmetic modulo p in four 64-bit limbs whose carries and reductions are taken by masks, the complete addition formulas of Renes, Costello and Batina (2016, Algorithm 4), which need no case for infinity or for doubling, and a Montgomery ladder with swaps by masks.
It is tested against RFC 5903's group-19 example and RFC 8448's HelloRetryRequest trace; the formulas were first checked in Python against affine arithmetic.
The disassembly of `kera_ecc_test`'s harness was read as for phase 1: in `p256_ecdh`'s `mul`, `select`, `add_limbs`, `subtract_limbs`, `conditional_swap` and `point_add` the only conditional jump is the stack check; `ladder` adds its loop counter and the bounds check of `scalar[i / 64]`, `invert` the bits of its public exponent, and `scalar` and `multiply` the verdicts on a scalar out of range and on a Z of zero.

The transcript is kept as the bytes of every handshake message and hashed when a hash is needed, five or six times in a handshake of a few kilobytes; a running hash would need hashers that can be cloned and would complicate the HelloRetryRequest rewrite to message_hash.
Messages may span records and records may hold several messages, but none may span a change of keys.
A record of more than 2^14 + 256 bytes, or a plaintext of more than 2^14 + 1, is refused with record_overflow; padding is removed by scanning from the end; a handshake message is at most 256 KiB.
Every error that this client detects sends its alert, under the keys of the moment, before the error is returned: a certificate error maps to certificate_expired, unknown_ca, unsupported_certificate, certificate_unknown or bad_certificate.
After the handshake, NewSessionTicket is read and ignored, KeyUpdate changes the server's key and, if asked, the client's, and close_notify ends `read` with 0.
A stream that ends without close_notify is an error of kind `UnexpectedEof`, since the data could have been cut; `www.google.com` closes that way after `Connection: close`, so an HTTP client has to rely on the response's own length.
`close` sends close_notify; dropping a `TlsStream` sends nothing, since a write in `drop` could block.

Rejected, for the first version: TLS 1.2 and older, whose CBC suites and RSA key exchange are the parts that broke; session resumption and 0-RTT, whose early data can be replayed and which a pooled connection gains little from; client certificates, so a CertificateRequest gets an empty Certificate; record padding on send; and server-side TLS, which a reverse proxy does better for now.
`TlsConfig::insecure_skip_verification` turns off the chain and host checks, but CertificateVerify is still checked against the leaf's key; it exists for tests.

Secrets are the X25519 and P-256 scalars, the key schedule's secrets and the traffic keys.
X25519, P-256 ECDH and the AEADs aim at constant time as their crates describe, SHA-2, HMAC and HKDF use wrapping arithmetic with no branch on their data, which their disassembly confirms ("Constant time and wiping"), and Finished is compared by `equal_in_constant_time`.
Not constant time: removing a record's padding, whose length the peer chose and RFC 8446 (5.4) allows to show, and everything about certificates and signatures, which are public.
Secrets are wiped from memory when they are dropped, within the limits that "Constant time and wiping" gives.

The tests replay RFC 8448's traces against the client.
Section 3, the simple 1-RTT handshake, is checked step by step (HKDF labels, X25519, every secret of the key schedule, both Finished values, the traffic keys and IVs, and the protection of each record) and then whole: with the trace's ClientHello, randoms and key, fed the server's records, the client writes the trace's records byte for byte, its application data and close_notify included, and reads the server's.
Section 5, the HelloRetryRequest to P-256, is replayed whole in the same way.
Hand-made servers cover the rest: a changed record, a wrong Finished, a forged CertificateVerify, an untrusted, expired or misnamed certificate, a server without TLS 1.3, a retry for a group not offered, a retry with only a cookie, an oversized record, an alert from the server, and messages split across records after a ChangeCipherSpec; each checks the alert that the client sends.
A CertificateVerify by a P-384 leaf, signed with OpenSSL, is accepted under ecdsa_secp384r1_sha384 and refused under ecdsa_secp256r1_sha256.
`bazel run //kera-tls:live_check -- www.google.com 443` fetches a page with the system's bundle, and so do runs that offer each suite alone, and runs against `github.com`, `example.com` and `www.rfc-editor.org`, whose chains need P-384.

## Porting RustCrypto and rustls (#24)

Keratine's crypto and TLS were written from scratch, so on 20 December 2026 RustCrypto's crates, rustls-webpki and rustls were tried as the Rust dialect, which keeps the verdict, unlike a crate compiled by rustc and linked as foreign code.
Each was compiled from its crates.io source with the compiler bootstrapped on 19 December, unproved first, until the first error that a port would have to change code for; apart from sha2's, the sources and those runs are not kept, and the versions are those of that day.

- **`sha2` 0.11.3 → kera-sha: its compression functions are ported, the crate is not.**
  `third_party/rustcrypto-sha2` holds sha2's `consts.rs` and its portable backends unchanged, but for `load_rk` in `soft/unroll.rs`: sha2 asserts `R < len` in a `const` block, which the dialect refuses as a constant that depends on a generic parameter, and reads the constant through a raw pointer, with `read_volatile` off x86, which Rattle's library doesn't have; it indexes instead.
  The other backend, `soft/compact.rs`, compiled unchanged, but sha2 picks it only by a `--cfg` that a Rattle build can't set.
  The hashers around the compression functions, the block buffer and the padding, are Keratine's: sha2's come from `digest`, `block-buffer` and `hybrid-array`, which size arrays with `typenum`, and `typenum` 1.20.1 doesn't compile, since its signed and unsigned integers compute their constants from their generic parameters (`const I8: i8 = -((U::U8 - 1) as i8) - 1`, 15 such constants).
  sha2's other backends need `core::arch`, `asm!` and `cpufeatures`, which the dialect has none of.
  It is proved memory safe, passes the FIPS 180-4 vectors that kera-sha passes, and agrees with kera-sha at every length up to 300 bytes, whole and in pieces.
  `tools/constant-time.sh` lists it: the compression functions jump only on the count of blocks and index nothing, and the hashers jump only on lengths and bounds of constant indices.
  `bench` hashes 64 MiB with each; on a machine under load, best of six, sha2's unrolled rounds were about as fast as kera-sha for SHA-256 and 1.1 times as fast for SHA-512 in a build like the test harness's, and 1.2 and 1.4 times as fast with `o3 = True` (287 against 239 MiB/s, and 422 against 299).
  Rattle's dev build doesn't inline sha2's `#[inline(always)]` scheduled rounds, which stay a call each, and still kept pace.
  Keep kera-sha: the gain is in speed, which the hashes don't limit here, and kera-sha also wipes its state and buffer when they are dropped, which the port's hashers, Keratine's own, don't; its unrolled rounds are the thing to borrow if hashing ever shows in a profile.
- **AES-GCM and ChaCha20-Poly1305 → kera-aead: blocked by `typenum`.**
  `aes-gcm` 0.11.1 and `chacha20poly1305` 0.11.0 build on `aead`, `cipher` and `universal-hash`, which take their sizes from `crypto-common` and so from `hybrid-array` and `typenum`; `aes`, `polyval`, `poly1305` and `chacha20` choose their backends with `cpufeatures`.
  Their portable backends could be taken alone, as sha2's were, but then the modes, the tag and the API around them would be Keratine's again, and kera-aead's bitsliced AES and GHASH are already BearSSL's constant-time designs.
  Keep kera-aead.
- **P-256, P-384 and X25519 → kera-ecc: blocked.**
  `p256` and `p384` 0.14.0 build on `elliptic-curve` 0.14.3, which requires `hybrid-array`; `x25519-dalek` 3.0.0 builds on `curve25519-dalek` 5.1.0, which requires `curve25519-dalek-derive`, a procedural macro, and `cpufeatures`.
  `p384` adds P-384 field arithmetic from `fiat-crypto`, generated and proved by Coq, which is plain Rust and the best candidate to take alone if P-384 ECDH or P-521 is wanted.
  Keep kera-ecc.
- **RSA → kera-rsa: blocked.**
  `rsa` 0.10.0 requires `crypto-common`, `digest` and `sha2`'s API, so `hybrid-array` and `typenum` again, besides `crypto-bigint` and `crypto-primes`.
  Keep kera-rsa.
- **zeroize → kera-wipe: blocked by the language.**
  `zeroize` 1.9.2 wipes with volatile writes behind an inline-assembly optimization barrier; Rattle's library has neither `ptr::write_volatile` nor `ptr::read_volatile`, and the dialect has no `asm!`, so kera-wipe's wipe in a function that is never inlined is still what this compiler allows.
  For a port that names `zeroize`, a shim with its `Zeroize` trait and `Zeroizing` wrapper over kera-wipe compiled in place of it, as rustls-pki-types and rustls use them.
  Keep kera-wipe.
- **rustls-webpki → kera-x509: it compiles.**
  `rustls-webpki` 0.103.17 has no unsafe code, and with `rustls-pki-types` 1.16.0 and `untrusted` 0.9.0 it compiled in the dialect, with `alloc` and `std`, after three changes: its and pki-types' 27 `include_bytes!` of DER files written out as byte arrays, which a script does, two lines of pki-types (a match arm that binds `&&str` where the dialect wants `*s`, and a `R: BufRead + ?Sized` parameter given a `dyn BufRead`, which the dialect refuses, written as `&mut dyn BufRead`), and the zeroize shim.
  It brings what kera-x509 lacks, nameConstraints, CRLs and years of fuzzing, and its signature algorithms are a trait, so kera-ecc and kera-rsa can supply them.
  It wasn't proved or run against certificates here; porting it, and proving it, is #25, which "rustls-webpki in place of kera-x509" below describes.
- **rustls → kera-tls: not yet.**
  `rustls` 0.23.49 forbids unsafe code and its build script does nothing without the `read_buf` feature, but with the shims above, `subtle` 2.6.1 with `core_hint_black_box` (its default reads through `read_volatile`), and `once_cell` 1.21.3 with its two `clone_from` overrides removed (the dialect makes a provided method final), it stopped at `Arc<dyn Trait>`: its verifiers, certificate resolvers, session stores, signing keys and time provider are `Arc<dyn …>` in ten fields, and the dialect has `Box<dyn T>` alone.
  That is its plug-in design throughout, not a few lines, so kera-tls stays until the dialect has `Arc<dyn T>`; then server-side TLS and resumption are the reason to try again.

What a port gains is review that ours never had; what it costs is that a port is unproved code in our tree that has to follow upstream, and that every crate here was written for rustc's optimizer and `core::arch`, so its portable path is the one fewest people use.
`log`: a port that calls `log::debug!` would need a `log` shim, which #24's comment of 20 December describes; none of the crates tried here needed one, since rustls' `logging` feature is optional.

## rustls-webpki in place of kera-x509 (#25)

On 20 December 2026 rustls-webpki 0.103.17 was ported as the Rust dialect, with rustls-pki-types 1.16.0 and untrusted 0.9.0, under `third_party/`, and `kera-tls` checks a server's chain with it.
`third_party/rustls-webpki/README.md` lists every change; each is marked `Keratine:` in place.

### What the port needed

#24 found three changes; proving it took five more, since #24 compiled without proofs.

- `include_bytes!`: `third_party/write-out-bytes.py` writes each one out as a byte string, marked with the file it came from, so the vendored sources stay upstream's otherwise and the script runs again on a new version.
- `const_eval = True` on pki-types and webpki, whose constants call `const fn`s and build ranges.
- pki-types' `PemObjectFilter: PemObject` supertrait was dropped: with the blanket `impl<T: PemObjectFilter> PemObject for T`, the dialect's trait solver went round between the two ("the bounds here lead back to themselves").
- pki-types' PEM reader is generic over a sized reader, where it took `&mut dyn BufRead` and coerced `ReadIter`'s reader to one; the prover can't yet follow a coercion to a `dyn` that borrows from a value whose type may not be `'static`.
- pki-types has two unsafe blocks, which #24's "no unsafe code" missed, since only webpki forbids it.
  `mem::transmute` of `[u16; 8]` to `[u8; 16]` became a loop that copies the bytes.
  `str::from_utf8_unchecked` in `strip_trailing_dot` stays, since it is in a `const fn` and Rattle's `str::from_utf8` isn't one; `third_party/rustls-pki-types/proofs/Lib.antt` proves its `requires`, that UTF-8 without its last byte, a full stop, is still UTF-8, from the library's `took_last`.
- Tests that need what Rattle can't build are off: webpki's that make certificates with rcgen, which builds on ring or aws-lc-rs, and pki-types' one that runs under Valgrind.

All three crates and their tests are proved memory safe, every module, with that one proof by hand.

### Keratine's signature algorithms: `kera-webpki-algs`

webpki takes its signature algorithms as `&dyn pki_types::SignatureVerificationAlgorithm`, so `kera-webpki-algs` implements the trait over `kera-ecc`, `kera-rsa` and `kera-sha`, with the algorithms of `webpki::ring` but Ed25519: ECDSA P-256 and P-384 with SHA-256 or SHA-384, RSA PKCS #1 v1.5 with SHA-256, SHA-384 or SHA-512, with NULL parameters or none, and RSASSA-PSS with SHA-256, SHA-384 or SHA-512.
Like ring's, they take RSA moduli of 2048 to 8192 bits (3072 for `rsa_pkcs1_3072_8192_sha384`) and odd exponents from 3 to 2^33 - 1, and read the key as a PKCS #1 RSAPublicKey whose INTEGERs are positive and minimal, for which `kera-rsa` gained `PublicKey::from_pkcs1_der`; `kera-x509` took any key of 512 bits or more.
`kera-rsa`'s `SignatureHash` gained SHA-512, which webpki's tests and some certificates use.
The crate depends on pki-types and not on webpki, so that webpki's own tests can take it: `src/keratine_alg_tests.rs` runs webpki's `alg_tests.rs`, Chromium's signature vectors that webpki runs against ring and aws-lc-rs, against these algorithms, and all 40 pass with the results that ring gets.

Each algorithm is a function, `ecdsa_p256_sha256()` for ring's `ECDSA_P256_SHA256`, and `all_verification_algs()` gives a new `Vec` of them, because three statics that ring's design uses can't be proved yet:

- a pointer to another crate's static that holds a `dyn`, whose vtable is function pointers ("a pointer to a static ... whose value another crate doesn't show");
- a constant or static that holds pki-types' `AlgorithmIdentifier`, whose private field is a pointer ("a constant or a static with another crate's private field that holds a pointer"), so the algorithms hold the identifiers' bytes and make an `AlgorithmIdentifier` when webpki asks;
- a crate's tests that take a crate that takes it: `rattle_library` builds a crate with its `.tests`, so `kera-webpki-algs`' own tests can't take webpki, and kera-x509's test chains run through webpki in the test crate `kera-webpki-algs/chains` instead.

### Panics on input

A panic aborts the process, and the dialect checks overflow, so the ported code was read for what a peer's certificate can reach.

- Every read of DER goes through untrusted, which bounds its index with `checked_add`, and webpki's path budget (100 signatures, 200,000 path-building calls, 250,000 name-constraint comparisons) counts down with `checked_sub`.
- The `unwrap`s and `unreachable!`s on the path are behind the checks that their comments name: a path's intermediates are indexed below `MAX_SUB_CA_COUNT`, which `push` checks; a time's month comes from two digits checked for range; a DNS name is skipped by a length checked before.
- Arithmetic on time is bounded by four-digit years, and the counters of a DNS name by its length.
- webpki 0.103's `OidDecoder` shifts by 8 bits where an OID's arcs have 7, and its test expects the wrong value (`[0x84, 0x37]` as 999 where it is 487); that can't panic, since the shift drops bits and the add fills the zeroed byte, and it only misnames the EKUs that `KeyPurposeId`'s `Debug` and `RequiredEkuNotFoundContext` list.
  The bug was fixed upstream in rustls/webpki#401, which shifts by 7, and rustls/webpki#478 then made a longer arc than a `usize` saturate rather than wrap; both are on main and in 0.104.0-alpha.9 but not in the 0.103 line, whose 0.103.17 is the latest, so the port takes them in place, marked `Keratine:` (#33).
  A shift by 7 can't panic either, for the same reason, so the saturation is taken for the value: an arc of 2^133 wraps to 0 with the shift, where it saturates to `usize::MAX`, and `keratine_oid_tests` checks both that and 1.2.840.113549.1.1.11.
- No `HashMap` is keyed by a peer's data; the one `BTreeMap` holds a CRL's serials, which the application loads.
- `kera-webpki-algs/chains` checks every truncation of a leaf's DER, in a process of its own that a panic would fail.

### What changes in kera-tls

`TlsConfig::new` still takes `kera_x509::TrustAnchors`, and turns each anchor into webpki's `TrustAnchor` once, which took 0.7 to 3 ms for the system's 112.
The handshake parses the leaf with `EndEntityCert`, checks the chain with `verify_for_usage` for serverAuth at the configuration's time, the host with `verify_is_valid_for_subject_name`, and CertificateVerify with `EndEntityCert::verify_signature` and the algorithm of its scheme; a scheme whose key doesn't fit the leaf's, a curve or an RSA scheme with an ECDSA key, is illegal_parameter.
`TlsError::Certificate` holds webpki's `Error`, mapped to the same alerts as before; `peer_certificates` gives `CertificateDer`s; `keratine-client` reports a bundle it can't read as `ClientError::Io`, since that is no TLS error.

What a server now meets that it didn't:

- nameConstraints are checked, where kera-x509 refused an intermediate that marked them critical;
- RSA keys under 2048 bits are refused, so RFC 8448's 1024-bit trace replays in the tests with `SmallRsa`, an algorithm of the tests' own, and a test checks that the default algorithms refuse it;
- a leaf that is itself an anchor is no longer trusted as it is: webpki checks its signature with the anchor's key, so a pinned self-signed certificate still works if it is valid and its key is one these algorithms take;
- an anchor that says it isn't a CA signs as one, as RFC 5280 treats anchors and webpki does;
- webpki's list of eight distrusted CA keys, the `src/data/distrusted/*.spki.der` that its 0.103.17 added, ends any path through them;
- an EKU list without serverAuth is refused, as before, with webpki's reason.

Revocation stays out: webpki checks CRLs that the caller gives, and kera-tls gives none, for the reason "`kera-x509`" gives.

Speed is the same: `bazel run //kera-webpki-algs:bench -- CHAIN_PEM HOST` checks www.google.com's chain, a P-256 leaf under an RSA-2048 intermediate under GTS Root R1's RSA-4096 key, against the system's bundle, and on a machine whose load average was 20 to 40 the best of six runs was 63 ms for kera-x509 and 72 ms for webpki, nearly all of it in `kera-rsa`'s two verifications.
The live check passed against `www.google.com`, `github.com`, `example.com` and `www.rfc-editor.org`, and `keratine-client`'s against `example.com` and `www.google.com`.

### Whether kera-x509 goes

It goes.
Nothing checks a chain, a host or a signature with it any more, and webpki does all that it did, and nameConstraints, CRLs and the review that comes with rustls.
What is left is `TrustAnchors`, which reads a PEM bundle for `kera-tls`'s configuration, and `X509Error`, its errors; `keratine-client`, `kera-otlp`, `keratine-mysql` and `keratine-postgres` name the type.
Moving `TrustAnchors` into `kera-tls` over pki-types' PEM reader, and then deleting `kera-x509`, is the next step; it wasn't taken here because `keratine-mysql` and `keratine-postgres` were being rewritten for #27 at the same time.
Its test chains already live on in `kera-webpki-algs/chains`, with what each test expects in webpki's terms.

## An HTTP client: `keratine-client`

`keratine-client` sends HTTP/1.1 requests over TCP, and over `kera-tls` for `https`, and reads whole responses.
It is a crate of its own beside `keratine-core`, so that the server doesn't take TLS, and it depends on `keratine-core` for the framing and the field parsing that are already proved there.
A connection whose response leaves it open waits in a pool for the next request to the same origin ("Kept-alive connections").
Over TLS, the client offers `http/1.1` by ALPN, since that is all it speaks; HTTP/2 waits for the reasons in "Why HTTP/1.1 alone, for now".

### Sharing the proved framing

The response's bytes come from the network, so they get the same treatment as a request's.
`keratine-core`'s `wire` and `head` modules became public, and the functions that `head.rt` used privately to read header fields (`parse_fields`, `find_length`, `find_coding`, `line_end`, `is_unfolded`, `is_token` and a few more) became `pub`, with their contracts unchanged.
The client frames a response's head with `Inbox::take_head`, a `Content-Length` body with `Inbox::take`, and a chunked one with `Inbox::take_chunk`, and it writes its request's head with `head_bytes`, so every claim of "What is proved about HTTP" about those functions holds for the client too.
Moving `wire.rt` and the field functions into a crate of their own, which both `keratine-core` and the client would take, was rejected for now: `server.rs` uses them, and a move while the server is being rewritten for readiness I/O would collide with that work.
The cost is that the client takes `keratine-core` and `kera-json` with it; once the server settles, the bytes-only modules can move into a `kera-http1` crate with no change to their contracts.

### What is proved about a response

`keratine-client/src/response_head.rt` is plain Rattle, `#[total]`, and the build proves its contracts against `keratine-core/specs/` and `keratine-client/specs/`.
If `parse_response_head` accepts a head:

- no LF in it is followed by a space or a tab (`unfolded`);
- the status is from 100 to 599, and the reason phrase has no CR, LF or NUL;
- every field's name is a token and its value has no CR, LF or NUL (`AllFields`);
- every `Content-Length` field gives the same decimal length, and that is the head's length; there is none unless there is such a field (`OneLength`);
- it doesn't have both `Content-Length` and `Transfer-Encoding` (`lengths_and_codings`), a chunked head has no length, and it is chunked exactly when it has `Transfer-Encoding`, since any coding but `chunked` is refused.

`framing` then gives the body's framing, by RFC 9112 (6.3): none for a response to HEAD or with a status of 1xx, 204 or 304 (`bodiless`); a length only when that is the head's `Content-Length`; chunked only for a chunked head; and until the connection closes only for a head with neither.
RFC 9112 lets a client take `Transfer-Encoding` over `Content-Length` when both come; the client refuses such a response instead, as the server refuses such a request, since the two framings disagree on where the next message starts.
The same assumptions apply as for the request parser: the claims are about the bytes that the functions are given, and that `client.rs` passes them what the socket delivered is dialect code that its tests check.
Like `parse_head`'s, these contracts proved from their callees' contracts, with no answer in `proofs/`.
Planting four bugs at once made the build refuse the clauses they guard, and no others: dropping the reason's check (`parse_status_line`'s), the refusal of a length with a coding (`one_framing` and `chunked`), widening the status range to 699 (`status_code`'s), and leaving 304 out of `framing`'s test (`bodiless`).

### Ends, timeouts and cut bodies

A body is framed by its length, by chunks, or by the end of the connection.
A TLS stream that ends without close_notify is an `UnexpectedEof` error in `kera-tls`, and `www.google.com` closes that way after `Connection: close`, so the client never reads past a body that its length or its last chunk frames; it is done with the connection once the body is whole.
A body that ends before its length or its last chunk is `ClientError::BodyCut`, with the bytes that came and the length that was expected, and so is a body that only the end frames when the end over TLS had no close_notify, since anyone on the path can end a TCP stream.
Over plain TCP the end of the stream is the end of such a body, as RFC 9112 says.

`kera-tls` reports a timeout and an end without close_notify alike, as `UnexpectedEof`, so the client wraps the TCP stream in a `Socket` that remembers which happened, and asks it when a read fails.
The timeouts are those of the server: `connect_timeout` (10 seconds) for connecting, to the host's addresses in turn, and for the TLS handshake, `head_timeout` (30 seconds) for the whole head after the request is sent, and `body_timeout` (60 seconds) for the whole body, each a deadline that every read's timeout is cut to, not a timeout per read.
`write_timeout` (30 seconds) bounds each write, and name lookup has no timeout of its own, since std's `to_socket_addrs` takes none.

A request's method has to be a token, its header names tokens and its values free of CR, LF and NUL, or it is refused before anything is sent; `Content-Length`, `Transfer-Encoding` and `Connection` are the client's own.
A URL with user information is refused rather than sent in the clear, and so is one with a byte that isn't visible ASCII, which the caller percent-encodes.
Interim 1xx responses are read and skipped, and 101 is refused, since the client never asks to switch protocols.

Rejected, for the first version: redirects, cookies, compression and proxies, each of which a caller can add above `send`; and reading `Transfer-Encoding` codings other than `chunked`, which the client doesn't ask for.

The tests run each against a server on an ephemeral port of the loopback, in the test's own process: a body by `Content-Length` arriving in two writes, a chunked body split inside a size line and inside its data, with an extension and a trailer, a body until the end of an HTTP/1.0 response, no body after 204 or for HEAD, interim 100 and 103 heads, a length body and a chunked body cut short, a connection closed before or inside a head, the head and the body timing out, a closed port, and the bytes of a POST request.
A scripted source stands in for a TLS stream that ends without close_notify: a body that only the end frames is then `BodyCut`, while a body framed by its length or its chunks is whole and no error, as `www.google.com` needs.
Thirteen heads are refused, among them `Content-Length` with `Transfer-Encoding`, two lengths, a folded line, a NUL in the reason, statuses 099, 600 and 2000, HTTP/2 and a bare LF.

`bazel run //keratine-client:live_check` fetched `http://example.com/` (200, a chunked body of 577 bytes) and `https://www.google.com/` (200, a chunked body of 91,064 bytes) on 20 December 2026, and `http://www.google.com/robots.txt`, `https://www.google.com/robots.txt`, `http://neverssl.com/` and `https://www.google.com/favicon.ico`, each framed by `Content-Length`.
Once `kera-ecc` had P-384, it fetched `https://github.com/` and `https://example.com/` too, both chunked.

### Kept-alive connections

A `Client` holds a pool of idle connections behind a `Mutex`, so that one client can serve several threads, each request taking a connection of its own from the pool or opening one.
A connection is kept by origin, the scheme, the host in lower case and the port, and is kept after a response only if all of these hold:

- the response is HTTP/1.1, and its `Connection` field doesn't list `close` (RFC 9112, 9.3), read by `keratine::head::lists_token`, which the server's parser uses for requests and which became `pub`;
- its body isn't framed by the connection's end;
- the request was sent whole, so a server that answered early and stopped reading, as with 413, doesn't get a connection whose next bytes it would misread;
- nothing came after the response, in the `Inbox` or in TLS's decrypted records, since such bytes would be read as the next response.

`max_idle_per_origin` (4) bounds the idle connections of an origin, and the oldest is closed for a newer one; `idle_timeout` (30 seconds) closes one that waited too long, checked when the pool is used, since there is no thread to sweep it.
`max_idle_per_origin = 0` turns the pool off, and then every request sends `Connection: close`, as every request did before.
Closing the client, or `close_idle`, sends close_notify on each idle TLS connection.

A kept connection may have been closed by the server while it idled, and HTTP/1.1 gives no way to know but to look.
Before a connection is used again, the client peeks at its socket without blocking: an end, an error, or any byte means it is not used, since a server that closes may first send a 408 or close_notify, and neither belongs to the next request.
That finds a close that came before the request, and not one that crosses it on the way.
For that, a request over a kept connection that fails with nothing of a response read, by an end or an error and not by a timeout, is sent again over a new connection if its method is idempotent by RFC 9110 (9.2.2): GET, HEAD, OPTIONS, TRACE, PUT and DELETE.
Any other request fails instead, since the server may have acted on it before it closed (RFC 9112, 9.3.1).
Go's client leaves PUT and DELETE out of this; we follow the RFC, since a PUT or a DELETE that isn't idempotent breaks its method's meaning anyway.

Rejected: a thread that sweeps expired connections, which every client would carry for little gain; pipelining, which few servers handle and which HTTP/2 replaces; and a limit on the connections open at once, which belongs to the caller as long as each request has its own.

The tests run against servers on the loopback that serve a plan per connection: three requests over one connection, with lengths, chunks and no body; responses that close it (`Connection: keep-alive, Close`, HTTP/1.0, a body until the end) and one with bytes after its body, none of which is kept; a connection that the server closed while idle, which is passed over before a POST goes out; a GET sent again after a kept connection closed without answering, and a POST that isn't; expiry; two threads at once over a pool of one; and `Connection: close` when the pool is off.
On 20 December 2026, `live_check` fetched each URL twice: the second fetch went over the kept connection, in 120 ms against 468 ms for `https://www.google.com/`, 30 ms against 141 ms for `https://github.com/` and 154 ms against 293 ms for `http://example.com/`.

### Why HTTP/1.1 alone, for now

HTTP/2 (RFC 9113) is what a client is asked about first, and it is #29.
It waits because what it brings is not what this client lacked, and what it costs is large:

- Every public server that this client has met answers HTTP/1.1, and so do the APIs that a web application calls; HTTP/2 is needed for gRPC and APNs, and gains most for many requests at once to one host.
  Many clients in wide use still speak HTTP/1.1 alone, such as Python's `requests`.
- The cost of a new connection per request, a TCP and a TLS handshake each, was the larger loss, and kept-alive connections remove most of it.
- HTTP/2 brings HPACK, whose dynamic table is state that a peer drives, frames, flow control on the connection and each stream, and a state machine per stream; each is a place where implementations have been attacked, by Rapid Reset (CVE-2023-44487), CONTINUATION floods and HPACK bombs.
  The HTTP/1.1 framing is proved, and a large unproved layer in front of it would undo what that is for.
- Streams over one connection from several threads need a reader that hands each stream its frames, and the dialect has no `Arc<dyn T>` yet.

So it goes in steps: kept-alive connections and ALPN, which are here; HPACK as `kera-hpack`, a crate of its own with contracts, in #28; then frames and streams in #29.
HTTP/3 needs QUIC, a transport of its own over UDP, and is not planned.

## Templates: `kera-template`

A page that the server renders is a template, which becomes a Rust function at build time: `templates/index.html` with `@param todos: &[Todo]` becomes `pub fn index(todos: &[Todo]) -> Html` in a module `templates`.
A misspelt field or a value of the wrong type is then a compile error, and nothing is looked up by name at run time, which is what the design principles ask and what Spider Silk gets from jte.
Rejected: a template read at run time against a map of values, like Mustache over a `Json`, which would find a misspelt name only when the page is served.
Rejected too: building HTML with function calls in code, which keeps the types but makes a page hard to read once it is longer than a few elements.

The syntax follows jte's: `${expr}`, `@if(...)`, `@elseif(...)`, `@else`, `@endif`, `@for(x in xs)`, `@endfor`, and a header of `@import` and `@param` lines.
`@raw` and `@endraw` keep the lines between them as they are, for a `<script>` that uses JavaScript's own `${...}`.
Every directive and value closes on the line where it opens, so the compiler can say which line is wrong without knowing Rust's grammar; inside `${...}` and `@if(...)` it only balances brackets, skipping string and character literals, and leaves the code to Rust's compiler.
A line that holds one directive and nothing else is dropped with its line break, so a template's blocks can be indented without leaving blank lines in the output.

An `.html` template escapes `&`, `<`, `>`, `"` and `'` in every value it prints, unless the value is already `Html`; a `.txt` template prints values as they are, for mail and other text.
That makes a value safe in an element's text and in a quoted attribute, and not in an unquoted attribute, a script, a style or a URL, which the template has to avoid.
`Html::trusted` is the one way to make markup that isn't escaped, and its name says who answers for it.
The crate isn't called `kera-html`, since the compiler and `Render` serve text templates as well and only the escaping is HTML's.

Rattle has no procedural macros and no build scripts, so Bazel runs the compiler, `//kera-template/compiler`, a Rattle program.
Rattle looks for a module's file beside the crate's root, and a generated file sits under `bazel-bin`, so `template_sources` in `kera-template/templates.bzl` copies `src/` there and writes the module beside the copy, and the crate's `root` is the copy's.
The compiler's errors then name the copy, whose path after the macro's name is the same as after `src/`.
The compiler is in the genrule's `srcs`, not its `tools`: as a tool, Bazel built it in the exec configuration and proved Rattle's standard library again there, for more than ten minutes; Rattle builds only for x86-64 Linux, where the build runs too, so the target's build serves.

The compiler's tests cover the syntax and the code it writes, and `kera-template/check` compiles two templates with the macro and tests what they print.
### What is proved about escaping

A page is safe only as far as `escape_html` is right, so it is plain Rattle with contracts, in `kera-template/src/escape.rt`, which the build proves (#22).
The rest of the crate, `Html`, `Render` and the compiler, is dialect code, proved memory safe with no functional contract.

- **It writes what its twin says.**
  `out.new ≡ out.old ++ escape text`, where `escape` in `specs/Escape.antt` replaces each of the five bytes by its reference and keeps every other byte.
  The twin works on bytes, not characters, since every byte of a character beyond ASCII is 128 or more; the code goes a character at a time, and a lemma shows that the two agree for any character.
- **The output is safe, for any text.**
  `Safe (escape text)`: read from the start, every `&` begins one of `&amp;`, `&lt;`, `&gt;`, `&quot;` and `&#39;`, and none of `<`, `>`, `"` and `'` stands outside them.
  A reader of HTML then takes the output as characters only, whichever references it knows besides these five.
- **The output decodes back.**
  `decode (escape text) ≡ text`, where `decode` turns the five references into their characters and keeps every other byte, a `&` that begins none of them included.
  Both clauses hold of any bytes, UTF-8 or not, so they need no `requires`, and `Html::escape` and `Render::render_html`, which are dialect code, call it as before.
- **What it doesn't say.**
  That the output is safe in an unquoted attribute, a `<script>`, a `<style>` or a URL: it isn't, and a template has to keep values out of them.
- **Planted bugs were refused.**
  With the `'` case dropped from the code alone, the build refused `escape_char`'s contract; dropped from the code and from the twin alike, so that the first clause still held, it refused the `'` case of the lemma that `Safe` rests on.
- **The proof is short.**
  `proofs/Escape.antt` has four lemmas by induction and six by cases: one splits a byte into the five and the rest, and the others use it.
  `decode` and `Safe` skip the bytes of a reference with a count, so they recur on the list and need no measure.

## Times in `example-todo`

Rattle's std has `SystemTime`, `Instant` and `Duration`, and no calendar type, and `keratine-db` reads MySQL's DATETIME as text.
So a todo keeps `created_at` as milliseconds since the Unix epoch in an `INTEGER` or `BIGINT` column, which reads back the same from every database and is what JavaScript's `Date` takes.
The application reads the clock and passes the time to `TodoRepository::add`, as Spider Silk's example passes `now` to `Card.create`, instead of leaving it to a column default that differs between the databases.
A calendar type would be a `kera-*` crate of its own, worth writing when something needs dates and not only instants.
