# The async half of the drivers over the network

One part of the decisions; `notes/decisions.md` lists the others.
`async.md` has what these drivers build on, `keratine-db`'s async half (#207) and the HTTP client's futures (#210), and SQLite's half (#212).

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

**No close is sent for a transaction that was dropped**, so its connection has no `Drop`.
A statement outside a transaction needs none, since its own request closes the stream.
For a transaction, a close would be a request of its own, and this is what `sqld` 0.24.33 did on 26 December 2026, with a transaction that held the write lock and another writer that asked for it right after:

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
- **What works is to finish the exchange that is under way and then close or roll back**, by a task that outlives the handler's future, which nothing here has: `kera-async` has no `spawn`, and #207 left the pool without a thread of its own for the same reason.
  *A future kept in the options and polled by the next caller* was rejected, since the next caller may be the writer that waits.

So the server's limits end such a transaction: five seconds after it took the write lock if another writer waits, and otherwise once its stream has rested for about ten (it was there after 8 s and gone after 11 s).
It is rolled back in every case, and none of its rows was ever seen.
A client that leaves in the middle of a write transaction can thus hold up the other writers for five seconds, which `database.md` of `keratine-web` tells the application's author.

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

**Not measured:** what an `AsyncDatabase` over libSQL gains or costs beside a `Database` (#213).
