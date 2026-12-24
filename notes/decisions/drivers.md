# Decisions: the database drivers

One part of the decisions; `notes/decisions.md` lists the others.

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

## SQLite's statements, kept per connection (#71)

#57's profile of `example-todo` at O3 put 12.1% of the server's samples on `GET /api/todos` under `ksq_prepare`, more than the 8.3% under `ksq_step`: parsing the SQL cost more than running it, since the driver prepared each statement anew and finalized it after one use.
So each connection keeps the statements it prepared, by their SQL text, as the MySQL and PostgreSQL drivers do.

- **Bounded by count:** `SqliteOptions::statement_cache(n)` keeps at most `n` on each connection, 64 by default, as MySQL's `statement_cache`; the one used longest ago is finalized to make room, and `0` finalizes each after its one use, as before.
  `example-todo`'s statements held 1.3 to 4.9 KB each by `sqlite3_stmt_status(SQLITE_STMTSTATUS_MEMUSED)` in a scratch C program on SQLite 3.55, so 64 statements of that size hold about 300 KB on a connection, beside its page cache of up to 2 MB; there is no server whose limit to read, as MySQL's driver reads `max_prepared_stmt_count`.
  The map's hasher has a random key, since SQL may be built from input.
- **In the URL too (#84):** `sqlite:todo.db?statement_cache=0` turns the cache off, so `--db` can, as `statement_cache` in a MySQL or PostgreSQL URL does.
  An SQLite URL took no query string of the driver's before: the driver opens with `SQLITE_OPEN_URI`, so a URI name such as `sqlite:file:todo.db?mode=ro` handed its whole query to SQLite, which reads `mode`, `cache`, `immutable` and the rest itself.
  So the driver now takes `statement_cache` out of the options after the first `?`, and with a `file:` name hands every other one to SQLite in its order, the name and the options as they were written, since SQLite decodes a URI's escapes itself; before, the driver decoded them once and SQLite again, so a `%25` or a `%3F` in a URI name meant something else.
  With a plain name or `:memory:`, an option other than `statement_cache` is a `Usage` error that names it, as `mode in an SQLite URL needs a file: name, as sqlite:file:todo.db?mode=ro`, and a `?` in a file's name is written `%3F`.
  Ignoring the options that the driver doesn't know, as the other drivers did until #149, was rejected: the first version of #84 did, and then a `mode=ro` written for SQLite was dropped, so a database asked to be read-only opened to write; refusing them on a plain name, where SQLite would read none, keeps a mistyped option from passing in silence too.
- **Taken out while it runs, and kept after it succeeds or breaks a constraint.**
  A run takes the statement out of the map, and puts it back once its last step has returned `SQLITE_DONE`, or once `query_each`'s callback stopped it, which is the caller's error and not the statement's.
  A step that fails with a constraint violation, `SQLITE_CONSTRAINT` and its extended codes such as a unique key's 2067, a foreign key's 787 or NOT NULL's 1299, puts it back too (#84): the violation is the data's, SQLite has undone the one statement, and `sqlite3_reset` leaves it fit for its next run, so a form posted twice doesn't cost a parse the next time.
  Any other failure of a step or a bind drops it, which finalizes it; #71 dropped it after every failure, and #84 kept the narrower rule for the rest, since an error such as `SQLITE_IOERR` or `SQLITE_NOMEM` says more about the connection than about the statement, and is rare enough that a parse after it costs nothing that shows.
- **Its column names kept with it (#84).**
  A kept statement holds the names of its columns, read at the first row of its first run and shared, as one `Arc`, by every row of every run after it, where #71 copied them into new strings at each run.
  A schema change needs no more than that: statements from `sqlite3_prepare_v3` prepare themselves again inside `sqlite3_step` when the schema they were made under has changed (`SQLITE_SCHEMA`), and `ksq_stmt_reprepares` reads how many times, by `sqlite3_stmt_status(SQLITE_STMTSTATUS_REPREPARE)`, so the names are read again at the first row after that count has moved, once a column may have been added or renamed; a table that is gone fails the step, and the statement is dropped.
  Comparing the column count alone was rejected, since a renamed column keeps the count; reading the names at every run and comparing them was the cost to save.
- **Reset when it goes back, not when it is taken.**
  `ksq_reset` calls `sqlite3_reset` and `sqlite3_clear_bindings` as the statement goes back, since a statement left in the middle of its rows holds its read of the database: with a rollback journal, a writer on another connection can't commit, and with WAL, a checkpoint can't pass its snapshot.
  A test stops `query_each` after its first row and then writes from another connection with no busy timeout; resetting at the next use instead made that write fail with `database is locked`.
  Clearing the bindings lets go of the copies of text and blobs that the last run bound, which would otherwise live as long as the statement is kept.
- **Persistent:** a statement that may be kept is prepared with `SQLITE_PREPARE_PERSISTENT`, which tells SQLite to take its memory from the heap rather than the connection's lookaside, a small store meant for statements finalized soon; a script's statements, which `execute_batch` prepares for one use each, aren't.
- **`BEGIN`, `COMMIT`, `ROLLBACK`** and the `PRAGMA query_only` of a read-only transaction are kept as any statement, since every transaction runs them; scripts go through `execute_batch` and are prepared for each use.
- **Savepoints too (#84).**
  `SqliteConnection` overrides the trait's `savepoint`, `rollback_to_savepoint` and `release_savepoint`, which went through `execute_batch`, so `SAVEPOINT keratine_1`, `ROLLBACK TO SAVEPOINT keratine_1` and `RELEASE SAVEPOINT keratine_1` are kept by their text as any statement; the pool names each depth the same way every time, so a connection keeps three statements for each depth it reaches.
- **The handles stay safe by construction.**
  A statement is owned by the connection that prepared it, in its map or, while it runs, in the `&mut self` method that runs it, so it is never used from another connection or after its connection is closed; `SqliteConnection`'s `Drop` finalizes the statements it keeps before it closes its own handle.
  `ksq_reset` is the shim's 24th function and `ksq_stmt_reprepares` its 27th, and like the others they are safe at the handles that the driver passes and no others, as "SQLite through C, MySQL in Rattle" above says.

`SqliteConnection::statements_prepared` counts the connection's calls to `sqlite3_prepare`, which the driver's tests read to show that a second run of the same SQL prepares nothing, and `cached_statements` how many it keeps; a test of #84 compares the address of two results' column names to show that they are one list, and two after a column is renamed.
`notes/load.md` ("SQLite's statements kept (#71)" and "SQLite's column names kept, and statements after a constraint error (#84)") has what each saved.

## SQLite's writers take turns (#72)

SQLite lets one connection write at a time, and one that finds the database locked waits in the busy handler that `sqlite3_busy_timeout` installs, which sleeps for 1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50 and then 100 ms between tries and has no way to learn that the writer has finished.
#57 measured `POST /api/todos` at about 20,000/s with a p99 of about 20 ms, and its trace had the workers asleep in `sqlite3_step` for 91 of their 96 busy seconds, so a write waited for milliseconds after the writer before it had finished; since #66 the pool has four connections for each processor, and as many write at once.
So the connections that one `SqliteOptions` opens take turns to write in Rattle, before SQLite's lock, and the next writer is woken when one commits.

- **The turn** is `WriteTurn`, a `Mutex<bool>` and a `Condvar` in an `Arc` that the options and their clones share, so a pool's connections share it.
  A connection takes it before it steps a statement that may write, which `sqlite3_stmt_readonly` tells: INSERT, UPDATE, DELETE, DDL, `BEGIN IMMEDIATE` and `PRAGMA journal_mode` may, and SELECT, `BEGIN`, `COMMIT` and `ROLLBACK` don't.
  It gives it back after a statement has ended, once `sqlite3_txn_state` says that the connection holds no write transaction, and wakes one waiter with `notify_one`.
  So a write outside a transaction holds it for its one statement, and a transaction from its first write to its COMMIT or ROLLBACK, even one that a script opened with `BEGIN; INSERT …`; a write that failed before it took SQLite's lock gives it back at once, a COMMIT that failed keeps it with the transaction that is still open, and a connection dropped while it holds it gives it back after `sqlite3_close_v2` has rolled its transaction back.
- **A transaction that may write starts with `BEGIN IMMEDIATE`**, which takes the turn and SQLite's write lock at its start and holds both to its end.
  A deferred `BEGIN` that read, and then wrote after another connection had committed, fails with `SQLITE_BUSY_SNAPSHOT` (517) at once, whatever the busy timeout, since a read transaction can't be upgraded once another connection has modified the database (SQLite's `lang_transaction.html`); the driver's test of 16 threads that each read a counter and write it back in a transaction failed with 517 when `BEGIN IMMEDIATE` was planted back as `BEGIN`.
  Taking the turn at a deferred transaction's first write was rejected for that reason: the turn would order the writers, and that transaction would still fail.
  The cost is that a transaction that only reads, and isn't marked so, keeps the writers out until it ends; `TransactionOptions::read_only()` is still a plain `BEGIN` under `PRAGMA query_only`, which takes no turn and runs beside the writer in WAL mode, as reads outside a transaction do.
- **The busy timeout bounds the wait for the turn.**
  `take` waits on the condition variable until the timeout has passed, and then fails with `ErrorKind::Concurrency` and code 5, `SQLITE_BUSY`, as SQLite's own wait does, so `busy_timeout(Duration::ZERO)` fails at once, and a thread that holds the turn in a transaction and writes on another connection of the pool fails after the timeout, as it did, rather than waiting for itself for ever.
  SQLite's busy handler stays set to the same timeout, for writers that don't share the turn: another process, or connections from options made apart; a write can so wait up to twice the timeout, for the turn and then for SQLite's lock.
  The pool's `acquire_timeout` is unchanged: a caller waits for a connection, and then the connection for the turn.
- **SQLite's lock still keeps the database whole.**
  The turn only orders the writers that share it, and a statement that writes without `sqlite3_stmt_readonly` saying so still meets SQLite's lock and waits in its busy handler, as before; the turn makes that meeting rare, and correctness never depends on it.
- **Fast rather than fair.**
  A writer that comes while the turn is free takes it at once, ahead of one that has been woken and not yet run, as the pool's handoff does ("The pool's size, and its handoff (#66)" in `decisions/keratine-db.md`); tickets served in order were rejected, since a condition variable can't wake the one ticket that is next, and waking every waiter at each commit would wake dozens of threads for one to run.
  The busy timeout bounds how long a writer can lose.
- **A private in-memory database has no turn,** since each connection has its own.
- **A new connection asks for WAL mode without the turn (#111).**
  `sqlite3_stmt_readonly` says that `PRAGMA journal_mode = WAL` may write, even on a database that is in WAL mode already, where it writes nothing and takes no lock; so each new connection waited for the turn, and a read that made the pool open one while a transaction wrote failed after the busy timeout, even in the transaction's own thread.
  `open` now runs that PRAGMA itself, before the `setup` statements, outside the turn; a `PRAGMA journal_mode` that a program gives to `setup` still takes it.
  On a file that isn't in WAL mode yet, SQLite's lock orders the connections that change it, from one process or several, but its busy handler doesn't: each holds a lock to read, which neither can raise while the other holds its own, and SQLite fails one with `SQLITE_BUSY` at once.
  So `open` tries again a millisecond later, until the busy timeout: four processes that opened 300 new files at the same moments failed 38 of 1,200 times before, and none of 2,400 after, all in WAL mode.
  Asking for the mode first, and setting it under the turn only where it isn't WAL, was rejected: `PRAGMA journal_mode` alone isn't read-only to `sqlite3_stmt_readonly` either, and two processes share no turn, so the second try is needed all the same.

These were rejected:

- **A busy handler in the shim that waits for a wakeup**, through `sqlite3_busy_handler`: SQLite calls it only after a try for its lock has failed, so the writers would still race for that lock, and the shim would hold a lock, a condition variable and state that Rattle can't see, where it now does one SQLite call in each function.
- **A writer's lock in `keratine-db`'s pool:** the core knows no database, and MySQL's and PostgreSQL's writers lock rows, not the database, so many write at once.
- **A connection kept for writes alone**, as many SQLite applications have: the driver would have to know before a transaction starts that it will write, and a second pool would hold it; the turn learns it at the first statement that writes.
- **A table of turns by the file's path**, so that options made apart would share one: it is a lookup by name at run time, and two paths can name one file; options made apart wait for each other in SQLite's busy handler, as every writer did before.

`ksq_stmt_readonly` and `ksq_txn_state` are the shim's 25th and 26th functions, and like the others each takes a handle that the driver made and does one SQLite call.
`notes/load.md` ("SQLite's writers take turns (#72)") has what the turn changed.

## `mmap_size` and a lighter turn, measured (#90)

#72's profile left two costs in a `POST`: SQLite's `readDbPage` at 5 to 11% of the samples, as each connection read pages again after another had committed, and `WriteTurn::take` at 5.6%.
Both remedies that #90 named were measured at O3 against #72's build, and neither was taken; `notes/load.md` ("SQLite's `mmap_size` and a lighter turn, measured and not taken (#90)") has the runs.

- **`PRAGMA mmap_size` stays at SQLite's default, 0, and the driver has no option for it.**
  It can't spare the reads that the profile found, as SQLite 3.55's pager shows.
  A connection in WAL mode drops its whole page cache when it begins a read transaction after another connection has committed (`pagerBeginReadTransaction`, on the WAL index's `changed`), and reads each page again in `readDbPage`: a page that the WAL holds, as the pages that the last writes touched do, comes from the WAL file with `pread` whatever `mmap_size` says, since only the database file is mapped, and the pages that a `POST` reads are mostly those, the B-tree's pages that the inserts before it rewrote.
`getPageMMap` also leaves page 1, and in a write transaction such as a `POST`'s `BEGIN IMMEDIATE` every page but those that a cursor only reads, to the copying path.
  It costs something instead: at that same reset the connection unmaps the whole file (`sqlite3OsUnfetch(pPager->fd, 0, 0)`), to map it again at its next read from it, so under writes each transaction can add an `munmap` and an `mmap`.
  Measured, a `POST` took 58.1 µs of user time with 256 MiB and 60.3 µs with 16 MiB against 54.0 µs without, at no higher a rate, and a `GET`, which with no writer never drops its cache and reads no page, moved within the noise.
  An I/O error on a mapped file also comes as `SIGBUS`, which ends the process with every request in flight (SQLite's `mmap.html`), where a failed `pread` is an `SQLITE_IOERR` that the driver returns as a `DbError`.
  A `SqliteOptions::mmap_size` method and an `mmap_size=N` URL option were written for the measurement and left out, since nothing measured calls for them; a program that wants the map can still ask for it with `setup("PRAGMA mmap_size = 268435456")`.
- **The turn stays #72's `Mutex<bool>` and `Condvar`.**
  The lighter turn was an `AtomicBool` taken by compare-and-swap, with the mutex and the condition variable only for the writers that have to sleep, counted so that `give_back` locks and notifies only when one sleeps; std's `Condvar::notify_one` makes a `futex` call each time, waiter or not, and the futex word under it is private to std, so dialect code can't sleep on a word of its own.
  A second version spun up to 64 times while no writer slept, before it slept.
  Over HTTP/1.1 both answered fewer `POST`s than #72's turn in the run beside them in 8 of 10 pairs, 21,830/s and 23,022/s against 25,371/s in the second round, with a higher p99, and used the same processor time a request within the noise.
  A writer that comes while the turn is free takes it ahead of one that has been woken, as #72's turn allows too ("Fast rather than fair" above); with no lock to pass, such writers win more often, and a woken writer that loses sleeps again, which may be why the rate fell, though nothing here measured it.
  Alone, the lighter turn costs 54 to 103 ns a `take` and `give_back` against 483 to 1,044 ns, in the test harness's dev build, so it saves under a microsecond on a write that no other writer waits for, a hundredth of a `POST`, and nothing once writers queue; a turn that sleeps pays for the sleep and the wake-up, and both versions sleep.

## SQLite's SQL, read by both of its drivers (#109, #110)

`insert` has to know a little of the SQL it is given, on SQLite and on libSQL alike, so `keratine_sqlite_sql`, a crate in `keratine-sqlite/sql`, splits a statement into SQLite's tokens and answers for both.

- **It knows spaces, comments, quotes, words and parameters, and parses nothing.**
  SQLite refuses SQL that is wrong; the crate only has to agree with it on where a comment or a string ends, so an unclosed one runs to the end of the text, and `[name]` and `` `name` `` are quoted names.
- **A crate, not a copy in each driver.**
  Each driver had a `starts_with_keyword` of its own, and they had grown apart: SQLite's sliced the text at the keyword's length, which can be inside a character, as in `-- 사용자 추가`, and that panic ended the process, while libSQL's used `get(..)` (#109).
  `keratine-libsql` can't take it from `keratine-sqlite`, which links C, and the core of `keratine-db` knows no database, so it is a crate that depends on std alone.
- **Comments may stand before `INSERT` and `REPLACE`** in `insert`, line and block ones, since SQLite takes them there and a comment that names a statement is a habit worth keeping; before, `insert` refused them with a `Usage` error, where it didn't panic.
  A `WITH` before the INSERT is still refused.
  libSQL's driver sends a SELECT again after a lost connection, and now knows one behind a comment too.
- **Comments may stand after the `;` that ends a statement** (#121).
  SQLite stops at the first statement's `;`, and `prepare_new` refuses what is left if it holds another; it knew spaces and `;` alone, so `INSERT …; -- note` was refused as two statements, where the other drivers' servers take it.
  `holds_no_statement` now reads the rest as SQLite's tokens, in which only a `;` is no statement, so `SELECT 1; /* a */ SELECT 2` is refused still; `execute_batch` ends a script by it too.
  Preparing the rest and seeing whether SQLite finds a statement was rejected: it would report a syntax error there, or a table that the first statement has yet to create, in place of the plain refusal.
- **An INSERT that may update a row asks for its key with `RETURNING`** (#110).
  For `INSERT … ON CONFLICT DO UPDATE` that updates, `sqlite3_changes` is 1 and `sqlite3_last_insert_rowid` stays at an earlier insert's, perhaps into another table: SQLite's driver gave 5 where the updated row's id was 1, and `sqld`, whose statement outside a transaction has a stream of its own, gave 0.
  So both drivers add a `RETURNING` of the key, as PostgreSQL's does, to a statement with the words `DO UPDATE` outside its strings, quoted names and comments; UPDATE is a word that SQLite reserves, so nothing but an upsert has the two together.
  It goes after the statement's last token, before the `;` or the comment that ends it, and a statement with a `RETURNING` of its own, always its last clause, gets the key there, behind a `,`; the driver reads the last column of the last row, since `last_insert_rowid` is the last row's too.
  The key is always in quotes, since SQLite ignores the case of a quoted name too, and `keratine-sqlite` builds SQLite with `SQLITE_DQS=0`, so a name that no column has is an error and not a string.
  So in an upsert alone `key` has to name a column with an integer, where a plain INSERT's id is the row id whatever `key` says.
- **An INSERT into a `WITHOUT ROWID` table asks for its key with `RETURNING` too, and is known before it runs** (#120).
  Such an INSERT doesn't set `sqlite3_last_insert_rowid`, so `insert` returned 4, another table's id, where the new key was 9; `sqld` 0.24.33 reports 0 for one on a stream of its own, and in a transaction the other table's id again.
  SQLite says itself whether the table has a rowid: it refuses to prepare the INSERT with `RETURNING rowid, oid, _rowid_` if it has none, with `no such column: rowid`.
  All three names are asked for, since a `WITHOUT ROWID` table may have a column with one of them; one that has all three passes for a table with a rowid, and still gets a wrong id.
  Reading the table's name from the SQL for `PRAGMA table_list` was rejected, since the driver would have to resolve schemas, quotes, `temp` and views as SQLite does.
- **On SQLite the question is a second `sqlite3_prepare` and never a run,** at the first `insert` of a kept statement, so a plain INSERT run again costs what it did (`notes/load.md`, "Asking whether a table has a rowid (#120)").
  With `statement_cache=0`, and for a table with no rowid, it is asked at every `insert`.
  SQLite prepares a kept statement again inside its first step once the schema has changed, so a table dropped and made again with no rowid between two runs is noticed only after the row is written: that one `insert` returns an error that says so, never an id, and the next one gives the key.
- **On libSQL the INSERT is sent with that `RETURNING`, and its rows left out of the reply** by `want_rows`, so an ordinary insert is still one exchange, and only one into a table with no rowid takes a second, after a refusal that wrote nothing.
- **The key comes back if it is an integer, and otherwise no row is written.**
  The `RETURNING` is `CASE typeof("key") WHEN 'integer' THEN "key" ELSE abs(-9223372036854775808) END`, whose `abs` fails with `integer overflow`, and SQLite undoes the statement that failed, in a transaction or not; without it, a text key would be found out after its row was committed.
  An upsert has the same `CASE` since #128: with a plain `RETURNING "key"`, one asked for a text key gave its error with the row added or updated, and committed outside a transaction.
  Refusing every such table was rejected, since the key is there to be had; a savepoint around the INSERT was too, as three more statements, or three more exchanges.
  Setting the last insert id to 0 before each INSERT and reading it after was rejected, since it finds out once the row is written.
- **A plain INSERT into a table with a rowid still takes the last insert id.**
  Adding `RETURNING` to every INSERT was rejected: it took 0.5 to 1.2 µs more an insert, where looking for `DO UPDATE` took about 0.2 µs (`notes/load.md`, "Finding an upsert in an INSERT (#110)"), and it would fail for a `key` that isn't the column's name, which SQLite's driver has never read.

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
  The driver takes a key only as the one answer to its own request for it, which only that option sends (#97).
  Until then it encrypted the password to any key that came, so a server that sent its own unasked got the password with the option off, with `server_public_key` set, and even inside TLS; now that is a connection error, before anything made from the password is written, and a switch of plugins ends an open request.
- TLS is off by default, as it was before it existed, and `tls=preferred` or `tls=required` turns it on.
  MySQL's default is preferred, but its generated certificates name no host, so a default that checks certificates would break every container, and one that doesn't would protect nothing.
  Both modes check the chain, against `tls_ca` or the system's bundle, and the host name unless `tls_verify_host=false`; there is no mode that encrypts without checking, as MySQL's `REQUIRED` does, since anyone on the path could then read the password.
  `preferred` uses TLS if the server's greeting offers it; once SSLRequest is sent, a failed handshake fails the connection, with no fallback to plain TCP.
- Whether a transaction is open comes from the status flags of the server's last reply (#96), for the pool, which rolls back what a caller left open ("A connection's state between statements (#96, #100, #107, #108)" in `keratine-db.md`).
  An ERR packet carries no flags, and an error may have changed the status: a deadlock rolls the whole transaction back, DDL commits it before it fails, and a procedure may fail after its `START TRANSACTION`.
  So after an error the driver sends COM_PING, whose OK carries them, but only once somebody asks, and not after the errors that surely change nothing: a SELECT, INSERT, UPDATE, DELETE or REPLACE outside a transaction in autocommit mode, and one that a unique or foreign key refused inside one.
  A list of the errors that end a transaction was rejected: it differs between MySQL and MariaDB, and for the lock wait timeout it depends on `innodb_rollback_on_timeout`.
  After a script, the reply to the `COM_SET_OPTION` that turns multi-statements off says it, whether the script failed or not.
- DECIMAL, dates and times come back as text, so no precision is lost to a float or a time zone.
  A BIGINT UNSIGNED above `i64::MAX` comes back as text too.
- JSON comes back as text by its column type (#113), since its charset doesn't tell it from bytes.
  MySQL 8.4.11 reported a JSON column, and `JSON_EXTRACT` of it, with the binary charset (63), which makes a `Blob` of any other type, and `JSON_OBJECT`'s result or a subquery's with the connection's (45), in both protocols.
  MariaDB's JSON is a LONGTEXT, which was read as text before.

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
  An upsert on SQLite and libSQL is asked with `RETURNING` too ("SQLite's SQL, read by both of its drivers (#109, #110)" above).
  The key is asked for as `key & -1::bigint`, so that one that is no integer, such as a `uuid`, is refused before the row is written (#128).
  PostgreSQL has an `&` with a `bigint` for its three integer types, and a domain over one, and for no other type, so the server refuses the statement with 42883 as it reads it, in the same round trip; the driver names the key in front of the server's message.
  It was read as text before and refused by the driver, with the row committed by then, and a caller that tried again wrote it twice.
  `key::bigint` was rejected since it takes a text key that holds digits, and `CASE pg_typeof(key) …` since it needs a list of the types and refuses a domain; reading the type from RowDescription before Execute is a round trip more.
  An `oid` key, which the driver took before, is refused too.
  What stays: a NULL in an integer column is an error with the row there, and so is an INSERT on MySQL into a table with no `AUTO_INCREMENT`, since MySQL's reply has an id or 0 and nothing of the column, and asking `information_schema` first would be a round trip and a parser of the table's name.
  On SQLite and libSQL a plain INSERT into a table with a rowid gives the row id whatever `key` names, as it did.
  The column is named by the caller, since PostgreSQL can't say which column is the key, and a plain name goes unquoted, so that PostgreSQL folds its case as it folded the table's.

**An option that a driver doesn't have is refused (#149)**, with a `Usage` error that names it, by the MySQL, PostgreSQL and libSQL drivers; SQLite's did so already for a plain file name, and hands a `file:` name's options to SQLite ("SQLite's statements, kept per connection (#71)" above).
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
- **What follows `authToken` isn't named** by the libSQL driver, since it may be the rest of a token with an `&`; the message says what the one other option is, and to write `%26`.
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

## A server that goes silent (#150)

`read_timeout` bounds how long a statement waits for MySQL or PostgreSQL, and a program that opens its database through `Drivers::open` had no way to set it, since only the options types did; the URL now takes `read_timeout=SECONDS` for both, and `connect_timeout=SECONDS` for MySQL as it did for PostgreSQL.

- **It stays unset by default.**
  A batch job's statement may run for an hour, and Connector/J's and PgJDBC's `socketTimeout` are off by default too; a default of, say, 30 seconds would break such a job only once its table had grown.
  The price is that a web application has to be told, since a silent server holds its workers one by one until none is left, so the drivers' documentation and the `keratine-web` skill say to set it.
- **0 means no limit for `read_timeout`, and one second for `connect_timeout`.**
  The first is `socketTimeout=0` in both JDBC drivers, and is what a program that fills in the URL from its configuration needs to turn it off; the builder's `read_timeout(Duration::ZERO)` means the same now, where the socket refused a zero before and kept `connect_timeout`'s limit in silence.
  The second is what PostgreSQL's option did already: a connection that waits for ever is never wanted here, though libpq's 0 is that.
- **A number of seconds is at most `u32::MAX`,** since Linux reads a timeout past `i64::MAX` seconds as no time at all, and every read would fail.
- **When it runs out, the connection is closed and the statement is not cancelled.**
  The late answer would otherwise be read as the next statement's (#107, "A connection's state between statements (#96, #100, #107, #108)" in `keratine-db.md`).
  The server may run the statement to its end and, outside a transaction, keep what it changed; an open transaction is rolled back once the server sees the connection gone.
  The live checks hold both servers to that, with an UPDATE that waits for a row that another transaction holds.
  Sending PostgreSQL's CancelRequest or MySQL's `KILL QUERY` over a second connection was left out: it needs a server that answers, which is what is missing, and it would add another connect to the wait.
- **The limit is for each read,** as in both JDBC drivers, so a result that keeps coming may take longer; since #163 it is for each write too, below.

### `read_timeout` bounds a write too (#163)

A statement larger than the socket's buffers, such as one with a BLOB or a batch of `execute_many`, waits in the write once the server or the network takes no more bytes, and nothing bounded that wait: the kernel gives a dead peer up after many minutes, and one that keeps answering with a closed window never.
The limit in force now holds for both directions, `connect_timeout` while a connection logs in, the pool's for its check, and `read_timeout` for a statement.

- **The JDBC drivers had no answer to take over.**
  Connector/J 26.10.0 and PgJDBC 42.7.15 give `socketTimeout` to Java's `Socket.setSoTimeout` and to nothing else (`NativeSocketConnection.connect` and `NativeProtocol.setSocketTimeout`, and `PGStream.setNetworkTimeout`), which bounds a `read()` alone; Connector/J describes it as a timeout "on network socket operations" and PgJDBC as one "for socket read operations", and in both a write to a server that takes nothing waits for the kernel.
- **One limit and not a `write_timeout` of its own.**
  Whoever sets `read_timeout` wants a database that is gone to give its caller back, and doesn't know in which direction it will be waiting; a second option is a second one to forget, and forgetting it is what holds the workers.
  Nor would the two have different values: a write may wait for the server's work as a read does, since PostgreSQL reads on in a batch's pipeline only as it runs the statements before, so whoever leaves `read_timeout` unset for a long statement would have to leave the other unset too.
  The price is a name that says half of it, which the message makes up for: `the PostgreSQL server took nothing more for 30 s (read_timeout)`.
- **Renaming it `socket_timeout` was rejected:** `read_timeout` is in the URLs of #150 already, and an unknown option is an error.
- **`keratine-client` keeps its own `write_timeout`,** whose default of 30 seconds suits a request to any host; a statement has no such default, as #150 says.
- **A write goes in parts of 64 KiB while a limit is in force, each with the whole limit,** so a large statement over a slow network may take longer than the limit in all, and fails only if 64 KiB don't go within it.
  Without parts, a short write couldn't be told from one that had been making progress until just before.
- **A short write after the limit's length is the timeout.**
  Linux gives a write that ran out of time after a part had gone into the buffers as a short one and no error, and the next waits as long again: taken as progress, it made the tests' login and their statement wait three times the limit.
- **After a failed write the driver writes nothing more,** and each later statement gets the first one's error at once.
  With that check taken out, a second statement went out into the middle of the first one's parameter, as the kernel had found room for it by then, and was waited for as a silent server's; what the driver sends as it closes, COM_STMT_CLOSE and COM_QUIT or Terminate, would do the same.
  The pool refuses such a statement too (#107), so this is for the close, and for a connection without a pool.
  Over TLS a record that is half written can't be taken up again either, and `kera-tls` fails its stream by itself.
- **A statement whose write ran out is not run,** since the server never gets the whole of it, so the message doesn't say that it may still finish.
  What went before it on the connection may have run: on MySQL, the rows of an `execute_many` outside a transaction that had their answers.
- **Without `read_timeout` nothing changed:** a write waits for as long as the kernel does.

The tests send a parameter of 40 MiB, past the 4 MiB and 32 MiB that Linux lets the two sockets hold, to a server that reads nothing, in plain TCP and over TLS, and a login of that size.

### The message says which limit ran out (#162)

Linux reports a socket's timeout as `Resource temporarily unavailable (os error 11)`, and both drivers passed that on, so a log said neither that a limit had run out nor which setting to change.
The message is now `the PostgreSQL server sent nothing for 30 s (read_timeout), and may still finish the statement`, and the kind is still `Connection`, by which the pool closes the connection.

- **One socket has four limits in turn, so it carries the one in force.**
  `connect_timeout` holds until the login is over, `read_timeout` from then on, and the pool's check of a resting connection sets its own for one round trip.
  The fourth is what was left of `acquire_timeout`, where the pool opens a connection in place of a dead one: naming `connect_timeout` there would give a length that nobody had set.
  `keratine_db::Limit` has the four, and a driver sets one where it used to set a bare duration.
- **`keratine_db::Socket` does it for both drivers,** since the rule was the same text in each, and a third driver would have to find it out again; it takes the server's name for its messages and knows no database.
- **It keeps the message beside giving it as the read's error,** because `kera-tls` puts an error of its own in the socket's place, `no whole TLS record has come yet`; the driver asks the socket after a failure, as `keratine-client` does.
  In the TLS handshake the socket is gone with the failure, and there `kera-tls` quotes the socket's error, so the message comes through behind `the TLS handshake with the MySQL server failed`.
- **That the server may still finish the statement is in the message,** and only in `read_timeout`'s, since it is what someone who reads the log has to know before running the statement again, and the documentation is a step further away.
- **`cannot connect to …: connection timed out`** is left as it was: it comes from connecting, says what happened, and names no error number.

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
- `useServerPrepStmts` and `cachePrepStmts` need no option here: the MySQL driver always prepares statements with parameters on the server and keeps them by their SQL text (`statement_cache`), the PostgreSQL driver keeps its parsed statements the same way, and the SQLite driver its prepared ones ("SQLite's statements, kept per connection (#71)").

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
- **COPY to or from the client is not supported, and goes with Flush in place of Sync (#112).**
  The driver answers a `COPY … FROM STDIN` with CopyFail, so its caller gets SQLSTATE 57014, and drops the data of a `COPY … TO STDOUT`.
  A server that waits for a COPY's data ignores a Sync, and after the error it skips everything up to one, so `execute` and `query`, whose Sync went out with Execute, waited for ever.
  Now a statement whose first word is COPY is sent as one with a fetch size is, with Flush, and its Sync goes once the COPY has ended, so there is one Sync and one ReadyForQuery however it ends, for one round trip more.
  A second Sync after the CopyFail, as #112 proposed, was tried and rejected: PostgreSQL refuses a COPY into a view after it has asked for the data and before it reads anything, so it answers the first Sync and the second too, and the next statement on the connection got no rows.
  In `execute_many` a COPY's runs go one at a time, since a Bind that comes while the server waits for data ends the session ("protocol synchronization was lost").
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

## libSQL over HTTP

libSQL is SQLite as a server, which Turso hosts, and `keratine-libsql` reaches it by Hrana over HTTP: each call is a `POST /v3/pipeline` in JSON, sent by `keratine-client` and read by `kera_json`.
til wrote it first, as `til_libsql`, to move from Go to Keratine, and it moved here because a driver is "a crate of its own, `keratine-<database>`" (#50).

- **HTTP, not WebSocket and not C.**
  libSQL's C client would have brought Rust's libsql crate behind a C shim, a second crate whose verdict assumes foreign code; Hrana over HTTP needs nothing that Keratine lacks, so the whole driver is inside what Rattle proves.
  Hrana over WebSocket was rejected for now: a socket kept per connection would need a ping to find a dead one, and `kera-tls` and `keratine-client` speak HTTP already; `wss://` and `ws://` URLs are read as their HTTP forms.
- **A connection holds no socket.**
  Outside a transaction a statement is one exchange that opens a stream, runs and closes it, and `keratine-client`'s pool keeps the TCP or TLS connections; so `is_alive` is the default, and a pool's size bounds only the statements in flight.
  A transaction is a stream kept open: `begin` sends no `close`, and each reply's baton goes with the next request until `commit` or `rollback`.
- **`Connect::target` says `sqlite`.**
  The SQL is SQLite's, and an application branches on the system for a table's definition, as `example-todo` does; a system of its own, such as `libsql`, would have made every such branch name it twice.
- **What the servers taught, each seen on 20 December 2026.**
  `sqld` 0.24.33 reports a broken constraint with the primary code `SQLITE_CONSTRAINT` alone, so the kind comes from SQLite's message (`UNIQUE constraint failed`, `FOREIGN KEY constraint failed`); a server that sends the extended code is read by the code.
  It counts the parameters itself and refuses a mismatch with `ARGS_INVALID`, so the driver doesn't count them, as `keratine-sqlite` has to.
  It takes `BEGIN TRANSACTION READONLY` and still runs the changes inside it, and refuses `PRAGMA query_only`, so `begin` refuses a read-only transaction with a `Usage` error.
  A transaction that holds the write lock while another statement waits is ended by the server after about five seconds, and the waiter runs; the holder's next statement gets `TRANSACTION_TIMEOUT`, and the stream is then in autocommit, so the driver answers every later statement of that transaction, and its `commit`, with `Concurrency` without sending it, rather than let it commit by itself.
  A stream that the server dropped, as `sqld` drops one that rested for 12 seconds with `STREAM_EXPIRED`, or that a failed exchange lost, ends the transaction the same way, with `Connection`: til's driver opened a new stream for the next statement, which ran outside the transaction, and let `commit` pass.
  Turso closes an HTTP connection that has rested for 4 to 5 seconds (til's measurement), and `keratine-client` doesn't send a POST again, since the server may have run it, so the driver's client keeps an idle connection for 3 seconds only, and sends a statement that starts with SELECT once more if nothing of an answer came.
- **Hrana 3, for `get_autocommit`** (#125).
  A failed `INSERT OR ROLLBACK` rolls the whole transaction back and says only that a constraint was broken, so over Hrana 2 the driver ran a closure's next statements on a stream in autocommit, each committed by itself.
  Each pipeline inside a transaction now ends with `get_autocommit`, so its answer comes with the statement's and costs no exchange, and `in_transaction` says what the server last said; once it says that no transaction is open, the driver refuses what follows, as after `TRANSACTION_TIMEOUT`, and `commit` fails.
  It covers a batch, a script and a savepoint's statements alike, since all of them go through `send`, and a COMMIT that a closure ran itself.
  A reply without the answer ends the transaction with `Connection`, since the next statement might run outside it.
- **A server that speaks only Hrana 2 is refused, with no way back.**
  `sqld` 0.24.33 refuses `get_autocommit` over `/v2/pipeline`, "only supported in protocol version hrana3 and higher", so a driver that fell back would lose the check in silence; a 404 from `/v3/pipeline` gives an error that names Hrana 3 instead.
  Turso's service was not asked: its HTTP reference documents `/v2/pipeline` alone, but its own clients, the JavaScript driver in `serverless/javascript` of `tursodatabase/turso` and the Rust crate `libsql` 0.10.0, send to `/v3/pipeline`, the first with `get_autocommit` in its pipelines (read on 22 December 2026).
- **`execute_many` is one `batch` request for each thousand rows,** whose every step runs only if the one before it succeeded, so it stops at the first error and keeps the rows before it, as SQLite's does.
  Several `execute` requests in one pipeline were rejected, since the server runs every request of a pipeline even after one fails.
  Each step commits by itself outside a transaction, so 2,500 rows took 3.4 to 4.6 s against 76 to 88 ms inside one (`notes/load.md`); a job that writes many rows runs its batch in `transaction`.
- **Values.**
  An integer travels as text both ways, since a JSON number may be a double elsewhere, and a blob as base64 by `kera-rsa`, which the server writes without padding and reads with it.
  A NaN goes as NULL, as SQLite binds it, and an infinite float is refused with `Usage`, since JSON has no number for it.
- **The token is a password.**
  It comes as `?authToken=`, as libSQL's own clients read it, or through `auth_token`, and goes as `Authorization: Bearer` only over TLS or to this machine; `Debug` leaves it out.
  A `base_url` that the server names for a stream is followed only within TLS, if the URL was `https://`, so that the token never leaves it.
  `tls_ca=PATH` trusts a private CA in place of the system's bundle, as the other drivers' option does.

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
