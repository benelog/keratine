# Decisions: SQLite

One part of the decisions; `notes/decisions.md` lists the others.
Why it is linked as C, and what its driver shares with the others, is in `drivers.md`.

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
  `ksq_reset` is the shim's 24th function and `ksq_stmt_reprepares` its 27th, and like the others they are safe at the handles that the driver passes and no others, as "SQLite through C, MySQL in Rattle" in `decisions/drivers.md` says.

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
  Since #212 a future waits for it too, by its waker, in a queue beside the condition variable, and giving it back wakes one of each ("SQLite's async half: only its locks are waited for (#212)" in `async-drivers.md`).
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

## The write transaction in place of a lock by name (#184)

SQLite has no advisory lock, so the driver's `Connection::lock` is `BEGIN IMMEDIATE`, and says `HeldByTransaction` ("A lock by name (#184)" in `drivers.md`).

- It waits for the turn to write first and then for SQLite's own lock, for `limit` in all; the busy timeout is what is left of it for that one statement, and is set back after it.
- Another process, or a pool made from other options, shares no turn and meets SQLite's lock, which the operating system lets go when a process dies.
- What runs under the lock is one transaction, so nothing of it is kept if the process dies, and a statement that SQLite refuses inside one can't run there: `VACUUM`, a change of `journal_mode`, and `PRAGMA foreign_keys`, which does nothing without saying so.
  A migration that rebuilds a table that others refer to therefore runs on a pool whose connections were opened with foreign keys off, by `SqliteOptions::setup("PRAGMA foreign_keys = OFF")`, or the `DROP TABLE` deletes the rows that refer to it by `ON DELETE CASCADE`.
- A lock file beside the database was rejected: it stays when the process dies unless the operating system locks it, which is what SQLite does already.
