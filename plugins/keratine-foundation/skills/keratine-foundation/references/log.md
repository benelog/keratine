# Logging: `kera-log`

`kera-log` has levels, named loggers, appenders, a file that rolls and Logback's patterns, over Rattle's std alone.
It is what a small `logback.xml` gives a JVM application, with one difference that shapes all code that uses it: a logger is a value, and there is no global one.

```starlark
deps = [
    "@keratine//kera-log:kera_log",
    "@rattle//library/std",
]
```

```rust
use kera_log::{debug, error, info, warn, Async, Console, Level, Logger, Pattern, RollingFile, WhenFull};
```

## Building a logger

The application builds one root logger in `main` and passes it on, as it does a database.

```rust
let root = Logger::builder()
    .spec("info,todo.repository=debug,keratine=warn")?           // Result<_, String>
    .appender(Console::new())                                      // %msg%n on standard error
    .appender(
        RollingFile::new("logs/todo.log")
            .daily()
            .max_size(10 << 20)
            .keep(30)
            .pattern(Pattern::parse("%d %-5level [%thread] %logger{36} - %msg%n")?),
    )
    .build();

let log = root.named("todo.repository");
info!(log, "added {}", id);
```

| Builder method | What it sets |
|---|---|
| `level(Level)` | The root's level; `INFO` without it |
| `level_of(name, Level)` | The level of `name` and its descendants |
| `spec(&str)` | A spec applied over the levels set so far; a bad one is an `Err(String)` that says why |
| `levels(Levels)` | All the levels at once, from `Levels::parse(spec)` or `Levels::new(root)` |
| `appender(a)` | One more appender; every logger writes to every appender, in the order added |
| `context(c)` | One more `Context`, whose fields every record gets |
| `clock(c)` | The clock that times records, such as a `ManualClock` in a test |
| `build()` | The root logger |

A builder with no appender builds a logger that writes nowhere.
`Logger::console(Level::Info)` is the short form for standard error alone, and `Logger::off()` takes nothing, which suits a test.

## Levels and names

`Level` is `Trace`, `Debug`, `Info`, `Warn`, `Error` and `Off`, where `Off` is only a threshold.
`Level::parse` reads a name in any case, and `WARNING` for `WARN`.

A spec is RUST_LOG's form: a level alone is the root's, `name=level` sets one name's, and later items win.
`info,todo.repository=debug,keratine=warn` reads as `<root level="info"/>` and two `<logger>` elements.
The library reads no environment variable itself: the application decides where the spec comes from, as `example-todo` reads `TODO_LOG`.

`root.named("todo.repository")` makes the logger of that name, with the same appenders.

- A logger takes the level of the longest name that is its own or an ancestor's: `todo` is an ancestor of `todo.repository`, not of `todos`.
- Names are absolute: `log.named("sql")` on the logger `todo.repository` is `sql`, not `todo.repository.sql`.
- The level is read once, when `named` makes the logger, and levels can't change after `build()`.
- A `Logger` is `Clone`, cheap to clone, and `Send`, so a clone goes into each closure or thread that logs.

## Logging

```rust
error!(log, "cannot open the database: {}", cause);
warn!(log, "slow statement: {}ms", millis);
info!(log, "added {}", id);
debug!(log, "row {:?}", row);
trace!(log, "tick");
log!(log, Level::Info, "at a level that is a value: {}", id);
```

The logger is always the first argument.
The macros check `enabled` before they call `format!`, so a record that is off costs one comparison and formats nothing.

```rust
if log.enabled(Level::Debug) {
    let dump = expensive_dump();                  // work beyond formatting, guarded by hand
    debug!(log, "state: {}", dump);
}

log.log(Level::Warn, "a message that is already a &str");
log.log_with(Level::Error, &message, &[("exception.type", "HttpError"), ("exception.message", cause)]);
```

`log_with` adds `&str` key-values to that one record.
Patterns don't print them; an appender reads them from `Record::attributes`, as OpenTelemetry's sends them as attributes.

## Appenders

`Console::new()` writes to standard error as `%msg%n`; `Console::new().pattern(pattern)` lays lines out otherwise.

`RollingFile::new(path)` writes to a file, laid out as `%d %-5level [%thread] %logger - %msg%n`, and never rolls until told when:

| Method | What it does |
|---|---|
| `daily()` | Rolls at the first record of a later day than the file's, in UTC; a late record of the day before goes into the current file |
| `max_size(bytes)` | Rolls before a record that would take the file past `bytes`; a longer record still goes in, alone |
| `keep(archives)` | Keeps at most that many rolled files, deleting the oldest |
| `keep_days(days)` | Deletes rolled files whose day is `days` or more before the current record's |
| `pattern(pattern)` | The layout |
| `archives()` | The names of the rolled files, oldest first |

- The active file keeps its path, and a rolled one is renamed to the day its records began and an index within that day: `logs/todo.log` rolls to `logs/todo.2026-12-20.0.log`, then `.1.log`.
- The directory is made if it is missing, and the file is appended to across restarts.
- Archives of an earlier run are counted and deleted with the rest, and a file left by an earlier run counts as begun on the day it was last changed.
- Days are UTC, since Rattle's std has no time zone.
- Rolling happens on the thread that writes, under the appender's lock; there is no compression.

## Writing from a thread of its own

`Async::new(appender)` wraps any appender, so the thread that logs only copies the record into a bounded queue, and a thread of its own, named `kera-log`, writes it, as Logback's `AsyncAppender` does.

```rust
let root = Logger::builder()
    .spec("info")?
    .appender(Async::new(Console::new()))
    .appender(Async::new(RollingFile::new("logs/todo.log").daily().max_size(10 << 20).keep(30)))
    .build();
// ... at the end of main, after the server has stopped:
root.flush(std::time::Duration::from_secs(5));  // true once every appender wrote what it was given
```

| Method | What it does |
|---|---|
| `capacity(records)` | How many records the queue holds, all threads' together; 8,192 by default, and threads that find room at the same moment may each add one past it |
| `when_full(WhenFull::DropBelow(Level::Warn))` | The default: a record below `WARN` that finds the queue full is dropped and counted, and one at `WARN` or above waits for room |
| `when_full(WhenFull::Wait)` | Every record waits for room, so nothing is lost and logging goes as fast as the appender writes |
| `when_full(WhenFull::Drop)` | Every record that finds the queue full is dropped, so the thread that logs never waits |
| `dropped()` | How many records were dropped since the `Async` was made |

- The record's time, thread, message and context fields are copied where it is logged, so `%d`, `%thread` and `%X{trace_id}` print what they would have; the pattern runs on the writer.
- Each thread that logs has a queue of its own, up to 64 threads, so threads that log at once share no lock; one counter numbers the records, and they keep the order of their numbers, which is the order they were logged in.
  The writer hands what is queued to the appender in one `append_all`, which `Console` and `RollingFile` make one write.
- The writer gathers records for 10 ms before it takes the queue, so a line reaches the console or the file up to 10 ms after it is logged, or once the write before it ends; a queue half full, `flush` and dropping the `Async` end the wait at once, so a test reads what was logged after `flush`, not after a sleep.
- What was dropped is said on standard error, at most once a second: `kera-log: dropped 120 records for the logs/todo.log appender, as its queue was full`.
- `Logger::flush(timeout)` waits until every appender has written what it was given, and returns whether all did in time; call it before the program exits, since `std::process::exit` runs no destructor and a record still queued is lost.
  Dropping the last clone of the logger writes what is queued too.
- An appender that reads the thread it runs on, such as a thread-local, reads the writer's under `Async`; `keratine-otel`'s `Otel` is one, and it already queues, so it goes to `appender` as it is.

## Patterns

`Pattern::parse(text)` reads Logback's syntax and returns `Err(String)` for what it refuses, such as `unknown conversion word: %nope`, so a typo shows at startup.

| Word | Prints |
|---|---|
| `%d`, `%date` | The record's time in UTC, as `2026-12-20 13:04:05,067`; `%d{yyyy-MM-dd'T'HH:mm:ss.SSSXXX}` gives `2026-12-20T13:04:05.067Z` |
| `%level`, `%le`, `%p` | `TRACE`, `DEBUG`, `INFO`, `WARN` or `ERROR` |
| `%logger`, `%lo`, `%c` | The logger's name, `ROOT` for the root; `%logger{36}` shortens leading segments to a letter until it fits |
| `%thread`, `%t` | The thread's name, or `thread-N` from its id |
| `%msg`, `%message`, `%m` | The message |
| `%X{key}`, `%mdc{key}` | A context field, empty if there is none; `%X` alone prints all as `key=value, key=value` |
| `%n`, `%%` | A line break, and a percent sign |

- Date letters are `y`, `M`, `d`, `H`, `m`, `s`, `S`, `X` or `Z` for the zone (always `Z`), and text in single quotes; `%d{ISO8601}` is the default.
- Widths are Logback's: `%-5level` pads on the right to 5, `%5level` on the left, `%.10logger` keeps the last 10 characters, `%.-10logger` the first 10.
- A letter straight after `%n` joins the word, so `a%nb` is refused as `%nb`; end the pattern with `%n` or put a space or punctuation after it.
- There is no `%class`, `%line`, `%ex` or `%highlight`: Rattle has no stack walking, and an unknown word is an error, not a blank.

`Pattern::message_only()` is `%msg%n`, and `Pattern::default_file()` is the file's default.
`pattern.to_line(&record)` returns a record's line, and `pattern.format(&record, &mut out)` appends it.

## An appender or a context of one's own

```rust
use std::sync::{Arc, Mutex};
use kera_log::{Appender, Context, Pattern, Record};

#[derive(Clone)]
struct Memory {
    pattern: Pattern,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Appender for Memory {
    fn name(&self) -> String {
        "memory".to_string()                 // for kera-log's own messages about it
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        self.lines.lock().unwrap().push(self.pattern.to_line(record));
        Ok(())
    }
}

struct Trace;

impl Context for Trace {
    fn add_fields(&self, fields: &mut Vec<(String, String)>) {
        fields.push(("trace_id".to_string(), "abc".to_string()));   // what %X{trace_id} prints
    }
}

let memory = Memory { pattern: Pattern::parse("%msg trace=%X{trace_id}")?, lines: Arc::new(Mutex::new(Vec::new())) };
let log = Logger::builder().context(Trace).appender(memory.clone()).build();
```

A `Record` has the public fields `time_millis` (since 1970, UTC), `level`, `logger`, `thread`, `message`, `fields` (from the contexts) and `attributes` (from `log_with`), and `record.field(key)` reads one context field.
Both traits need `Send + Sync`, and `append` takes `&self`, so an appender keeps its state behind a `Mutex`.
`Appender` has two more methods with defaults: `append_all(&[Record])`, which `Async` calls with what was queued and which by default calls `append` for each, and `flush(timeout) -> bool`, which by default has nothing to wait for.
An appender that queues records itself and sends them from a thread of its own, as `keratine-otel`'s `Otel` does, waits in `flush` until what it queued is sent, so `Logger::flush` covers it.
The crate has no appender that keeps records in memory, since one would grow without bound in a server: a test defines its own, as above.

`Clock` is the third trait, with `SystemClock` as the default and `ManualClock::new(millis)`, with `set` and `advance`, for tests of rolling and of `%d`.

## Failures

A panic aborts a Rattle process, so nothing here panics on a failure of its own.
An appender returns `Err(String)`, and the logger then writes one line to standard error, `kera-log: the logs/todo.log appender failed, and records are dropped until it works again: ...`, drops that appender's records while it lasts, and says when it works again.
The other appenders keep getting every record.
`RollingFile` closes its file after a failure and opens it again at the next record, so a disk with room again, or a directory made again, works again.
An old archive that `keep` or `keep_days` can't delete is no such failure: the records are written, the other archives are deleted, and one line says so, `kera-log: the logs/todo.log appender failed to delete old archives, and goes on writing records: ...`, once until the deletions work again.
A record that would take the file past the process's file size limit (`ulimit -f`) is such a failure, `cannot write logs/todo.log: it would pass the file size limit of 65536 bytes`, and is dropped, since writing it would end the process with `SIGXFSZ`, which Rattle's std can't ignore; standard error on a file, and so `Console`, has no such guard.
Return the failure from `append` in an appender of your own; never `unwrap()` in one.

## What goes wrong by habit

| Habit | Here |
|---|---|
| `log::info!("...")` or `tracing::info!` with no logger | `info!(log, "...")`: the logger is the first argument |
| `log::set_logger`, `env_logger::init()`, a `static LOGGER` | Build the logger in `main` and pass it to what logs, as a field or a parameter |
| `RUST_LOG` read for you | Read your own variable and hand it to `.spec(&text)?` |
| `info!(log, key = value, "...")` structured fields | `log.log_with(level, &message, &[("key", "value")])`, with `&str` values |
| `log.named("child")` meaning a child | Names are absolute: `root.named("parent.child")` |
| Changing a level at run time | Levels are fixed at `build()`; build another logger |
| A `logback.xml` or another configuration file | Code in `main`: there is no file format |
| Local time in `%d` | UTC always |
| `std::process::exit` right after `error!` with `Async` | `root.flush(timeout)` first, or the line may still be queued |
