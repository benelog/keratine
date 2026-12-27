# The drivers' async halves

One part of the decisions; `notes/decisions.md` lists the others.
"`keratine-db`'s async half (#207)" in `async.md` has the pool and the traits that these implement, and "The HTTP client's futures (#210)" there what libSQL's is built on.

## The PostgreSQL driver's async half (#208)

`PostgresOptions` is an `AsyncConnect`, so `drivers.open_async(&url, &reactor, config)` gives an `AsyncDatabase` over PostgreSQL from the URL that `open` takes.
Every option means the same, every way to log in and every `sslmode` works, and the messages of the errors are the same words.

### One sequence, in `async fn`s, for both halves

What a connection sends and what it takes for the answer, from the login to a batch with a lost statement, is in `session.rs` once, as `async fn`s over a `Wire`.
`Wire` (`keratine-db-wire`) is the connection to the server, over TCP or TLS, and there are two kinds of it, which the type doesn't tell apart:

- One that was connected with a reactor waits on it, and holds no thread.
- One that was connected without has a socket that blocks, and waits inside the poll.
  So every future over it is ready at its first poll, and `now` takes its result out: it polls once, with a waker that does nothing.

`PostgresConnection` is then a line for each method, `now(self.session.query(sql, params))`, and `AsyncPostgresConnection` the same with `Box::pin`.

An `async fn` is a state machine that says where it waits, which the compiler writes, so this is what the issue asked for with the sequence still written as a sequence.

- *A state machine by hand*, which gives bytes to send and is fed what came, as `kera_tls::ClientConnection` is, was rejected: each local that lives over a wait, such as the names to close and the outcome so far, would be a field of an enum's variant, and each loop around a wait a transition.
  It suits TLS, whose records come in an order that the peer chooses; here the driver knows what comes next.
- *Two copies*, one that blocks and one that awaits, would have had the login, the batch, #112's COPY and the kept statements that the server lost in each, about 600 lines.
- *`block_on` for the plain half* was left for the reason that #207 gives in `async.md` ("Two databases, each with a pool"): every plain program would pay for a reactor's thread and two switches a query.
- *A `Wire` trait with a type for each kind*, which would have the compiler refuse a plain call that waits, was left without a trial: what it rules out is a bug that `now` reports, and the two kinds differ in a few `match`es in `wire.rs` alone.

**What it cost.**

- The driver's connection was 1,135 lines in `connection.rs` and `channel.rs`, and is 1,260 with both halves, of which 175 are the methods of the two; `Wire` has 346 more, which MySQL's half shares.
- `live_check`, which calls both halves, took 1.62 MB before and 2.01 MB as soon as the options could open an async connection, still calling the plain half alone; so a program that uses `PostgresOptions` links the async half, whether it calls it or not.
- A plain call makes a future and polls it once, on the stack and with no allocation, and each message read is a call through a few more of them.
  It wasn't measured; it stands beside a round trip to the server.
- The rows' destination is a trait, `Rows`, and no longer an enum, since a plain `query_each`'s callback needn't be `Send` and the async one's future has to be; so `run` and `read` are compiled for each kind of it.
- `now` gives an error if a future waits for something else than its socket, where a call that blocks couldn't have: a driver that awaits a timer in its shared part has that bug in the plain half alone, and only a test sees it.

### What `keratine-db-wire` has, and why it is a crate

MySQL's `packet.rs` has the same socket, TLS and failed writes as `channel.rs` had, so #209 put its packets over the same `Wire`.
It is no part of `keratine-db`, which would then bring TLS to a program with SQLite alone.

- **TLS is `ClientConnection` for both kinds**, where the plain half had `TlsStream`; so a handshake, an answer to a KeyUpdate and an alert go one way.
- **A write that began and didn't end refuses every later one**, whether it failed or was dropped, and `goodbye` then sends nothing.
  So a Terminate goes after a call that was dropped as it *read*, too, since all that was sent before it is whole; PostgreSQL then ends the session as one that was closed, and its log had no `unexpected EOF on client connection` after the live runs.
  A flag set around each call, as #207's notes had it, would leave that out.
- **`goodbye` on a reactor is one `try_write`**, since a drop can't wait.
- **The limits' messages come from `keratine_db::Limit`**, so both halves say `the PostgreSQL server sent nothing for 30 s (read_timeout), and may still finish the statement`.
- **A result whose bytes are there faster than they are read gives its thread back once in 256 KiB**, where 1 MB from a server on the same machine once came with a single wait.
  `kera_async::TcpStream::read` does it, so a `Wire` on a reactor has it, over TLS too, and one that blocks has a socket of its own and never does ("Bytes that are always there: a budget for reads (#215)" in `async.md`).
- **Reading a CA's file blocks** in both halves, since a local file has nothing that `epoll` could wait for: at the first login over TLS and at the first after the file has changed ("A CA's file is read once, until it changes (#218)" in `network-drivers.md`).
  The handshake and SCRAM's PBKDF2 hold their thread too, since they are work and no wait.

### A future dropped at a wait

The pool closes a connection whose call was dropped ("A future dropped halfway closes its connection" in `async.md`), so the driver has nothing to undo.
What the driver adds is that its last words don't go into the middle of a message, and that a login dropped halfway closes its socket, which the `Wire` in the future does by itself.

`a_statement_or_a_transaction_dropped_at_any_wait_leaves_no_connection_behind` drops a query, a script and a transaction at their first wait, the next at the second, and so on until one gets through, against a server that gives each answer in five pieces, in cleartext and over TLS.
It looks for the next caller's statement among all that the server saw, with a number that no other round has, and not at the last of it, which may be the goodbye of the connection dropped before, on a session of its own: with that noted 100 ms late, the test as it was failed 2 runs of 10 (#217).
After each, the pool holds no connection, the next statement gets its own row, and the server saw it come outside any transaction.
A login and a parameter of 40 MiB that the server doesn't take are dropped in the same way, and `live_check` does it with PostgreSQL 17.

### The checks run over both halves

`keratine-db/testing` has `Db`, a `Database` or an `AsyncDatabase` behind one set of calls that block, so `live_check` and the driver's tests are written once and run over each; it has `drop_at` as well, and MySQL's checks take both.
It is for checks alone: an async transaction's work runs in a `block_on` inside another, which holds the thread.

### What the proof says, and what the tests have to

`keratine-db-wire`, `keratine-postgres`, `keratine-db/testing` and their tests are proved memory safe, with no contract, no answer by hand, no `unproved` and no `axioms`; the first two passed on their first proved build.
That says nothing of what is sent or left unread, so bugs were planted, one at a time with the crates unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| A goodbye goes after a write that was dropped or failed, or a write under way isn't marked (two bugs) | `a_goodbye_goes_only_after_whole_messages` |
| A failed write is forgotten | `after_a_write_that_ran_out_a_connection_sends_nothing_more`, `a_wait_that_runs_out_names_its_limit_and_the_server` |
| The alert of a failed handshake isn't sent | `a_connection_that_cannot_be_made_says_why` |
| An end over TLS without close_notify isn't told to TLS | `the_servers_end_is_told_from_a_cut` |
| A read, or a write, on a reactor has no limit (two bugs) | `a_wait_that_runs_out_names_its_limit_and_the_server` and more, some of which wait for ever |
| The goodbye goes in clear over TLS | `a_goodbye_goes_only_after_whole_messages`, `a_login_dropped_at_any_wait_closes_what_it_opened` |
| Only the first 64 KiB of a write go over TLS | `bytes_go_both_ways_whole_and_in_order` and three more |
| The statements keep `connect_timeout` | `a_read_timeout_in_the_url_ends_the_wait_for_a_silent_server` and three more |
| The login ends before ReadyForQuery, or a query at CommandComplete (two bugs) | `a_statement_or_a_transaction_dropped_at_any_wait_leaves_no_connection_behind` and more |
| No transaction is said to be open | the same, `a_transaction_that_a_script_left_open_is_rolled_back_on_return` and two more |
| What an earlier read brought is lost at a wait | the same, `a_login_dropped_at_any_wait_closes_what_it_opened`, `statements_that_wait_hold_no_thread` |
| No Terminate | `a_login_dropped_at_any_wait_closes_what_it_opened` |
| `open_async` takes an `sslrootcert` with no TLS | `a_tls_option_with_no_tls_is_refused`, which ran over the plain half alone before |

The tests that run over both halves met the bugs in `session.rs` in either.
Every test of the two crates ran 10 times, eight harnesses at once, without a failure.

**Measured since:** the plain half takes about 2% more processor time a request than before it went through a future, and the async one 2 to 4 times as much as the plain for a query of well under a millisecond ("What async handlers gain, with a database and without (#213)" in `async.md`).

## The MySQL driver's async half (#209)

`MySqlOptions` is an `AsyncConnect`, so `drivers.open_async(&url, &reactor, config)` gives an `AsyncDatabase` over MySQL or MariaDB from the URL that `open` takes, by either scheme.
Every option means the same, every way to log in and every `tls` works, and the messages of the errors are the same words.

It is built as PostgreSQL's half is, above: `session.rs` has the sequence once, as `async fn`s over a `Wire`, `MySqlConnection` runs them with `now`, and `AsyncMySqlConnection` boxes them.
`packet.rs` has a `Wire` where it had a socket or a `TlsStream`, and still takes packets with the proved `frame.rt`; no `.rt` module changed.
What is MySQL's own:

- **An error doesn't say whether a transaction is open**, so `in_transaction` gives `None` after one that may have changed it, and `ask_in_transaction` sends the COM_PING whose OK says it.
  The plain half does both in one call, since it may wait there.
  Which errors surely change nothing is decided in `session.rs`, so both halves ask as often: the test that counts the pings has one list of commands for the two.
- **The statements that a connection keeps are closed in its goodbye**, a COM_STMT_CLOSE for each and COM_QUIT, now in one write and no longer in one each, since a drop on a reactor may try only once.
- **COMMIT, ROLLBACK and the savepoints are one COM_QUERY each**, so the async half overrides the trait's defaults as the plain one does: `execute_batch` would turn multi-statements on and off around each.
- **A read's buffer still grows with a large packet**, in place, so a read that was dropped leaves it as it is.
- **Whether a login goes over TLS is asked of the `Wire`**, and is no argument beside it any more, so the test that the password goes as it is, and that no key is taken, logs in over TLS, where it had said so on a plain socket.
- **Bytes behind the greeting are refused before the TLS handshake**, by the driver, which alone knows that the server has nothing to say there; a test sends some now.

**What it cost.**
`connection.rs` and `packet.rs` were 1,237 lines, and with both halves the four files are 1,388, of which 215 are the methods of the two.
`live_check` as it was, which calls the plain half alone, took 1.57 MB before and 1.80 MB with this driver, so a program that uses `MySqlOptions` links the async half, whether it calls it or not.

**A future that is dropped** leaves a connection that the pool closes, as over PostgreSQL.
`a_statement_or_a_transaction_dropped_at_any_wait_leaves_no_connection_behind` drops six things at their first wait, their second and so on: a query, a prepared statement, a cursor between its fetches, a script of two statements, a CALL that fails, whose pool then asks what is open, and a transaction, in cleartext and over TLS, against a server that answers in five pieces.
A login, with the question for `max_prepared_stmt_count` in it, and a statement of 40 MiB that the server doesn't take are dropped in the same way.
`live_check` drops a query, a cursor, a procedure that fails in its transaction and a transaction against MySQL 8.4 and MariaDB 11, and then reads the table `FOR UPDATE`, which would wait for a transaction that was still there.

**What the proof says, and what the tests have to.**
The driver, its tests and its live check are proved memory safe, with no new contract, no answer by hand, no `unproved` and no `axioms`; the driver and its tests passed on their first proved build.
The contracts of the four `.rt` modules hold as before ("What is proved about MySQL" in `proofs.md`).
Bugs were planted for the rest, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| No COM_QUIT | `a_login_dropped_at_any_wait_closes_what_it_opened` |
| The kept statements aren't closed at the end | `prepares_a_statement_used_twice_once`, `evicts_the_statement_used_longest_ago` |
| A script's later results are left unread | `a_transaction_that_a_script_left_open_is_rolled_back_on_return`, `a_statement_or_a_transaction_dropped_at_any_wait_leaves_no_connection_behind` |
| After an error the status before it is taken for the status still, or never is (two bugs) | `only_an_error_that_may_have_changed_the_transaction_asks_the_server`, `after_a_deadlock_the_transaction_runs_nothing_more` |
| The futures take a status that isn't known for no transaction | the same two |
| The futures can't ask what is open | the same two, and the one that drops at any wait |
| No transaction is said to be open | the same three and two more |
| A cursor stops after its first fetch | the one that drops at any wait |
| What an earlier read brought is lost at a wait | the two that drop, `statements_that_wait_hold_no_thread` and two more |
| Bytes behind the greeting are kept over the TLS handshake | `what_comes_before_the_tls_handshake_is_refused` |
| `tls=required` goes on in clear, the host is never checked, or always (three bugs) | `tls_is_used_as_the_option_says` |
| The login doesn't notice TLS | `over_tls_the_password_goes_as_it_is_and_no_key_is_taken` |
| An RSA key is taken unasked | the same, `a_key_that_was_not_asked_for_is_refused_before_the_password` |
| `open_async` takes a `tls_ca` with no TLS | `a_tls_option_with_no_tls_is_refused` |
| The statements keep `connect_timeout` | `a_read_timeout_in_the_url_ends_the_wait_for_a_silent_server` and three more |
| The check's limit stays for the statements | `a_check_leaves_the_statements_their_own_timeout` |

The tests that run over both halves met the bugs in `session.rs` in either.
Every test of the crate ran 10 times, eight harnesses at once, without a failure.

**Measured since:** as over PostgreSQL, about 2% more processor time for the plain half, and more than twice the plain's for the async one on a quick query ("What async handlers gain, with a database and without (#213)" in `async.md`).

## libSQL's async half (#211)

`LibsqlOptions` is an `AsyncConnect`, so `Drivers::open_async` and `LibsqlOptions::async_pool` give an `AsyncDatabase` over a libSQL server, with the plain half's URL, options, SQL, values and errors.
A clone of the options shares the HTTP client, so both halves may use the same kept connections.

**What is shared and what is written twice.**
`session.rs` has all that a connection knows of its stream: the baton, whether the transaction is still open, what goes into each request, what each answer means, the refusals of #197 and how a transaction ends.
It sends nothing: it makes an `Exchange`, and is given what came of sending it.
`connection.rs` and `async_connection.rs` send it, one by `Client::send` and the other by `send_async`, and have the few sequences of more than one exchange twice, such as an INSERT that is asked for its key again.
The tests of the driver's rules run over both, and the live check too: an adapter awaits each future where it is made, and stands behind a `Database`.

- *The plain half as `block_on` of the futures* was rejected, as for the client: a program with plain calls alone would start a reactor's thread.

**The baton goes with the request.**
From the moment that a request is made, the connection has no baton, and its transaction counts as lost until the answer has been read.
So after an exchange that was dropped, a statement can't run in the old transaction, nor in autocommit on a new stream, even if someone called the driver again; the pool doesn't.

**A transaction that was dropped needs a request of its own to end it**, where a statement outside a transaction needs none, since its own request closes the stream.
This is what `sqld` 0.24.33 did on 26 December 2026, with a transaction that held the write lock and another writer that asked for it right after:

| What was given up | What was sent | How long the next writer waited |
|---|---|---|
| A slow statement, while it ran | Nothing but the end of the HTTP connection | 5 ms: the server gives the stream up with the request |
| A quick statement, at once or up to 1 ms after it was sent | The same | 5 s in 20 of 24 runs, and 4 to 6 ms in the others |
| A quick statement whose answer had come and wasn't read | The same | 5 s in 8 of 8 |
| Such a statement, or a slow one | A close by the baton that it was sent with | The close is refused, `400 Received a baton that has already been used` |
| A transaction between two statements | Nothing | 5 s |
| The same | A close by its baton, and the end of the HTTP connection at once | 5 s in 14 of 25, and 3 to 10 ms in the others |

- **After an exchange that was dropped, there is nothing to name the stream by.**
  The new baton is in the answer that nobody read, and the old one is refused.
- **Between two statements the baton is there, but a drop can't wait.**
  A close that goes out and whose connection ends at once, as the client's dropped future does, is lost more often than not, since the server gives up a request whose client is gone.
  It would be a chance for the rarer case, where a handler waits for something else inside its write transaction, and nothing for the usual one.
- **What works is to finish the exchange that is under way and then roll back**, by something that outlives the handler's future.
  #211 had nothing that does, and left the transaction to the server; "A dropped transaction is ended by a thread (#216)" below has what does now.

**What the proof says**: the driver and its tests are memory safe, with no contract, no `unproved` and no `axioms`.
That a dropped future leaves no stream behind is the tests' to say, over a server of their own that keeps streams, batons and transactions as `sqld` does: a statement, a transaction with a savepoint and a batch, and a lock are dropped at their first wait, at their second, and so on, and a statement and a transaction that follow over the same pool have streams of their own.
Ten bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| A dropped exchange keeps the baton, or leaves the transaction open with no stream (two bugs) | `a_connection_whose_exchange_was_dropped_has_lost_its_transaction` |
| The futures always say that no transaction is open, or that one is (two bugs) | the tests that drop at each wait, `a_transaction_that_or_rollback_ended_refuses_what_follows` and more |
| The futures' COMMIT loses its error | the first and `a_transaction_that_the_server_ended_refuses_what_follows` and more |
| The futures' SELECT doesn't go again, or everything does (two bugs) | `only_a_select_goes_again_over_a_new_connection` |
| The futures' lock is a plain BEGIN | `a_lock_is_the_servers_write_transaction`, `a_lock_dropped_at_any_wait_commits_nothing_and_nothing_runs_under_it` |
| The futures don't ask for a key again | `an_insert_into_a_table_without_a_rowid_asks_for_the_key` and one more |
| The futures' batch stops after a thousand rows | `a_batch_goes_a_thousand_rows_at_a_time` |

The futures' own tests and the one of what goes again ran 25 times each beside other builds, at a load average of 23 to 38 on 8 processors, without a failure.
Two of them passed at first, the one that sends everything again and the last, and a test was sharpened and one written for them.

**Measured since:** it answers as many quick queries as a `Database`, since the server is the limit, for half as much processor time again ("What async handlers gain, with a database and without (#213)" in `async.md`).

## A dropped transaction is ended by a thread (#216)

A client that left in the middle of a write transaction on libSQL kept every other writer out for up to five seconds, as the table above shows.
Now the driver ends the transaction itself, and another writer has the lock within milliseconds.

**How it is built** (`endings.rs`).

- **The exchange is handed over as it is.**
  Each exchange of a transaction is a boxed future that owns its request and a clone of the client and of the reactor.
  If the call that waits for it is dropped, the future goes on in another place, with the `Session` that knows what its answer means, and then a ROLLBACK goes out by the new baton, with the stream's `close` in the same request.
- **Between two calls** the baton is there, so the connection's `Drop` hands over the session alone.
- **One thread of the driver's polls all that was handed over**, at the same time, so none waits behind another.
  It starts with the first and ends when none is left, as `kera-async`'s threads for names do, so a program that drops no transaction never has it.
  The drop itself takes a lock and may start a thread, and waits for nothing.
- **A COMMIT that is under way is finished too**, since its request ends the stream as well.
  So a transaction that is dropped in its COMMIT is now nearly always committed, where it was one or the other before.
  Every other exchange of a dropped transaction ends in a ROLLBACK, even one that hadn't been sent yet.
- **The answer has 500 ms**, after which the exchange is given up with its HTTP request, as every dropped one was before.
  A statement that is still running then ends with its stream, by the table's first row, so a slow one holds the lock for half a second longer than it did in place of for as long as it runs.
- **The ROLLBACK has five seconds**, after which the server has ended the transaction for whoever waits.
- **At most 100 are ended at once.**
  The pool gives a dropped connection's place back at once, so clients that leave faster than a slow server answers would otherwise pile up sockets; those past it are left to the server's limits.

**How it ends with the program.**
What was handed over takes 5.5 s at most, and then the thread ends and lets go of the reactor, whose own thread then ends too if it was the last.
Until then neither keeps the program from ending: `main`'s return ends every thread, and nothing waits for this one, neither `Server`'s stop nor a `Drop`.
A server of `keratine-core` with a handler inside such a transaction and a `stop_timeout` of 300 ms exited 406 ms after SIGTERM.
But the lock is then the server's to end, since the program was gone before the ROLLBACK was: the next writer waited for 3.6 s.
That is what a killed process leaves with the plain half too, and it concerns only the handlers that `stop_timeout` cuts.

**What `sqld` 0.24.33 did**, on 27 December 2026, on 8 processors at a load average of 30 to 50 from other builds:

| What was dropped | How long the next writer waited |
|---|---|
| A write transaction at each of its five waits, in the live check | 6 to 56 ms, for two writers one after the other |
| One in the middle of a statement that runs for seconds | 527 to 547 ms |
| A handler's, by a client that left while it waited for something else | 227 ms |
| About 7,000 small ones, after 0 to 15 ms each | A median of 5 to 22 ms in each of 28 runs, and over a second 19 times |

The server stalled by itself in those minutes: with nothing dropped, single writes took up to 2.0 s, and one of the 19, of 3.6 s, followed a dropped BEGIN that held no lock.
One was the driver's to answer for: the server had stalled, the exchange was given up at 500 ms, and the next writer waited for 5.5 s.
Two more, of 4.0 and 4.2 s, weren't explained.
So a server that answers a small statement in more than half a second can still keep a dropped transaction's lock.

**What was rejected**, with what each would have cost:

- *Leaving it to the server*: five seconds without a write for each client that leaves at the wrong moment, which one client can repeat.
- *A public `spawn` in `kera-async`*: it is this thread, with an API that every program sees, and that has to say who polls, how many may run, what a stop waits for and what a task that never ends does.
  One driver's need of about a hundred lines doesn't settle those; PostgreSQL's and MySQL's, to cancel a statement, may.
- *The server's workers*: a driver would have to know `keratine-core`, or `keratine-db` a hook for it, and a program under `block_on` has no workers.
- *The reactor's thread*, by a waker that polls: every other wait of the program is held up while it decrypts and parses an answer, which `kera-async` rules out for wakers.
- *Plain calls on a thread*: they can't take over an answer that a future has half read, and one silent server would hold up those behind it.
- *A thread for each dropped transaction* under `block_on`: less code, and as many as 100 threads for what one does.
- *The next caller of the pool*: it may be the writer that waits.
- *A `Drop` of the options that waits for the rest*, so that a stopping program leaves no lock: it could run on the reactor's thread, which the rest needs, and would hold a program's end up for a server that is silent.
- *Keeping the pool's place until the transaction is ended*, in place of the limit of 100: a change to `keratine-db` for one driver.

A script outside a transaction that opens one itself, `BEGIN; …; COMMIT` through `execute_batch`, is still given up with its request, as before.

**What the proof says**: as above, that all of it is memory safe, with no contract, no `unproved` and no `axioms`.
That a transaction is ended is the tests' to say.
Their server ends no stream by itself, and runs no request whose client is gone by then, as `sqld` doesn't; after a drop at each wait, every stream has to be closed.
Twelve bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| A dropped exchange isn't handed over | `a_transaction_dropped_at_any_wait_commits_nothing_and_nothing_runs_in_it`, `a_lock_dropped_at_any_wait_commits_nothing_and_nothing_runs_under_it` and three more |
| A transaction dropped between two calls isn't | the same two and `transactions_are_ended_at_the_same_time_and_again_after_a_rest` |
| Its COMMIT isn't | `a_commit_that_is_dropped_is_finished` |
| The answer is read and nothing rolled back, or it is committed (two bugs) | the first three |
| The connection keeps the transaction that it handed over | `a_connection_whose_exchange_was_dropped_has_lost_its_transaction` |
| The thread isn't woken for one that comes later | `transactions_are_ended_at_the_same_time_and_again_after_a_rest` |
| It ends one after the other | the same and `no_more_transactions_are_ended_at_once_than_a_hundred` |
| Its end isn't noted, or what it has ended still counts (two bugs) | the first two |
| The answer has no limit | `what_ends_transactions_ends_by_itself_and_lets_the_reactor_go` and two more |
| There is no limit of 100 | `no_more_transactions_are_ended_at_once_than_a_hundred` |

Two of them passed at first, the COMMIT and the answer's limit, and the made server was changed for them.
Each of the futures' own tests ran 25 times beside other builds, at a load average of 18 to 30 on 8 processors, without a failure.

## SQLite's async half: only its locks are waited for (#212)

SQLite reads its file on the thread that calls it, so there is no socket to wait for, and #193 and #207 had taken it that an async half would gain nothing.
A query does wait for something, though: for another connection's write transaction, up to `busy_timeout`, 5 seconds by default, and a handler that waits so holds its worker.
Three ways were built and measured on 26 December 2026, taking turns, three times in all (`keratine-sqlite/bench:ways`; `notes/load.md`, "SQLite in an async handler (#212)", has every figure; these are the quietest run's):

| | `plain`: a `Database`, called from the async handler | `turn`: SQLite on the polling thread, and only its locks awaited | `thread`: a thread of the driver's for each connection |
|---|---|---|---|
| A read by key: processor time | 3.5 µs | 3.2 µs | 15.5 µs |
| The same, one after the other | 5.9 µs | 5.6 µs | 50.9 µs |
| The same over HTTP/1.1, with 32 workers | 26,085/s | 21,113/s, within `plain`'s spread | 11,213/s |
| Two workers, four writes behind a transaction of 200 ms: `/health` answered meanwhile | none; it waited 202 ms | 42 times; the slowest took 13.5 ms | 37 times; 8.2 ms |
| The same, the transaction another process's | none; 234 ms | 37 times; 10.5 ms | 34 times; 15.8 ms |
| Two workers, eight clients that write without a pause: `/health`'s p50 and p99 | 21.4 and 40.0 ms | 1.3 and 16.2 ms | 0.9 and 12.0 ms |

**`turn` was taken.**

- **It costs a short query nothing**, where a thread costs it four to five times the processor time and seven to nine times the wait, in each of three runs: the statement and its values are copied to the thread, and two switches follow.
- **It frees the workers as well as threads do while a lock is waited for**, which is what a `Database` can't: with every worker behind one writer, a server answers nobody, and `/health` least of all.
- **What it doesn't free them from** is SQLite's own work: a long query, a page that comes from the disk, and the sync of a commit.
  Threads do, and it shows in the last row, where a commit's sync holds one of only two workers: their p99 was a quarter to a third shorter there in each of the three runs.
  But one connection commits at a time, so that is one worker, and a long query keeps a processor busy on any thread; an application that has many of those sets `ServerConfig::workers` higher, or runs them on a thread of its own.
- The figures come from a machine that others used, at a load average of 11 to 65 on 8 processors, with quartiles often twice apart.
  The choice hangs on none of the small differences: a read's cost by threads and `/health`'s wait behind a writer differ by several times what the runs differ by.

### How it is built

`AsyncSqliteConnection` is a `SqliteConnection` that has no patience: its busy timeout is zero, and so is its wait for the turn to write (#72).
Each call of the plain half is tried as it is, and one that was refused for a lock is tried again, so the statements, the cache, `insert`'s key and the errors are the plain half's own code, and the async half is about 180 lines and the turn's queue of wakers about 100.

- **The turn has wakers beside its condition variable.**
  A future waits for it in a queue, as for a connection of the pool ("The pool" in `async.md`): it keeps its number until it has the turn or gives up, and one that was woken and is dropped wakes the next.
  Giving the turn back wakes one thread and one future, since neither queue knows of the other, and the one that comes second waits on.
- **So a `Database` and an `AsyncDatabase` made from clones of one `SqliteOptions` share the turn.**
  Two that were opened by a URL each don't, and meet at SQLite's lock.
- **For SQLite's own lock, which another process may hold, nothing wakes anyone**, so it tries again on the reactor's timer, after the same 1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50 and then 100 ms as SQLite's busy handler.
  It holds no turn meanwhile, so each waiting writer tries for itself, and at most as many do as the pool has connections.
- **The limits are the plain half's**: `busy_timeout` for the turn, and as long again for the lock.
  `SQLITE_BUSY_SNAPSHOT` is given at once, since no waiting cures it.
- **What is run again has done nothing.**
  The driver finalizes a statement that SQLite refused with `SQLITE_BUSY`, which undoes it, and a COMMIT refused so leaves its transaction open.
  A script goes on at the statement that was refused, by the bytes that it has run, and `query_each` doesn't run a statement again that has handed over a row, which a rollback journal's commit can refuse after the last one.
- **A transaction of statements alone runs on one worker from its BEGIN to its end**, since a statement that holds the write lock waits for nothing, so only its BEGIN gives the worker back.
- **A future is never dropped inside SQLite**, only while it waits for a lock, when nothing of it has run.
  The pool closes its connection all the same, since it can't tell; opening one again took no login.

**What to know of it**, and `database.md` says:

- A transaction that waits for something else, such as another service, holds the turn meanwhile, and every other writer waits.
  With plain writers beside it that hold every worker, it isn't polled again until one of them gives up at `busy_timeout`; a transaction in a `Database` can't do that, since its closure can't wait.
- `sqlite::memory:` lives in its one connection, so a transaction that is dropped at such a wait takes the database with it.

**What was rejected.**

- *No async half*, with the plain API called from an async handler: it was the way until the figures above, and it still is what a `Database` does there.
  An application whose URL picks the database also had no `AsyncDatabase` for SQLite, as in its tests.
- *Threads of the driver's own*: the figures above.
  `keratine-sqlite/bench/threaded.rs` keeps the prototype, over any `Connect`, for the measurement alone.
- *Threads for what may write, and the polling thread for reads*: the lock is what a write waits for longest, and that needs no thread.
- *A waker in SQLite's busy handler*, a callback in C: SQLite calls it inside a step that has to return first, so it could only say no, which a timeout of zero does.
- *`sqlite3_unlock_notify`*, which calls back once a lock is let go: it is for connections that share one cache in one process, which these don't.

### What the proof says, and what the tests have to

The crate and its tests are proved memory safe, with no contract, no answer by hand and no `unproved`, assuming the C functions as before; no function was added to those.
`tests.rs` runs twice, over a `SqliteConnection` and, included again by `async_tests.rs`, over an async connection whose calls are waited for, and 16 tests are the async half's own.
Most have a busy timeout of an hour, so a poll that waited for a lock on its thread would never come back.
Each of the 16 ran 30 times in a row without a failure.
Bugs were planted, one at a time with the crate unproved, and a test failed for each:

| Bug | Refused by |
|---|---|
| Giving the turn back wakes no future | `a_write_waits_for_the_turn_and_is_woken_when_it_comes` and five more |
| It wakes no thread | `threads_and_futures_take_turns_and_lose_no_write`, `many_writers_take_turns_and_every_write_succeeds` |
| It wakes the one that came last, one that was woken too late goes to the back, or one that is dropped when woken wakes nobody (three bugs) | `the_turn_wakes_the_one_that_has_waited_longest` |
| One that is dropped stays in the queue, or one that was served (two bugs) | the same, `what_is_dropped_while_it_waits_for_a_lock_has_done_nothing` and two more |
| A later poll keeps the first one's waker | `a_later_poll_changes_whom_the_turn_wakes` |
| The time is looked at before the turn | `a_turn_that_comes_as_the_time_runs_out_is_taken` |
| The wait for the turn has no end, or that for SQLite's lock (two bugs) | `the_busy_timeout_ends_either_wait` |
| A turn that came isn't noted on the connection | `a_write_waits_for_the_turn_and_is_woken_when_it_comes` and four more |
| SQLite's lock isn't waited for | `a_script_goes_on_where_a_lock_stopped_it` and six more |
| A snapshot that is too old is waited out | `a_snapshot_that_is_too_old_is_not_waited_out` |
| A script starts over | `a_script_goes_on_where_a_lock_stopped_it` |
| A statement runs again after it handed over a row | `no_row_is_handed_over_twice` |
| The thread waits in SQLite's busy handler | `what_is_dropped_while_it_waits_for_a_lock_has_done_nothing`, which waits for ever |
| It waits for the turn on the condition variable | `a_write_waits_for_the_turn_and_is_woken_when_it_comes`, which waits for ever |
| `lock` waits on the thread | `a_lock_is_the_write_transaction_and_holds_no_thread_while_it_is_waited_for`, which waits for ever, and one more |

One more change made no bug: without the line of `patiently` that gives the turn back after each try, `run_statement` has done so already.
The line is for a try that ends before that, as when SQLite has no memory left to prepare the statement, which no test brings about.

**Not measured:** a long query beside short ones over SQLite; #213 measured the other databases, and over SQLite only that a server of one worker answers while transactions wait for each other ("What async handlers gain, with a database and without (#213)" in `async.md`).
