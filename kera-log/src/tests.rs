use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::rolling::delete_archive;
use crate::{
    debug, error, info, log, trace, warn, Appender, Async, Context, Level, Levels, Logger, ManualClock, Pattern, Record,
    RollingFile, WhenFull,
};

/// Keeps each record's line, for tests: it never lets one go, so nothing else should use it.
#[derive(Clone)]
struct Memory {
    pattern: Pattern,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Memory {
    fn new() -> Memory {
        Memory { pattern: Pattern::short(), lines: Arc::new(Mutex::new(Vec::new())) }
    }

    fn pattern(self, pattern: Pattern) -> Memory {
        Memory { pattern, lines: self.lines }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl Appender for Memory {
    fn name(&self) -> String {
        "memory".to_string()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        self.lines.lock().unwrap().push(self.pattern.to_line(record));
        Ok(())
    }
}

/// 2026-12-20 00:00:00 UTC.
const DEC_20: u64 = 1_797_724_800_000;
const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

fn record<'a>(message: &'a str, fields: &'a [(String, String)]) -> Record<'a> {
    Record {
        time_millis: DEC_20 + 13 * HOUR + 4 * 60_000 + 5_000 + 67,
        level: Level::Warn,
        logger: "todo.repository.sql",
        thread: "worker-3",
        message,
        fields,
        attributes: &[],
    }
}

fn render(pattern: &str) -> String {
    let fields = vec![("trace_id".to_string(), "4bf9".to_string()), ("user".to_string(), "kim".to_string())];
    Pattern::parse(pattern).unwrap().to_line(&record("added 7", &fields))
}

/// A directory of its own for one test, empty. Each test runs in its own process, so the name is enough.
fn scratch(name: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let directory = format!("{}/kera-log-{}-{}", base, name, std::process::id());
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap()
}

// ---- Levels and the hierarchy

#[test]
fn a_threshold_takes_its_level_and_above() {
    assert!(Level::Info.takes(Level::Info));
    assert!(Level::Info.takes(Level::Error));
    assert!(!Level::Info.takes(Level::Debug));
    assert!(Level::Trace.takes(Level::Trace));
    assert!(!Level::Off.takes(Level::Error));
    assert!(!Level::Trace.takes(Level::Off));
}

#[test]
fn levels_parse_in_any_case() {
    assert_eq!(Level::parse("debug"), Some(Level::Debug));
    assert_eq!(Level::parse(" WARNING "), Some(Level::Warn));
    assert_eq!(Level::parse("Off"), Some(Level::Off));
    assert_eq!(Level::parse("verbose"), None);
}

#[test]
fn the_longest_ancestor_wins() {
    let levels = Levels::parse("warn,todo=info,todo.repository=debug,keratine=error").unwrap();
    assert_eq!(levels.of(""), Level::Warn);
    assert_eq!(levels.of("todo"), Level::Info);
    assert_eq!(levels.of("todo.routes"), Level::Info);
    assert_eq!(levels.of("todo.repository"), Level::Debug);
    assert_eq!(levels.of("todo.repository.sql"), Level::Debug);
    assert_eq!(levels.of("todos"), Level::Warn);
    assert_eq!(levels.of("keratine.server"), Level::Error);
    assert_eq!(levels.of("other"), Level::Warn);
}

#[test]
fn a_spec_without_a_root_keeps_info_and_later_items_win() {
    let levels = Levels::parse(" todo = debug , , todo=trace").unwrap();
    assert_eq!(levels.root(), Level::Info);
    assert_eq!(levels.of("todo.x"), Level::Trace);
}

#[test]
fn a_bad_spec_says_why() {
    assert_eq!(Levels::parse("info,todo=loud").unwrap_err(), "not a level: \"loud\"");
    assert_eq!(Levels::parse("chatty").unwrap_err(), "not a level: \"chatty\"");
    assert!(Levels::parse("=debug").is_err());
}

#[test]
fn named_loggers_take_their_levels_and_share_appenders() {
    let memory = Memory::new();
    let root = Logger::builder().spec("warn,todo.repository=debug").unwrap().appender(memory.clone()).build();
    let repository = root.named("todo.repository");
    let routes = root.named("todo.routes");
    assert_eq!(root.level(), Level::Warn);
    assert_eq!(repository.level(), Level::Debug);
    assert_eq!(repository.name(), "todo.repository");

    debug!(repository, "added {}", 7);
    trace!(repository, "not shown");
    info!(routes, "not shown");
    warn!(routes, "slow: {}ms", 120);
    error!(root, "failed");
    assert_eq!(
        memory.lines(),
        vec!["DEBUG todo.repository - added 7", "WARN todo.routes - slow: 120ms", "ERROR ROOT - failed"]
    );
}

#[test]
fn level_of_on_the_builder_sets_one_name() {
    let memory = Memory::new();
    let root = Logger::builder().level(Level::Error).level_of("todo", Level::Trace).appender(memory.clone()).build();
    trace!(root.named("todo.x"), "yes");
    info!(root.named("other"), "no");
    assert_eq!(memory.lines(), vec!["TRACE todo.x - yes"]);
}

/// Formats its message only when asked to, and counts how often.
struct Counted(Arc<AtomicBool>);

impl std::fmt::Display for Counted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.store(true, Ordering::Release);
        f.write_str("counted")
    }
}

#[test]
fn a_record_that_is_off_is_not_formatted() {
    let formatted = Arc::new(AtomicBool::new(false));
    let log = Logger::builder().level(Level::Info).appender(Memory::new()).build();
    debug!(log, "{}", Counted(formatted.clone()));
    assert!(!formatted.load(Ordering::Acquire));
    info!(log, "{}", Counted(formatted.clone()));
    assert!(formatted.load(Ordering::Acquire));
}

#[test]
fn log_takes_a_level_as_a_value() {
    let memory = Memory::new();
    let log = Logger::builder().appender(memory.clone()).build();
    let level = Level::Warn;
    log!(log, level, "{}-{}", 1, 2);
    log!(log, Level::Off, "never");
    assert_eq!(memory.lines(), vec!["WARN ROOT - 1-2"]);
}

#[test]
fn an_off_logger_takes_nothing() {
    let log = Logger::off();
    assert!(!log.enabled(Level::Error));
    error!(log, "nowhere");
}

#[test]
fn loggers_go_to_other_threads() {
    let memory = Memory::new();
    let log = Logger::builder().appender(memory.clone()).build();
    let mut handles = Vec::new();
    for i in 0..4 {
        let log = log.named("worker");
        handles.push(std::thread::spawn(move || info!(log, "from {}", i)));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let mut lines = memory.lines();
    lines.sort();
    assert_eq!(lines, vec!["INFO worker - from 0", "INFO worker - from 1", "INFO worker - from 2", "INFO worker - from 3"]);
}

// ---- Patterns

#[test]
fn each_conversion_word_prints_its_part() {
    assert_eq!(render("%d"), "2026-12-20 13:04:05,067");
    assert_eq!(render("%date{yyyy-MM-dd'T'HH:mm:ss.SSSXXX}"), "2026-12-20T13:04:05.067Z");
    assert_eq!(render("%d{ISO8601}"), "2026-12-20 13:04:05,067");
    assert_eq!(render("%d{yy/M/d H:m:s}"), "26/12/20 13:4:5");
    assert_eq!(render("%level %le %p"), "WARN WARN WARN");
    assert_eq!(render("%logger %lo %c"), "todo.repository.sql todo.repository.sql todo.repository.sql");
    assert_eq!(render("%thread %t"), "worker-3 worker-3");
    assert_eq!(render("%msg %message %m"), "added 7 added 7 added 7");
    assert_eq!(render("%X{trace_id} %mdc{user} [%X{missing}]"), "4bf9 kim []");
    assert_eq!(render("%X"), "trace_id=4bf9, user=kim");
    assert_eq!(render("a%n%msg"), "a\nadded 7");
    assert_eq!(Pattern::parse("a%nb").unwrap_err(), "unknown conversion word: %nb");
    assert_eq!(render("100%% %msg"), "100% added 7");
}

#[test]
fn widths_pad_and_cut() {
    assert_eq!(render("[%-5level]"), "[WARN ]");
    assert_eq!(render("[%5level]"), "[ WARN]");
    assert_eq!(render("[%.3thread]"), "[r-3]");
    assert_eq!(render("[%.-3thread]"), "[wor]");
    assert_eq!(render("[%-10.12logger]"), "[pository.sql]");
    assert_eq!(render("[%3level]"), "[WARN]");
}

#[test]
fn a_logger_length_shortens_packages_from_the_left() {
    assert_eq!(render("%logger{0}"), "sql");
    assert_eq!(render("%logger{19}"), "todo.repository.sql");
    assert_eq!(render("%logger{18}"), "t.repository.sql");
    assert_eq!(render("%c{10}"), "t.r.sql");
    assert_eq!(render("%c{1}"), "t.r.sql");
}

#[test]
fn the_root_prints_as_root() {
    let line = Pattern::parse("%logger").unwrap().to_line(&Record {
        time_millis: 0,
        level: Level::Info,
        logger: "",
        thread: "main",
        message: "",
        fields: &[],
        attributes: &[],
    });
    assert_eq!(line, "ROOT");
}

#[test]
fn a_bad_pattern_says_why() {
    assert_eq!(Pattern::parse("%nope").unwrap_err(), "unknown conversion word: %nope");
    assert!(Pattern::parse("%d{yyyy").is_err());
    assert!(Pattern::parse("%d{yyyy-QQ}").is_err());
    assert!(Pattern::parse("%logger{x}").is_err());
    assert!(Pattern::parse("100%").is_err());
}

#[test]
fn the_console_default_is_the_message_alone() {
    assert_eq!(Pattern::message_only().to_line(&record("added 7", &[])), "added 7\n");
}

// ---- Contexts

struct Trace;

impl Context for Trace {
    fn add_fields(&self, fields: &mut Vec<(String, String)>) {
        fields.push(("trace_id".to_string(), "abc".to_string()));
    }
}

#[test]
fn contexts_add_fields_to_every_record() {
    let memory = Memory::new().pattern(Pattern::parse("%msg trace=%X{trace_id}").unwrap());
    let log = Logger::builder().context(Trace).appender(memory.clone()).build();
    info!(log, "hello");
    assert_eq!(memory.lines(), vec!["hello trace=abc"]);
}

/// Keeps the attributes of each record.
#[derive(Clone)]
struct Attributes {
    seen: Arc<Mutex<Vec<Vec<(String, String)>>>>,
}

impl Appender for Attributes {
    fn name(&self) -> String {
        "attributes".to_string()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        let pairs = record.attributes.iter().map(|(key, value): &(&str, &str)| (key.to_string(), value.to_string())).collect();
        self.seen.lock().unwrap().push(pairs);
        Ok(())
    }
}

#[test]
fn a_call_adds_attributes_to_its_record_alone() {
    let kept = Attributes { seen: Arc::new(Mutex::new(Vec::new())) };
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let log = Logger::builder().appender(kept.clone()).appender(memory.clone()).build();
    log.log_with(Level::Error, "failed", &[("exception.type", "HttpError")]);
    info!(log, "plain");
    // Off records are not even built.
    log.log_with(Level::Debug, "hidden", &[("a", "b")]);
    let seen = kept.seen.lock().unwrap().clone();
    assert_eq!(seen, vec![vec![("exception.type".to_string(), "HttpError".to_string())], vec![]]);
    // Patterns print the message, not the attributes.
    assert_eq!(memory.lines(), vec!["failed", "plain"]);
}

#[test]
fn the_clock_times_records() {
    let clock = ManualClock::new(DEC_20 + 1);
    let memory = Memory::new().pattern(Pattern::parse("%d{HH:mm:ss.SSS} %msg").unwrap());
    let log = Logger::builder().clock(clock.clone()).appender(memory.clone()).build();
    info!(log, "one");
    clock.advance(HOUR + 2);
    info!(log, "two");
    assert_eq!(memory.lines(), vec!["00:00:00.001 one", "01:00:00.003 two"]);
}

#[test]
fn a_thread_without_a_name_prints_its_number() {
    let memory = Memory::new().pattern(Pattern::parse("%thread").unwrap());
    let log = Logger::builder().appender(memory.clone()).build();
    info!(log, "x");
    let lines = memory.lines();
    assert!(lines[0].starts_with("thread-") || lines[0] == "main", "{}", lines[0]);
}

// ---- Failing appenders

/// Fails while `broken` is set.
struct Flaky {
    broken: Arc<AtomicBool>,
    memory: Memory,
}

impl Appender for Flaky {
    fn name(&self) -> String {
        "flaky".to_string()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        if self.broken.load(Ordering::Acquire) {
            return Err("disk full".to_string());
        }
        self.memory.append(record)
    }
}

#[test]
fn a_failing_appender_drops_records_and_spares_the_others() {
    let broken = Arc::new(AtomicBool::new(true));
    let flaky = Memory::new();
    let other = Memory::new();
    let log = Logger::builder()
        .appender(Flaky { broken: broken.clone(), memory: flaky.clone() })
        .appender(other.clone())
        .build();
    info!(log, "one");
    info!(log, "two");
    broken.store(false, Ordering::Release);
    info!(log, "three");
    broken.store(true, Ordering::Release);
    info!(log, "four");
    assert_eq!(flaky.lines(), vec!["INFO ROOT - three"]);
    assert_eq!(other.lines().len(), 4);
}

#[test]
fn a_file_that_cannot_be_opened_works_once_it_can() {
    let directory = scratch("blocked");
    let path = format!("{}/logs/app.log", directory);
    // A file stands where the directory should be made, so the log file can't be opened and the record is dropped.
    fs::write(format!("{}/logs", directory), "in the way").unwrap();
    let log = Logger::builder()
        .clock(ManualClock::new(DEC_20))
        .appender(RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap()))
        .build();
    info!(log, "one");
    info!(log, "two");
    fs::remove_file(format!("{}/logs", directory)).unwrap();
    info!(log, "three");
    assert_eq!(read(&path), "three\n");
}

// ---- Rolling files

fn file_logger(clock: &ManualClock, file: RollingFile) -> Logger {
    Logger::builder().clock(clock.clone()).appender(file.pattern(Pattern::parse("%msg%n").unwrap())).build()
}

fn names(file: &RollingFile) -> Vec<String> {
    file.archives().unwrap()
}

#[test]
fn a_file_rolls_at_its_size() {
    let directory = scratch("size");
    let path = format!("{}/app.log", directory);
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).max_size(10));
    info!(log, "aaaa");
    info!(log, "bbbb");
    info!(log, "cccc");
    info!(log, "a line longer than ten");
    assert_eq!(read(&path), "a line longer than ten\n");
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "aaaa\nbbbb\n");
    assert_eq!(read(&format!("{}/app.2026-12-20.1.log", directory)), "cccc\n");
    assert_eq!(names(&RollingFile::new(&path)), vec!["app.2026-12-20.0.log", "app.2026-12-20.1.log"]);
}

#[test]
fn a_file_rolls_at_the_change_of_day() {
    let directory = scratch("day");
    let path = format!("{}/app.log", directory);
    let clock = ManualClock::new(DEC_20 + 23 * HOUR);
    let log = file_logger(&clock, RollingFile::new(&path).daily());
    info!(log, "late");
    clock.advance(2 * HOUR);
    info!(log, "early");
    info!(log, "same day");
    clock.advance(DAY);
    info!(log, "next");
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "late\n");
    assert_eq!(read(&format!("{}/app.2026-12-21.0.log", directory)), "early\nsame day\n");
    assert_eq!(read(&path), "next\n");
}

#[test]
fn a_late_record_of_the_day_before_rolls_nothing() {
    let directory = scratch("late");
    let path = format!("{}/app.log", directory);
    for name in ["app.2026-12-18.0.log", "app.2026-12-19.0.log"] {
        fs::write(format!("{}/{}", directory, name), "old\n").unwrap();
    }
    let clock = ManualClock::new(DEC_20 + 23 * HOUR);
    let log = file_logger(&clock, RollingFile::new(&path).daily().keep(3));
    info!(log, "the 20th");
    clock.set(DEC_20 + DAY);
    info!(log, "the 21st");
    clock.set(DEC_20 + DAY - 1);
    info!(log, "late");
    clock.set(DEC_20 + DAY + 1);
    info!(log, "the 21st again");
    assert_eq!(names(&RollingFile::new(&path)), vec!["app.2026-12-18.0.log", "app.2026-12-19.0.log", "app.2026-12-20.0.log"]);
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "the 20th\n");
    assert_eq!(read(&path), "the 21st\nlate\nthe 21st again\n");
}

#[test]
fn a_late_record_that_rolls_at_the_size_leaves_the_file_its_day() {
    let directory = scratch("late_size");
    let path = format!("{}/app.log", directory);
    let clock = ManualClock::new(DEC_20 + DAY);
    let log = file_logger(&clock, RollingFile::new(&path).daily().max_size(10));
    info!(log, "aaaa");
    info!(log, "bbbb");
    clock.set(DEC_20 + DAY - 1);
    info!(log, "late");
    clock.set(DEC_20 + DAY + 1);
    info!(log, "cccc");
    assert_eq!(names(&RollingFile::new(&path)), vec!["app.2026-12-21.0.log"]);
    assert_eq!(read(&path), "late\ncccc\n");
}

#[test]
fn size_and_day_together_count_within_a_day() {
    let directory = scratch("both");
    let path = format!("{}/app.log", directory);
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).daily().max_size(6));
    info!(log, "one");
    info!(log, "two");
    info!(log, "six");
    clock.advance(DAY);
    info!(log, "new");
    let file = RollingFile::new(&path);
    assert_eq!(names(&file), vec!["app.2026-12-20.0.log", "app.2026-12-20.1.log", "app.2026-12-20.2.log"]);
    assert_eq!(read(&path), "new\n");
}

#[test]
fn keep_deletes_the_oldest_archives_also_from_an_earlier_run() {
    let directory = scratch("keep");
    let path = format!("{}/app.log", directory);
    for name in ["app.2026-12-01.0.log", "app.2026-12-19.0.log", "app.2026-12-19.10.log", "app.2026-12-19.2.log", "other.2026-12-01.0.log", "app.log.bak"] {
        fs::write(format!("{}/{}", directory, name), "old\n").unwrap();
    }
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).max_size(4).keep(3));
    info!(log, "a");
    let file = RollingFile::new(&path);
    // The first record opened the file and trimmed what an earlier run left.
    assert_eq!(names(&file), vec!["app.2026-12-19.0.log", "app.2026-12-19.2.log", "app.2026-12-19.10.log"]);
    info!(log, "b");
    info!(log, "c");
    assert_eq!(names(&file), vec!["app.2026-12-19.2.log", "app.2026-12-19.10.log", "app.2026-12-20.0.log"]);
    assert!(fs::metadata(format!("{}/other.2026-12-01.0.log", directory)).is_ok());
    assert!(fs::metadata(format!("{}/app.log.bak", directory)).is_ok());
}

#[test]
fn keep_days_deletes_archives_by_their_day() {
    let directory = scratch("days");
    let path = format!("{}/app.log", directory);
    for name in ["app.2026-12-17.0.log", "app.2026-12-18.0.log", "app.2026-12-19.0.log"] {
        fs::write(format!("{}/{}", directory, name), "old\n").unwrap();
    }
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).daily().keep_days(2));
    info!(log, "today");
    clock.advance(DAY);
    info!(log, "tomorrow");
    // On the 21st, two days are the 20th and the 21st.
    assert_eq!(names(&RollingFile::new(&path)), vec!["app.2026-12-20.0.log"]);
}

/// A `RollingFile` of `%msg%n` over a directory with a directory named like its oldest archive, which can't be deleted
/// as a file, and two archives.
fn with_a_stuck_archive(directory: &str) -> RollingFile {
    fs::create_dir(format!("{}/app.2026-12-01.0.log", directory)).unwrap();
    for name in ["app.2026-12-02.0.log", "app.2026-12-03.0.log"] {
        fs::write(format!("{}/{}", directory, name), "old\n").unwrap();
    }
    RollingFile::new(&format!("{}/app.log", directory)).pattern(Pattern::parse("%msg%n").unwrap())
}

#[test]
fn an_archive_that_cannot_be_deleted_stops_neither_the_records_nor_the_other_deletions() {
    let directory = scratch("stuck");
    let file = with_a_stuck_archive(&directory).max_size(10).keep(1);
    // The first record opens the file, and the third rolls it inside a batch.
    assert_eq!(file.append(&at(Level::Info, "one", &[])), Ok(()));
    assert_eq!(names(&file), vec!["app.2026-12-01.0.log", "app.2026-12-03.0.log"]);
    let records = [at(Level::Info, "two", &[]), at(Level::Info, "six", &[]), at(Level::Info, "ten", &[])];
    assert_eq!(file.append_all(&records), Ok(()));
    assert_eq!(names(&file), vec!["app.2026-12-01.0.log", "app.2026-12-20.0.log"]);
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "one\ntwo\n");
    assert_eq!(read(&format!("{}/app.log", directory)), "six\nten\n");
    // Two passes failed, and the failure was said once.
    assert_eq!(file.deletion_reports(), 1);
    // Once a pass deletes all it means to, a later failure is said again.
    fs::remove_dir(format!("{}/app.2026-12-01.0.log", directory)).unwrap();
    assert_eq!(file.append_all(&records), Ok(()));
    assert_eq!(names(&file), vec!["app.2026-12-20.2.log"]);
    assert_eq!(file.deletion_reports(), 1);
    fs::create_dir(format!("{}/app.2026-12-01.0.log", directory)).unwrap();
    assert_eq!(file.append_all(&records), Ok(()));
    assert_eq!(file.deletion_reports(), 2);
}

#[test]
fn an_archive_that_cannot_be_deleted_by_its_day_stops_nothing_either() {
    let directory = scratch("stuck_days");
    let file = with_a_stuck_archive(&directory).daily().keep_days(2);
    assert_eq!(file.append(&at(Level::Info, "one", &[])), Ok(()));
    let mut tomorrow = at(Level::Info, "two", &[]);
    tomorrow.time_millis = DEC_20 + DAY;
    assert_eq!(file.append(&tomorrow), Ok(()));
    assert_eq!(names(&file), vec!["app.2026-12-01.0.log", "app.2026-12-20.0.log"]);
    assert_eq!(read(&format!("{}/app.log", directory)), "two\n");
    assert_eq!(file.deletion_reports(), 1);
}

#[test]
fn an_archive_that_is_gone_already_is_no_failure() {
    let directory = scratch("gone");
    let path = format!("{}/app.2026-12-01.0.log", directory);
    fs::write(&path, "old\n").unwrap();
    assert_eq!(delete_archive(&path), Ok(()));
    assert_eq!(delete_archive(&path), Ok(()));
    fs::create_dir(&path).unwrap();
    assert!(delete_archive(&path).unwrap_err().starts_with("cannot delete "));
}

#[test]
fn a_file_without_an_extension_rolls_too() {
    let directory = scratch("bare");
    let path = format!("{}/app", directory);
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).max_size(2));
    info!(log, "x");
    info!(log, "y");
    assert_eq!(names(&RollingFile::new(&path)), vec!["app.2026-12-20.0"]);
}

#[test]
fn a_file_appends_to_what_an_earlier_run_wrote() {
    let directory = scratch("append");
    let path = format!("{}/app.log", directory);
    fs::write(&path, "before\n").unwrap();
    let clock = ManualClock::new(DEC_20);
    let log = file_logger(&clock, RollingFile::new(&path).max_size(100));
    info!(log, "after");
    assert_eq!(read(&path), "before\nafter\n");
}

#[test]
fn a_record_past_the_file_size_limit_is_dropped() {
    let directory = scratch("limit");
    let path = format!("{}/app.log", directory);
    fs::write(&path, "before\n").unwrap();
    let file = RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap()).size_limit(16);
    assert_eq!(file.append(&at(Level::Info, "four", &[])), Ok(()));
    // 12 bytes are in the file, so a line of 5 would take it to 17.
    let refused = file.append(&at(Level::Info, "five", &[])).unwrap_err();
    assert!(refused.contains("file size limit of 16 bytes"), "{}", refused);
    assert_eq!(file.append(&at(Level::Info, "abc", &[])), Ok(()));
    assert_eq!(read(&path), "before\nfour\nabc\n");
}

#[test]
fn a_batch_past_the_file_size_limit_keeps_what_fits() {
    let directory = scratch("limit_batch");
    let path = format!("{}/app.log", directory);
    let file = RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap()).size_limit(10);
    let records = [at(Level::Info, "one", &[]), at(Level::Info, "two", &[]), at(Level::Info, "six", &[]), at(Level::Info, "x", &[])];
    assert!(file.append_all(&records).is_err());
    assert_eq!(read(&path), "one\ntwo\n");
}

#[test]
fn the_file_size_limit_counts_what_another_process_appended() {
    let directory = scratch("limit_other");
    let path = format!("{}/app.log", directory);
    let file = RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap()).size_limit(10);
    assert_eq!(file.append(&at(Level::Info, "one", &[])), Ok(()));
    let mut other = fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut other, b"other\n").unwrap();
    assert!(file.append(&at(Level::Info, "two", &[])).is_err());
    assert_eq!(read(&path), "one\nother\n");
}

#[test]
fn a_file_rolls_before_it_reaches_the_file_size_limit() {
    let directory = scratch("limit_roll");
    let path = format!("{}/app.log", directory);
    let clock = ManualClock::new(DEC_20);
    // The third record would pass the limit, but it rolls first.
    let log = file_logger(&clock, RollingFile::new(&path).max_size(10).size_limit(12));
    info!(log, "aaaa");
    info!(log, "bbbb");
    info!(log, "cccc");
    assert_eq!(read(&path), "cccc\n");
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "aaaa\nbbbb\n");
}

#[test]
fn the_file_default_pattern_has_time_level_thread_and_logger() {
    let directory = scratch("default");
    let path = format!("{}/app.log", directory);
    let log = Logger::builder().clock(ManualClock::new(DEC_20 + 5)).appender(RollingFile::new(&path)).build();
    let named = log.named("todo");
    std::thread::Builder::new().name("worker-1".to_string()).spawn(move || info!(named, "hi")).unwrap().join().unwrap();
    assert_eq!(read(&path), "2026-12-20 00:00:00,005 INFO  [worker-1] todo - hi\n");
}

// ---- Writing from a thread of its own

/// A record at `level` saying `message`, for an appender called directly.
fn at<'a>(level: Level, message: &'a str, fields: &'a [(String, String)]) -> Record<'a> {
    Record { time_millis: DEC_20, level, logger: "", thread: "main", message, fields, attributes: &[] }
}

/// Holds the writer in `append_all` until it is opened, and counts the batches that came in, so a test can fill the
/// queue behind a writer that is busy.
#[derive(Clone)]
struct Gate {
    memory: Memory,
    open: Arc<(Mutex<bool>, Condvar)>,
    /// The size of each batch that came in, in order.
    batches: Arc<(Mutex<Vec<usize>>, Condvar)>,
}

impl Gate {
    fn new() -> Gate {
        Gate {
            memory: Memory::new().pattern(Pattern::parse("%msg").unwrap()),
            open: Arc::new((Mutex::new(false), Condvar::new())),
            batches: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
        }
    }

    fn open(&self) {
        *self.open.0.lock().unwrap() = true;
        self.open.1.notify_all();
    }

    /// Waits until the writer has brought `count` batches.
    fn wait_for_batches(&self, count: usize) {
        let mut batches = self.batches.0.lock().unwrap();
        while batches.len() < count {
            batches = self.batches.1.wait(batches).unwrap();
        }
    }

    fn batches(&self) -> Vec<usize> {
        self.batches.0.lock().unwrap().clone()
    }
}

impl Appender for Gate {
    fn name(&self) -> String {
        "gate".to_string()
    }

    fn append(&self, record: &Record<'_>) -> Result<(), String> {
        self.memory.append(record)
    }

    fn append_all(&self, records: &[Record<'_>]) -> Result<(), String> {
        self.batches.0.lock().unwrap().push(records.len());
        self.batches.1.notify_all();
        let mut open = self.open.0.lock().unwrap();
        while !*open {
            open = self.open.1.wait(open).unwrap();
        }
        drop(open);
        for record in records {
            self.memory.append(record)?;
        }
        Ok(())
    }
}

/// Long enough for any flush in these tests; a constant `Duration` would need `const_eval`.
fn long() -> Duration {
    Duration::from_secs(30)
}

/// An `Async` over a closed gate, whose writer is holding `first` and whose queue is then filled with `queued`.
fn busy(gate: &Gate, capacity: usize, policy: WhenFull, queued: &[&str]) -> Arc<Async> {
    let appender = Arc::new(Async::new(gate.clone()).capacity(capacity).when_full(policy));
    appender.append(&at(Level::Info, "first", &[])).unwrap();
    gate.wait_for_batches(1);
    for message in queued {
        appender.append(&at(Level::Info, message, &[])).unwrap();
    }
    appender
}

#[test]
fn async_keeps_the_order_of_records() {
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let log = Logger::builder().appender(Async::new(memory.clone())).build();
    let mut expected = Vec::new();
    for i in 0..3000 {
        info!(log, "{}", i);
        expected.push(i.to_string());
    }
    assert!(log.flush(long()));
    assert_eq!(memory.lines(), expected);
}

#[test]
fn async_keeps_each_threads_order() {
    let memory = Memory::new().pattern(Pattern::parse("%thread %msg").unwrap());
    let log = Logger::builder().appender(Async::new(memory.clone()).capacity(64).when_full(WhenFull::Wait)).build();
    let mut threads = Vec::new();
    for t in 0..4 {
        let log = log.clone();
        let name = format!("w{}", t);
        threads.push(std::thread::Builder::new().name(name).spawn(move || {
            for i in 0..1000 {
                info!(log, "{}", i);
            }
        }).unwrap());
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(log.flush(long()));
    let lines = memory.lines();
    assert_eq!(lines.len(), 4000);
    for t in 0..4 {
        let prefix = format!("w{} ", t);
        let numbers: Vec<u32> = lines.iter().filter_map(|line| line.strip_prefix(prefix.as_str())).map(|n| n.parse().unwrap()).collect();
        assert_eq!(numbers, (0..1000).collect::<Vec<u32>>());
    }
}

/// Each thread has a queue of its own, so records that threads log in turn are in different queues, and the writer
/// puts them back in the order they were logged, over many short batches (#82).
#[test]
fn async_keeps_the_order_of_records_from_threads_that_take_turns() {
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let appender = Async::gathering(memory.clone(), Duration::from_millis(1)).capacity(1 << 20);
    let log = Logger::builder().appender(appender).build();
    let turn = Arc::new(Mutex::new(0u32));
    let mut threads = Vec::new();
    for _ in 0..6 {
        let log = log.clone();
        let turn = turn.clone();
        threads.push(std::thread::spawn(move || loop {
            let mut next = turn.lock().unwrap();
            if *next == 6000 {
                return;
            }
            info!(log, "{}", *next);
            *next += 1;
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(log.flush(long()));
    assert_eq!(memory.lines(), (0..6000).map(|i| i.to_string()).collect::<Vec<String>>());
}

/// Past 64 threads, threads share queues, and every record is still written once.
#[test]
fn async_takes_records_from_more_threads_than_queues() {
    let memory = Memory::new().pattern(Pattern::parse("%thread %msg").unwrap());
    let log = Logger::builder().appender(Async::new(memory.clone()).capacity(1 << 20)).build();
    let mut threads = Vec::new();
    for t in 0..80 {
        let log = log.clone();
        threads.push(std::thread::Builder::new().name(format!("w{}", t)).spawn(move || {
            for i in 0..50 {
                info!(log, "{}", i);
            }
        }).unwrap());
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(log.flush(long()));
    let lines = memory.lines();
    assert_eq!(lines.len(), 80 * 50);
    for t in 0..80 {
        let prefix = format!("w{} ", t);
        let numbers: Vec<u32> = lines.iter().filter_map(|line| line.strip_prefix(prefix.as_str())).map(|n| n.parse().unwrap()).collect();
        assert_eq!(numbers, (0..50).collect::<Vec<u32>>());
    }
}

#[test]
fn async_keeps_what_the_thread_that_logged_saw() {
    let memory = Memory::new().pattern(Pattern::parse("%d{HH:mm:ss} %level %logger [%thread] %X{trace_id} %msg").unwrap());
    let log = Logger::builder().clock(ManualClock::new(DEC_20 + 13 * HOUR)).context(Fixed).appender(Async::new(memory.clone())).build();
    let named = log.named("todo");
    std::thread::Builder::new().name("worker-1".to_string()).spawn(move || warn!(named, "hi")).unwrap().join().unwrap();
    assert!(log.flush(long()));
    assert_eq!(memory.lines(), vec!["13:00:00 WARN todo [worker-1] 4bf9 hi"]);
}

/// Adds the same trace id to every record.
struct Fixed;

impl Context for Fixed {
    fn add_fields(&self, fields: &mut Vec<(String, String)>) {
        fields.push(("trace_id".to_string(), "4bf9".to_string()));
    }
}

#[test]
fn the_writer_takes_what_is_queued_as_one_batch() {
    let gate = Gate::new();
    let appender = busy(&gate, 100, WhenFull::Wait, &["a", "b", "c", "d"]);
    gate.open();
    assert!(appender.flush(long()));
    assert_eq!(gate.batches(), vec![1, 4]);
    assert_eq!(gate.memory.lines(), vec!["first", "a", "b", "c", "d"]);
}

#[test]
fn a_full_queue_drops_info_and_holds_a_warning_by_default() {
    let gate = Gate::new();
    let appender = busy(&gate, 3, WhenFull::DropBelow(Level::Warn), &["a", "b", "c", "dropped", "dropped too"]);
    assert_eq!(appender.dropped(), 2);
    let done = Arc::new(AtomicBool::new(false));
    let warning = {
        let appender = appender.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            appender.append(&at(Level::Warn, "warning", &[])).unwrap();
            done.store(true, Ordering::Release);
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    assert!(!done.load(Ordering::Acquire), "a warning waits for room");
    gate.open();
    warning.join().unwrap();
    assert!(appender.flush(long()));
    assert_eq!(gate.memory.lines(), vec!["first", "a", "b", "c", "warning"]);
    assert_eq!(appender.dropped(), 2);
}

#[test]
fn a_full_queue_that_waits_loses_nothing() {
    let gate = Gate::new();
    let appender = busy(&gate, 2, WhenFull::Wait, &["a", "b"]);
    let late = {
        let appender = appender.clone();
        std::thread::spawn(move || {
            for message in ["c", "d", "e"] {
                appender.append(&at(Level::Info, message, &[])).unwrap();
            }
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    gate.open();
    late.join().unwrap();
    assert!(appender.flush(long()));
    assert_eq!(gate.memory.lines(), vec!["first", "a", "b", "c", "d", "e"]);
    assert_eq!(appender.dropped(), 0);
}

#[test]
fn a_full_queue_that_drops_never_waits() {
    let gate = Gate::new();
    let appender = busy(&gate, 2, WhenFull::Drop, &["a", "b", "c"]);
    appender.append(&at(Level::Error, "an error", &[])).unwrap();
    assert_eq!(appender.dropped(), 2);
    gate.open();
    assert!(appender.flush(long()));
    assert_eq!(gate.memory.lines(), vec!["first", "a", "b"]);
}

#[test]
fn a_flush_that_outlasts_its_time_says_so() {
    let gate = Gate::new();
    let appender = busy(&gate, 10, WhenFull::Wait, &["a"]);
    assert!(!appender.flush(Duration::from_millis(50)));
    gate.open();
    assert!(appender.flush(long()));
    assert_eq!(gate.memory.lines(), vec!["first", "a"]);
}

#[test]
fn every_line_is_in_the_file_after_the_flush_at_stop() {
    let directory = scratch("async-flush");
    let path = format!("{}/app.log", directory);
    let log = Logger::builder()
        .clock(ManualClock::new(DEC_20))
        .appender(Async::new(RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap())))
        .build();
    let mut expected = String::new();
    for i in 0..5000 {
        info!(log, "line {}", i);
        expected.push_str(&format!("line {}\n", i));
    }
    assert!(log.flush(long()));
    assert_eq!(read(&path), expected);
}

#[test]
fn dropping_the_logger_writes_what_is_queued() {
    let directory = scratch("async-drop");
    let path = format!("{}/app.log", directory);
    let log = Logger::builder()
        .clock(ManualClock::new(DEC_20))
        .appender(Async::new(RollingFile::new(&path).pattern(Pattern::parse("%msg%n").unwrap())))
        .build();
    let mut expected = String::new();
    for i in 0..2000 {
        info!(log, "line {}", i);
        expected.push_str(&format!("line {}\n", i));
    }
    drop(log);
    assert_eq!(read(&path), expected);
}

/// Waits up to `long()` for `memory` to hold `count` lines, with no flush, and says whether it came to.
fn wait_for_lines(memory: &Memory, count: usize) -> bool {
    let start = std::time::Instant::now();
    while memory.lines().len() < count {
        if start.elapsed() > long() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Waits up to `long()` for the writer to sleep with no timeout.
fn wait_for_sleep(appender: &Async) -> bool {
    let start = std::time::Instant::now();
    while !appender.sleeping() {
        if start.elapsed() > long() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

#[test]
fn records_that_come_while_the_writer_gathers_wake_nothing_and_come_as_one_batch() {
    let gate = Gate::new();
    gate.open();
    let appender = Async::gathering(gate.clone(), Duration::from_secs(20));
    for i in 0..100 {
        appender.append(&at(Level::Info, &i.to_string(), &[])).unwrap();
    }
    assert_eq!(appender.wakes(), 0);
    let start = std::time::Instant::now();
    assert!(appender.flush(long()));
    assert!(start.elapsed() < Duration::from_secs(10), "a flush ends the gathering");
    assert_eq!(gate.batches(), vec![100]);
    assert_eq!(gate.memory.lines(), (0..100).map(|i| i.to_string()).collect::<Vec<String>>());
}

#[test]
fn a_record_is_written_when_the_gathering_ends_with_no_flush() {
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let appender = Async::gathering(memory.clone(), Duration::from_millis(50));
    appender.append(&at(Level::Info, "a", &[])).unwrap();
    assert_eq!(appender.wakes(), 0, "the writer gathers from its start");
    assert!(wait_for_lines(&memory, 1));
    assert_eq!(memory.lines(), vec!["a"]);
}

#[test]
fn a_sleeping_writer_is_woken_once_for_each_sleep() {
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let appender = Async::gathering(memory.clone(), Duration::from_millis(20));
    for (i, message) in ["a", "b"].iter().enumerate() {
        assert!(wait_for_sleep(&appender));
        appender.append(&at(Level::Info, message, &[])).unwrap();
        assert_eq!(appender.wakes(), i as u64 + 1);
        assert!(wait_for_lines(&memory, i + 1));
    }
    assert_eq!(memory.lines(), vec!["a", "b"]);
}

#[test]
fn a_queue_half_full_ends_the_gathering_and_dropping_ends_it_too() {
    let memory = Memory::new().pattern(Pattern::parse("%msg").unwrap());
    let appender = Async::gathering(memory.clone(), Duration::from_secs(3600)).capacity(10);
    for i in 0..4 {
        appender.append(&at(Level::Info, &i.to_string(), &[])).unwrap();
    }
    assert_eq!(appender.wakes(), 0);
    appender.append(&at(Level::Info, "4", &[])).unwrap();
    assert_eq!(appender.wakes(), 1, "the fifth record of ten wakes the writer");
    assert!(wait_for_lines(&memory, 5));
    appender.append(&at(Level::Info, "5", &[])).unwrap();
    drop(appender);
    assert_eq!(memory.lines(), (0..6).map(|i| i.to_string()).collect::<Vec<String>>());
}

#[test]
fn a_failing_appender_behind_async_spares_the_logger() {
    let broken = Arc::new(AtomicBool::new(true));
    let memory = Memory::new();
    let log = Logger::builder().appender(Async::new(Flaky { broken: broken.clone(), memory: memory.clone() })).build();
    info!(log, "one");
    assert!(!log.flush(long()), "a batch that failed is not written");
    broken.store(false, Ordering::Release);
    info!(log, "two");
    assert!(log.flush(long()));
    assert_eq!(memory.lines(), vec!["INFO ROOT - two"]);
}

#[test]
fn a_file_rolls_between_the_records_of_a_batch() {
    let directory = scratch("batch");
    let path = format!("{}/app.log", directory);
    let file = RollingFile::new(&path).daily().max_size(10).pattern(Pattern::parse("%msg%n").unwrap());
    let fields = Vec::new();
    let mut records = Vec::new();
    for message in ["aaaa", "bbbb", "cccc"] {
        records.push(at(Level::Info, message, &fields));
    }
    let mut tomorrow = at(Level::Info, "next day", &fields);
    tomorrow.time_millis = DEC_20 + DAY;
    records.push(tomorrow);
    file.append_all(&records).unwrap();
    assert_eq!(read(&format!("{}/app.2026-12-20.0.log", directory)), "aaaa\nbbbb\n");
    assert_eq!(read(&format!("{}/app.2026-12-20.1.log", directory)), "cccc\n");
    assert_eq!(read(&path), "next day\n");
}
