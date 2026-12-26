//! The async half: every test of `tests.rs` over its connections, each call waited for on the test's thread, and then what
//! only it does, most of it polled by hand.

use std::fmt;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use keratine_db::{params, AsyncConnection, AsyncDatabase, Connect, Connection, Database, DbError, DbTarget, Drivers, ErrorKind, Fetch, Lock, PoolConfig, Row, TransactionOptions, Value};

use crate::async_connection::AsyncSqliteConnection;
use crate::tests::{schema, TempDb};
use crate::turn::WriteTurn;

/// `tests.rs` again, whose `super` is this module.
#[path = "tests.rs"]
mod both;

/// `crate::SqliteOptions` whose connections are the async half's.
#[derive(Clone)]
struct SqliteOptions {
    options: crate::SqliteOptions,
    reactor: Reactor,
}

impl SqliteOptions {
    fn of(options: crate::SqliteOptions) -> SqliteOptions {
        SqliteOptions { options, reactor: Reactor::start().unwrap() }
    }

    fn file(path: &str) -> SqliteOptions {
        SqliteOptions::of(crate::SqliteOptions::file(path))
    }

    fn memory() -> SqliteOptions {
        SqliteOptions::of(crate::SqliteOptions::memory())
    }

    fn from_url(url: &str) -> Result<SqliteOptions, DbError> {
        Ok(SqliteOptions::of(crate::SqliteOptions::from_url(url)?))
    }

    fn busy_timeout(self, timeout: Duration) -> SqliteOptions {
        SqliteOptions { options: self.options.busy_timeout(timeout), reactor: self.reactor }
    }

    fn statement_cache(self, count: usize) -> SqliteOptions {
        SqliteOptions { options: self.options.statement_cache(count), reactor: self.reactor }
    }

    fn setup(self, sql: &str) -> SqliteOptions {
        SqliteOptions { options: self.options.setup(sql), reactor: self.reactor }
    }

    fn open(&self) -> Result<SqliteConnection, DbError> {
        Ok(SqliteConnection { half: block_on(self.options.open_async(&self.reactor))? })
    }

    fn pool(self, max_connections: usize) -> Database {
        Database::new(self, PoolConfig { max_connections, ..PoolConfig::default() })
    }
}

impl fmt::Debug for SqliteOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.options.fmt(f)
    }
}

impl Deref for SqliteOptions {
    type Target = crate::SqliteOptions;

    fn deref(&self) -> &crate::SqliteOptions {
        &self.options
    }
}

impl Connect for SqliteOptions {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Ok(Box::new(self.open()?))
    }

    fn target(&self) -> DbTarget {
        self.options.target()
    }

    fn connection_limit(&self) -> Option<usize> {
        self.options.connection_limit()
    }
}

/// A connection of the async half, each of whose calls is waited for.
struct SqliteConnection {
    half: AsyncSqliteConnection,
}

impl Deref for SqliteConnection {
    type Target = crate::SqliteConnection;

    fn deref(&self) -> &crate::SqliteConnection {
        &self.half.connection
    }
}

impl DerefMut for SqliteConnection {
    fn deref_mut(&mut self) -> &mut crate::SqliteConnection {
        &mut self.half.connection
    }
}

impl Connection for SqliteConnection {
    fn execute(&mut self, sql: &str, params: &[Value]) -> Result<u64, DbError> {
        block_on(self.half.execute(sql, params))
    }

    fn query(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Row>, DbError> {
        block_on(self.half.query(sql, params))
    }

    fn execute_batch(&mut self, sql: &str) -> Result<(), DbError> {
        block_on(self.half.execute_batch(sql))
    }

    fn insert(&mut self, sql: &str, params: &[Value], key: &str) -> Result<i64, DbError> {
        block_on(self.half.insert(sql, params, key))
    }

    fn query_each(&mut self, sql: &str, params: &[Value], fetch: Fetch, each: &mut dyn FnMut(&Row) -> Result<(), DbError>) -> Result<u64, DbError> {
        block_on(self.half.each_row(sql, params, fetch, |row: &Row| each(row)))
    }

    fn execute_many(&mut self, sql: &str, batch: &[Vec<Value>]) -> Result<u64, DbError> {
        block_on(self.half.execute_many(sql, batch))
    }

    fn begin(&mut self, options: &TransactionOptions) -> Result<(), DbError> {
        block_on(self.half.begin(options))
    }

    fn commit(&mut self) -> Result<(), DbError> {
        block_on(self.half.commit())
    }

    fn rollback(&mut self) -> Result<(), DbError> {
        block_on(self.half.rollback())
    }

    fn savepoint(&mut self, name: &str) -> Result<(), DbError> {
        block_on(self.half.savepoint(name))
    }

    fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        block_on(self.half.rollback_to_savepoint(name))
    }

    fn release_savepoint(&mut self, name: &str) -> Result<(), DbError> {
        block_on(self.half.release_savepoint(name))
    }

    fn in_transaction(&mut self) -> Result<Option<bool>, DbError> {
        Ok(self.half.in_transaction())
    }

    /// Asks again until `limit` is over, as the pool of an `AsyncDatabase` does.
    fn lock(&mut self, name: &str, limit: Duration) -> Result<Lock, DbError> {
        let started = Instant::now();
        loop {
            let lock = block_on(self.half.lock(name))?;
            let left = limit.saturating_sub(started.elapsed());
            if lock != Lock::Busy || left.is_zero() {
                return Ok(lock);
            }
            thread::sleep(left.min(Duration::from_millis(20)));
        }
    }
}

/// Counts its wakes.
struct Bell {
    rung: AtomicUsize,
}

impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        self.rung.fetch_add(1, Ordering::SeqCst);
    }
}

/// A future that the test polls by hand.
struct Task<'a, T> {
    future: Pin<Box<dyn Future<Output = T> + 'a>>,
    bell: Arc<Bell>,
}

impl<'a, T> Task<'a, T> {
    fn new<F: Future<Output = T> + 'a>(future: F) -> Task<'a, T> {
        Task { future: Box::pin(future), bell: Arc::new(Bell { rung: AtomicUsize::new(0) }) }
    }

    fn poll(&mut self) -> Option<T> {
        let waker = Waker::from(self.bell.clone());
        match self.future.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        }
    }

    /// How often it has been woken so far.
    fn rung(&self) -> usize {
        self.bell.rung.load(Ordering::SeqCst)
    }

    /// Polls it whenever it is woken, until it is ready.
    fn finish(mut self) -> T {
        let started = Instant::now();
        let mut seen = 0;
        loop {
            if let Some(output) = self.poll() {
                return output;
            }
            while self.rung() == seen {
                assert!(started.elapsed() < Duration::from_secs(30), "nothing woke it");
                thread::sleep(Duration::from_millis(1));
            }
            seen = self.rung();
        }
    }
}

const ADD: &str = "INSERT INTO deck (name) VALUES (?)";

/// The names in the file, by a connection that shares no turn.
fn names(file: &TempDb) -> Vec<String> {
    let mut reader = crate::SqliteOptions::file(&file.path).open().unwrap();
    reader.query("SELECT name FROM deck ORDER BY id", params![]).unwrap().iter().map(|row| row.get::<String>("name").unwrap()).collect()
}

/// A file with the schema, its options, and an async pool of `max` over them.
///
/// Its busy timeout is an hour, so a poll that waited for a lock on this thread wouldn't come back.
fn made(name: &str, max: usize) -> (TempDb, crate::SqliteOptions, AsyncDatabase, Reactor) {
    let file = TempDb::new(name);
    let options = crate::SqliteOptions::file(&file.path).busy_timeout(Duration::from_secs(3600));
    options.open().unwrap().execute_batch(schema()).unwrap();
    let reactor = Reactor::start().unwrap();
    let db = AsyncDatabase::new(options.clone(), &reactor, PoolConfig { max_connections: max, ..PoolConfig::default() });
    (file, options, db, reactor)
}

fn turn_of(options: &crate::SqliteOptions) -> &WriteTurn {
    options.turn.as_ref().unwrap()
}

/// That nobody waits for the turn or a timer, that the turn is free, and that the pool has its places back.
fn assert_clean(db: &AsyncDatabase, options: &crate::SqliteOptions, reactor: &Reactor) {
    assert_eq!(turn_of(options).waiting(), 0);
    turn_of(options).take(Duration::ZERO).unwrap();
    turn_of(options).give_back();
    assert_eq!(reactor.waits().timers, 0);
    assert_eq!((db.state().used, db.state().waiting), (0, 0));
}

#[test]
fn what_meets_no_lock_is_ready_at_the_first_poll() {
    let (file, options, db, reactor) = made("async-at-once", 2);
    let mut whole = Task::new(async {
        let id = db.insert(ADD, params!["a"], "id").await?;
        let seen = db
            .transaction(|tx| {
                Box::pin(async move {
                    tx.execute(ADD, params!["b"]).await?;
                    tx.transaction(|inner| Box::pin(async move { inner.execute(ADD, params!["c"]).await })).await?;
                    let rows = tx.query("SELECT name FROM deck", params![]).await?;
                    Ok::<usize, DbError>(rows.len())
                })
            })
            .await?;
        let undone: Result<(), DbError> = db
            .transaction(|tx| {
                Box::pin(async move {
                    tx.execute(ADD, params!["d"]).await?;
                    Err(DbError::statement("give up"))
                })
            })
            .await;
        assert_eq!(undone.unwrap_err().message(), "give up");
        Ok::<(i64, usize), DbError>((id, seen))
    });
    assert_eq!(whole.poll().unwrap().unwrap(), (1, 3));
    drop(whole);
    assert_eq!(names(&file), ["a", "b", "c"]);
    assert_clean(&db, &options, &reactor);
}

#[test]
fn a_write_waits_for_the_turn_and_is_woken_when_it_comes() {
    let (file, options, db, reactor) = made("async-turn", 2);
    let mut writer = options.open().unwrap();
    writer.begin(&TransactionOptions::new()).unwrap();
    writer.execute(ADD, params!["first"]).unwrap();
    let mut waiting = Task::new(db.execute("INSERT INTO deck (name) VALUES ('second')", params![]));
    assert!(waiting.poll().is_none());
    assert_eq!(turn_of(&options).waiting(), 1);
    // A read beside it waits for nothing.
    assert_eq!(Task::new(db.query("SELECT name FROM deck", params![])).poll().unwrap().unwrap().len(), 0);
    assert_eq!(waiting.rung(), 0);
    writer.commit().unwrap();
    assert_eq!(waiting.rung(), 1);
    assert_eq!(waiting.poll().unwrap().unwrap(), 1);
    drop(waiting);
    assert_eq!(names(&file), ["first", "second"]);
    assert_clean(&db, &options, &reactor);
}

/// A query dropped halfway, at each lock that it can wait for.
#[test]
fn what_is_dropped_while_it_waits_for_a_lock_has_done_nothing() {
    let (file, options, db, reactor) = made("async-dropped", 1);
    for is_apart in [false, true] {
        // One that shares the turn, and one that holds SQLite's lock alone, as another process would.
        let holding = if is_apart { crate::SqliteOptions::file(&file.path) } else { options.clone() };
        let mut holder = holding.open().unwrap();
        holder.begin(&TransactionOptions::new()).unwrap();
        let whole: Vec<Pin<Box<dyn Future<Output = Result<u64, DbError>> + '_>>> = vec![
            Box::pin(db.execute("INSERT INTO deck (name) VALUES ('dropped')", params![])),
            Box::pin(db.query_each("INSERT INTO deck (name) VALUES ('dropped') RETURNING id", params![], |_| Ok(()))),
            Box::pin(db.transaction(|tx| Box::pin(async move { tx.execute(ADD, params!["dropped"]).await }))),
            Box::pin(async {
                db.execute_batch("CREATE TEMP TABLE near (n INTEGER); INSERT INTO deck (name) VALUES ('dropped')").await?;
                Ok(0)
            }),
        ];
        for future in whole {
            let mut task = Task::new(future);
            assert!(task.poll().is_none());
            assert_eq!(db.state().used, 1);
            // SQLite's lock is tried again after a millisecond, which may have passed.
            assert!(reactor.waits().timers > 0 || (is_apart && task.rung() > 0));
            assert_eq!(turn_of(&options).waiting(), if is_apart { 0 } else { 1 });
            drop(task);
            assert_eq!((db.state().used, db.state().idle), (0, 0), "its connection is closed");
            assert_eq!((turn_of(&options).waiting(), reactor.waits().timers), (0, 0));
        }
        holder.rollback().unwrap();
        drop(holder);
        assert_clean(&db, &options, &reactor);
        block_on(db.execute(ADD, params![if is_apart { "far" } else { "near" }])).unwrap();
    }
    assert_eq!(names(&file), ["near", "far"]);
}

#[test]
fn a_transaction_dropped_between_its_statements_is_rolled_back_and_gives_the_turn_back() {
    let (file, options, db, reactor) = made("async-between", 1);
    let mut open = Task::new(db.transaction(|tx| {
        let reactor = reactor.clone();
        Box::pin(async move {
            tx.execute(ADD, params!["dropped"]).await?;
            reactor.sleep(Duration::from_secs(3600)).await;
            Ok::<(), DbError>(())
        })
    }));
    assert!(open.poll().is_none());
    // It holds the turn over the wait.
    assert_eq!(turn_of(&options).take(Duration::ZERO).unwrap_err().code(), Some(5));
    drop(open);
    assert_clean(&db, &options, &reactor);
    block_on(db.execute(ADD, params!["kept"])).unwrap();
    assert_eq!(names(&file), ["kept"]);
}

#[test]
fn the_busy_timeout_ends_either_wait() {
    let file = TempDb::new("async-timeout");
    let reactor = Reactor::start().unwrap();
    let limit = Duration::from_millis(150);
    let options = crate::SqliteOptions::file(&file.path).busy_timeout(limit);
    options.open().unwrap().execute_batch(schema()).unwrap();
    for holding in [options.clone(), crate::SqliteOptions::file(&file.path)] {
        let mut holder = holding.open().unwrap();
        let mut waiting = block_on(options.open_async(&reactor)).unwrap();
        holder.begin(&TransactionOptions::new()).unwrap();
        let started = Instant::now();
        let busy = block_on(waiting.execute(ADD, params!["late"])).unwrap_err();
        assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
        assert!(busy.is_concurrency_failure(), "{}", busy);
        assert_eq!(busy.code().map(|code| code & 0xff), Some(5));
        assert!(!waiting.connection.holds_turn);
        assert_eq!((turn_of(&options).waiting(), reactor.waits().timers), (0, 0));
        holder.rollback().unwrap();
        assert_eq!(block_on(waiting.execute(ADD, params!["in time"])).unwrap(), 1);
        block_on(waiting.execute("DELETE FROM deck", params![])).unwrap();
    }
}

#[test]
fn a_snapshot_that_is_too_old_is_not_waited_out() {
    let (_file, options, _db, reactor) = made("async-snapshot", 1);
    let mut writer = options.open().unwrap();
    let mut reader = block_on(options.open_async(&reactor)).unwrap();
    block_on(reader.execute_batch("BEGIN; SELECT count(*) FROM deck")).unwrap();
    block_on(reader.query("SELECT name FROM deck", params![])).unwrap();
    writer.execute(ADD, params!["newer"]).unwrap();
    // An hour of patience, and none of it used.
    let stale = Task::new(reader.execute(ADD, params!["older"])).poll().expect("no wait").unwrap_err();
    assert_eq!(stale.code(), Some(517));
    // The turn that the write took is back.
    turn_of(&options).take(Duration::ZERO).unwrap();
    turn_of(&options).give_back();
    block_on(reader.rollback()).unwrap();
}

#[test]
fn a_turn_that_was_waited_for_goes_back_though_its_statement_fails() {
    let (_file, options, _db, reactor) = made("async-gone", 1);
    let mut holder = options.open().unwrap();
    let mut waiting = block_on(options.clone().statement_cache(0).open_async(&reactor)).unwrap();
    holder.begin(&TransactionOptions::new()).unwrap();
    let mut late = Task::new(waiting.execute("DELETE FROM card", params![]));
    assert!(late.poll().is_none());
    // The table is gone once the turn comes, so the statement fails.
    holder.execute_batch("DROP TABLE card").unwrap();
    holder.commit().unwrap();
    assert_eq!(late.poll().unwrap().unwrap_err().kind(), ErrorKind::Statement);
    drop(late);
    turn_of(&options).take(Duration::ZERO).unwrap();
    turn_of(&options).give_back();
}

#[test]
fn a_script_goes_on_where_a_lock_stopped_it() {
    let (file, _options, db, _reactor) = made("async-script", 1);
    let mut far = crate::SqliteOptions::file(&file.path).open().unwrap();
    far.begin(&TransactionOptions::new()).unwrap();
    far.execute(ADD, params!["far"]).unwrap();
    // The temporary table is the connection's own, which no lock of the file's keeps it from; made twice, it is an error.
    let mut script = Task::new(db.execute_batch("CREATE TEMP TABLE near (n INTEGER); INSERT INTO near VALUES (1); INSERT INTO deck (name) SELECT 'near ' || count(*) FROM near; -- 끝"));
    assert!(script.poll().is_none());
    far.commit().unwrap();
    script.finish().unwrap();
    assert_eq!(names(&file), ["far", "near 1"]);
}

#[test]
fn no_row_is_handed_over_twice() {
    let file = TempDb::new("async-rows");
    let reactor = Reactor::start().unwrap();
    // With a rollback journal, a reader keeps a writer from committing, which a statement does after its last row.
    let options = crate::SqliteOptions::file(&file.path).setup("PRAGMA journal_mode = DELETE").busy_timeout(Duration::from_millis(100));
    let mut reader = options.open().unwrap();
    reader.execute_batch(schema()).unwrap();
    reader.execute(ADD, params!["a"]).unwrap();
    let mut writer = block_on(options.open_async(&reactor)).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    assert_eq!(reader.query("SELECT name FROM deck", params![]).unwrap().len(), 1);
    let mut handed = 0;
    let refused = block_on(writer.query_each("INSERT INTO deck (name) VALUES ('b'), ('c') RETURNING name", params![], Fetch::Configured, &mut |_| {
        handed += 1;
        Ok(())
    }))
    .unwrap_err();
    assert_eq!((handed, refused.code().map(|code| code & 0xff)), (2, Some(5)));
    assert_eq!(writer.in_transaction(), Some(false));
    // `execute`, which hands nothing over, waits for the reader, and succeeds once it has gone.
    let mut waiting = Task::new(writer.execute("INSERT INTO deck (name) VALUES ('d')", params![]));
    assert!(waiting.poll().is_none());
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(waiting.finish().unwrap(), 1);
    assert_eq!(reader.query("SELECT name FROM deck", params![]).unwrap().len(), 2);
}

#[test]
fn a_connection_waits_to_open_for_a_file_that_another_holds() {
    let file = TempDb::new("async-open");
    let reactor = Reactor::start().unwrap();
    let mut holder = crate::SqliteOptions::file(&file.path).setup("PRAGMA journal_mode = DELETE").open().unwrap();
    holder.execute_batch(schema()).unwrap();
    holder.begin(&TransactionOptions::new()).unwrap();
    holder.execute(ADD, params!["held"]).unwrap();
    let options = crate::SqliteOptions::file(&file.path);
    let mut opening = Task::new(options.open_async(&reactor));
    assert!(opening.poll().is_none());
    drop(opening);
    let mut opening = Task::new(options.open_async(&reactor));
    assert!(opening.poll().is_none());
    holder.commit().unwrap();
    drop(holder);
    let mut opened = opening.finish().unwrap();
    assert_eq!(block_on(opened.query("PRAGMA journal_mode", params![])).unwrap()[0].get::<String>("journal_mode").unwrap(), "wal");
    assert_eq!(reactor.waits().timers, 0);
}

#[test]
fn the_turn_wakes_the_one_that_has_waited_longest() {
    let turn = WriteTurn::default();
    let reactor = Reactor::start().unwrap();
    let long = Duration::from_secs(3600);
    turn.take(Duration::ZERO).unwrap();
    let mut first = Task::new(turn.wait(&reactor, long));
    let mut second = Task::new(turn.wait(&reactor, long));
    let mut third = Task::new(turn.wait(&reactor, long));
    assert!(first.poll().is_none() && second.poll().is_none() && third.poll().is_none());
    turn.give_back();
    assert_eq!((first.rung(), second.rung(), third.rung()), (1, 0, 0));
    // Another comes first; the one that was woken keeps its place in front of the others.
    turn.take(Duration::ZERO).unwrap();
    assert!(first.poll().is_none());
    turn.give_back();
    assert_eq!((first.rung(), second.rung(), third.rung()), (2, 0, 0));
    // It is dropped without having looked, and the next is woken in its stead.
    drop(first);
    assert_eq!((second.rung(), third.rung()), (1, 0));
    assert!(second.poll().unwrap().is_ok());
    drop(second);
    assert_eq!((turn.waiting(), third.rung()), (1, 0));
    // One that is dropped before it was woken wakes nobody.
    let mut fourth = Task::new(turn.wait(&reactor, long));
    assert!(fourth.poll().is_none());
    drop(fourth);
    assert_eq!((turn.waiting(), third.rung()), (1, 0));
    turn.give_back();
    assert!(third.poll().unwrap().is_ok());
    assert_eq!(turn.waiting(), 0);
    turn.give_back();
}

#[test]
fn a_later_poll_changes_whom_the_turn_wakes() {
    let turn = WriteTurn::default();
    let reactor = Reactor::start().unwrap();
    turn.take(Duration::ZERO).unwrap();
    let mut waiting = Task::new(turn.wait(&reactor, Duration::from_secs(3600)));
    assert!(waiting.poll().is_none());
    let before = std::mem::replace(&mut waiting.bell, Arc::new(Bell { rung: AtomicUsize::new(0) }));
    assert!(waiting.poll().is_none());
    turn.give_back();
    assert_eq!((before.rung.load(Ordering::SeqCst), waiting.rung()), (0, 1));
}

#[test]
fn a_turn_that_comes_as_the_time_runs_out_is_taken() {
    let turn = WriteTurn::default();
    let reactor = Reactor::start().unwrap();
    turn.take(Duration::ZERO).unwrap();
    let mut waiting = Task::new(turn.wait(&reactor, Duration::from_millis(20)));
    assert!(waiting.poll().is_none());
    thread::sleep(Duration::from_millis(40));
    turn.give_back();
    assert!(waiting.poll().unwrap().is_ok());
    turn.give_back();
}

/// The two halves over one file, whose writers share a turn: threads sleep for it and futures wait for it.
#[test]
fn threads_and_futures_take_turns_and_lose_no_write() {
    const EACH: i64 = 30;
    let (file, options, db, reactor) = made("async-mixed", 6);
    options.open().unwrap().execute_batch("CREATE TABLE counter (n INTEGER NOT NULL); INSERT INTO counter VALUES (0)").unwrap();
    let plain = options.clone().pool(6);
    let mut threads = Vec::new();
    for at in 0..16 {
        let (db, plain) = (db.clone(), plain.clone());
        threads.push(thread::spawn(move || -> Result<(), DbError> {
            for round in 0..EACH {
                if at % 2 == 0 {
                    plain.transaction(|tx| {
                        let n = tx.query("SELECT n FROM counter", params![])?[0].get::<i64>("n")?;
                        tx.execute("UPDATE counter SET n = ?", params![n + 1])
                    })?;
                    continue;
                }
                // Every fifth is dropped, wherever it is then, before it is run to its end.
                let count = || {
                    db.transaction(|tx| {
                        Box::pin(async move {
                            let n = tx.query("SELECT n FROM counter", params![]).await?[0].get::<i64>("n")?;
                            tx.execute("UPDATE counter SET n = ?", params![n + 1]).await
                        })
                    })
                };
                if round % 5 == 0 {
                    let mut dropped = Task::new(count());
                    if dropped.poll().is_some() {
                        continue;
                    }
                }
                block_on(count())?;
            }
            Ok(())
        }));
    }
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let mut check = crate::SqliteOptions::file(&file.path).open().unwrap();
    assert_eq!(check.query("SELECT n FROM counter", params![]).unwrap()[0].get::<i64>("n").unwrap(), 16 * EACH);
    assert_clean(&db, &options, &reactor);
}

#[test]
fn a_lock_is_the_write_transaction_and_holds_no_thread_while_it_is_waited_for() {
    let (file, options, db, reactor) = made("async-lock", 1);
    let mut holder = options.open().unwrap();
    holder.begin(&TransactionOptions::new()).unwrap();
    let mut connection = block_on(db.connection()).unwrap();
    let refused: Result<(), DbError> = block_on(connection.with_lock("a", Duration::ZERO, |_| Box::pin(async { Ok(()) })));
    assert!(refused.unwrap_err().is_concurrency_failure());
    let mut waiting = Task::new(connection.with_lock("a", Duration::from_secs(30), |locked| {
        Box::pin(async move { locked.execute(ADD, params!["locked"]).await })
    }));
    assert!(waiting.poll().is_none());
    holder.commit().unwrap();
    assert_eq!(waiting.finish().unwrap(), 1);
    drop(connection);
    assert_eq!(names(&file), ["locked"]);
    assert_clean(&db, &options, &reactor);
}

#[test]
fn a_url_opens_an_async_pool() {
    let reactor = Reactor::start().unwrap();
    let db = Drivers::new().with(crate::SqliteDriver).open_async("sqlite::memory:", &reactor, PoolConfig::default()).unwrap();
    assert_eq!((db.state().max, db.target().system.as_str()), (1, "sqlite"));
    block_on(async {
        db.execute_batch(schema()).await.unwrap();
        assert_eq!(db.insert(ADD, params!["a"], "id").await.unwrap(), 1);
        assert_eq!(db.query("SELECT name FROM deck", params![]).await.unwrap().len(), 1);
    });
    let refused = Drivers::new().with(crate::SqliteDriver).open_async("sqlite:todo.db?mode=ro", &reactor, PoolConfig::default()).err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::Usage);
}
