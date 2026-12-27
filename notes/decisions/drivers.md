# Decisions: the database drivers

One part of the decisions; `notes/decisions.md` lists the others.
What concerns SQLite alone is in `sqlite.md`, and MySQL, PostgreSQL and libSQL each in `network-drivers.md`.
`keratine-db`, which they all implement, is in `keratine-db.md`.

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
  PostgreSQL's `RETURNING` goes after the statement's last word, before the `;` and the comments that may end the SQL, which stay for the server's log.
  At the very end, as it was until #118, a line comment swallowed it, so the row was written and the caller was told that none was; a line break before it was rejected, since after `; -- note` it would start a second statement.
  An INSERT with a `RETURNING` of its own gets `, key` there instead, since it is the last clause, and the driver reads the last column of the first row (#126); a second `RETURNING` was a syntax error, where SQLite and libSQL took the same SQL.
  Refusing it with a `Usage` error was rejected: it is less code, but a program that changes its database URL would still meet the error on PostgreSQL alone.
  The key goes there even if the clause returns it already or is `RETURNING *`, since PostgreSQL returns a column twice, and only the last place is known without reading the list.
  PostgreSQL reserves the word, so the driver looks for it outside strings, quoted names and comments, and outside parentheses, where it is another statement's, as in `WITH x AS (INSERT … RETURNING id) INSERT …`, or a JSON function's.
  Reserved or not, any word is a name after a `.` or an `AS`, as in `SELECT 1 AS returning`, so it is no clause there, unless the `.` ends a number, as in `1. RETURNING a`.
  `insert` is for one row, and of several it gives the first one's id on PostgreSQL and MySQL and the last one's on SQLite and libSQL, which the trait and the skill say and a test or a live check holds each to (#127).
  Giving the same row's everywhere was rejected: MySQL reports the first one's alone, and adding the count to it is right only where the ids follow one another, which `innodb_autoinc_lock_mode`, `auto_increment_increment` and ids given in the INSERT can break; SQLite reports the last one's alone, and asking it for the first with `RETURNING` would cost every INSERT.
  Refusing more than one row was rejected too: the count is known only once the rows are written, and `INSERT … SELECT` doesn't say it.
  An upsert on SQLite and libSQL is asked with `RETURNING` too ("SQLite's SQL, read by both of its drivers (#109, #110)" in `decisions/sqlite.md`).
  The key is asked for as `key & -1::bigint`, so that one that is no integer, such as a `uuid`, is refused before the row is written (#128).
  PostgreSQL has an `&` with a `bigint` for its three integer types, and a domain over one, and for no other type, so the server refuses the statement with 42883 as it reads it, in the same round trip; the driver names the key in front of the server's message.
  It was read as text before and refused by the driver, with the row committed by then, and a caller that tried again wrote it twice.
  `key::bigint` was rejected since it takes a text key that holds digits, and `CASE pg_typeof(key) …` since it needs a list of the types and refuses a domain; reading the type from RowDescription before Execute is a round trip more.
  An `oid` key, which the driver took before, is refused too.
  What stays: a NULL in an integer column is an error with the row there, and so is an INSERT on MySQL into a table with no `AUTO_INCREMENT`, since MySQL's reply has an id or 0 and nothing of the column, and asking `information_schema` first would be a round trip and a parser of the table's name.
  On SQLite and libSQL a plain INSERT into a table with a rowid gives the row id whatever `key` names, as it did.
  The column is named by the caller, since PostgreSQL can't say which column is the key, and a plain name goes unquoted, so that PostgreSQL folds its case as it folded the table's.

**An option that a driver doesn't have is refused (#149)**, with a `Usage` error that names it, by the MySQL, PostgreSQL and libSQL drivers; SQLite's did so already for a plain file name, and hands a `file:` name's options to SQLite ("SQLite's statements, kept per connection (#71)" in `decisions/sqlite.md`).
The three ignored it until then, and TLS is off by default for MySQL and PostgreSQL, so `?sslmod=verify-full`, or `?sslmode=verify-full` on a MySQL URL, connected in plain text and nothing said so.

- The message has the option's name and never its value, since the value may be a secret, as libSQL's `authToken` is; what else it may quote is below (#160).
- An option with no `=` is refused as well, whether the driver knows its name or not; `DbUrl` still gives it an empty value and says which it was with `valueless_option`, since a driver of someone else's may have options that are flags.
  An empty piece, as in a URL that ends in `?` or `&`, is no option.
- A URL copied from a provider has to drop what the driver doesn't have, such as `channel_binding=require` in a PostgreSQL URL or `ssl-mode=REQUIRED` in a MySQL one.
  A list of well-known options to let pass was rejected: `channel_binding=require` asks that the login be bound to the TLS channel, and the driver doesn't do that, so ignoring it would drop a protection that the URL asks for.
- A warning in place of an error was rejected, since the drivers have no logger, and a connection that should have been encrypted would still be open.

**What a message may quote of a URL (#160).**
A password or a token that isn't escaped is cut where it has a character that means something in a URL, and its pieces are read as the host, the port or an option's name.
`postgres://kera:pa?ss@host/db` said `the port 'pa' is not a number up to 65535`, `mysql://kera:p@ss?word@host/db` said that there is no option `word@host/db`, and `{:?}` on a `DbUrl` printed the `authToken`.

- **An `@` after the first `?` is refused, before anything is read,** by `keratine_db::split_options`, which `DbUrl::parse` and the MySQL driver's own parser share.
  A `?` in a password always leaves one there, the `@` that ends the password, so every such URL is caught, and the message says to write `%3F` and quotes nothing.
  It also refuses `?application_name=a@b`, which was taken, and says to write `%40`: `user:p@host/db?application_name=a@b` can as well be a password with an `@` and a `?` in it, so nothing tells the two apart.
  Refusing only where another error was about to be written was rejected: a URL that was cut and then read without an error would go on to connect to a piece of the password, and the error for that names the host.
- **`DbUrl::parse` quotes nothing of the URL,** the port included.
- **A driver names the first option that is wrong, in the URL's order.**
  In `?password=a&b` that is `password`, and not `b`, which is a piece of its value.
- **What follows `authToken` isn't named** by the libSQL driver, since it may be the rest of a token with an `&`; the message says what the two other options are, and to write `%26`.
- **`DbUrl`'s `Debug` has the number of its options and neither names nor values,** since a name can be such a piece too.

Tests in `keratine-db` and in each of the three drivers put over a hundred secrets with such characters into a URL, unescaped, and look for each of their pieces in the errors and in `Debug`.

**A TLS option that would have no effect is refused (#161).**
`?sslrootcert=/etc/ca.pem` with no `sslmode` was a plain connection, since `disable` is the default, though whoever writes a CA's file expects its server to be checked; libpq's default is `prefer`, so there the same URL at least tries TLS.
`sslrootcert` now needs an `sslmode` other than `disable`, MySQL's `tls_ca` and `tls_verify_host` a `tls` other than `off`, and libSQL's `tls_ca` a scheme that uses TLS, whatever the order of the options.

- **Turning TLS on because a CA is given was rejected:** it would have to guess between `prefer`, `require` and `verify-full`, and a URL that says `sslmode=disable` beside a CA contradicts itself.
- **`prefer` and `preferred` are enough,** since they check the server with the file if it offers TLS; that such a connection may be plain is what those modes say.
- **The builders are held to it as they open.**
  `PostgresOptions::ssl_root_cert` and `MySqlOptions::tls_ca_file` may be called before the mode is set, so `open` checks, before it connects, and a pool reports it at its first statement.
  A program that takes the mode from its configuration gives no CA when that is off.
  `tls_verify_host(false)` without TLS is let pass from code: it asks for less and not for more, so nothing that was asked for is missing; in a URL it is refused with the rest, since it says that TLS was meant.

What still differs is SQL that the databases spell differently, such as a table's definition (`AUTOINCREMENT`, `AUTO_INCREMENT`, `GENERATED ALWAYS AS IDENTITY`).
That is the application's to write, by `db.target().system`, as `example-todo` does for its one table; a dialect layer that rewrote DDL was rejected as a query builder in disguise.

## Large results and batches

Batch jobs read results larger than memory and write rows by the hundred thousand, and Connector/J has options for both: `setFetchSize(Integer.MIN_VALUE)` to stream, `useCursorFetch` with a fetch size to read from a server-side cursor, and `rewriteBatchedStatements` to send an INSERT batch as one statement of many rows.
`keratine_db` takes them as two methods that every driver has, so a job that uses them runs on each database unchanged.

- **`query_each(sql, params, each)`** hands each row to a callback as it is read and keeps none, and returns how many there were.
  A callback rather than an iterator, since the rows borrow the connection, and a callback can't run another statement on it while the result is open, which is what MySQL's protocol requires; a `Row` that the caller wants to keep it copies.
  An error from the callback stops the reading: the driver reads and drops what the server still sends, or closes the cursor, so the connection stays in step, and returns that error.
  `Fetch` says how rows come: `Stream`, the whole result at once and read a row at a time (Connector/J's `Integer.MIN_VALUE`); `Cursor(n)`, at most `n` rows for each request; or `Configured`, the default, which is `Cursor` if the URL has `fetch_size=N` and `Stream` without it.
  It is a setting of the `Database` or the connection, `db.with_fetch(Fetch::Cursor(1000))`, as the fetch size is of a `JdbcTemplate` ("keratine-db as a whole" in `keratine-db.md`).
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
  PostgreSQL aborts a transaction at any error, so a statement that failed in `transaction` can't be retried in it; a statement that may fail goes in a transaction of its own inside, `tx.transaction(…)`, which is a savepoint that the failure rolls back to ("keratine-db as a whole" in `keratine-db.md`).
- `useServerPrepStmts` and `cachePrepStmts` need no option here: the MySQL driver always prepares statements with parameters on the server and keeps them by their SQL text (`statement_cache`), the PostgreSQL driver keeps its parsed statements the same way, and the SQLite driver its prepared ones ("SQLite's statements, kept per connection (#71)" in `decisions/sqlite.md`).

Measured on one machine against containers, with every statement in its own autocommit transaction:

| | MySQL 8.4 | MariaDB 11 | PostgreSQL 17 |
|---|---|---|---|
| INSERT, a row at a time | 2,000 rows in 9.5 s | 2,000 rows in 6.6 s | |
| INSERT, `execute_many` | 98,000 rows in 2.0 s, rewritten into 5 statements | 98,000 rows in 1.2 s | 20,000 rows in 0.23 s, and 0.13 s rewritten |
| `query_each`, streamed | 100,001 rows in 0.38 s | 100,001 rows in 0.17 s | 20,000 rows in 0.025 s |
| `query_each`, `Cursor(1000)` | 100,001 rows in 0.30 s, 101 fetches | 100,001 rows in 0.19 s | 20,000 rows in 0.044 s |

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

## Times in `example-todo`

Rattle's std has `SystemTime`, `Instant` and `Duration`, and no calendar type, and `keratine-db` reads MySQL's DATETIME as text.
So a todo keeps `created_at` as milliseconds since the Unix epoch in an `INTEGER` or `BIGINT` column, which reads back the same from every database and is what JavaScript's `Date` takes.
The application reads the clock and passes the time to `TodoRepository::add`, as Spider Silk's example passes `now` to `Card.create`, instead of leaving it to a column default that differs between the databases.
The calendar is `kera-time` (#54), for a table that already holds times as text, such as RFC 3339; a new table still does best with the integer, which needs no parsing and sorts the same in every database.

## A lock by name (#184)

Two instances of a program that start at once would both run a schema change, so `keratine-migrate` needs what one connection to a database has at a time, whichever process it belongs to.
`PooledConnection::with_lock(name, limit, work)` runs `work` while the connection holds it, over two methods of `Connection`, `lock` and `unlock`; each driver takes the lock that its database has, and the core of `keratine-db` knows none of them.

- **The lock belongs to the connection, and goes with it.**
  A process that dies leaves none behind, since the database ends its session.
  A row in a table as the lock was rejected: it stays when the process dies, and then nobody migrates until a person deletes it.
- **It is let go before the connection returns to the pool**, which keeps connections open, so a lock that `with_lock` forgot would be held for ever.
  If letting go fails, the connection may still have it, so the pool closes that connection, and the database lets go.
- **A closure, and no guard**, as `transaction` is one: the work is what is inside it, and the error of letting go has somewhere to be returned, which a `Drop` has not.
- **It is no transaction.**
  What the work ran stays when it returns `Err`, and what belongs together goes in `transaction` inside it.
- **`Lock` has two ways to hold it.**
  `Held` is a session's lock, on MySQL and PostgreSQL.
  `HeldByTransaction` is the database's write transaction, on SQLite and libSQL, which have one writer at a time and no lock by name: the driver leaves it open, the pool treats it as the outermost transaction, so that a `transaction` in the work is a savepoint, and commits it at the end.
  A failing `COMMIT` there takes back all that ran under the lock, so its error comes back from `with_lock`.
  The write transaction shuts out every writer, whatever the name, so a program there holds such a lock for as short as it can.
- **The waiting is the pool's.**
  `Connection::lock` answers `Busy`, and the pool asks again every 100 ms until the limit is over; then the caller gets `Concurrency`, whose message names the lock and how long it waited.
  A statement that waits on the server, as `GET_LOCK(name, 60)` and `pg_advisory_lock` do, was rejected: the server says nothing while it waits, so a `read_timeout` shorter than the wait closes the connection with an error about a silent server ("A server that goes silent (#150)" in `network-drivers.md`), and PostgreSQL's has no limit of its own but `lock_timeout`, which the session would have to set and set back.
  A question that asks and returns is an ordinary statement, which `read_timeout` bounds as any other.
  The cost is up to 100 ms after a lock comes free, and no queue: which of those that wait gets it is chance.
- **Both methods have a default that refuses**, with `Usage`, so a driver outside this repository goes on compiling, and its `with_lock` says that it has no locks and doesn't run the work.
  A default that let the work run was rejected, since two would run what one should.
  `lock` and `unlock` run no transaction's words, so the observers see `LOCK name` and `UNLOCK name` as a `StatementKind::Transaction`; a new kind would have broken each `match` over them outside this repository.
- **One lock at a time, and outside a transaction**, or `Usage`: on SQLite a second one is the first again, and inside a transaction it can't be the write transaction that it needs.

## A right that is missing (#197)

A role that may log in and not do what a statement asks gets `ErrorKind::Statement` on every database, and a login that is refused gets `Connection`.
MySQL (1142) and PostgreSQL (`42501`) report a missing right like any other refusal of a statement, and the session goes on.
A libSQL server says it by the HTTP status of the whole answer, and the driver had made every status other than 200 a `Connection` error, so a missing right looked like a server that had gone.

| HTTP status from a libSQL server | `ErrorKind` | What it says |
|---|---|---|
| 200 | by the code of each result in the body | The server ran the pipeline |
| 403 with a body `{"error": "…"}` | `Statement` | The token hasn't the right, and nothing of the request ran |
| 403 with any other body | `Connection` | A proxy's, which says nothing about the stream |
| 401 | `Connection` | The token is missing, wrong or expired: a refused login |
| 404 | `Connection`, which names Hrana 3 | No `/v3/pipeline` there |
| Every other, 400 and 5xx among them | `Connection` | The stream is unknown to the server, or nothing says what was done |

`sqld` 0.24.33 answered so on 25 December 2026, to tokens signed with its key and `"a": "ro"`:

- A write gets 403 and `{"error":"Authorization forbidden: …"}`, whether it is an `execute`, a step of a `batch` or a statement of a `sequence`, and also behind a `SELECT` in the same pipeline.
  `BEGIN IMMEDIATE`, `SAVEPOINT` and `COMMIT` are no writes to it.
- **The stream doesn't survive a 403.**
  Its baton gets 400, `Received an invalid baton`, from then on, what a transaction on it had written is gone, and another writer gets the lock at once.
  So the driver ends the transaction: its later statements and its `commit` fail with `Statement` and aren't sent, and `rollback` passes.
  The connection itself is used again, since the next statement or transaction opens a stream of its own.
- A 401 leaves the stream as it was, with the same baton, but nothing can be sent on it with that token.
- **The body tells the server's 403 from a proxy's**, and not the server's text, whose wording may change.
  A proxy that answers in the same form is believed: then the stream may still be open on the server, but the driver has let go of it, so nothing on it is ever committed.

An `ErrorKind` of its own for a missing right was rejected: an application can do no more about it than about any other refused statement, and on MySQL and PostgreSQL the code or the SQLSTATE names it.
