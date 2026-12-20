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
- **Rolling is by size, by day, or both, in UTC.**
  Days are UTC, computed from the records' own times by `kera-time`, which `keratine-core`'s `Date` header uses too, and which has no zone database (`decisions/time.md`, "Zones: fixed offsets now, the zone database later (#54)").
  An archive is named by the day its records began and an index within that day, as `todo.2026-12-20.0.log`, and the next index is read from the directory, so archives of an earlier run are counted and, with `keep` or `keep_days`, deleted with the rest.
  A file left by an earlier run counts as begun on the day it was last changed, so a daily file rolls at the first record of a later day even across a restart.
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
  It swaps the queue for an empty one under the lock and hands the records to `Appender::append_all`, which `Console` makes one `write` and `RollingFile` one `write` between rolls, under one taking of its lock.
  The thread that logs holds the lock for a push, and wakes the writer only when the queue was empty, since the writer sleeps on nothing else.
- **Flushing is the program's to call.**
  `Logger::flush(timeout)` waits until each appender has written what it was given, and says whether all was; a program calls it after its server has stopped and before it exits, since `std::process::exit` runs no destructor, and `example-todo` calls it last in its stop ("Stopping on a signal, within a deadline (#56)" in `decisions/server.md`) and before each exit that follows an error.
  Dropping an `Async`, with the last clone of its logger, writes what is queued and joins the thread.
  A record still queued when the process dies, as a panic aborts it, is lost, which a synchronous appender would have written.
- **Rejected.**
  One `Async` over both appenders, to copy and queue each record once, was tried as a scratch build and gained nothing that the machine's noise didn't hide, so an `Async` wraps one appender.
  `std::sync::mpsc::sync_channel` gives a bounded queue but neither a batch taken in one step nor a count of what was dropped, which a `Mutex` around a `Vec` and three `Condvar`s give.
