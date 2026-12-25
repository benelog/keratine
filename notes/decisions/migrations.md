# Decisions: schema migrations

`keratine-migrate`, which runs each change of a schema once; `decisions.md` lists the other files.

## Schema migrations: `keratine-migrate` (#184)

`example-todo` made its table with `CREATE TABLE IF NOT EXISTS` at each start, which leaves a table that exists as it is, so a deployed one could never gain a column.
`keratine-migrate` runs numbered scripts, each once, and writes them down in the database, as Flyway and sqlx's `migrate!` do.

### A crate of its own, which knows no database

- `keratine-db` got the lock by name alone ("A lock by name (#184)" in `drivers.md`), since that is what a driver has to implement; a table of versions is a policy, and an application may want another.
- The crate names no driver and no system.
  Its table is SQL that every database takes (BIGINT and VARCHAR, times as milliseconds), and what a database does when a script fails is found out by looking and not by a list ("A script that fails halfway" below).
  Its tests run on SQLite, whose C they name in `axioms`; the crate has none.
- **Scripts are values in the program**: `Migration::new(1, "create note", "…")`, with `.on("mysql", "…")` for the SQL of a database that spells it another way.
  A directory read at run time was rejected, as nothing in Keratine is looked up by name at run time, and the executable would no longer be whole without it; a file can still come in through `kera-embed`.
- **The version is a number that the program gives**, and the list has to go up, so that two branches that both add a version 7 meet as a conflict in the source or as a refused list, and not as an order that depends on who was deployed first.
- Undoing a migration and making one from the difference of two schemas are left out: a change is undone by another migration, which is the one way that also works once rows were written.

### The table, and what is refused

`keratine_migration` has a row for each script: version, name, digest, `started_at` and `finished_at`.

- **The digest is SHA-256 of the script that ran on this database, byte for byte.**
  Leaving out white space, as some tools do, needs a reader of SQL's strings to be right, and a script that ran has no reason to be reformatted.
  The name isn't compared, since it changes nothing.
- **An edited script is refused** before anything runs, and so is a version that ran and is gone from the list while later ones are in it, and a new one below the newest that ran.
  Running the last one anyway, as Flyway's `outOfOrder` does, gives two databases of one program different schemas.
- **Versions above the list's last are let be.**
  They are what a newer program ran, and during a rollout, or after one is taken back, the old program starts again over them; refusing them would turn a restart in the middle of a rollout into an outage.
  Whether the old program works on the new schema is the author's to see to, and the guide says how.

### One script, one lock, one transaction

- `run` takes the lock, reads the table, runs the first script that is missing, lets go, and starts again until nothing is missing.
  One lock over the whole list was rejected: where the lock is the write transaction, as on SQLite and libSQL, a failing `COMMIT` at its end would take back the scripts that ran before, and a libSQL server ends a transaction that others wait for after five seconds.
  So two programs that start at once may each run some of the scripts, which the live check on libSQL showed, and each script still runs once.
- Each script runs in `transaction`, a savepoint where the lock is a transaction, with its row.
  So a script has no `BEGIN` or `COMMIT` of its own, and a statement that refuses to run in a transaction, such as PostgreSQL's `CREATE INDEX CONCURRENTLY`, takes a script that says so ("A script outside a transaction (#189)" below).
- A program that waits for the lock for longer than `lock_timeout`, 60 seconds by default, fails and names the lock.
  It isn't endless, so that a stuck migration shows as an instance that doesn't start, with a message, and not as one that hangs.

### A script that fails halfway

The row goes in first, with no `finished_at`, in the script's own transaction, and `finished_at` is set as the last thing in it.

- **SQLite, PostgreSQL and libSQL take a schema change back with its transaction**, so a script that fails leaves nothing, its row included, and a corrected one runs from its start.
- **MySQL commits at each schema change**, and the first one commits the row with it.
  If the script fails after that, or the process dies, the row stays without `finished_at`, and every later run is refused with `Unfinished` until a person has looked: they compare the schema with the script, and delete the row to have it run again or set `finished_at` to go on after it.
  Nothing here can know which of the script's statements took hold, so going on by itself would be a guess, and `IF NOT EXISTS` everywhere would hide a wrong table.
- **Nothing asks which database it is.**
  After a failure `run` looks for the row: gone, the failure left nothing (`Kept::Nothing`); there, a part stayed (`Kept::Part`); and if it can't be read, or the script ended the transaction by itself, it isn't known (`Kept::Unknown`).
  A script that MySQL ran whole has lost its transaction by the end, which the pool says, so its `finished_at` is set outside one, where the row is there; if the process dies between the two, the next run says `Unfinished` of a script that did finish, which errs on the side of a person looking.
- The error says what stayed and what to do, since whoever reads it at a failed deployment has not read this.
- The advice that follows for MySQL is one schema change to a script.

### A script outside a transaction (#189)

A plain `CREATE INDEX` stops writes to a large table while it runs, and PostgreSQL's `CREATE INDEX CONCURRENTLY`, which doesn't, refuses to run in a transaction.
`outside_transaction()` runs a script outside one, still under the lock and written down in the table.

- **The row is committed before the script starts, and `finished_at` is set after it**, so an error and the death of the process both leave it unfinished, on every database, as a schema change does on MySQL.
  The failure is always `Kept::Part`: a statement that was refused before it did anything looks the same from here as one that left an invalid index, and the cost of the guess is that a person looks once for nothing.
  The message names the invalid index, since the schema looks right at a glance with it there.
  Dropping it and trying again by itself was rejected, as it takes a reader of SQL to know what the script made.
- **It is said of one script, the one given just before**, and not of the whole migration.
  A program that runs on PostgreSQL and SQLite wants `CREATE INDEX CONCURRENTLY` on the one and a plain `CREATE INDEX`, in a transaction, on the other, in one migration.
- **SQLite and libSQL refuse it**, with `MigrateError::List`.
  The lock there is the write transaction, so the script would have to run with no lock, and another program that starts meanwhile could tell a script that is running from one whose program died only by guessing.
  Running it inside the transaction all the same was rejected: `VACUUM` would fail, but `PRAGMA foreign_keys` would do nothing without a word.
  The refusal comes before anything of the list runs, so that a new database isn't left with half of the schema by a list that can never finish.
  Nothing asks which database it is: the lock was `HeldByTransaction`, which the connection says by being in one.
- **A script is one statement, which the server enforces where it matters.**
  PostgreSQL runs several statements of one simple query in a transaction of their own, where `CREATE INDEX CONCURRENTLY` is refused as in any other (`25001`).
  Sending each by itself was rejected, since finding where one ends takes a reader of each database's strings and `$$` bodies, and several statements are several migrations, each with its own row to say how far it came.
  It goes through `execute_batch` as the other scripts do, and not `execute`, which would read a `?` in it as a parameter.
- **Programs that wait for the lock don't hold it up.**
  `CREATE INDEX CONCURRENTLY` waits for every transaction older than itself, and the pool asks for the lock with a statement that returns at once, and sleeps with no transaction open.
  The live check has an open transaction hold the statement up for a second while three other programs ask for the lock, and all four end within 150 ms after it.
- The digest is of the script's text alone, so taking `outside_transaction()` off a script that ran, or adding it, is no change.

### A database made before there was a table of versions

`example-todo`'s first migration is the `CREATE TABLE IF NOT EXISTS` that its versions before ran at each start: over their databases it changes nothing and is written down, and a new database gets the table from it.
A `baseline` call, as Flyway has, was rejected: it is a second way to say what has run, which somebody has to call once on some databases and never on others.
It works only since the table made before is the one that the statement describes; where databases differ, the first migration is the schema that all of them have, and the second brings them together.
Later migrations go without `IF NOT EXISTS`, so that a table that shouldn't be there is an error.

### At startup, or as a command

`Migrations::run(&db)` is a call, and where it stands is the application's choice; `keratine-web`'s `references/database.md` ("Migrations") says what each means during a rollout, when the old version still runs beside the new schema.
`example-todo` runs it at startup, since it is one program with one table.

### Asking what is pending (#190)

A program that a command migrates can be deployed without that command having run, and `run` was the only call, which its role may not be allowed to make.
`Migrations::pending(&db)` gives the versions that `run` would run now, and `run`'s errors for a list that doesn't fit the history, by the same walk over the rows, so the two can't disagree.

- **It returns the versions and no verdict.**
  A call that fails when something is pending, as Flyway's `validate` does, was rejected: whether that stops the program, or is only logged, is the application's to say, and one `if` says it.
- **It makes no table**, so it has to tell a table that isn't there from one that it can't read, or a role without `SELECT` would be told that everything is pending.
  It queries the table and reads the failure: PostgreSQL's SQLSTATE `42P01` and MySQL's `42S02` say that there is no such table, and nothing else does.
  SQLite and libSQL give no SQLSTATE, and one code for every mistake in a statement, so after a failure without one `sqlite_master` is asked, and only its answer that the table isn't there counts.
  Asking a catalog first was rejected: `information_schema.tables` leaves out what the role has no right to, which is the very case to tell apart, and each system would have to be known by its name.
  A new database costs an observer one failed statement at the start.
- **On PostgreSQL a role without `USAGE` on the schema is told that everything is pending**, since the server says to it that there is no such table.
  The program doesn't start either way.
- **It takes no lock.**
  A lock is a write transaction on SQLite, and waiting for a migration that is running would turn a question into a wait.
  So on MySQL, where a script's row is committed with its first schema change, a script that another program is running now looks like one that died halfway, and `Unfinished` says so in its message before it tells a person to delete a row.

### Reading before making the table (#194)

`run` sent `CREATE TABLE IF NOT EXISTS keratine_migration` before each reading, and PostgreSQL asks for the right to create tables before it looks whether the table is there, so a program with a role of few rights couldn't start on a schema that was up to date.
Now `run` reads the table first, by the same query as `pending`, and makes it only when that says that there is none.

- **With nothing left to run, `SELECT` on `keratine_migration` is enough.**
  With a script pending, the row that says that it began goes in first, so a role without `INSERT` is refused there, before the script has done anything.
- **The error names the statement**, as `INSERT INTO keratine_migration: permission denied for table keratine_migration`, and so does one of the `UPDATE` that sets `finished_at`.
  PostgreSQL's own message names the table and not the right, and a reader would look for the fault in the script.
  The error keeps its kind, code and SQLSTATE.
- **A row that was refused says that nothing was kept, also where the table can't be asked** (#197).
  A libSQL server closes the stream over a right that the token lacks, and the transaction that is the lock goes with it, so `run` can't look for the row afterwards, and gave `Kept::Unknown` for a script that had never started.
  Now `Kept::Nothing` follows from what failed: the row goes in before the script starts, and an error that isn't `Connection` says that the database refused it.
  The table is still asked first, and its answer counts where there is one.
  A `Connection` error stays `Unknown`.
  A right that the script itself lacks, with the row written, would be `Unknown` there too, but `sqld`'s token may write everything or nothing.
- **The failed `SELECT` runs under the lock, and each database goes on after it.**
  On MySQL and PostgreSQL the lock is the session's and no transaction is open, so there is none that PostgreSQL could end.
  On SQLite and libSQL the lock is a transaction, which a statement that fails for want of a table leaves open.
  A savepoint around the `SELECT` was left out, since nothing needs it; a database whose lock is a transaction that an error ends would.
- **The table is read again once it is made**, and the `CREATE` keeps its `IF NOT EXISTS`.
  Under the lock nobody else makes it, but a table that did turn up would have its rows read, and not be taken for empty.
- **The lock takes no right of its own.**
  `GET_LOCK` is open to every MySQL and MariaDB user, and PostgreSQL lets every role call `pg_try_advisory_lock` unless somebody revoked it.
  SQLite's `BEGIN IMMEDIATE` is a plain read transaction on a file opened with `mode=ro`, and `sqld` takes it from a token that may only read, so there too a list that is up to date runs, and only writing a script's row is refused.
  That was tried against each server, since #194 expected SQLite and libSQL to refuse at the lock.
- A new database costs an observer one failed statement, as `pending` does.
