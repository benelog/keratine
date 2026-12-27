# Databases: `keratine_db` and its drivers

`keratine_db` (`@keratine//keratine-db:keratine_db`) has the pool, statements, rows, transactions and errors, and knows no database.
A driver crate implements it for one: `keratine_sqlite`, `keratine_mysql` (MySQL and MariaDB), `keratine_postgres` and `keratine_libsql` (a libSQL server, Turso's or `sqld`).
The types follow Spring's `JdbcTemplate`, `NamedParameterJdbcTemplate` and `TransactionTemplate`, so that is the analogy to reason by, not sqlx or an ORM.
SQL is written by hand, and there is no query builder and no mapping by derive; `keratine_migrate` runs the scripts that change the schema.

Contents: [Opening a database](#opening-a-database), [URLs and their options](#urls-and-their-options), [Statements](#statements), [Parameters](#parameters), [Rows and values](#rows-and-values), [A repository](#a-repository), [Transactions](#transactions), [Large results and batches](#large-results-and-batches), [The pool](#the-pool), [In an async handler](#in-an-async-handler), [A lock by name](#a-lock-by-name), [Errors](#errors), [SQL that differs](#sql-that-differs), [Migrations](#migrations).

## Opening a database

A program names the drivers it links, and a URL picks one of them by its scheme:

```rust
use keratine_db::{Database, DbError, Drivers, PoolConfig};
use keratine_libsql::LibsqlDriver;
use keratine_mysql::MySqlDriver;
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;

fn open(url: &str) -> Result<Database, DbError> {
    let drivers = Drivers::new().with(SqliteDriver).with(MySqlDriver).with(PostgresDriver).with(LibsqlDriver);
    drivers.open(url, PoolConfig::default())
}
```

Moving to another database then changes the URL in the configuration and not the code.
Link only the drivers the program can use: each one is a `deps` entry, and `SqliteDriver` brings C and its extra build steps ([setup.md](setup.md)).
A URL whose scheme no linked driver reads fails with a `Usage` error.

A driver can also be used alone, with its options type in place of a URL:

```rust
let db = SqliteOptions::file("todo.db").pool(10);
let db = PostgresOptions::from_url(&url)?.pool(10);
let db = LibsqlOptions::from_url("libsql://todo-me.turso.io")?.auth_token(&token)?.pool(10);
let db = MySqlOptions::new("127.0.0.1", 3306, "kera", "secret").database("todo").pool(10);
```

Connections are opened as callers need them, so `open` and `pool` succeed with a server that is down; the first statement reports it.
An application that should refuse to start without its database runs a statement at startup, as `example-todo` does with its migrations.

## URLs and their options

| Database | URL | Default port |
|---|---|---|
| SQLite | `sqlite:todo.db`, `sqlite:///var/db/todo.db`, `sqlite::memory:` | |
| MySQL, MariaDB | `mysql://user:password@host:3306/database`, `mariadb://...` | 3306 |
| PostgreSQL | `postgres://user:password@host:5432/database`, `postgresql://...` | 5432 |
| libSQL | `libsql://host?authToken=TOKEN` and `https://host` over TLS, `http://host:8080` in plain text; `wss://` and `ws://` read as `https://` and `http://` | 443, 80 |

The user, the password and the database may be percent-encoded, and a host may be an IPv6 address in brackets.
A password with a `?` has to have it as `%3F`, and an option with an `@` as `%40`: a URL of a server with an `@` after its first `?` is refused, by a message that says so and quotes nothing of the URL.
An `&` in a token or in any option's value is `%26`.
Options follow `?`, joined by `&`, as `name=value`.
An option that the driver doesn't have, or one with no `=`, is refused with a `Usage` error that names it and not its value, so a misspelt `sslmode` never connects in plain text.
A URL copied from a provider or another client therefore drops what isn't in the driver's table below: `channel_binding=require` from a PostgreSQL URL, and `ssl-mode=REQUIRED` or `sslmode=...` from a MySQL one, where TLS is `tls=required`.
An option for TLS is refused where TLS is off, so a CA's file alone never gives a plain connection: `sslrootcert` needs an `sslmode` other than `disable`, MySQL's `tls_ca` and `tls_verify_host` need `tls=required` or `preferred`, and libSQL's `tls_ca` needs `https://` or `libsql://`.
`PostgresOptions::ssl_root_cert` and `MySqlOptions::tls_ca_file` are held to the same when a connection opens, which a pool does at its first statement.

**SQLite.**
A file is created if it is missing, in WAL mode with foreign keys enforced.
`sqlite::memory:` is a private database for each connection, so its pool has one connection whatever is asked for.
`SqliteOptions` has `busy_timeout(Duration)`, `setup(sql)` for a statement, such as a PRAGMA, that runs on each new connection, and `statement_cache(n)` for how many prepared statements each connection keeps by their SQL text, 64 by default and 0 for none, which `statement_cache=N` in the URL sets too, as `sqlite:todo.db?statement_cache=0`.
A `?` in a file's name is written `%3F`, since the URL's options follow the first `?`.
With SQLite's URI names, as `sqlite:file:todo.db?mode=ro`, every option other than `statement_cache` goes to SQLite, as `mode`, `cache` and `immutable`; with a plain name or `:memory:`, any other option is refused, as the other drivers refuse an unknown one.
SQLite has one writer at a time, so a pool's connections take turns to write: a statement that writes waits for the turn, which a transaction that may write holds from its `BEGIN IMMEDIATE` to its end, and fails with `Concurrency` after `busy_timeout`, 5 seconds by default.
Reads don't wait, outside a transaction or in a read-only one, so a transaction that only reads is started `read_only()`, or it keeps writers out until it ends.

**MySQL.**

| Option | Meaning |
|---|---|
| `tls=off`, `preferred`, `required` | Whether to use TLS 1.3; `off` by default |
| `tls_ca=PATH` | A PEM file of the certificates to trust; the system's bundle by default. Needs `tls`. [Read once, and again when it changes](#a-cas-file) |
| `tls_verify_host=false` | Check the chain but not the host name. Needs `tls`. MySQL's self-generated certificates name no host |
| `allow_public_key_retrieval=true` | Without TLS, ask the server for its RSA key to send the password under. It trusts whoever answers, so it is for a local container |
| `connect_timeout=SECONDS` | How long to wait for the server each time while connecting and logging in; 10 by default, and 0 is read as 1 |
| `read_timeout=SECONDS` | How long a statement waits for the server each time it reads or writes; for ever by default and with 0. A web application should set it, as [below](#a-server-that-goes-silent) |
| `statement_cache=N` | Prepared statements kept on each connection; 64 by default |
| `fetch_size=N` | `query_each` reads from a server-side cursor, N rows at a time; without it, it streams |
| `rewrite_batched_statements=true` | `execute_many` sends an INSERT's rows as statements of many rows |

MySQL 8's default authentication (`caching_sha2_password`) needs the password itself on a connection's first login after the server restarts.
Over TLS it goes inside the encrypted connection.
Without TLS the driver needs the server's RSA key, from `MySqlOptions::server_public_key(pem)` or from `allow_public_key_retrieval=true`; with neither, the login is refused with an error that names both.

**PostgreSQL.**

| Option | Meaning |
|---|---|
| `sslmode=disable`, `prefer`, `require`, `verify-ca`, `verify-full` | Whether to use TLS 1.3; `disable` by default. Every mode that uses TLS checks the chain, and all but `verify-ca` check the host name too |
| `sslrootcert=PATH` | A PEM file of the certificates to trust; the system's bundle by default. Needs an `sslmode` that uses TLS. [Read once, and again when it changes](#a-cas-file) |
| `application_name=NAME` | What `pg_stat_activity` shows; `keratine` by default |
| `connect_timeout=SECONDS` | How long to wait for the server each time while connecting and logging in; 10 by default, and 0 is read as 1 |
| `read_timeout=SECONDS` | How long a statement waits for the server each time it reads or writes; for ever by default and with 0. A web application should set it, as [below](#a-server-that-goes-silent) |
| `statement_cache=N` | Parsed statements kept on each connection; 64 by default |
| `fetch_size=N` | `query_each` asks for N rows at a time |
| `rewrite_batched_inserts=true` | `execute_many` sends an INSERT's rows as statements of up to 128 rows |

Authentication is SCRAM-SHA-256, PostgreSQL's default since version 14.
md5 is refused, and a password in clear is sent only over TLS.
As of 27 December 2026 the driver's live check has passed against PostgreSQL 17, over plain TCP and over TLS 1.3.

**libSQL.**
The driver speaks Hrana over HTTP through `keratine_client`, with no C, and its target's `system` is `sqlite`, since the SQL is SQLite's: write SQLite's SQL, and a table's definition for SQLite serves it.

| Option | Meaning |
|---|---|
| `authToken=TOKEN` | The token, sent as `Authorization: Bearer`; `LibsqlOptions::auth_token(&token)` sets it without a URL. It goes only over TLS, or over `http://` to this machine |
| `tls_ca=PATH` | A PEM file of the certificates to trust; the system's bundle by default. Needs `https://` or `libsql://`. [Read again when it changes](#a-cas-file) |
| `read_timeout=SECONDS` | How long a statement waits for the server; 20 by default, and for ever with 0. A statement that takes longer fails, as [below](#a-server-that-goes-silent) |

What differs from SQLite's driver:

- The server has to speak Hrana 3, at `/v3/pipeline`, as `sqld` 0.24.33 does; without it the first statement fails with `Connection`.
- A connection holds no socket: outside a transaction each statement is one HTTP exchange, and a transaction is a stream on the server, which drops it after about ten seconds of rest, so keep a transaction short.
- A read-only transaction is refused with a `Usage` error, since the server doesn't enforce one.
- A transaction that holds the write lock while another statement waits is ended by the server after about five seconds; its next statement and its commit fail with `Concurrency`, and it runs again.
- `query_each` reads the whole result first, up to 16 MiB, and `Fetch` changes nothing.
- `execute_many` sends a thousand rows for each exchange in a transaction.
  Outside one each row commits by itself, so a large batch is much slower there; an exchange then has a hundred rows at first and later as many as take the server about two seconds, so that a slow disk doesn't outlast the driver's wait.
  A `read_timeout` below 20 makes both smaller: a row at first for each 200 ms of it, and later as many as take a tenth of it.
  One row that takes longer than `read_timeout` still fails, and so do a thousand together in a transaction, so keep it longer than either takes.
  An error says how many rows are kept, as in `(150 of the 300 rows of this execute_many are done and kept; the one after them failed, and no other was run)`; if the answer was lost, it says of how many more that isn't known, and the server may still be running them, so look before running those again.
- A NaN binds as NULL, as it does on SQLite, and an infinite float is refused.

### A CA's file

The MySQL and PostgreSQL drivers read the file of `tls_ca` or `sslrootcert`, or the system's bundle, at the first login over TLS, and keep what they read for every login after it, of a `Database` and of an `AsyncDatabase`.
Each login looks whether the file has changed and reads it again if it has, so a rotated CA takes no restart: the next connection that the pool opens trusts what was added to the file and no longer what was taken out.
Connections that are open stay.
Put a new file in its place by a rename, as `mv` in one directory does, since a login may meet one that is being written half done.

A file that is missing, isn't PEM or has no certificate fails the login with an error of kind `Connection`, such as `cannot read the certificates to trust: cannot read /etc/ca.pem: ...`, also after an earlier one was read, and not where the options or the pool are made.
To find it at startup, run a statement there, which finds a wrong password or host as well.

libSQL's driver reads the file when it reads the URL, where one that can't be used is a `Usage` error, and again at the next HTTP connection that it opens after the file has changed.
A kept connection stays trusted, and is closed once it has rested for 3 seconds, so on a busy application one may outlast the change.
A file that has gone by then fails the statement with an error of kind `Connection` that starts with `cannot reach the libSQL server at`, and the server has run nothing.

### A server that goes silent

On MySQL and PostgreSQL a statement waits for its answer for ever unless `read_timeout` is set, and the caller that waits is one of the web server's workers, so a database that goes silent, as after a failover, ends up stopping the server.
**A web application should set `read_timeout` in its URL, longer than its slowest statement**, as `postgres://...?read_timeout=30`.
The default stays unset, since a batch job's statement may run for an hour; give such a job a URL of its own, without it.

When it runs out:

- The caller gets an error of kind `Connection`, such as `the PostgreSQL server sent nothing for 30 s (read_timeout), and may still finish the statement`, and the pool closes that connection and opens another for the next caller.
  A server that goes silent while a connection is made gives the same with `(connect_timeout)`, or with `(what was left of acquire_timeout)` where the pool was replacing a dead connection.
- The server may not notice, and may run the statement to its end.
  Outside a transaction what it changed then stays, so a write that timed out may have happened: look before running it again, or write it so that a second run does no harm.
- A transaction that was open is rolled back, once the server sees that the connection is gone, and it holds its locks until then; only when the lost statement was the `COMMIT` itself may it have been committed.
- The limit is for each read, so a large result that keeps coming may take longer than it.

`read_timeout` bounds a write too, which waits once the server takes no more bytes, as in the middle of a BLOB or a batch: it runs out once the server has taken nothing for that long, and begins again whenever it takes some, so a large statement on a slow network may take longer in all. It may run out up to a fifth later, 2 s at most, or some 0.4 s later under one of a second or two.
There is no `write_timeout` to set beside it.
The error is of kind `Connection` as well, such as `the PostgreSQL server took nothing more for 30 s (read_timeout)`, and the server doesn't run that statement, since it never got the whole of it; earlier rows of an `execute_many` on MySQL, outside a transaction, stay.

`MySqlOptions::read_timeout(Duration)` and `PostgresOptions::read_timeout(Duration)` set the same without a URL.

**libSQL's driver has a `read_timeout` of 20 seconds by default**, so one statement or script that takes longer, such as an index on a large table, needs a longer one, as `https://db.example.com?read_timeout=600`, or `LibsqlOptions::read_timeout(Duration)`.
It bounds the wait for the answer to begin, which the server sends once the statement is done, then the time until the whole of it is there, and each wait for the server to take more of a large request.
Give a report or a job a pool of its own with a long one, and keep it short for the web application's.
It doesn't make a transaction last: one that has held the write lock for five seconds is ended by the server once another writer waits, however long the driver would.
SQLite runs in the process and has none.

libSQL's error is of kind `Connection`, and says what is known of the work:

- `the libSQL server at http://db:8080 gave no answer within 20 s (read_timeout), and may have run the statement or may still finish it`: look before running it again.
  The same follows a connection that ended before the answer came.
- In a transaction it ends `and rolls back the transaction that this was in`, so run the transaction again; only after a lost COMMIT does it say `and may have committed the transaction or may still do so, or else rolls it back`.
- `cannot reach the libSQL server at …` alone means that nothing of it was run.

## Statements

`Database` is the pool.
Each of its methods takes a connection, runs one statement on it, and gives it back.

```rust
use keratine_db::{named_params, params};

let changed: u64 = db.execute("UPDATE todo SET done = ? WHERE id = ?", params![true, 3])?;
let id: i64 = db.insert("INSERT INTO todo (title) VALUES (?)", params!["write the manual"], "id")?;
let rows: Vec<Row> = db.query("SELECT id, title FROM todo", params![])?;
let row: Option<Row> = db.query_one("SELECT id, title FROM todo WHERE id = ?", params![id])?;
let titles: Vec<String> = db.query_map("SELECT title FROM todo ORDER BY id", params![], |row| row.get("title"))?;
db.execute_batch("DELETE FROM note; DELETE FROM todo")?;
```

| Method | Returns |
|---|---|
| `execute(sql, params)` | How many rows it changed |
| `insert(sql, params, key)` | The key that the database generated for the column `key` |
| `query(sql, params)` | Every row |
| `query_one(sql, params)` | The first row, or `None` |
| `query_map(sql, params, map)` | Each row turned into a `T` by `map: FnMut(&Row) -> Result<T, DbError>` |
| `query_each(sql, params, each)` | The count; rows are handed over one at a time and not kept |
| `execute_many(sql, batch)` | The rows changed in all, over one statement run for each element |
| `execute_batch(sql)` | Nothing; several statements separated by `;`, with no parameters. A table is made by a [migration](#migrations) |

`insert` gets the new row's id the same way on every database: from SQLite's, MySQL's and libSQL's last insert id, and from PostgreSQL by appending `RETURNING key`.
An `INSERT ... ON CONFLICT (...) DO UPDATE` on SQLite and libSQL gets the updated row's id, by `RETURNING key` too, so there `key` has to be the column's name.
So does an `INSERT` into a `WITHOUT ROWID` table there.
Where the key is asked for by `RETURNING`, on PostgreSQL always, a key that is not an integer, such as a `UUID`, is an error and no row is written or changed; use `execute`, or `query` with a `RETURNING` of your own.
Elsewhere the row is written: a plain INSERT on SQLite and libSQL returns the row id whatever `key` names, and MySQL gives an error after the row is there if its table has no `AUTO_INCREMENT`.
An INSERT with a `RETURNING` of its own works too: on PostgreSQL the key is added to it as its last column, and `insert` returns the key and drops the other columns, so use `query_one` to read them.
So write a plain INSERT, and name the key column.
Insert one row with it: of several, PostgreSQL and MySQL give the first row's id, and SQLite and libSQL the last one's.
Never count from it to the others' ids; call `insert` for each row in a transaction, or on PostgreSQL, SQLite and libSQL read them all with `query` and a `RETURNING`.
On SQLite and libSQL, comments may stand before the `INSERT`; a `WITH` may not.
A parameter never becomes part of the SQL text on any driver, so values from a request are safe as parameters and never as `format!` into the SQL.
Table and column names cannot be parameters; pick them from a fixed list in code.

## Parameters

**By position**, with `?` on every database:

```rust
db.query("SELECT id FROM todo WHERE done = ? AND title LIKE ?", params![false, format!("{}%", prefix)])?;
```

The PostgreSQL driver numbers the `?`s as `$1`, `$2` itself, outside strings, quoted identifiers, comments and dollar quotes.
PostgreSQL's own `?` operator is written `??`.
Do not write `$1` in application SQL.

**By name**, with `:name`, as `NamedParameterJdbcTemplate` takes them:

```rust
use keratine_db::{list, named_params, NamedParams};

db.execute("UPDATE todo SET done = :done WHERE id = :id", named_params! { id: 7, done: true })?;
let open = db.query_map(
    "SELECT title FROM todo WHERE done = :done AND id IN (:ids)",
    named_params! { done: false, ids: list(vec![1, 2, 3]) },
    |row| row.get::<String>("title"),
)?;
let params = NamedParams::new().add("type", "note").add("id", 7);     // a name that is not an identifier in Rust
db.execute("UPDATE item SET type = :type WHERE id = :id", &params)?;
```

- The parameters say which form the SQL has. One statement has `?` or `:name`, never both, and one transaction can run statements of each form.
- A name used twice binds its value twice, and names are compared as written: `:userId` and `:userid` are two names.
- `list(values)` becomes one `?` for each element, for `IN (:ids)`. An empty list is an error, since `IN ()` is not SQL: check for it and skip the query.
- `::` is left alone, so PostgreSQL's cast `x::int` works. Nothing inside quotes or comments is a placeholder.
- A quote inside a string is doubled, `'it''s'`; a backslash does not escape one.
- A name with no value, an empty list, or `?` mixed with `:name` fails with a `Usage` error before anything is sent.

**What a value can be.**
`params!` and `named_params!` convert each value with `Value::from`: the integer types that fit an `i64`, `bool`, `f64`, `&str`, `String`, `&String`, `Vec<u8>`, `&[u8]`, and an `Option` of any of them, where `None` is NULL.
A `u64`, a `usize` and an `isize` have no conversion, since one above `i64::MAX` has no integer to be: write `i64::try_from(n)` and decide what such a value means.

## Rows and values

A `Value` is `Null`, `Int(i64)`, `Float(f64)`, `Text(String)` or `Blob(Vec<u8>)`, on every database.

```rust
let id: i64 = row.get("id")?;
let title: String = row.get("title")?;
let done: bool = row.get("done")?;                 // an integer 1 or 0, as every driver returns a boolean
let note: Option<String> = row.get("note")?;       // NULL reads only as an Option
let count: usize = row.get_at(0)?;                 // by position, for SELECT COUNT(*)
```

- Column names are compared without regard to ASCII case. If two columns share a name, as `a.id` and `b.id` of a join do, the first is read: give one an alias.
- Conversions are strict. A text column does not become a number, a NULL does not become a `String`, and an integer that does not fit the type asked for is an error. Each is a `Conversion` error, not a panic.
- Booleans come back as `Int` 1 or 0. NUMERIC, DECIMAL, dates and timestamps come back as `Text`, so no precision is lost to a float or a time zone; read them as `String` and parse them.
  JSON columns come back as `Text` too.
- A new table does best to store a time as milliseconds since the Unix epoch in a BIGINT, as `example-todo` does, since every database stores and returns it alike.
  A time held as text is read as `String` and parsed with `kera_time` (keratine-foundation's `references/time.md`).
  MySQL's DATETIME, SQLite's `datetime()` and PostgreSQL's `timestamp` have no offset, so `kera_time::DateTime::parse(&text)?.instant(Zone::UTC)?` reads them, with the zone they were written in.
  RFC 3339 text, as Go's `RFC3339Nano` writes it, is `kera_time::Instant::parse_rfc3339(&text)?`.
  PostgreSQL's `timestamptz` comes as `2026-12-20 13:04:05.067+09`, whose offset RFC 3339 doesn't take, so select it as `created_at AT TIME ZONE 'UTC'` and read that as UTC.
- `row.value(name)` and `row.value_at(i)` give the `&Value` itself, and `row.columns()` the names.

## A repository

The mapping from a row to a type is a function, and a repository is a struct over the `Database`:

```rust
use keratine_db::{named_params, Database, DbError, Row};

fn todo_from_row(row: &Row) -> Result<Todo, DbError> {
    Ok(Todo { id: row.get("id")?, title: row.get("title")?, done: row.get("done")? })
}

const COLUMNS: &str = "SELECT id, title, done FROM todo";

#[derive(Clone)]
pub struct TodoRepository {
    db: Database,
}

impl TodoRepository {
    /// Over a database that has the table: `main` has run the migrations.
    pub fn new(db: Database) -> TodoRepository {
        TodoRepository { db }
    }

    pub fn list(&self) -> Result<Vec<Todo>, DbError> {
        self.db.query_map(&format!("{} ORDER BY id", COLUMNS), named_params!(), todo_from_row)
    }

    pub fn find(&self, id: i64) -> Result<Option<Todo>, DbError> {
        match self.db.query_one(&format!("{} WHERE id = :id", COLUMNS), named_params! { id: id })? {
            Some(row) => Ok(Some(todo_from_row(&row)?)),
            None => Ok(None),
        }
    }

    pub fn delete(&self, id: i64) -> Result<bool, DbError> {
        Ok(self.db.execute("DELETE FROM todo WHERE id = :id", named_params! { id: id })? > 0)
    }
}
```

`format!` here joins constant SQL with constant SQL.
A handler calls `todos.find(id)?`, and the `DbError` becomes a 500 by `?`.

## Transactions

Statements that belong together run in a closure on one connection: COMMIT if it returns `Ok`, ROLLBACK if it returns `Err`, as `TransactionTemplate::execute` does.

```rust
let todo = db.transaction(|tx| {
    let id = tx.insert("INSERT INTO todo (title) VALUES (:title)", named_params! { title: title }, "id")?;
    match tx.query_one("SELECT id, title, done FROM todo WHERE id = :id", named_params! { id: id })? {
        Some(row) => todo_from_row(&row),
        None => Err(DbError::statement("the new todo vanished")),
    }
})?;
```

- **Run the statements on `tx`.** It has every method that `Database` has. A statement run on `db` from inside the closure takes another connection, is outside the transaction, and on a pool of one waits for the connection that the transaction holds.
- **The error type is the caller's**, as long as a `DbError` converts into it. When the compiler cannot tell, say it: `Ok::<i64, DbError>(id)`. A closure that returns `HttpError` lets a handler refuse from inside, and the transaction rolls back.
- **A transaction inside one is a savepoint.** `tx.transaction(|inner| ...)` that returns `Err` undoes only its own statements, and the outer one goes on if its closure handles that error:

  ```rust
  db.transaction(|tx| {
      let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id")?;
      let noted: Result<u64, DbError> = tx.transaction(|inner| inner.execute("INSERT INTO note (todo_id) VALUES (?)", params![id]));
      Ok::<i64, DbError>(id)          // kept even if the note failed
  })?;
  ```

- **A transaction that the database ended runs nothing more.** After a deadlock on MySQL or `INSERT OR ROLLBACK` on SQLite and libSQL, every later statement in the closure is an error, and so is `transaction`, even if the closure swallowed the first error. MySQL commits before DDL, so a `CREATE TABLE` inside `transaction` ends it too; run DDL outside.
- **`tx.set_rollback_only()`** rolls back even if the closure returns `Ok`, for a dry run or a test that leaves nothing behind.
- **Who may be called where.** A function that takes `&mut Transaction` has to be called in one. A function that takes `&mut PooledConnection` runs inside one, with `tx`, or outside, with `&mut db.connection()?`.

An isolation level or read-only is asked for with `transaction_with`:

```rust
use keratine_db::{Isolation, TransactionOptions};

let report = TransactionOptions::new().isolation(Isolation::RepeatableRead).read_only();
let open = db.transaction_with(report, |tx| tx.query("SELECT id FROM todo WHERE done = ?", params![false]))?;
```

`Isolation` is `ReadUncommitted`, `ReadCommitted`, `RepeatableRead` or `Serializable`.
A database without a level gives the next stronger one: PostgreSQL runs `ReadUncommitted` as `ReadCommitted`, and SQLite runs every level as serializable.
On SQLite, a transaction that isn't read-only takes the turn to write when it begins, so it never loses to another writer; a read-only one doesn't, and runs beside the writer.
A nested transaction takes no options.

A transaction that lost to another one, as a deadlock's victim, a serialization failure or a lock wait that ran out, fails with `ErrorKind::Concurrency` on every database, and the application runs the whole of it again:

```rust
let mut tries = 0;
let moved = loop {
    match db.transaction_with(TransactionOptions::new().isolation(Isolation::Serializable), |tx| transfer(tx, from, to, amount)) {
        Err(error) if error.is_concurrency_failure() && tries < 3 => tries += 1,
        other => break other,
    }
}?;
```

Nothing retries by itself.

## Large results and batches

`query` and `query_map` hold every row in memory.
A batch job reads a result larger than memory a row at a time:

```rust
use keratine_db::Fetch;

let count = db.query_each("SELECT id, title FROM todo WHERE done = ?", params![false], |row| {
    export(row.get::<i64>("id")?, &row.get::<String>("title")?)
})?;
let count = db.with_fetch(Fetch::Cursor(1000)).query_each("SELECT id FROM todo", params![], |row| visit(row))?;
```

- Without a fetch size the result is streamed: the server sends it whole and the driver keeps no row. The connection can run nothing else until the last row is read, and on MySQL the server holds the result's locks until then.
- `Fetch::Cursor(n)`, or `fetch_size=n` in the URL, reads n rows for each round trip from a cursor on the server.
- An `Err` from the callback stops the reading and is returned.
- The callback gets no connection, by design: a statement cannot run on the connection whose result is still open.

Many rows go in a few round trips with `execute_many`:

```rust
use keratine_db::Value;

let rows: Vec<Vec<Value>> = titles.iter().map(|title| vec![Value::from(title)]).collect();
db.execute_many("INSERT INTO todo (title) VALUES (?)", &rows)?;
```

It takes a list of value lists, or a list of `NamedParams` for SQL with `:name`.
It stops at the first error, so run it in a transaction when the batch must be all or nothing on every database.
`rewrite_batched_statements=true` (MySQL) and `rewrite_batched_inserts=true` (PostgreSQL) in the URL also turn an INSERT's rows into statements of many rows.

## The pool

```rust
use std::time::Duration;
use keratine_db::PoolConfig;

let config = PoolConfig { max_connections: 20, acquire_timeout: Duration::from_secs(5), ..PoolConfig::default() };
let db = drivers.open(&url, config)?;
```

| Field | Default | Meaning |
|---|---|---|
| `max_connections` | 4 for each processor, from 10 to 64; a container's CPU quota counts as its processors, rounded up | The most connections the pool opens |
| `acquire_timeout` | 30 s | How long a caller waits for one before a `PoolTimeout` error |
| `validation_interval` | 500 ms | A connection that came back less than this ago is handed out without asking whether it is alive; one that rested longer has a second to answer, and no more than what is left of `acquire_timeout` |

- Each worker that runs a handler uses at most one connection at a time unless the handler nests calls on `db` inside a transaction. The default pool has 4 connections for each processor, as the server has workers by default, so with both defaults no handler waits for one on up to 16 processors, where the pool's 64 stop; an application that sets `ServerConfig::workers` sets `max_connections` to the same count, as `PoolConfig { max_connections: workers, ..PoolConfig::default() }`.
- `db.connection()?` borrows one connection for several statements outside a transaction, and gives it back when dropped.
- `db.state()` tells `used`, `idle`, `max` and `waiting`, and `db.target()` what the pool is connected to (`system`, `namespace`, `host`, `port`), never the password.
- A connection that fails with a connection error runs nothing more, `COMMIT` included, and is closed instead of returned to the pool.
- A transaction that a script or a `BEGIN` of your own left open is rolled back when its connection returns, so `execute_batch("BEGIN; ...; COMMIT")` that fails in the middle leaves nothing behind; prefer `transaction`.
- `db.observed(observer)` shows every statement to a `StatementObserver`, as `keratine_otel::Otel` is; see [observability-and-pages.md](observability-and-pages.md).

## In an async handler

An `AsyncDatabase` has the methods of a `Database` as futures, for an async handler (`app.get_async`, [web.md](web.md#an-async-handler)).
**All four drivers have it**, by `drivers.open_async(&url, &reactor, config)`, which is a `Usage` error only with a driver of another's that has no async half.

- **A `Database` blocks, whatever its driver.** An async handler that queries one holds its worker for the length of the query, as a plain one does.
- **The URL and its options are the same**, and so are the SQL, `params!`, the rows, the errors and `PoolConfig`. In code, the driver's options go into `AsyncDatabase::new(options, &reactor, config)`.
- **The closure of `transaction` boxes its future**, `|tx| Box::pin(async move { … })`, and says its error type, as `Ok::<i64, DbError>(id)`. It may borrow what is around it.
- **A future that is dropped while it waits closes its connection**, as when the client leaves or `reactor.timeout(limit, db.query(…))` runs out. An open transaction is rolled back, and a single statement, or a COMMIT, may have been done all the same. The next caller gets another connection.
- **It is a pool of its own.** A program with a `Database` beside it, for its plain handlers or for `keratine_migrate`, adds both `max_connections` up against what the server allows. The pool bounds how many queries run at once, so more handlers that wait don't make the database faster.
- `query_each`'s callback is no future and runs between two waits, so it may not block. Over PostgreSQL and MySQL the worker is given back once in 256 KiB of a result, however fast the rows come. `db.connection().await?` lends one connection for several statements, and `with_lock` on it takes a lock by name.

### Plain or async

**For quick queries keep the plain `Database`.**
With queries of well under a millisecond on PostgreSQL, 32 workers and 32 connections, plain handlers answered 77,500 to 78,900 requests a second, and async ones 54,800 to 60,400 at 2 to 4 times the processor time.

**For slow queries raise the pool before anything else.**
With queries of 100 ms, a pool of 32 connections gives 320 a second, with any number of workers, plain or async:

| 1,000 clients, queries of 100 ms | A pool of 32 | A pool of 256 | A pool of 1,000 |
|---|---|---|---|
| Plain, as many workers as connections (1,024 for 1,000) | 309/s | 2,475/s | 9,684/s |
| Async, 32 workers | 309/s | 2,475/s | 9,682/s |

Raise it for slow queries alone: with quick ones a pool of 256 answered a third fewer requests than one of 32, on 256 workers.
A plain handler needs a worker for each connection of the pool, or the connections go unused: 32 workers over a pool of 256 still gave 309.
An async one needs none, and gives other routes a free worker meanwhile: on a server of one worker, `/health` was answered within a millisecond while four queries of 300 ms ran, and over a `Database` only after all four.
So use an `AsyncDatabase` where slow queries run beside fast routes, or where a handler waits for a database and for other services too.

```rust
// Beside each other in one App: the quick query plain, the slow report async.
app.get("/todos/{id}", with(&db, |db: &Database, req: &Request| find(db, req)));
app.get_async("/report", with_async(&reports, |reports, req| Box::pin(report(reports, req))));
```

**A client that leaves an async handler ends its transaction, though not the statement that runs.**
Its connection is closed at once and nothing of it is kept, but PostgreSQL and MySQL notice only once the statement is done, and hold the transaction's locks until then: after a client left 1 s into a query of 3 s, the next writer of the same row waited 2 s.

**Over PostgreSQL**, a handler holds no worker while the server works on its query, and **over MySQL and MariaDB** neither, with `keratine_mysql::MySqlDriver` and a `mysql://` URL in the same program:

```rust
// BUILD.bazel: deps = [..., "@keratine//keratine-postgres:keratine_postgres", "@keratine//kera-async:kera_async"]
use kera_async::Reactor;
use keratine::{with_async, App, HandlerResult, Request, Response, Shutdown};
use keratine_db::{params, AsyncDatabase, DbError, Drivers, PoolConfig};
use keratine_postgres::PostgresDriver;

async fn count(db: &AsyncDatabase, _req: &Request) -> HandlerResult {
    let row = db.query_one("SELECT count(*) AS n FROM todo WHERE done = ?", params![false]).await?;
    let open = row.ok_or_else(|| DbError::statement("no count"))?.get::<i64>("n")?;
    Ok(Response::text(format!("{} open\n", open)))
}

async fn add(db: &AsyncDatabase, req: &Request) -> HandlerResult {
    let title = req.body_text()?;
    let id = db
        .transaction(|tx| {
            Box::pin(async move {
                let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id").await?;
                tx.execute("INSERT INTO note (todo_id) VALUES (?)", params![id]).await?;
                Ok::<i64, DbError>(id)
            })
        })
        .await?;
    Ok(Response::text(format!("{}\n", id)))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let shutdown = Shutdown::subscribe()?;                       // before the reactor starts a thread
    let reactor = Reactor::start()?;
    let url = std::env::var("DATABASE_URL")?;                    // postgres://user:password@db.internal/todo?read_timeout=30
    let db = Drivers::new().with(PostgresDriver).open_async(&url, &reactor, PoolConfig::default())?;

    let mut app = App::new();
    app.get_async("/todos/count", with_async(&db, |db, req| Box::pin(count(db, req))));
    app.post_async("/todos", with_async(&db, |db, req| Box::pin(add(db, req))));
    app.start(8080)?.stop_on(shutdown);
    Ok(())
}
```

**Over SQLite**, a query is work on the thread that asks, in an `AsyncDatabase` too, and what the handler gives its worker back for is the wait for another writer, up to `busy_timeout`:

```rust
use kera_async::Reactor;
use keratine_db::{params, AsyncDatabase, DbError, PoolConfig};
use keratine_sqlite::SqliteOptions;

let reactor = Reactor::start().expect("a thread");            // after Shutdown::subscribe
let options = SqliteOptions::file("todo.db");
let db = AsyncDatabase::new(options.clone(), &reactor, PoolConfig::default());

let id = db.transaction(|tx| Box::pin(async move {            // waits for its turn to write, and holds no worker
    let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params!["milk"], "id").await?;
    tx.execute("UPDATE list SET newest = ?", params![id]).await?;
    Ok::<i64, DbError>(id)
})).await?;
```

- **Use it where handlers write**: with a `Database`, as many handlers as there are workers behind one long transaction, or behind another process's, leave the server answering nobody until it ends.
- A read costs what it does in a `Database`, and never waits for a lock, in WAL mode. A long query, a read from the disk and a commit's sync hold the worker for as long as they take, as in a plain handler.
- **Keep a transaction to its statements.** One that awaits something else, such as another service, holds the turn to write meanwhile, and every other writer waits for it. Beside plain handlers that write, those can hold every worker until `busy_timeout`, so that it can't go on either.
- A `Database` beside it, for plain handlers, is made from a clone of the same `SqliteOptions`, `Database::new(options, config)`, so that the two take turns to write; opened by a URL each, they wait for each other's lock by trying again every 1 to 100 ms.
- **`sqlite::memory:`** is in its pool's one connection: a transaction that is dropped while it awaits something else closes it, and the database is gone.

**Over libSQL**, every wait for the server is a future's, and no worker is held meanwhile:

```rust
// BUILD.bazel: deps has "@keratine//kera-async:kera_async" too
use std::error::Error;

use kera_async::Reactor;
use keratine::{with_async, App, HandlerResult, HttpError, Request, Response};
use keratine_db::{named_params, params, AsyncDatabase, DbError, Drivers, PoolConfig};
use keratine_libsql::LibsqlDriver;

async fn add(db: &AsyncDatabase, req: &Request) -> HandlerResult {
    let title = req.query_param("title").ok_or_else(|| HttpError::bad_request("a todo needs a title"))?;
    let title = title.as_str();
    let id = db.transaction(|tx| Box::pin(async move {
        let id = tx.insert("INSERT INTO todo (title) VALUES (?)", params![title], "id").await?;
        tx.execute("UPDATE list SET newest = :id", named_params! { id: id }).await?;
        Ok::<i64, DbError>(id)
    })).await?;
    Ok(Response::text(id.to_string()))
}

fn build(url: &str) -> Result<App, Box<dyn Error>> {
    let reactor = Reactor::start()?;                                // one for the program, which the HTTP client can use too
    let db = Drivers::new().with(LibsqlDriver).open_async(url, &reactor, PoolConfig::default())?;
    let mut app = App::new();
    app.post_async("/todos", with_async(&db, |db, req| Box::pin(add(db, req))));
    Ok(app)
}
```

- The URL and its options are the plain half's, and `LibsqlOptions::async_pool(&reactor, 10)` is `pool` for futures. A `Database` over a clone of the same `LibsqlOptions` shares its HTTP connections.
- **A handler's future is dropped if its client leaves.** A statement on its own may have run then. A transaction is never committed, unless it was dropped in its COMMIT, which is then finished, and nothing later runs in it.
- **A dropped transaction is rolled back at once**, on a thread that the driver starts for it and that ends by itself, so other writers have the write lock within milliseconds, or half a second if a slow statement was running. If the program ends right then, as when `stop_timeout` cuts a handler, or the server is slow to answer, the lock stays taken until the server's own limit, for up to five seconds. A write transaction keeps every other writer out while it is open, so call other services before or after it, not inside.

## A lock by name

`with_lock` runs work that one connection to the database does at a time, in this process or another, as ShedLock does for a job that every instance has scheduled:

```rust
let done = db.connection()?.with_lock("nightly", Duration::from_secs(5), |connection| {
    connection.execute("DELETE FROM session WHERE expires_at < ?", params![now])
})?;
```

- It waits for the lock for the limit, and then fails with `Concurrency` without running the work; with `Duration::ZERO` it asks once.
- The lock is let go when the closure returns, and by the database when the process dies.
- It is no transaction: what ran stays even if the closure returns `Err`. Put what belongs together in `connection.transaction` inside it. It is refused inside a transaction, and so is a second lock inside the first, with `Usage`.
- PostgreSQL has it as a session's advisory lock, per database, and MySQL as `GET_LOCK`. Neither works through a proxy that gives each transaction another session, as PgBouncer's `pool_mode=transaction` does, and MySQL's is one server's, not a cluster's.
- **On SQLite and libSQL it is the database's one write transaction**, whatever the name: every other writer waits, and what ran is committed only at the end, so keep it short. A libSQL server gives it to another that waits after five seconds and undoes what the first one ran, which then fails with `Concurrency`; it, and not the limit, decides how long the wait is.

## Errors

Every method returns `Result<_, DbError>`, and a `DbError` has a kind that is the same on every database.

| `ErrorKind` | Meaning | Usual answer |
|---|---|---|
| `Connection` | The connection could not be made, a refused login or libSQL token included, or broke | 500 or 503; the same call may work later |
| `UniqueViolation` | A UNIQUE or PRIMARY KEY constraint refused a row | 409 |
| `ForeignKeyViolation` | A FOREIGN KEY constraint refused a change | 409 or 422 |
| `Concurrency` | The transaction lost to another one, or a `with_lock` was not given its lock in time | Run the transaction again |
| `PoolTimeout` | No connection came free in time | 503 |
| `Conversion` | A column did not convert to the type asked for, or no column has that name | A bug |
| `Statement` | The database refused the statement for another reason, a right that the role lacks included | A bug, or a missing `GRANT` |
| `Usage` | Nothing was sent: a `:name` without a value, a URL no driver reads, a bad option | A bug or bad configuration |

`error.kind()`, `error.is_unique_violation()`, `error.is_concurrency_failure()`, `error.message()`, `error.code()` (the database's own number) and `error.sql_state()` read one.
An application makes its own with `DbError::statement(message)`, `DbError::conversion(message)` or `DbError::new(kind, message)`.
In a handler, `?` turns any `DbError` into a 500 whose message is logged and not shown, so match the kinds that the client caused before `?`:

```rust
match users.add(&name) {
    Ok(user) => Ok(Response::json(&user).with_status(Status::CREATED)),
    Err(error) if error.is_unique_violation() => Err(HttpError::conflict("that name is taken")),
    Err(error) => Err(error.into()),
}
```

## SQL that differs

The statements are the same for every database as long as the SQL is common to them.
Where it is not, as in a table's definition, `db.target().system` says which database the pool is connected to: `sqlite`, `mysql` or `postgresql`, and `sqlite` for a libSQL server.

```rust
let recent = match db.target().system.as_str() {
    "mysql" => "SELECT id FROM todo WHERE made > NOW() - INTERVAL 1 DAY",
    "postgresql" => "SELECT id FROM todo WHERE made > now() - interval '1 day'",
    _ => "SELECT id FROM todo WHERE made > datetime('now', '-1 day')",
};
```

A table's definition differs too, which `Migration::on` chooses in the same way ([Migrations](#migrations)).
A new driver, such as one for Oracle, implements `keratine_db::Connection`, `Connect` and `Driver`; `notes/adding-a-database.md` in the repository is the checklist.

## Migrations

`keratine_migrate` (`@keratine//keratine-migrate:keratine_migrate`) runs numbered SQL scripts, each once and in order, and writes them down in the table `keratine_migration`, as Flyway does.
The scripts are values in the program, and nothing is read from a directory; a long one can come from a file through `kera-embed`.

```rust
use keratine_migrate::{MigrateError, Migration, Migrations};

pub fn migrations() -> Migrations {
    Migrations::new(vec![
        Migration::new(1, "create note", "CREATE TABLE note (id INTEGER PRIMARY KEY AUTOINCREMENT, text TEXT NOT NULL)")
            .on("mysql", "CREATE TABLE note (id BIGINT AUTO_INCREMENT PRIMARY KEY, text TEXT NOT NULL)")
            .on("postgresql", "CREATE TABLE note (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, text TEXT NOT NULL)"),
        Migration::new(2, "add due", "ALTER TABLE note ADD COLUMN due BIGINT"),
    ])
}

let ran: Vec<i64> = migrations().run(&db)?;      // Result<_, MigrateError>: the versions that ran now
```

- A script is one or more statements separated by `;`, as `execute_batch` takes, with no `BEGIN` or `COMMIT` of its own, since each runs in a transaction, unless `outside_transaction()` says otherwise, as below. `.on(system, sql)` replaces it on one database, by `db.target().system`, and an empty one runs nothing there.
- Versions go up in the list, and any `i64` will do, such as `20261225`. Never edit, remove or insert before a script that has run anywhere: `run` refuses, with `Changed`, `Missing` or `OutOfOrder`. A change of the schema is a new script at the end.
- Versions above the list's last are ignored, so the program of the version before still starts on a database that a newer one migrated.
- Instances that start at once run each script once between them, under `with_lock`. One waits for another for up to 60 seconds for each script, or `lock_timeout(limit)`, and then fails with a `Database` error of kind `Concurrency`.
- **The role in the URL needs `SELECT` on `keratine_migration` alone when nothing is left to run**, so a program that calls `run` at startup can start on an up-to-date schema with a role of few rights, a libSQL token that may only read, or a SQLite file opened with `mode=ro`. The lock takes no right of its own on any of them.
- With a script to run, the role also needs `INSERT` and `UPDATE` on `keratine_migration`, and what the script itself does, such as creating a table. Without `INSERT` the run fails before the script starts, with `INSERT INTO keratine_migration: ` and the database's own message. The first run on a new database makes `keratine_migration`, which takes the right to create tables, and costs one failed `SELECT` that an observer sees.

**A script that fails** stops `run` with `MigrateError::Failed`, whose `kept` says what stayed; the scripts before it stay.

- On SQLite, PostgreSQL and libSQL nothing of it stays (`Kept::Nothing`): correct it and run again.
- MySQL and MariaDB commit at each `CREATE`, `ALTER` or `DROP`, so what ran before the failure stays (`Kept::Part`), and every run after that is refused with `Unfinished`, also when the process died in the middle. A person compares the schema with the script, then undoes the part and deletes the script's row from `keratine_migration`, or finishes it by hand and sets the row's `finished_at`. **Write one schema change to a script there**, so that there is no halfway.
- A script outside a transaction leaves its part on every database, in the same way and with the same repair.
- `Kept::Unknown` is a lost connection: run again, and the table says. A right that is missing on `keratine_migration` is `Kept::Nothing` on every database.

**A script outside a transaction.** PostgreSQL's `CREATE INDEX CONCURRENTLY`, which lets writes go on while it builds the index, refuses to run in a transaction, and so do `VACUUM` and a few others.
`outside_transaction()` runs the script given just before it, by `new` or by `on`, outside one:

```rust
Migration::new(3, "index due", "CREATE INDEX note_due ON note (due)")
    .on("postgresql", "CREATE INDEX CONCURRENTLY note_due ON note (due)")
    .outside_transaction(),                  // PostgreSQL's script alone
```

- Write one statement in it. PostgreSQL runs several that are sent together in a transaction of their own, and refuses `CREATE INDEX CONCURRENTLY` there too.
- Programs that start at once still run it once between them, and the others wait for it, so give `lock_timeout` longer than the index takes. `CREATE INDEX CONCURRENTLY` also waits for every transaction that began before it, such as one that an application left open.
- **If it fails, its part stays** (`Kept::Part`), and every later run is refused with `Unfinished`. A failed `CREATE INDEX CONCURRENTLY` leaves an invalid index, which `\d note` in `psql` marks `INVALID`: `DROP INDEX note_due`, then `DELETE FROM keratine_migration WHERE version = 3`, then run again.
- **SQLite and libSQL refuse it**: their lock is the write transaction, so `run` fails with `MigrateError::List`, before any script of the list runs. Give them a script that runs in a transaction, as above, or an empty one, `.on("sqlite", "")`. `VACUUM` is run by hand there.

**A database that already has tables**, made by hand or with `CREATE TABLE IF NOT EXISTS` at startup: let the first migration be that same `CREATE TABLE IF NOT EXISTS`. It changes nothing there, is written down, and makes the table on a new database, as in `example-todo`. Later scripts go without `IF NOT EXISTS`.

**During a rollout the version before still runs**, on the schema that the new one has just changed, whichever way the scripts are started. So a script has to suit both:

- Add in one release: a table, or a column that is nullable or has a default, since the old version's `INSERT` doesn't name it. Name the columns in every `INSERT`, and read rows by name.
- Take away in a later one: drop or rename a column only when no running version uses it. A rename is a new column, code that writes both, a script that copies, and a drop a release later.
- Taking a release back starts the old program on the new schema, which works for the same scripts and for no others.
- A script that locks a large table stops the old version's statements too, as PostgreSQL's `CREATE INDEX` stops writes; make it with `CREATE INDEX CONCURRENTLY` in a script outside a transaction, as above.

**Where to run it:**

| | At startup, before the server listens | As a command of its own, before the rollout |
|---|---|---|
| How | `migrations().run(&db)?` in `main` | The same line behind an argument, such as `todo migrate`, in a Kubernetes or Cloud Run job |
| Suits | A small application, whose scripts take seconds | Scripts that take long, many instances, or a program whose own role may not change tables |
| When it fails | The new instance exits, and the old ones go on serving | The rollout doesn't start |
| Mind | Instances wait for the one that migrates, so a startup probe that gives up sooner kills them, on MySQL perhaps halfway through a script; a program that starts with no database reachable doesn't start | Deploying without the command leaves the new version on the old schema, which its first statement finds out, unless the program asks `pending` at its start |

**A program that a command migrates asks at its start whether that has run**, and doesn't serve if it hasn't:

```rust
use std::error::Error;
use std::io::Write;

fn main() {
    if let Err(cause) = serve() {
        let _ = writeln!(std::io::stderr(), "cannot start: {}", cause);
        std::process::exit(1);
    }
}

fn serve() -> Result<(), Box<dyn Error>> {
    let db = open(&std::env::var("DATABASE_URL")?)?;
    let pending: Vec<i64> = migrations().pending(&db)?;      // Result<_, MigrateError>
    if !pending.is_empty() {
        return Err(format!("migrations {:?} haven't run on this database; run `todo migrate` first", pending).into());
    }
    // build the App over db, and start it
    Ok(())
}
```

- `pending` gives the versions that `run` would run now, and `run`'s errors for a list that doesn't fit what ran: `List`, `Changed`, `Missing`, `OutOfOrder` and `Unfinished`. Versions above the list's last are ignored, so the version before still starts.
- It changes nothing, makes no table and takes no lock. The role in the URL needs `SELECT` on `keratine_migration` alone, as for `run` when nothing is left to run. Grant it once the first migration has made the table.
- In a rollout, a new version that starts before its migration has run exits with status 1 and never listens. Its startup probe never passes, so Kubernetes starts it again, with a growing pause, and Cloud Run fails the new revision, while the old version goes on serving. Once the command has run, the next start passes.
- While the command is running, `pending` still names the script, or says `Unfinished` where the script has committed on the way, as on MySQL; the program exits then too, and a later start passes.

- `read_timeout` in the URL holds a script too, which the server may go on running after the caller has given up: give long scripts a URL without it.
- On libSQL it is 20 seconds unless the URL says otherwise, so a script that takes longer needs `?read_timeout=600`, or 0; without it the script fails and nothing of it is kept.
  Run such a script from one place: one of more than five seconds is undone if another instance waits.
- On SQLite `PRAGMA foreign_keys` does nothing inside a migration. A script that makes a table anew and drops the old one deletes the rows that refer to it with `ON DELETE CASCADE`, so run it on a pool of `SqliteOptions::file(path).setup("PRAGMA foreign_keys = OFF")`.
- In a test, `migrations().run(&SqliteOptions::memory().pool(1))` makes the schema.
