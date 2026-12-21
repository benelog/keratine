# Decisions: logging

One part of the decisions; `notes/decisions.md` lists the others.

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
- **An archive that can't be deleted stops no record (#105).**
  A directory with an archive's name, or an archive of another owner, is left, the other archives are still deleted, and one that is gone already is no failure.
  Until #105 the deletion's error was the append's, returned before the record was written, so every record was dropped while the file itself could be written.
  The appender says the failure itself on standard error, `kera-log: the logs/todo.log appender failed to delete old archives, and goes on writing records: cannot delete …`, since an `Err` from `append` makes the logger say that records are dropped and `Async` count its flush as incomplete, and neither is so.
  It says it once until a pass over the archives has no failure, and only the first failure of a pass, not once an archive.
  `keep` still keeps the newest archives, and one that can't be deleted stays beside them, in the place of none.
- **Rolling is by size, by day, or both, in UTC.**
  Days are UTC, computed from the records' own times by `kera-time`, which `keratine-core`'s `Date` header uses too, and which has no zone database (`decisions/time.md`, "Zones: fixed offsets now, the zone database later (#54)").
  An archive is named by the day its records began and an index within that day, as `todo.2026-12-20.0.log`, and the next index is read from the directory, so archives of an earlier run are counted and, with `keep` or `keep_days`, deleted with the rest.
  A file left by an earlier run counts as begun on the day it was last changed, so a daily file rolls at the first record of a later day even across a restart.
  Only a later day rolls it: a record of the day before that comes late, as threads that log around midnight can bring, goes into the current file, and a late record that rolls the file at its size leaves the new file the old one's day (#104).
  Until #104 any other day rolled it, so records of the 21st, the 20th and the 21st rolled three times and `keep` deleted two archives too many.
  A clock set back by days therefore rolls no daily file until it passes the file's day again; the records keep their own times, and `max_size` still rolls the file.
  Rolling happens on the thread that writes, under the appender's lock, and compressed archives are out of scope; `Async` moves the writing to a thread of its own ("Writing logs from a thread of their own (#58)").
- **Patterns are Logback's, parsed once.**
  `Pattern::parse` refuses an unknown conversion word, so a typo shows at startup and not as a blank column.
  `%d` takes Logback's letters (`yyyy`, `MM`, `dd`, `HH`, `mm`, `ss`, `SSS`, quoted text and `X` for the zone, always `Z`), and `%logger{n}` shortens names as Logback does.
- **The console's default prints what Keratine printed before.**
  `Logger::console` writes `%msg%n`, and Keratine's messages keep their text, `keratine:` included, so an application that sets no logger sees the same lines; a file pattern with `%logger` shows the name beside it.
- **The server names its threads.**
  `keratine-poller` and `keratine-worker-N`, through the dialect's `thread::Builder`, so `%thread` tells them apart; a thread with no name prints as `thread-N` from its id.
  If Linux refuses one of them, the threads already started are stopped and `start` returns the error, where `thread::spawn` would have panicked.
- **No appender keeps records in memory.**
  One would grow without bound in a server, so the crates' tests each define their own, and only `Console`, `RollingFile` and `Async`, whose queue is bounded, are public.
- **What a request sends can't add a line to the log (#102).**
  `keratine-core` logs a request's path decoded, so `/x%0Aforged%1B[31m` used to start a line of the client's own choosing and to colour a terminal, for any path, since a 404 is logged too.
  `app.rs`'s `for_log` percent-encodes the path's control characters (C0's, DEL and C1's) and U+2028 and U+2029, in the request line and in a 5xx's, and leaves the rest decoded, so a path in any script stays readable.
  Logging the path as it came on the wire was rejected: the parser lets a raw ESC through in a target, so it would need the same escaping, and it would turn every path that isn't ASCII into `%` codes.
  A path that has `%250A` prints as one that has `%0A` does, which is the cost of a decoded path, and starts no line either way.
  Escaping in `kera-log`'s patterns was rejected too, since a message with newlines is legitimate there, as a cause over several lines is.
  For the same reason the message of a 5xx keeps its LF and TAB, and loses its other control characters; it is the application's text, so an application that puts a request's text into an `HttpError` decides what of it goes there.
- **Context fields are a trait.**
  A `Context` adds key-values to every record, which `%X{key}` prints; `keratine-otel`'s `Otel` is one, adding the trace and span ids that it keeps in a thread-local (#20).
- **A call can add attributes to its own record.**
  `Logger::log_with(level, message, &[("exception.type", "HttpError")])` gives an appender key-values for that record alone, which patterns don't print and OpenTelemetry's appender sends as attributes.
  They are `&str` pairs, not typed values, as a record is plain text everywhere else in `kera-log`.

## Writing logs from a thread of their own (#58)

With `log_requests`, each request wrote its line to the console and the file on the worker that answered it, under the file's lock and with two `write` calls, and on 20 December 2026 that cost about a quarter of the O3 `example-todo`'s throughput (`notes/load.md`, "Request logging from a thread of its own (#58)").
`Async::new(appender)` wraps any appender, as Logback's `AsyncAppender` does and as Jetty's `AsyncRequestLogWriter` does for its request log, and `example-todo` wraps its console and its file.

- **The worker copies the record, and the writer lays it out.**
  The issue proposed formatting on the worker, so that the time, the thread and the trace id are read where they are true; they are, since the logger reads them and the record's copy holds them, so only the pattern runs on the writer, which takes that cost off the worker too.
  A copy, not a line, is what lets `Async` wrap any appender, whose input is a `Record`.
  An appender that reads the thread it runs on would read the writer's: `keratine-otel`'s `Otel` reads the request's trace from a thread-local, and it already only queues, so it is not wrapped.
- **The queue is bounded, and a full one drops records below `WARN`.**
  `WhenFull::DropBelow(Level::Warn)` is the default: a request line that finds 8,192 records waiting is dropped and counted, and a warning or an error waits for room.
  A request log that waits ties the server's rate to the disk or the terminal, the cost that `Async` is there to remove; one that drops loses lines, but a request line is one of many, and the count is said on standard error at most once a second.
  A warning or an error is rare and is what explains a failure, so losing it costs more than the wait, which lasts until the writer takes the queue.
  Logback's `AsyncAppender` chose the same by default, though from 80% full (`discardingThreshold`), and its `neverBlock` drops all; Jetty's writer drops and warns; Log4j 2's async loggers wait by default.
  `WhenFull::Wait` and `WhenFull::Drop` give the other two, and `capacity` the size; 8,192 is about a tenth of a second of the measured rate, and a few megabytes of copies.
- **The writer takes the whole queue at once.**
  It moves what each thread's queue holds into its batch, puts the records in the order they were numbered ("A queue for each thread that logs (#82)"), and hands them to `Appender::append_all`, which `Console` makes one `write` and `RollingFile` one `write` between rolls, under one taking of its lock.
  The thread that logs holds its own queue's lock for a push, and wakes the writer only when the writer sleeps with no timeout or the queues reach half their capacity ("When the writer wakes, and how long a record waits (#70)").
- **Flushing is the program's to call.**
  `Logger::flush(timeout)` waits until each appender has written what it was given, and says whether all was; a program calls it after its server has stopped and before it exits, since `std::process::exit` runs no destructor, and `example-todo` calls it last in its stop ("Stopping on a signal, within a deadline (#56)" in `decisions/stopping.md`) and before each exit that follows an error.
  An appender that queues on its own does the same in its `flush`: `keratine-otel`'s `Otel` sends the records that wait for the collector (#81, "Observers, and OpenTelemetry in a crate of its own" in `decisions/observers.md`).
  Dropping an `Async`, with the last clone of its logger, writes what is queued and joins the thread.
  A record still queued when the process dies, as a panic aborts it, is lost, which a synchronous appender would have written.
- **Rejected.**
  One `Async` over both appenders, to copy and queue each record once, was tried as a scratch build and gained nothing that the machine's noise didn't hide, so an `Async` wraps one appender; #82 measured it again, beside its queues ("A queue for each thread that logs (#82)").
  `std::sync::mpsc::sync_channel` gives a bounded queue but neither a batch taken in one step nor a count of what was dropped, which a `Mutex` around a `Vec` and three `Condvar`s give.

## When the writer wakes, and how long a record waits (#70)

#58's writer slept whenever it found the queue empty, and the record that found it empty woke it with a futex.
A writer that keeps up finds the queue empty at once, so #57's trace of the O3 `example-todo` on `/health` saw about one append in five wake it, at about 7 µs each, and `perf` put 9.5% of the server's samples under the workers' `log_with` and 14.5% in the writer.

- **The writer gathers for 10 milliseconds before it takes the queue.**
  It takes the queue at most once each 10 ms, counted from its last take, and while it waits on its timeout no record wakes it, so a burst costs no wake at all and comes as one batch, one `write` for the console and one for the file.
  When a whole 10 ms brings nothing, it sleeps with no timeout and says so in the queue's state, and the next record wakes it; it then gathers for 10 ms from that wake, so a burst after a quiet spell wakes it once.
  The flag is the LMAX Disruptor's `LiteBlockingWaitStrategy`, whose producers signal the consumer only when it has said that it sleeps, and the timeout is that of Log4j 2's async loggers, whose default `Timeout` wait strategy wakes every 10 ms.
- **A record waits at most 10 ms, or until the write before it ends.**
  A record queued while the writer gathers is taken when the 10 ms since the last take are up; one queued while the writer writes is taken when that write ends, or when the 10 ms are up if that is later; one queued while it sleeps wakes it and is taken 10 ms later.
  The write of a batch is the appender's, so a slow disk lengthens it, as it would any write; the 10 ms are the bound that gathering adds.
  A lone request's line was in `example-todo`'s file 20 ms after `curl` had its answer, each of three times.
- **A flush, the close and a queue half full end the gathering at once.**
  `flush` and dropping the `Async` wake the writer as before, and it takes the queue without waiting out its time, so `Logger::flush` at stop is no slower.
  The record that brings the queue to half its capacity, 4,096 of the default 8,192, wakes the writer once until it takes the queue, so a burst faster than the writer gathers in 10 ms is written before the queue fills, and the full-queue policy applies, as before, only where the writer can't keep up.
- **10 ms, not 1 ms or 100 ms.**
  At the rates measured, 100,000 to 230,000 records a second for each appender, 10 ms is 1,000 to 2,300 records a batch, under half the queue, and a hundred timeouts a second, which cost the writer nothing worth counting; a line on a terminal or in a file is not read within 10 ms.
  1 ms would wake the writer ten times as often for batches of a few hundred, and 100 ms would fill the queue past half at these rates, so the fill level would do the waking.
  It is a constant, not an option, as Logback's `AsyncAppender` has none either; a test sets it through a constructor that only tests see.
- **The copy uses `String::from`.**
  `perf` showed `to_string` on the record's `&str`s going through `Display` and its formatter (`Formatter::pad`, `write_str` and a growing buffer), so `Queued::of` and the logger's thread name copy with `String::from`, which allocates the length once and copies.
- **Rejected.**
  Writing without waking, on a timer alone, would wake an idle program a hundred times a second for nothing, where a writer that sleeps with no timeout costs nothing until a record comes.
  Waking for a record at the level that waits for room, as the issue suggested, was left out: a warning is rare, and 10 ms is no later than a reader sees it; a record still queued when the process aborts is lost either way.
  What is left of `log_with` is the copy, its allocations and the queue's lock, which every worker shares: 10 to 12% of its samples spun for that lock.
  A queue for each worker, merged by the writer, would end the spinning at the cost of keeping the order across threads by a counter, and was left for when it shows; #82 built it ("A queue for each thread that logs (#82)").

## A log file at the file size limit (#77)

A file that reaches the process's file size limit, `ulimit -f` or `RLIMIT_FSIZE`, makes Linux send `SIGXFSZ` to the thread that writes at it, and the signal's default action ends the process, so a server whose log reached the limit died with status 153, every request in flight with it.
A write that starts below the limit is cut at it with no signal, but `write_all` then writes the rest at the limit, and that write is the one that signals.

- **`RollingFile` drops the record that would pass the limit, and the append fails.**
  It reads the limit with `prlimit64` each time it opens the file, and before each write it reads the file's length with `fstat`, so a record whose line would take the file past the limit is not written; the lines of a batch before it are, and it and the rest of the batch are dropped.
  The failure goes the way of a full disk's: the logger says once on standard error, `kera-log: the logs/todo.log appender failed, and records are dropped until it works again: cannot write logs/todo.log: it would pass the file size limit of 65536 bytes`, the file is closed and opened again at the next record, and a record that still fits, or a file made smaller, or a roll, works again.
  The length comes from `fstat`, not the appender's count, since another process may append to the same file; under no limit nothing is read, so a program with `ulimit -f unlimited`, the usual case, pays no system call for it.
  `max_size` below the limit makes the file roll before it reaches it, as the roll is decided first.
- **Ignoring the signal, as the issue asked, can't be done in Rattle's std.**
  With `SIGXFSZ` ignored, as nginx ignores it, the write fails with `EFBIG` instead and the appender drops it as it drops a write to a full disk (#74), and that would cover every file the process writes, standard error and SQLite's database included.
  But the library has no `rt_sigaction` in `std::os::linux`, and `rt_sigprocmask_block`, which would block it to the same effect, is private to `std::signal::Signals::new`, whose `Signal` names seven signals, not `SIGXFSZ`.
  A line of C would do it, but only `keratine-sqlite` calls C, and a signal's disposition is not SQLite's to set; a program that takes `kera-log` alone links no C at all.
  So the server's startup ignores nothing, and the guard sits in `kera-log`, which is std alone and which any program takes, not in `keratine-core`, which would protect only a Keratine server.
- **What it doesn't cover.**
  `Console`, and the server's own `writeln!` to standard error, still die by `SIGXFSZ` when standard error is a regular file that reaches the limit, as `todo 2>todo.err` under `ulimit -f` does; so does SQLite when its database or journal reaches it.
  Both wait for a way in Rattle's std to set a signal to ignored, which would make the guard above unneeded too.
- **Tested.**
  `kera-log`'s tests give the appender a limit by hand, since `prlimit64` may read a limit but not set one, and see a record that would pass it dropped, a batch keep what fits, a line that another process appended counted, and a roll come before the limit.
  `//example-todo:file_size_limit_test` runs `example-todo` under `ulimit -f 64`, 65,536 bytes, with a log left 300 bytes short of it, and sees it answer 21 requests, keep the file within the limit, say on standard error that records were dropped, and exit 0 on SIGTERM.
  With the guard turned off, the same test found no answer to its fourth request, as the program had exited with status 153, `SIGXFSZ`'s, after three request lines.

## A queue for each thread that logs (#82)

After #70, what was left of a request line's cost on its worker was the copy of the record and one lock on each `Async`'s queue, which every worker took to push; `perf` put 10 to 12% of `log_with`'s samples spinning for it.

- **Each thread that logs has a queue of its own in each `Async`.**
  A thread takes the next of 64 queues when it first logs, through a thread-local index that every `Async` shares, so up to 64 threads never share one, as many as `example-todo` has workers on 16 processors, and past that they share in turn.
  Each queue is a `Mutex<Vec>` on a cache line of its own (`#[repr(align(64))]`), so the one lock that a worker takes to log is its own, which the writer takes once each 10 ms.
- **One counter keeps the order across threads.**
  A record takes its number from an `AtomicU64` under its queue's lock, and the writer writes in the order of those numbers, so records that different threads log one after another come out in that order, as they did from one queue.
  The writer reads the counter before it takes the queues, and every record numbered below what it read is in its queue by then, since the number and the push happen under one taking of the queue's lock; a record numbered after the read may be taken too, and waits for the next batch, so none is written before one numbered earlier.
  With that hold-back taken out, `async_keeps_the_order_of_records_from_threads_that_take_turns` failed once in 30 runs, and with the sort taken out, every time; as written it passed 100 runs of 100.
  The counter is one cache line that every record writes, with one atomic add; the lock that it replaces was held across a push that could grow the vector, and kept every other worker waiting whenever its holder was descheduled.
- **The writer's flags are atomics, read with no lock.**
  How many records wait is the counter less what the writer took, so the policy for a full queue and the wake at half capacity read two atomics.
  The writer's sleep is a flag that it sets before it reads the counter a last time, and that a record reads after it adds to the counter, so with sequentially consistent atomics one of the two sees the other and no record is left with the writer asleep.
  A record takes the writer's lock only to wake it, as before, or to wait for room.
- **The capacity is the queues' total, a little loosely.**
  Threads that find room at the same moment all queue, so the queues may hold one record past `capacity` for each thread that logs at that moment; one thread alone, as in the tests, meets the bound exactly.
- **What it measured.**
  At O3 on `/health`, with the machine's load average at 26 to 66 throughout (`notes/load.md`, "The request log's queues (#82)"), the tracer put `log_with` at 1.6 to 1.9 µs a request in each of eight runs with the queues, and at 2.7 to 12.0 µs in each of eight before, and the lock waits inside `Async::append` at 0.002 and 0.009 µs a request, against 1.5 and 4.4 µs before.
  So on a loaded machine, a worker descheduled while it held the shared lock made every worker that logged wait for it, 0.3 to 1.3 ms on average a wait.
  The untraced server's rate and its processor time a request, 20.2 µs both, didn't move beyond the noise, so what the queues save is waiting, not processor time; they are kept because a worker no longer waits on another to log, at no cost that showed.
- **One `Async` over both appenders, measured again, and left for a change of its own.**
  An appender that hands each record to the console and the file, under one `Async`, copies and queues a record once: with the queues it took `log_with` from 1.7 to 1.1 µs a request in the tracer, while over one shared queue it changed nothing beyond the noise, as #58 found, and in neither did the rate change.
  It is not in this change: it would tie the console's lines to the file's writes and rolls, and one's failures to the other's report, and it needs a new appender in `kera-log`'s public API, which is a decision of its own.
- **Rejected.**
  Choosing the queue by the thread's id was rejected for a thread-local index: Rattle's `ThreadId` shows no number but through `Debug`, and a hash of it would cost each record a call.
  Lock-free queues were not tried: what is left is a lock that only the writer contends, a hundred times a second.
