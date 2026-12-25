# Decisions: `keratine-db`

One part of the decisions; `notes/decisions.md` lists the others.
This file is about `Database` and what every driver shares; `AsyncDatabase`, which follows it with futures in place of blocked threads, is in `async.md` ("`keratine-db`'s async half (#207)").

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
  #27 left four lists, with `NamedDatabase` beside `Database` and `NamedConnection` beside `PooledConnection`; the form of the placeholders is now said by the parameters, through the `Params` trait ("Named parameters" in `drivers.md`).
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
  Spring leaves the loop out of `TransactionTemplate` too, to `spring-retry`; here it is a `loop` around `transaction`, which `database.md` of the keratine-web skill shows ("Transactions").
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
  `f32` is left out both ways, since a `DOUBLE` doesn't fit it; DECIMAL and dates stay text ("MySQL details" in `network-drivers.md`).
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

- **`Value` has five variants,** with no boolean and no date: a boolean is an `Int` on all three databases, and a date type would bring a calendar ("Times in `example-todo`" in `drivers.md`).
- **`query_one` gives the first row** and says nothing of a second, where `queryForObject` throws; whether more than one row is a mistake is the query's to say, with `LIMIT 1` or a unique key.
- **`NamedParams::expand` copies the values** into the list that a driver takes, at each call; a statement has a few, and the copy is small beside the statement.
- **The pool never closes a connection for being idle or old.**
  A server that closes one first is found by the check, after the rest that made the server close it.

## The pool's size, and its handoff (#66)

`PoolConfig::max_connections` was 10 by default, which is HikariCP's default, while since #59 the server's default is four workers for each processor, 32 on 8 cores.
#59 found 64 workers answering `/api/todos` up to a fifth fewer than 32 with that pool, and as many with a pool of 64 ("Shards of workers, and how many (#59)" in `workers.md`).
The question was whether the size was the cost, or the way a returned connection reaches a caller who waits.

### What the pool's time goes to

A scratch build, not kept, counted in the pool as #59 counted in the server, since `perf` isn't allowed on the machine: each lock of the pool's `Mutex` tried first with `try_lock`, how long each `acquire` that had to wait waited, how often a caller woken by `notify_one` found no connection and waited again, how long each connection was out, and how long a connection given back while a caller waited rested before someone took it.
`notes/load.md` ("The pool's size, and its handoff (#66)") has the runs.

- **On MySQL the size was the bound.**
  With a pool of 10, 9.1 of the 10 connections were out on average, every connection given back found a caller waiting, and the rate was what Little's law gives, 10 connections over 340 µs each, about 29,000 a second, at 32 workers and at 64 alike.
  The handoff cost a returned connection about 22 µs of rest before a caller took it, 0.65 of the 10 connections on average, so a perfect handoff could have won 7% at most.
- **On SQLite it was neither.**
  With a pool of 10, 5.5 connections were out on average and 4 rested, and pools of 16 and 32 ran at the same rate within the noise, since every query runs on the server's own processors.
- **The pool's lock was not contended:** 2 to 6% of its locks found it taken, at every size.

### The handoff stays as it was

A connection given back goes on top of the stack of resting ones, `notify_one` wakes one caller that waits, and a caller that comes in the meantime takes the connection first, so a woken one finds none 25 to 50% of the time and waits again.
That is unfair to the one that waited, and two remedies were tried in the scratch build:

- **Handing the connection straight to the longest waiter,** in a queue that newcomers join behind, was rejected.
  It made every `acquire` wait while anyone did, and a connection then rested until its one owner was scheduled: 116,080 requests a second against 152,847 with 32 workers on SQLite, and 28,617 against 73,614 with 64.
  It is the lock convoy that a fair lock makes on a loaded machine.
- **Yielding the processor four times before sleeping** was rejected.
  On SQLite it won 5 to 7% and made a wait rarer but longer, up to 5 ms where it had been under 1, and the p99 a third to a half longer; on MySQL it changed nothing.

What the waiting costs is the waiting itself, which the size removes.

### Four connections for each processor, from 10 to 64

`PoolConfig::default()` now opens up to four connections for each processor that the process may run on, at least 10 and at most 64; 32 if Linux doesn't say.
Since #67 the processors are counted by `kera_cgroup::available_parallelism`, as the server's are, so a container's CPU quota counts, rounded up: 10 connections under `docker run --cpus 1`, where the affinity mask would have given 64 on a large machine ("Processors and memory from the control group (#67)" in `decisions/workers.md`).
With a pool of 32 and 32 workers on MySQL the rate was 36,200 a second against 28,900 with 10, and the p99 3.1 ms against 4.7 ms; with 16 it was 31,600.
What was weighed:

- **HikariCP's advice** is a pool of `cores × 2 + effective spindles`, counting the database's cores, since a database serves few queries at once well, and a larger pool only moves the queue into it.
  The numbers bear out the second half: from 10 connections to 32 each query took 780 µs in place of 340.
  But the rate still rose by a quarter, because what a connection waits for across a socket is the round trip as much as the server, and that wait is what the formula's spindles count; a server on another machine, with its own processors, has more room still.
- **A fixed size** caps every server at that many round trips at once, whatever its workers and processors.
- **Twice the processors,** HikariCP's formula with the app's processors for the database's, gave a third of the gain of four times on MySQL.
- **A size for each driver** had nothing to win: SQLite ran the same with 10, 16 or 32, and a driver that must cap the pool already does, through `Connect::connection_limit`, as `sqlite::memory:` caps it at one.
  What more connections cost on SQLite is memory, a page cache each of up to 2 MB by default, and the pool opens one only when a caller finds none free.
- **Following the server's workers by asking the server** would make `keratine-db` know `keratine-core`, which `AGENTS.md` forbids, so the default computes the server's count from the processors, as the server does, and `example-todo`, which knows both, passes its workers.
- **At most 64,** because PostgreSQL allows 100 connections by default and MySQL 151, across every client together, and a pool that opens one past the server's limit fails that request instead of waiting; 4 × 64 processors would be 256.
  So past 16 processors the pool is smaller than the server's default workers, and the handlers beyond it wait.
- **At least 10,** the old default, so no machine gets fewer than before; on one or two processors the server's default is 8 workers.

### `example-todo` sizes the pool from its workers

With 64 workers and a pool of 32, 9 to 14% of `acquire`s waited on MySQL, and 64 workers answered 32,900 a second against 36,200 for 32.
So `example-todo` passes `max_connections` equal to its workers, `--workers` or the server's default.
With that, 64 workers answered as many requests as 32 on MySQL within the noise, more in 9 rounds of 16 and 4% more on average, where with the pool of 10 they had answered more in 1 of 6; on SQLite they had already, before and after.

### No URL option for the size

A pool's size belongs to the program, in `PoolConfig`, as HikariCP's `maximumPoolSize` belongs to the `DataSource` and not to the JDBC URL.
A URL's options are the driver's to read, and an SQLite URL has none, since `?` may be part of a file's name.
A program that wants the size in its configuration reads it there, beside the URL.

## Past 16 processors, and a handoff to the woken (#78)

#66 left two questions: past 16 processors the default of 64 connections is below the server's default workers, and a caller woken for a returned connection finds it taken by one that came later.
Neither the default nor the handoff changed; `notes/load.md` ("The pool past 16 processors, and a handoff to the woken (#78)") has the runs.

### What was measured, and what wasn't

No machine with 32 processors was at hand, and a container can't have more processors than its host, so the server ran on 8 with the 128 workers that the default gives on 32, against MySQL and PostgreSQL in containers on the same 8.
That measures the queue at the pool when the workers outnumber its connections two to one; it doesn't measure a 32-processor machine, whose server has 32 shards, and whose database, on processors of its own, may serve more queries at once than one that shares 8 with the server and the load.
Each run counted in a scratch pool, as #66's did: how many `acquire`s waited and how long, how many wakes found no connection, and how long each connection was out.

### The default stays at 64

With 128 workers, a pool of 128 answered 4% fewer requests than the pool of 64 on MySQL and 6 to 9% more on PostgreSQL, and its p99 was a fifth to a third shorter on both.
On these 8 processors, the connections that a larger pool adds wait in the database or for a processor instead of at the pool: on MySQL a connection was out 3.2 to 3.9 ms in place of 1.8 to 2.4.

- **Past about 97, the default would fail requests on PostgreSQL's defaults.**
  Its `max_connections` is 100, 3 of them kept for superusers, across every client together; the same server with a pool of 128 against it answered hundreds of requests with 500 and PostgreSQL's 53300, `sorry, too many clients already`, since the pool fails the caller whose connection the server refuses.
  A pool that waits is slower; a pool past the server's limit is wrong.
- **The cap is a share of a limit that other clients have too,** a second instance of the program, a migration, a person with `psql`, and two instances at 64 already need more than PostgreSQL's 100; only the program knows how many instances it runs, so a size beyond the cap is its to set, as `max_connections`.
- **What was gained is in the tail, and small.**
  6 to 9% more requests on one database and fewer on the other doesn't make the case for raising a cap that #66 set under both databases' defaults, and a p99 a third shorter is what an application that needs it gets by setting `max_connections` to its workers, as `example-todo` does.
- **On a machine whose database has processors of its own, 128 connections may gain more,** up to what Little's law gives for 128 connections over the same time out; that wasn't measured, and the database's limit is the same there.

`example-todo` passes its workers as the pool's size, so on 25 processors or more, at 100 workers and up, it opens more connections than PostgreSQL allows by default and fails requests as the run above did; that is the program's choice to revisit, not the pool's default, and is left to an issue of its own.

### The handoff stays as it is

The remedy that #78 suggested was tried: a caller that comes in takes a resting connection only if one is left over the callers that `notify_one` has woken for one and that haven't run yet, which it counts, and a woken caller takes any.
It keeps #66's fast path when no one waits, and gives a returned connection to one who waited where one did, without #66's queue that named the waiter.
It lost on both databases, 20% of the requests on MySQL and 5 to 7% on PostgreSQL, fewer in 6 to 8 rounds of 8.

- **Every `acquire` waited while anyone did:** 83 to 96% of them, against 24 to 34%, since a caller that came during someone's wake found every resting connection promised.
- **A connection rested until its waiter ran.**
  With 128 workers on 8 processors a woken thread waits for a processor, and the connection waits with it; under the unfair handoff a thread already running takes it at once.
  It is #66's lock convoy again, smaller, because any woken waiter may take any promised connection.
- **What it fixed was little.**
  Almost no wake came to nothing, where 59 to 65% of wakes had, and a wait was 3 to 5 ms in place of 4.5 to 7.6, but the p99 was at most a tenth shorter, and no shorter over HTTP/2 on PostgreSQL.

The unfairness costs a woken caller another wait, which is processor time for a wake that came to nothing, not time that a connection lies unused; giving the connection to whoever runs first keeps the connections busy, which is what a pool that is the bound needs.

## A connection's state between statements (#96, #100, #107, #108)

### A transaction left open is rolled back on return

`transaction` ends what it begins, but a script or a statement can open a transaction of its own: `execute_batch("BEGIN; …; COMMIT")` with a statement that fails in the middle, `execute("BEGIN")`, a MySQL procedure with `START TRANSACTION` in it.
The connection went back to the pool with that transaction open.
On PostgreSQL the next caller got 25P02 for whatever it ran; on MySQL and SQLite its writes joined a transaction that nobody commits, unseen by every other connection, and on SQLite the connection kept the turn to write as well.

`Connection::in_transaction` now says whether a transaction is open, whoever opened it, and `PooledConnection` asks when it is dropped: an open one is rolled back, and the connection is closed if the rollback fails or leaves one open still.
The observer is shown that `ROLLBACK`, since it is a sign of a script that ends its transactions badly.

- **A clean connection pays no round trip.**
  A driver answers from what the database last said: PostgreSQL's ReadyForQuery carries the status after every round, MySQL's OK and EOF carry `SERVER_STATUS_IN_TRANS`, and SQLite is asked in the process, by `sqlite3_get_autocommit`.
  "MySQL details" in `network-drivers.md` has the one case where MySQL has to be asked, after an error that may have changed it.
- **`sqlite3_txn_state` wasn't enough,** though the turn to write goes by it: it says that nothing is open after a deferred `BEGIN` that has read and written nothing yet.
- **libSQL needs nothing.**
  Outside `transaction` each exchange closes its stream, and the server rolls back what a script left open with it, so its driver says that none is open outside `transaction`.
- **Closing the connection in place of the rollback** was rejected: it costs a login, and on `sqlite::memory:` it would take the database with it.
- **Committing** was rejected: whoever left the transaction open got an error or forgot it, and neither asks for the first half to be kept.
- **In a session with `autocommit=0`,** as MySQL's global setting may make it, a statement outside `transaction` opens a transaction that nobody commits, which used to linger until some later `START TRANSACTION` committed it; it is rolled back on return now, as HikariCP does, so an application on such a server has to use `transaction` for its writes.

### A broken connection runs nothing more (#107)

A connection error kept a connection from the pool, but not from the caller that held it.
After a read that timed out, a closure that went on sent its next statement, whose reply was the late one of the statement before: MySQL's sequence numbers start again with each command, and PostgreSQL's messages have none, so `UPDATE b` returned the count of `UPDATE a`, and a `COMMIT` could be told that it had succeeded by the answer to something else.

`PooledConnection::observed`, which every call goes through, now refuses each call on a broken connection with a connection error before the driver sees it, `COMMIT`, `ROLLBACK` and savepoints included, so `transaction` returns an error whatever its closure made of the first one.
The database rolls the transaction back when the connection closes.
The observer isn't shown a refused call, since nothing ran.

- **In the pool's layer, not in each driver,** since every driver needs it and a new one would have to remember it; `keratine-libsql` keeps its own guard, for a stream that ends while the server can still be reached.
- **A `COMMIT` that the database refused doesn't break the connection any more.**
  Any failure to end a transaction used to mark it broken, since the transaction might be open still, which now would refuse a holder's next statements too.
  The driver says whether it is: PostgreSQL has ended it when a deferred constraint fails, and SQLite has not, so it is rolled back, and the connection goes on.
  It is broken only if the rollback fails, or if the driver can't tell.

### A transaction that the database ended runs nothing more (#108)

InnoDB rolls the whole transaction back for a deadlock's victim, and SQLite does for `INSERT OR ROLLBACK`.
A closure that handled that error and went on ran its later statements outside any transaction, each committed by itself, and `transaction` returned `Ok` for a transaction whose first half was gone; with a savepoint inside, it returned an error with the later statements kept.

Before each statement inside `transaction`, and before its `COMMIT`, `PooledConnection` asks the driver whether the transaction is still open, and if it isn't, refuses the statement; `transaction` then returns an error whatever its closure returned.

- **It costs nothing on the way that works,** as on return: only MySQL has to ask, after an error that may have ended the transaction, so a closure that swallows one pays one round trip before its next statement.
- **The error's kind is `Concurrency` if the statement that ended the transaction failed with that,** so that an application's loop runs the transaction again even if the closure swallowed the deadlock, and `Statement` otherwise.
- **DDL inside `transaction` on MySQL is refused after its first statement,** since MySQL commits the transaction before each one.
  That worked before, as statements that commit one by one, which is not what `transaction` promises; such a script goes to `execute_batch`, outside one.
- **Checking after each statement instead,** and adding to its error, was rejected: on MySQL it would ask after errors that the closure is about to return anyway, when the answer changes nothing.
- **A `ROLLBACK` still goes to the driver** for a transaction that has ended, since SQLite's turns `PRAGMA query_only` off; there it runs no SQL, which would be an error, and on MySQL and PostgreSQL it does nothing.
- **libSQL's driver answers from Hrana 3's `get_autocommit`** (#125), which it sends behind each statement of a transaction, in the same exchange ("libSQL over HTTP" in `network-drivers.md`); it refuses by itself, too, what follows a transaction that the server ended.

### The check of a resting connection has a limit (#100)

`acquire` checks a connection that has rested past `validation_interval`, and the drivers waited for the answer as long as for a statement's, which `read_timeout` bounds and which is unbounded by default.
After a failover, or behind a NAT that forgot the connection, no answer ever comes, and a worker waited until TCP gave up, many minutes past `acquire_timeout`.

`Connection::is_alive` now takes the longest that it may wait: a second, and no more than what is left of `acquire_timeout`.
The drivers set it on the socket for the check and restore `read_timeout` after it.
A connection that doesn't answer is closed, and its caller goes on to the next resting one or to a new one, or gets `PoolTimeout` if its time is up.

- **A new connection after a dead one has what is left of `acquire_timeout`,** through `Connect::connect_within`, since a server that went silent is likely to be silent to a new connection too, and `connect_timeout`, 10 seconds by default, would be added to the wait.
  A connection opened because none rests still has `connect_timeout` alone, as before: the pool opens it on the caller's own time, so an `acquire_timeout` shorter than a TLS handshake would otherwise never get one open.
- **A second,** where HikariCP's `validationTimeout` is five: the check is one round trip that runs nothing, and a caller may meet several dead connections in a row, each of which costs it the limit.
  A server that takes longer than that to answer a ping loses its resting connections, which costs a login each.
- **No option for it,** since `validation_interval` and `acquire_timeout` bound it from both sides; one can come when somebody needs it.
- **The limit is for each read and each write,** as `read_timeout` is, and the answer is one small packet; a server that sent it a byte at a time could take longer.
- **The time of MySQL's connecting** was unbounded at its end for the same reason: `open` set `read_timeout` before it asked for `max_prepared_stmt_count`, and sets it last now.
- **SQLite and libSQL keep the trait's `is_alive`,** which waits for nothing: SQLite runs in the process, and a libSQL connection holds no socket.
