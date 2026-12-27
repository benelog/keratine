# Decisions: the drivers over the network

One part of the decisions; `notes/decisions.md` lists the others.
What they share with SQLite's is in `drivers.md`, and SQLite's SQL, which libSQL takes too, in `sqlite.md`.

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
- **The limit is for how long the server takes nothing,** and begins again whenever it takes some, so a large statement over a slow network may take longer in all.
  Both halves wait in slices of a tenth of the limit, a second at most, and try again after each, so a server that takes nothing is given up a slice or two late: `stalls.md` ("A write under a limit: `Stall` (#233)") says why.
  The blocking half does so in `Socket::write_all`, and the one on a reactor by `kera_async::TcpStream::write`.
- **Until #233 a server that took a little at a time was given up too.**
  The blocking half sent parts of 64 KiB, each with the whole limit, and took a short one after the limit's length for the timeout, since Linux gives a write that ran out of time after a part had gone as a short one and no error, and the next waits as long again.
  But a part whose rest waits for Linux's wake, which comes only once a third of the buffer is free, is short however much the server took, and the half on a reactor waited for that wake alone.
- **After a failed write the driver writes nothing more,** and each later statement gets the first one's error at once.
  With that check taken out, a second statement went out into the middle of the first one's parameter, as the kernel had found room for it by then, and was waited for as a silent server's; what the driver sends as it closes, COM_STMT_CLOSE and COM_QUIT or Terminate, would do the same.
  The pool refuses such a statement too (#107), so this is for the close, and for a connection without a pool.
  Over TLS a record that is half written can't be taken up again either, and `kera-tls` fails its stream by itself.
- **A statement whose write ran out is not run,** since the server never gets the whole of it, so the message doesn't say that it may still finish.
  What went before it on the connection may have run: on MySQL, the rows of an `execute_many` outside a transaction that had their answers.
- **Without `read_timeout` nothing changed:** a write waits for as long as the kernel does.

The tests send a parameter of 40 MiB, past the 4 MiB and 32 MiB that Linux lets the two sockets hold, to a server that reads nothing, in plain TCP and over TLS, and a login of that size.
Those of `keratine-db-wire` have a server that takes a little at a time for longer than the limit, which gets all of 14 MiB over both halves (#233).

### The message says which limit ran out (#162)

Linux reports a socket's timeout as `Resource temporarily unavailable (os error 11)`, and both drivers passed that on, so a log said neither that a limit had run out nor which setting to change.
The message is now `the PostgreSQL server sent nothing for 30 s (read_timeout), and may still finish the statement`, and the kind is still `Connection`, by which the pool closes the connection.

- **One socket has four limits in turn, so it carries the one in force.**
  `connect_timeout` holds until the login is over, `read_timeout` from then on, and the pool's check of a resting connection sets its own for one round trip.
  The fourth is what was left of `acquire_timeout`, where the pool opens a connection in place of a dead one: naming `connect_timeout` there would give a length that nobody had set.
  `keratine_db::Limit` has the four, and a driver sets one where it used to set a bare duration.
- **`Wire` in `keratine-db-wire` does it for both drivers,** since the rule was the same text in each, and a third driver would have to find it out again; it takes the server's name for its messages and knows no database.
  The blocking `Socket` under it is private; it was a public type of `keratine-db` until #219, where a program with SQLite or libSQL alone had it and used it for nothing.
  `Limit` stayed in `keratine-db`, since `Connect::connect_within` and `Connection::is_alive` are where two of the four come from, and the drivers name them all by it.
- **The message is made where the `Wire` reads and writes, for both of its kinds** (#223).
  The error of a socket's wait, on a thread or on a reactor, knows no server, and where it says that time ran out, `send` and `receive` put `Limit::took_nothing` or `Limit::sent_nothing` of the limit in force in its place.
  TLS runs beside the socket, on the bytes that `receive` gives it, so no error of its own can take the message's place, and a handshake that runs out has it behind `the TLS handshake with the MySQL server failed: `.
  Until #223 the blocking `Socket` made the message itself and kept a copy, from when TLS lay over it and gave `no whole TLS record has come yet` in its stead.
- **What says that time ran out differs between the two kinds.**
  On the blocking socket it is any error of the kind `WouldBlock` or `TimedOut` while a limit is in force, so the kernel's own `ETIMEDOUT`, for a peer that it has given up, is told as the limit too.
  On a reactor it is `kera_async::ran_out`, which tells the two apart.
- **That the server may still finish the statement is in the message,** and only in `read_timeout`'s, since it is what someone who reads the log has to know before running the statement again, and the documentation is a step further away.
- **`cannot connect to …: connection timed out`** is left as it was: it comes from connecting, says what happened, and names no error number.

## A CA's file is read once, until it changes (#218)

Both drivers read the file that `sslrootcert` or `tls_ca` names, or the system's bundle, and parsed every certificate in it at each login over TLS, on the thread that logged in, which in an async handler is a worker of the server.
Now `CaFile`, which is in `kera-tls` since #229, reads it at the first login that needs it and keeps what it read, and the options' clones share it, a pool's among them.
At each later login it asks the file system for the file's device, inode, size and times, and reads it again if one of them is another.

**A file that is replaced while the program runs is seen by the next login, as it was before.**
That holds for a CA that is added to the file and for one that is taken out, and a login after a file has gone or gone wrong is refused until there is a good one again.
Connections that are open stay so, as they did, since the certificate was checked when they were made.

- *Reading it again when a login is refused for an unknown issuer* was rejected: it finds a CA that was added and never one that was taken out, so a CA whose key had leaked would be trusted until a restart, which is the rotation that matters most.
  It would also need a second connection for the login, and whoever answers with a certificate of their own could have the file read each time.
- *A restart*, said in the documentation, was rejected for the same reason: an operator who rotates a CA has the next login take it today, and a pool that opens its next connection an hour later would be the first to tell them otherwise.
- *Keeping the old certificates while the new file can't be read* was rejected: it hides a mistake until the next restart, and trusts by a file that isn't there.
  A file that is written in place can be met half written, as before; a rename puts it there whole.
- *Looking only every so many seconds* was rejected, since asking the file system is one system call beside a handshake, and a test or an operator would have to know the number.

The time of the inode's last change is among what is compared because a program can't set it, so `cp -p`, or a tool that gives each file the same time, is noticed.
A symbolic link is followed, so a Kubernetes secret that is mounted as a volume, whose link moves to another directory, is another file.
What was opened is what the marks are of, taken before the first byte is read, so a file that is written to or replaced during the read is read again at the next login.
What is missed is a file written twice, in place, to the same length and within one tick of the clock that Linux stamps files by, with a login between the two.

**It is read at the first login, and not as the options are made.**

- `PostgresOptions::ssl_root_cert` and `MySqlOptions::tls_ca_file` give the options back and have no error to give, so only a URL's file could have been found wrong early, and the same mistake would show at two different times.
- `sslmode=prefer` and `tls=preferred` never need the file where the server has no TLS, and options may be made and not used, so an early read refuses programs that work.
- A read at startup doesn't settle it either, since each login looks again.
- So a wrong file is found where a wrong password or host is, at the first connection, and a program that wants to stop at startup for any of them runs a statement there, as one that migrates its schema does.

libSQL's `tls_ca` is looked at as the URL is read, and followed from then on by the HTTP client under the driver; "A file of certificates to trust, followed by whoever connects (#229)" in `certificates.md` says why it differs.

`CaFile` was in `keratine-db-wire` at first, since its errors were a `DbError`'s and nobody else used it; #229 gave it the HTTP client, libSQL's driver and `kera-otlp` as users, and moved it beside `TrustAnchors`.
`anchors_of` in `keratine-db-wire` is what is left there: it makes the `DbError` of kind `Connection`, for both drivers and a third.

Its lock is held while the file is read, so callers that come at once read it once and the rest wait for the one that does, for about what each of them would have taken; no future waits while it is held.
It is dialect code, proved memory safe with no contract; that a changed file is seen is shown by tests, each of which was seen to fail:

| Planted | Fails |
|---|---|
| The file is never looked at again | `a_ca_file_is_read_again_once_it_has_changed` in `kera-tls`, and `the_next_login_sees_a_ca_file_that_was_replaced` in both drivers |
| It is read at each login | `a_ca_file_is_read_once_by_all_who_share_it`, and `many_logins_over_tls_read_the_ca_file_once` in both drivers |
| The time of the inode's change is left out | `a_ca_file_with_its_old_size_and_time_is_still_told_apart` |
| A file that has gone leaves the last one in force | `a_ca_file_that_cannot_be_used_is_an_error_until_it_can`, and `the_next_login_sees_a_ca_file_that_was_replaced` in both drivers |
| A clone reads for itself | `a_ca_file_is_read_once_by_all_who_share_it`, and `many_logins_over_tls_read_the_ca_file_once` in both drivers |
| A driver reads the file past its options | `many_logins_over_tls_read_the_ca_file_once` in both drivers |

## MySQL details

- **What a connection sends and reads is written once, as `async fn`s in `session.rs`, for the plain half and the async one** (#209).
  "The MySQL driver's async half (#209)" in `async-drivers.md` has what it took and what it cost.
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
- **A lock by name is `GET_LOCK(name, 0)`** (#184, "A lock by name (#184)" in `drivers.md`), which belongs to the session: no `COMMIT` ends it, so it outlives the ones that each schema change makes.
  MySQL's names are the whole server's and at most 64 characters, so the driver sends `keratine_` and 40 hex digits of the SHA-256 of the URL's database and the name; two applications on one server don't wait for each other.
  The database is the URL's and not `DATABASE()`, which a script changes with `USE`, and its case is left out, since a server may take a name in either.
  The lock is one server's: behind a proxy that spreads sessions over several primaries, as Galera or group replication may have, two sessions can each hold it.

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
- **A lock by name is `pg_try_advisory_lock(key)`** (#184, "A lock by name (#184)" in `drivers.md`), the session's and not the transaction's, so a `ROLLBACK` in the work doesn't let it go.
  The key is the first eight bytes of the name's SHA-256: PostgreSQL's own `hashtext` was rejected, since it has 32 bits and its documentation doesn't mention it.
  The locks are the database's own, so the database isn't in the key.
  A proxy that gives each transaction another session, as PgBouncer does with `pool_mode=transaction`, breaks it, since the lock stays with a session that another client gets; a migration goes to the server itself.
  `pg_advisory_xact_lock`, which such a proxy allows, was rejected: it would hold one transaction over all of the work.
- **What a connection sends and reads is written once, as `async fn`s in `session.rs`, for the plain half and the async one** (#208).
  The plain half polls each once, over a socket that blocks; "The PostgreSQL driver's async half (#208)" in `async-drivers.md` has the reasons and what it cost.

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
  A 403 for a right that the token lacks closes the stream too, and is a `Statement` error (#197); "A right that is missing (#197)" in `drivers.md` has every HTTP status with its kind.
- **Hrana 3, for `get_autocommit`** (#125).
  A failed `INSERT OR ROLLBACK` rolls the whole transaction back and says only that a constraint was broken, so over Hrana 2 the driver ran a closure's next statements on a stream in autocommit, each committed by itself.
  Each pipeline inside a transaction now ends with `get_autocommit`, so its answer comes with the statement's and costs no exchange, and `in_transaction` says what the server last said; once it says that no transaction is open, the driver refuses what follows, as after `TRANSACTION_TIMEOUT`, and `commit` fails.
  It covers a batch, a script and a savepoint's statements alike, since all of them go through `send`, and a COMMIT that a closure ran itself.
  A reply without the answer ends the transaction with `Connection`, since the next statement might run outside it.
- **A server that speaks only Hrana 2 is refused, with no way back.**
  `sqld` 0.24.33 refuses `get_autocommit` over `/v2/pipeline`, "only supported in protocol version hrana3 and higher", so a driver that fell back would lose the check in silence; a 404 from `/v3/pipeline` gives an error that names Hrana 3 instead.
  Turso's service was not asked: its HTTP reference documents `/v2/pipeline` alone, but its own clients, the JavaScript driver in `serverless/javascript` of `tursodatabase/turso` and the Rust crate `libsql` 0.10.0, send to `/v3/pipeline`, the first with `get_autocommit` in its pipelines (read on 22 December 2026).
- **`execute_many` is a `batch` request for up to a thousand rows,** whose every step runs only if the one before it succeeded, so it stops at the first error and keeps the rows before it, as SQLite's does.
  Several `execute` requests in one pipeline were rejected, since the server runs every request of a pipeline even after one fails.
  Each step commits by itself outside a transaction, so 2,500 rows took 3.4 to 4.6 s against 76 to 88 ms inside one (`notes/load.md`); a job that writes many rows runs its batch in `transaction`.
  How many rows a request has outside one is "A batch that outlasts the wait for its answer (#225)" below.
- **Values.**
  An integer travels as text both ways, since a JSON number may be a double elsewhere, and a blob as base64 by `kera-rsa`, which the server writes without padding and reads with it.
  A NaN goes as NULL, as SQLite binds it, and an infinite float is refused with `Usage`, since JSON has no number for it.
- **The token is a password.**
  It comes as `?authToken=`, as libSQL's own clients read it, or through `auth_token`, and goes as `Authorization: Bearer` only over TLS or to this machine; `Debug` leaves it out.
  A `base_url` that the server names for a stream is followed only within TLS, if the URL was `https://`, so that the token never leaves it.
  `tls_ca=PATH` trusts a private CA in place of the system's bundle, as the other drivers' option does.
- **The write transaction is its lock by name** (#184, "A lock by name (#184)" in `drivers.md`), since the server has no advisory lock: `lock` sends `BEGIN IMMEDIATE`, on a stream that the pool commits.
  This is what `sqld` 0.24.33 did on 25 December 2026, with one stream holding the transaction and another asking for it:
  - The one that asked waited until the holder had had it for 5 seconds, and then got it; it got it at once if the holder had had it for longer than that.
  - The holder's next statement failed with `TRANSACTION_TIMEOUT`, and nothing that it had run was kept, a schema change included.
    A single statement of 8.6 seconds was not cut and reported success, but its transaction was over and its row gone, which the driver sees from `get_autocommit` in the same reply.
  - A holder that nobody waited for kept it for 7 seconds, with a statement each second, and could commit.
  So two never run the same work and none is half done, which is what the lock is for, and the driver takes it rather than refuse.
  But the server and not the caller's limit decides how long the wait is, and work of more than 5 seconds is undone if somebody waits: a long migration there is run by one program alone.
  A lock row with a time it expires at was rejected, since a holder that is slow and not dead would be taken for dead.

## A batch that outlasts the wait for its answer (#225)

libSQL's server answers a `batch` once all its steps are done, and the driver's client waits 20 seconds for the head of an answer.
Outside a transaction each step is a commit, so a thousand rows took 1.2, 10.6 and 12.9 s in three runs on a disk that other builds loaded, and at times more than 20 s: a batch that was going well failed with `Connection`, and nothing said how many of its rows were kept.

**The requests are sized by the time that the last one took.**
Outside a transaction the first request has 100 rows, or fewer with a shorter wait than the default ("The first request, by the wait (#231)" below), and each one after it as many as take the server a tenth of the wait, 2 s, at the speed of the one before: ten times as many as before at most, a thousand at most, and one at least (`next_rows` in `keratine-libsql/src/session.rs`).
A server may so become ten times slower from one request to the next, and the first request passes at up to 200 ms a row, where a thousand rows failed at 20 ms.
Every row still commits by itself, so nothing else changes: the rows before an error are kept, those after it are not run, and other writers get in between.
A quick server gets 2,500 rows in four requests, where it got them in three, and a batch of up to a hundred in one.
In a transaction a request keeps its thousand: the server commits once, a thousand rows took it 17 to 56 ms on the same loaded disk, and each round trip more would hold the write lock longer.

What was rejected:

- *A smaller number of rows for every request*, such as 100, which is the smallest change.
  It is a round trip for each hundred rows however quick the server is, so 98,000 rows at 100 ms to the server would spend 98 s on the way, where about a hundred requests spend 10 s; and it fails at 200 ms a row all through, where the measured size goes down to one row.
- *A transaction around each request's rows*, `BEGIN`, the rows and a `COMMIT` that runs whatever became of them.
  It is by far the quickest, and `sqld` does take a COMMIT among a batch's steps, with a condition of `not is_autocommit`: after a duplicate it committed the two rows before it, as wanted.
  But it isn't the same as rows that commit by themselves.
  An `INSERT OR ROLLBACK`, or a trigger's `RAISE(ROLLBACK)`, took the rows before it along, and none was kept where two are now; a deferred foreign key was refused at the COMMIT, with none kept and nothing to say which row it was, and would pass if a later row mended it.
  Each of these would need its rows run again the old way.
  It would hold the write lock for all of a request, which the server takes away after five seconds if another writer waits, so that a batch that passes today would fail with `Concurrency`; and rows that are slow by themselves, not by their commit, would outlast the wait all the same.
  Whoever wants this has it by one word, `transaction`.
- *An option for how long to wait.*
  It helps whoever knows to set it, and a longer wait for everything is a longer wait for a server that has gone silent, by a worker of the web server.
- *The documentation alone*, since the batch does nothing wrong that its caller could see.

**What the server does with a batch whose client has gone**, by `sqld` 0.24.33 on 27 December 2026, over connections closed 0.4 to 0.7 s after the request:

| The batch | What was kept |
|---|---|
| 1,000 plain INSERTs, gone at 0.05 to 0.6 s, six times | All 1,000: the server went on for seconds to the last row |
| 150 or 1,000 INSERTs that each compute for 1 to 20 ms, five times | 19 to 171 rows, and no more later: the server ended the statement that was computing, and the steps after it didn't run |

So after an answer that is lost nothing is known of that request's rows, not even that the server is done with them, and asking for a count right after would mislead.

**What the error says**, outside a transaction, behind the server's or the client's own message and with its kind:

- A row that failed: `(150 of the 300 rows of this execute_many are done and kept; the one after them failed, and no other was run)`, so it was the 151st.
- A request that was refused whole, with 401 or 403, one that didn't reach the server, or a value that can't be sent: `(100 of the 300 rows of this execute_many are done and kept, and none after them was run)`.
- Anything else, such as an answer that didn't come in time: `(100 of the 2500 rows of this execute_many are done and kept; of the 1000 after them the server may have run any number, and may go on)`.
  Smaller requests make that doubt smaller too.

In a transaction the error stays as it was, since what was done stays or goes with the transaction.
A number to read by code, on `DbError`, was left out: no caller has asked for it, and it would be a promise for every driver.

A float that is infinite can't be sent, and used to end the batch with the rows before it in the same request not run; now they are run first, as `execute_many` says of the rows before an error, since where a request ends is the driver's own affair.

**What the tests say**, over both halves: a made server that takes 3 ms a row, with a client that waits 2 s, takes 1,000 rows, which failed before; a batch goes from a hundred rows to more, and by thousands in a transaction; an error in the second request keeps 150 rows and says so; and a lost answer names what isn't known.
Seven bugs were planted, one at a time with the crate unproved, and a test refused each: a thousand rows always, growth that doesn't look at the time, no growth, a hundred in a transaction, a lost answer taken for none run, a refusal taken for unknown, and the rows before an error left out of the count.
Against `sqld`, 1,000 rows of an INSERT that computes for about 20 ms, at a load average of over 70 on 8 processors, failed after 20.5 s with 382 kept when all went in one request, and passed in 48.7 s with the requests sized.
In the live check, at a load average of up to 131, 2,500 plain rows took 55.5 s, 22 ms each, and passed too.

**What was left:** one statement that takes more than 20 s, by itself or as one row of a batch; "A `read_timeout` for libSQL (#228)" below is for that.

## An answer that doesn't come (#227)

Every failure of an HTTP exchange that wasn't an answer said `cannot reach the libSQL server at …: …`, also `…: timed out waiting for the response's head` of a statement that the server had and may have run, which reads like leave to run it again.
Now the error says that the server wasn't reached only where it had nothing to run, and otherwise what happened and what is known of the work; its kind is `Connection` either way, by which the pool closes the connection.

**The two are told apart by the `ClientError`** (`is_unsent` in `keratine-libsql/src/session.rs`), and `execute_many`'s `none after them was run` goes by the same function.

- *Not sent:* `Connect`, `TimedOut(Phase::Connect)` and `Tls`, since a request goes only over a connection whose handshake is over; a request that couldn't be made; and an HTTP/2 stream that the server refused, which by RFC 9113 (8.7) it didn't act on.
- *Sent, or partly:* every other one.
  A write that ran out of time over HTTP/1.1 never gave the server the whole of the request, but over HTTP/2 the client fails the connection for all of its requests, some of which had gone, and doesn't say which, so nothing is claimed of it.

**What happened** names the server and the wait, as `read_timeout`'s message does for the other two ("The message says which limit ran out (#162)" above): `the libSQL server at http://db:8080 gave no answer within 20 s (read_timeout)`, `didn't finish its answer within …`, `took nothing more for …`, or, for a connection that ended or an answer that breaks HTTP or the client's limits, `gave no answer that could be read (the server closed the connection before it answered)`.

**What is known of the work** depends on what was asked, so each exchange carries it (`Work`):

| What was sent | What follows |
|---|---|
| A statement by itself | `, and may have run the statement or may still finish it` |
| A script by itself | `, and may have run the script or a part of it, or may still finish it` |
| Rows of `execute_many` outside a transaction | Nothing but #225's count of the rows, which says it already |
| `BEGIN`, or the lock's | `, and has run nothing in the transaction that was to begin` |
| A statement in a transaction | `, and rolls back the transaction that this was in` |
| A script or a `COMMIT` of the caller's own in one | The same with `, unless this has ended it itself` |
| The transaction's `COMMIT` | `, and may have committed the transaction or may still do so, or else rolls it back` |
| Its `ROLLBACK` | `, and rolls the transaction back in any case` |

In a transaction the lost answer had the stream's next baton, so nobody can name the stream again, and the server rolls back what it held once the stream has rested for ten seconds or another writer has waited for five.
The statements refused after that said that the server *had rolled it back*, which was wrong after a `COMMIT` that the caller had sent itself, so they say now that it `rolls back what wasn't committed`.

One sentence that fits every case was rejected: `may have run` in a transaction would have its reader look for rows that can't be there, and `is rolled back` after a lost `COMMIT` would have them written twice.

**What the tests say**, over both halves: each of the ten kinds of work against a server that isn't there, one that closes the connection in place of an answer, one that is silent and one that stops in the middle of its answer, with a client that waits 2 s, and the whole message of each.
Four bugs were planted, one at a time with the crate unproved, and a test refused each: a wait for an answer that is counted as not sent, a transaction that is forgotten, a `COMMIT` taken for a statement, and rows that are spoken of twice.

## A `read_timeout` for libSQL (#228)

The driver waited 20 s for an answer and nothing could change that, so an index on a large table, a long migration or a report failed though the server went on with it, and an application that would rather give up sooner couldn't say so.
Now `read_timeout=SECONDS` in the URL and `LibsqlOptions::read_timeout` set the wait.

- **It has the name of the other two drivers' option, and means nearly the same.**
  It bounds the wait for the answer to begin, the time until the whole of it is there, and each wait for the server to take more of a large request, which is what `read_timeout` came to bound there too (#163), so `ClientConfig`'s `head_timeout`, `body_timeout` and `write_timeout` are one number.
  What differs is the body: `keratine-client` gives the whole of it one limit, where the others hold each read to theirs, so a result that keeps coming can fail here.
  Such a result has 16 MiB at most, and whoever has one that takes longer sets a longer wait.
  `connect_timeout` stays at 5 s, with no option, as before.
- **The default stays 20 s,** where the other two have none.
  Somebody who relies on it has a server that goes silent give its workers back, and taking it away would be found out by the first failover.
  A write was held to the client's own 30 s until now, which no document said, and has the same 20 s.
- **0 waits for ever, as it does there.**
  The client has no such setting, so it is 4,294,967,295 seconds, 136 years, the most that the URL takes; a longer `Duration` is cut to that, since adding it to the clock would panic.
- **It is read before and behind `authToken`.**
  A `&` ends the token, as it did for `tls_ca`; only an option that the driver doesn't have is refused behind it without its name, since it may be the rest of a token (#160).
- **A wrong value is refused as the others refuse one:** `read_timeout in a libSQL URL is a number of seconds`, which doesn't quote it.
- **The options make a new HTTP client when it is set,** since clones share one and its configuration can't change under those that use it.
  A clone from before keeps its wait and its connections, so a program can have a pool with a long wait for its reports beside the one for its requests.
- **A longer wait makes the requests of `execute_many` no larger** (`rows_time`).
  A tenth of 600 s would be a minute's rows in one request, which saves nothing but round trips that are lost in two seconds of work, and leaves a minute's rows in doubt if the answer is lost.
  A shorter wait makes them smaller, a tenth of it, and the first request too ("The first request, by the wait (#231)" below).
- **A transaction gets no longer by it.**
  The server ends one that has held the write lock for five seconds once another writer waits, whatever the client would wait for.
  While nobody waits it lets it be.
- **A long migration needs it,** since `keratine-migrate` runs each script in the lock's write transaction by one request.

On `sqld` 0.24.33 on 27 December 2026, with an INSERT that computes for half a minute and nobody else writing:

| | By default | With `read_timeout=600` |
|---|---|---|
| The INSERT by itself | Failed after 20.5 s, and its row didn't come later | Passed after 34.4 s |
| A script under the lock: a table, the INSERT and an index | Failed after 20.5 s, with nothing of it kept | Passed after 31.6 s, with all of it kept |

What was rejected:

- *No limit by default*, as the others have it, for the reason above.
- *An option for a statement*, since `keratine_db`'s calls have no place for one, and two pools do it.
- *`statement_timeout` or another name*, since the server isn't told and may go on.

**What the tests say**, over both halves: a statement that the server answers after 3 s fails after 2 with `read_timeout=2` in the URL, and passes with 60 and with 0; a request that is larger than the sockets hold is given up, by both halves well before twice the wait (#230), if the server reads none of it; and a batch with a wait of 600 s has requests of two seconds.
Five bugs were planted, one at a time with the crate unproved, and a test refused each: rows by a tenth of any wait, the trusted certificates left out of the new client, a write that keeps the client's limit, a head that keeps its 20 s, and a zero that is no time at all.

## The first request, by the wait (#231)

Outside a transaction each request of `execute_many` is sized by the time that the one before took (#225), and the first has none before it.
It had 100 rows whatever the wait was, so with `read_timeout=2` a batch failed at its first request once a row took 20 ms, where the default passed it at 200.

**The first request has a row for each 200 ms of the wait**, a hundred at most and one at least (`first_rows` in `keratine-libsql/src/session.rs`).
That is what the default comes to, 100 rows in 20 s, so the default is as it was, and a batch now begins at up to 200 ms a row with any wait: 10 rows with 2 s, 5 with 1 s.
Below 200 ms one row goes, which can take longer than the wait all the same.

- **A quick server pays a round trip or two for a short wait.**
  The later requests grow by ten times at most, so with 2 s a batch goes as 10, 100 and then up to 1,000 rows, one request more than by default, and with 1 s as 5, 50, 500 and 1,000.
  Only who has set a short wait pays it.
- **A longer wait leaves the first request at its hundred,** as #228 decided for the later ones: more rows would only leave more in doubt if the answer is lost.

What was rejected:

- *A smaller first request for everybody*, such as 10 rows.
  A batch of 11 to 100 rows would take two requests where it takes one, for a wait that few set; and 10 rows are too many still for a wait of a second at 200 ms a row.
- *Fewer rows by default too*, for the disk of #225 on which twenty rows once took 16.7 s.
  At 22 ms a row, which was that disk's usual speed under load, a hundred take 2.2 s of the 20.
  A stall of many seconds is no speed: it can hit one row as well as twenty, and no size of the first request helps against it.
- *One row first, as a measure*, with any wait: a round trip for each batch, and the time of one row says little about the next hundred.

**In a transaction a request keeps its thousand rows, however short the wait.**
They share one commit, so what a disk takes for it counts once, and a thousand plain rows took 17 to 56 ms on a loaded one (#225), where the shortest wait that a URL can set is a second.
Fewer in a request would be more round trips with the write lock held.
What can outlast a short wait there is a statement that is slow by itself, from a millisecond a row with a wait of 1 s: the batch fails, but nothing of it is kept or in doubt, since the transaction is rolled back, and it passes with a longer wait.

**What is left:** one row that takes longer than the wait fails in either case, for which `read_timeout` has to be longer than the slowest row takes.

**What the tests say**, over both halves: with a wait of 2 s, a server that takes 40 ms for each row gets 10 rows first, and all of 110 whose first hundred would have taken 4 s; and the first request has 100 rows by default, with 600 s and with no limit.
Four bugs were planted, one at a time with the crate unproved, and refused in each half: a hundred rows with any wait, ten with any wait, more than a hundred with a longer one, and none with a wait below 200 ms, which only the test of `first_rows` itself sees.
The live check has a batch of 120 rows that each compute for about 27 ms, with a wait of 2 s, and it passed against `sqld` 0.24.33 on 27 December 2026, in 3.1 to 4.1 s; a transaction of 1,500 plain rows passed with that wait too.
