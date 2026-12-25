//! The async half, over a driver made for these tests, whose every call waits as often as the test says. Most tests poll a
//! future by hand and drop it at each of its waits in turn.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Limit, Reactor};

use crate::*;

/// One session, as the server sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Session {
    has_transaction: bool,
    has_lock: bool,
    /// A reply was sent that nobody has read.
    is_unread: bool,
    is_closed: bool,
}

/// What the made driver's connections talk to.
#[derive(Default)]
struct Server {
    /// Each call as it reaches the server, after the session's number: `1 BEGIN`.
    log: Vec<String>,
    sessions: Vec<Session>,
    /// How often each statement is polled in vain before its reply is there, and the same for `connect` and `ping`.
    waits: usize,
    connect_waits: usize,
    ping_waits: usize,
    /// How many of the next pings fail.
    failing_pings: usize,
    /// How many of the next questions for a lock find it taken.
    busy: usize,
    /// A lock is the database's write transaction, as SQLite's is.
    locks_by_transaction: bool,
    /// The text of a statement that fails, and with what.
    fails: Option<(&'static str, ErrorKind)>,
    /// An error doesn't say whether a transaction is open, as on MySQL.
    is_vague: bool,
    /// The database rolls the transaction back over an error, as MySQL does for a deadlock's victim.
    ends_transactions: bool,
}

/// Longer than any test polls.
const NEVER: usize = usize::MAX;

type Shared = Arc<Mutex<Server>>;

/// Is ready at the poll after `times`, each of which wakes at once, as a socket that is quick does.
async fn pause(times: usize) {
    let mut left = times;
    poll_fn(|context: &mut Context<'_>| {
        if left == 0 {
            return Poll::Ready(());
        }
        if left != NEVER {
            left -= 1;
            context.waker().wake_by_ref();
        }
        Poll::Pending
    })
    .await
}

struct Made {
    server: Shared,
    /// Its place in `Server::sessions`, and one less than its number in the log.
    index: usize,
    known: Option<bool>,
}

impl Made {
    /// Sends `text`, which has its effect at once, and waits for the reply.
    async fn say(&mut self, text: &str) -> Result<(), DbError> {
        let (waits, fails, is_vague) = {
            let mut server = self.server.lock().unwrap();
            let server = &mut *server;
            let session = &mut server.sessions[self.index];
            assert!(!session.is_unread, "{} is sent while a reply waits to be read", text);
            session.is_unread = true;
            server.log.push(format!("{} {}", self.index + 1, text));
            let fails = server.fails.filter(|(statement, _)| text == *statement).map(|(_, kind)| DbError::new(kind, "refused"));
            if fails.is_none() {
                match text {
                    "BEGIN" => session.has_transaction = true,
                    "COMMIT" | "ROLLBACK" => session.has_transaction = false,
                    _ => {}
                }
            } else if server.ends_transactions {
                session.has_transaction = false;
            }
            (server.waits, fails, server.is_vague)
        };
        pause(waits).await;
        let mut server = self.server.lock().unwrap();
        let session = &mut server.sessions[self.index];
        session.is_unread = false;
        // Until here it says what the reply before said, as a driver does that knows of no reply to come.
        self.known = if fails.is_none() || !is_vague { Some(session.has_transaction) } else { None };
        match fails {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        let mut server = self.server.lock().unwrap();
        server.sessions[self.index].is_closed = true;
        server.log.push(format!("{} closed", self.index + 1));
    }
}

fn shown(sql: &str, params: &[Value]) -> String {
    let mut text = String::from(sql);
    for param in params {
        text.push_str(&format!(" [{}]", param));
    }
    text
}

impl AsyncConnection for Made {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        Box::pin(async move { self.say(&shown(sql, params)).await.map(|()| 1) })
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        Box::pin(async move {
            self.say(&shown(sql, params)).await?;
            let columns = Arc::new(vec![String::from("id")]);
            Ok(vec![Row::new(columns.clone(), vec![Value::Int(1)]), Row::new(columns, vec![Value::Int(2)])])
        })
    }

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        Box::pin(self.say(sql))
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], _key: &'a str) -> Waiting<'a, i64> {
        Box::pin(async move { self.say(&shown(sql, params)).await.map(|()| 7) })
    }

    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        Box::pin(async move {
            if !options.is_default() {
                self.say(&format!("SET {}", options.begin_sql())).await?;
            }
            self.say("BEGIN").await
        })
    }

    fn in_transaction(&self) -> Option<bool> {
        self.known
    }

    fn ask_in_transaction(&mut self) -> Waiting<'_, bool> {
        Box::pin(async move {
            self.say("ASK").await?;
            let is_open = self.server.lock().unwrap().sessions[self.index].has_transaction;
            Ok(is_open)
        })
    }

    fn lock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, Lock> {
        Box::pin(async move {
            if self.server.lock().unwrap().locks_by_transaction {
                self.say("BEGIN").await?;
                return Ok(Lock::HeldByTransaction);
            }
            self.say(&format!("LOCK {}", name)).await?;
            let mut server = self.server.lock().unwrap();
            if server.busy > 0 {
                server.busy -= 1;
                return Ok(Lock::Busy);
            }
            server.sessions[self.index].has_lock = true;
            Ok(Lock::Held)
        })
    }

    fn unlock<'a>(&'a mut self, name: &'a str) -> Waiting<'a, ()> {
        Box::pin(async move {
            self.say(&format!("UNLOCK {}", name)).await?;
            self.server.lock().unwrap().sessions[self.index].has_lock = false;
            Ok(())
        })
    }

    fn ping(&mut self) -> Waiting<'_, ()> {
        Box::pin(async move {
            let (waits, fails) = {
                let mut server = self.server.lock().unwrap();
                server.log.push(format!("{} PING", self.index + 1));
                server.sessions[self.index].is_unread = true;
                let fails = server.failing_pings > 0;
                server.failing_pings = server.failing_pings.saturating_sub(1);
                (server.ping_waits, fails)
            };
            pause(waits).await;
            self.server.lock().unwrap().sessions[self.index].is_unread = false;
            if fails { Err(DbError::connection("gone")) } else { Ok(()) }
        })
    }
}

struct Opener {
    server: Shared,
}

impl Connect for Opener {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        Err(DbError::usage("made for futures alone"))
    }

    fn target(&self) -> DbTarget {
        DbTarget::new("made")
    }
}

impl AsyncConnect for Opener {
    fn connect_async<'a>(&'a self, _reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        Box::pin(async move {
            let waits = self.server.lock().unwrap().connect_waits;
            pause(waits).await;
            let mut server = self.server.lock().unwrap();
            if matches!(server.fails, Some(("CONNECT", _))) {
                return Err(DbError::connection("refused"));
            }
            server.sessions.push(Session::default());
            let made: Box<dyn AsyncConnection> = Box::new(Made { server: self.server.clone(), index: server.sessions.len() - 1, known: Some(false) });
            Ok(made)
        })
    }
}

fn config(max: usize) -> PoolConfig {
    // No test here waits that long, so a check, and a time that is up, show only where a test asks for them.
    PoolConfig { max_connections: max, acquire_timeout: Duration::from_secs(3600), validation_interval: Duration::from_secs(3600) }
}

fn made_with(config: PoolConfig) -> (AsyncDatabase, Shared, Reactor) {
    let reactor = Reactor::start().unwrap();
    let server: Shared = Arc::new(Mutex::new(Server::default()));
    (AsyncDatabase::new(Opener { server: server.clone() }, &reactor, config), server, reactor)
}

fn made(max: usize) -> (AsyncDatabase, Shared, Reactor) {
    made_with(config(max))
}

fn log_of(server: &Shared) -> Vec<String> {
    server.lock().unwrap().log.clone()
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
}

/// That no session which the pool keeps, or anyone still holds, has anything left from a future that was dropped, and
/// that the pool counts right.
fn assert_clean(db: &AsyncDatabase, server: &Shared, at: usize) {
    let server = server.lock().unwrap();
    let kept: Vec<Session> = server.sessions.iter().copied().filter(|session| !session.is_closed).collect();
    assert!(kept.iter().all(|session| *session == Session::default()), "dropped at wait {}: {:?}, {:?}", at, kept, server.log);
    let state = db.state();
    assert_eq!((state.used, state.idle, state.waiting), (0, kept.len(), 0), "dropped at wait {}: {:?}", at, server.log);
}

#[test]
fn the_methods_do_what_the_plain_ones_do() {
    let (db, server, _reactor) = made(2);
    let seen = block_on(async {
        assert_eq!(db.execute("A ?", params![1]).await?, 1);
        assert_eq!(db.query("B", params![]).await?.len(), 2);
        assert_eq!(db.query_one("C", &vec![Value::Int(3)]).await?.unwrap().get::<i64>("id")?, 1);
        assert_eq!(db.query_map("D :d", named_params! { d: "x" }, |row| row.get::<i64>("id")).await?, vec![1, 2]);
        assert_eq!(db.insert("E IN (:list)", named_params! { list: list(vec![1, 2]) }, "id").await?, 7);
        let mut ids = Vec::new();
        assert_eq!(db.query_each("F", &[Value::Int(6)], |row| { ids.push(row.get::<i64>("id")?); Ok(()) }).await?, 2);
        assert_eq!(db.execute_many("G ?", &[vec![Value::Int(1)], vec![Value::Int(2)]]).await?, 2);
        assert_eq!(db.execute_many("H :h", &vec![NamedParams::new().add("h", 1), NamedParams::new().add("h", 2)]).await?, 2);
        db.execute_batch("I; J").await?;
        Ok::<Vec<i64>, DbError>(ids)
    });
    assert_eq!(seen.unwrap(), vec![1, 2]);
    let expected = ["1 A ? [1]", "1 B", "1 C [3]", "1 D ? [x]", "1 E IN (?, ?) [1] [2]", "1 F [6]", "1 G ? [1]", "1 G ? [2]", "1 H ? [1]", "1 H ? [2]", "1 I; J"];
    assert_eq!(log_of(&server), expected);
    // What `bind` refuses reaches no driver and no connection.
    let refused = block_on(db.execute("K :k", named_params! { l: 1 })).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Usage);
    let refused = block_on(db.execute_many("K IN (:k)", &vec![NamedParams::new().add("k", list(vec![1])), NamedParams::new().add("k", list(vec![1, 2]))])).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Usage);
    assert_eq!(log_of(&server).len(), expected.len());
    assert_clean(&db, &server, 0);
}

/// Parameters of an application's own, with `bind` alone.
struct Twice(i64);

impl Params for Twice {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Value]) -> Result<T, DbError>,
    {
        run(&format!("{}!", sql), &[Value::Int(self.0), Value::Int(self.0)])
    }
}

impl BatchParams for Twice {
    fn bind<T, F>(self, sql: &str, run: F) -> Result<T, DbError>
    where
        F: FnOnce(&str, &[Vec<Value>]) -> Result<T, DbError>,
    {
        run(sql, &[vec![Value::Int(self.0)], vec![Value::Int(self.0)]])
    }
}

#[test]
fn parameters_with_bind_alone_are_copied() {
    let (db, server, _reactor) = made(1);
    block_on(db.execute("A", Twice(4))).unwrap();
    block_on(db.execute_many("B", Twice(5))).unwrap();
    assert_eq!(log_of(&server), ["1 A! [4] [4]", "1 B [5]", "1 B [5]"]);
}

#[test]
fn a_transaction_commits_or_rolls_back() {
    let (db, server, _reactor) = made(1);
    let title = String::from("x");
    // The closure borrows what is around it, and gives its own error.
    let id = block_on(db.transaction(|tx| Box::pin(async { tx.insert("A ?", params![title.as_str()], "id").await })));
    assert_eq!(id.unwrap(), 7);
    let failed: Result<(), DbError> = block_on(db.transaction_with(TransactionOptions::new().read_only(), |tx| {
        Box::pin(async move {
            tx.execute("B", params![]).await?;
            Err(DbError::usage("no"))
        })
    }));
    assert_eq!(failed.unwrap_err().kind(), ErrorKind::Usage);
    let marked: Result<(), DbError> = block_on(db.transaction(|tx| {
        Box::pin(async move {
            tx.set_rollback_only();
            assert!(tx.is_rollback_only() && tx.in_transaction());
            Ok(())
        })
    }));
    marked.unwrap();
    assert_eq!(log_of(&server), ["1 BEGIN", "1 A ? [x]", "1 COMMIT", "1 SET BEGIN READ ONLY", "1 BEGIN", "1 B", "1 ROLLBACK", "1 BEGIN", "1 ROLLBACK"]);
}

#[test]
fn a_transaction_inside_another_is_a_savepoint() {
    let (db, server, _reactor) = made(1);
    let kept: Result<(), DbError> = block_on(db.transaction(|tx| {
        Box::pin(async move {
            let inner: Result<(), DbError> = tx
                .transaction(|tx| {
                    Box::pin(async move {
                        tx.execute("A", params![]).await?;
                        Err(DbError::usage("no"))
                    })
                })
                .await;
            assert!(inner.is_err());
            tx.transaction(|tx| Box::pin(async move { tx.execute("B", params![]).await })).await?;
            let refused = tx.transaction_with(TransactionOptions::new().read_only(), |_tx| Box::pin(async move { Ok::<(), DbError>(()) })).await;
            assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
            Ok(())
        })
    }));
    kept.unwrap();
    let expected = [
        "1 BEGIN",
        "1 SAVEPOINT keratine_1",
        "1 A",
        "1 ROLLBACK TO SAVEPOINT keratine_1; RELEASE SAVEPOINT keratine_1",
        "1 SAVEPOINT keratine_1",
        "1 B",
        "1 RELEASE SAVEPOINT keratine_1",
        "1 COMMIT",
    ];
    assert_eq!(log_of(&server), expected);
}

#[test]
fn a_savepoint_that_cannot_be_ended_rolls_back_the_whole() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().fails = Some(("RELEASE SAVEPOINT keratine_1", ErrorKind::Statement));
    let refused: Result<(), DbError> = block_on(db.transaction(|tx| {
        Box::pin(async move {
            assert!(tx.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await })).await.is_err());
            Ok(())
        })
    }));
    assert!(refused.unwrap_err().message().contains("savepoint"));
    assert_eq!(log_of(&server).last().map(|entry| entry.as_str()), Some("1 ROLLBACK"));
    assert_clean(&db, &server, 0);
}

#[test]
fn a_transaction_that_the_database_ended_runs_nothing_more() {
    // Once with a driver that knows it from the error, and once with one that has to ask.
    for is_vague in [false, true] {
        let (db, server, _reactor) = made(1);
        {
            let mut server = server.lock().unwrap();
            server.fails = Some(("A", ErrorKind::Concurrency));
            server.ends_transactions = true;
            server.is_vague = is_vague;
        }
        let lost: Result<(), DbError> = block_on(db.transaction(|tx| {
            Box::pin(async move {
                assert!(tx.execute("A", params![]).await.is_err());
                assert_eq!(tx.execute("B", params![]).await.unwrap_err().kind(), ErrorKind::Concurrency);
                Ok(())
            })
        }));
        assert_eq!(lost.unwrap_err().kind(), ErrorKind::Concurrency);
        let expected: &[&str] = if is_vague { &["1 BEGIN", "1 A", "1 ASK", "1 ROLLBACK"] } else { &["1 BEGIN", "1 A", "1 ROLLBACK"] };
        assert_eq!(log_of(&server), expected);
        assert_clean(&db, &server, 0);
    }
}

#[test]
fn a_transaction_that_a_script_left_open_is_not_kept() {
    let (db, server, _reactor) = made(1);
    // A call of the database's own can wait for the ROLLBACK, and a holder's drop can't, so it closes.
    block_on(db.execute_batch("BEGIN")).unwrap();
    assert_eq!(log_of(&server), ["1 BEGIN", "1 ROLLBACK"]);
    assert_clean(&db, &server, 0);
    let mut held = block_on(db.connection()).unwrap();
    block_on(held.execute_batch("BEGIN")).unwrap();
    drop(held);
    assert_eq!(log_of(&server), ["1 BEGIN", "1 ROLLBACK", "1 BEGIN", "1 closed"]);
    assert_clean(&db, &server, 0);
    // And if the ROLLBACK fails.
    server.lock().unwrap().fails = Some(("ROLLBACK", ErrorKind::Statement));
    block_on(db.execute_batch("BEGIN")).unwrap();
    assert_eq!(log_of(&server)[4..], ["2 BEGIN", "2 ROLLBACK", "2 closed"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn after_an_error_that_says_nothing_the_driver_asks() {
    let (db, server, _reactor) = made(1);
    {
        let mut server = server.lock().unwrap();
        server.fails = Some(("A", ErrorKind::UniqueViolation));
        server.is_vague = true;
    }
    assert!(block_on(db.execute("A", params![])).unwrap_err().is_unique_violation());
    // The connection is as good as before, and in a transaction whose ROLLBACK comes next nothing is asked.
    let failed: Result<u64, DbError> = block_on(db.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await })));
    assert!(failed.unwrap_err().is_unique_violation());
    assert_eq!(log_of(&server), ["1 A", "1 ASK", "1 BEGIN", "1 A", "1 ROLLBACK"]);
    assert_clean(&db, &server, 0);
    // If the question fails too, nobody knows, and the connection is closed.
    server.lock().unwrap().fails = Some(("B", ErrorKind::Statement));
    let mut held = block_on(db.connection()).unwrap();
    assert!(block_on(held.execute("B", params![])).is_err());
    drop(held);
    assert_eq!(db.state().idle, 1);
    server.lock().unwrap().fails = Some(("C", ErrorKind::Connection));
    assert!(block_on(db.execute("C", params![])).is_err());
    assert_eq!(db.state().idle, 0);
}

#[test]
fn a_commit_that_the_database_refused_is_rolled_back() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().fails = Some(("COMMIT", ErrorKind::ForeignKeyViolation));
    let mut held = block_on(db.connection()).unwrap();
    let refused: Result<u64, DbError> = block_on(held.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await })));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::ForeignKeyViolation);
    // The holder goes on, outside it.
    block_on(held.execute("B", params![])).unwrap();
    drop(held);
    assert_eq!(log_of(&server), ["1 BEGIN", "1 A", "1 COMMIT", "1 ROLLBACK", "1 B"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_connection_that_broke_runs_nothing_more() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().fails = Some(("A", ErrorKind::Connection));
    let broken: Result<(), DbError> = block_on(db.transaction(|tx| {
        Box::pin(async move {
            assert!(tx.execute("A", params![]).await.is_err());
            assert_eq!(tx.execute("B", params![]).await.unwrap_err().kind(), ErrorKind::Connection);
            Ok(())
        })
    }));
    assert_eq!(broken.unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(log_of(&server), ["1 BEGIN", "1 A", "1 closed"]);
    assert_clean(&db, &server, 0);
}

// The pool.

#[test]
fn a_returned_connection_wakes_the_one_that_waited_longest() {
    let (db, server, _reactor) = made(1);
    let mut held = block_on(db.connection()).ok();
    let mut waiting: Vec<Task<'_, Result<AsyncPooledConnection, DbError>>> = (0..3).map(|_| Task::new(db.connection())).collect();
    for task in waiting.iter_mut() {
        assert!(task.poll().is_none());
    }
    assert_eq!(db.state(), PoolState { used: 1, idle: 0, max: 1, waiting: 3 });
    // Each in its turn, one at a time, and nobody else is disturbed.
    for turn in 0..3 {
        held = None;
        let rung: Vec<usize> = waiting.iter().map(|task| task.rung()).collect();
        assert_eq!(rung, (0..3).map(|i| if i <= turn { 1 } else { 0 }).collect::<Vec<usize>>());
        assert_eq!(db.state().waiting, 3 - turn);
        held = waiting[turn].poll().and_then(|given| given.ok());
        assert!(held.is_some());
        assert_eq!(db.state().waiting, 2 - turn);
    }
    drop(held);
    drop(waiting);
    assert_eq!(server.lock().unwrap().sessions.len(), 1);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_newcomer_may_be_first_and_the_woken_one_keeps_its_turn() {
    let (db, server, _reactor) = made(1);
    let held = block_on(db.connection()).unwrap();
    let mut first = Task::new(db.connection());
    let mut second = Task::new(db.connection());
    assert!(first.poll().is_none() && second.poll().is_none());
    drop(held);
    // #66's handoff: whoever runs takes it.
    let newcomer = Task::new(db.connection()).poll().unwrap().unwrap();
    assert!(first.poll().is_none());
    assert_eq!((first.rung(), second.rung()), (1, 0));
    drop(newcomer);
    assert_eq!((first.rung(), second.rung()), (2, 0));
    let held = first.poll().unwrap().unwrap();
    drop(held);
    assert_eq!(second.rung(), 1);
    drop(second);
    drop(first);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_later_poll_changes_whom_to_wake() {
    let (db, _server, _reactor) = made(1);
    let held = block_on(db.connection()).unwrap();
    let mut waiting = Task::new(db.connection());
    assert!(waiting.poll().is_none());
    // As when the future goes from one task to another between two polls.
    let first = std::mem::replace(&mut waiting.bell, Arc::new(Bell { rung: AtomicUsize::new(0) }));
    assert!(waiting.poll().is_none());
    drop(held);
    assert_eq!((first.rung.load(Ordering::SeqCst), waiting.rung()), (0, 1));
}

#[test]
fn a_waiter_that_is_dropped_loses_no_connection() {
    let (db, server, _reactor) = made(1);
    let held = block_on(db.connection()).unwrap();
    let mut first = Task::new(db.connection());
    let mut second = Task::new(db.connection());
    let mut third = Task::new(db.connection());
    // Dropped before it ever waited.
    drop(Task::new(db.connection()));
    assert!(first.poll().is_none() && second.poll().is_none() && third.poll().is_none());
    // While it waits: it is no longer there to be woken.
    drop(first);
    assert_eq!(db.state().waiting, 2);
    drop(held);
    assert_eq!((second.rung(), third.rung()), (1, 0));
    // Woken, and dropped before it could look: the next one is woken in its stead.
    drop(second);
    assert_eq!(third.rung(), 1);
    let held = third.poll().unwrap().unwrap();
    drop(held);
    drop(third);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_waiter_whose_time_is_up_as_it_is_handed_a_connection_takes_it() {
    let (db, server, reactor) = made_with(PoolConfig { acquire_timeout: Duration::from_millis(50), ..config(1) });
    let held = block_on(db.connection()).unwrap();
    let mut first = Task::new(db.connection());
    let mut second = Task::new(db.connection());
    assert!(first.poll().is_none() && second.poll().is_none());
    thread::sleep(Duration::from_millis(80));
    drop(held);
    // Both times are over, and one of them has a connection to take.
    let held = first.poll().unwrap().unwrap();
    assert_eq!(second.poll().unwrap().err().map(|error| error.kind()), Some(ErrorKind::PoolTimeout));
    drop(held);
    drop(first);
    drop(second);
    assert_clean(&db, &server, 0);
    // One whose own caller gives it up at that moment passes the connection on.
    let held = block_on(db.connection()).unwrap();
    let mut first = Task::new(reactor.timeout(Limit::new("patience", Duration::from_millis(1)), std::future::pending::<()>()));
    let mut second = Task::new(db.connection());
    let mut third = Task::new(db.connection());
    assert!(first.poll().is_none() && second.poll().is_none() && third.poll().is_none());
    drop(held);
    drop(second);
    assert_eq!(third.rung(), 1);
    assert!(third.poll().unwrap().is_ok());
}

#[test]
fn acquire_timeout_ends_a_wait_and_leaves_nothing() {
    let (db, server, reactor) = made_with(PoolConfig { acquire_timeout: Duration::from_millis(60), ..config(1) });
    let held = block_on(db.connection()).unwrap();
    let started = Instant::now();
    let refused = block_on(db.execute("A", params![])).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PoolTimeout);
    assert!(started.elapsed() >= Duration::from_millis(60));
    assert_eq!(db.state(), PoolState { used: 1, idle: 0, max: 1, waiting: 0 });
    assert_eq!(reactor.waits().timers, 0);
    drop(held);
    assert_eq!(block_on(db.execute("A", params![])).unwrap(), 1);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_failed_opening_gives_its_place_to_the_next() {
    let (db, server, _reactor) = made(1);
    {
        let mut server = server.lock().unwrap();
        server.connect_waits = 1;
        server.fails = Some(("CONNECT", ErrorKind::Connection));
    }
    let mut first = Task::new(db.connection());
    let mut second = Task::new(db.connection());
    assert!(first.poll().is_none() && second.poll().is_none());
    assert_eq!(db.state(), PoolState { used: 1, idle: 0, max: 1, waiting: 1 });
    assert_eq!(first.poll().unwrap().err().map(|error| error.kind()), Some(ErrorKind::Connection));
    assert_eq!(second.rung(), 1);
    server.lock().unwrap().fails = None;
    assert!(second.poll().is_none());
    assert!(second.poll().unwrap().is_ok());
    assert_clean(&db, &server, 0);
}

#[test]
fn a_caller_dropped_while_its_connection_opens_or_is_checked_gives_the_place_back() {
    let (db, server, _reactor) = made_with(PoolConfig { validation_interval: Duration::ZERO, ..config(1) });
    server.lock().unwrap().connect_waits = NEVER;
    let mut opening = Task::new(db.connection());
    let mut waiting = Task::new(db.connection());
    assert!(opening.poll().is_none() && waiting.poll().is_none());
    drop(opening);
    assert_eq!(waiting.rung(), 1);
    drop(waiting);
    assert_eq!(db.state().used, 0);
    server.lock().unwrap().connect_waits = 0;
    drop(block_on(db.connection()).unwrap());
    // Checked, with the answer on its way: that connection isn't one to keep.
    server.lock().unwrap().ping_waits = NEVER;
    let mut checking = Task::new(db.connection());
    let mut waiting = Task::new(db.connection());
    assert!(checking.poll().is_none() && waiting.poll().is_none());
    drop(checking);
    assert_eq!(waiting.rung(), 1);
    assert_eq!(log_of(&server), ["1 PING", "1 closed"]);
    assert!(waiting.poll().unwrap().is_ok());
    assert_clean(&db, &server, 0);
}

#[test]
fn a_resting_connection_is_checked_after_the_interval_and_no_longer_than_a_second() {
    let (db, server, _reactor) = made_with(PoolConfig { validation_interval: Duration::ZERO, ..config(2) });
    let both = (block_on(db.connection()).unwrap(), block_on(db.connection()).unwrap());
    drop(both);
    // The first is dead and says so, the second answers.
    server.lock().unwrap().failing_pings = 1;
    block_on(db.execute("A", params![])).unwrap();
    let log = log_of(&server);
    assert_eq!(log.iter().map(|entry| &entry[2..]).collect::<Vec<&str>>(), ["PING", "closed", "PING", "A"]);
    // One that never answers takes a second, and a new one is opened.
    server.lock().unwrap().ping_waits = NEVER;
    let started = Instant::now();
    block_on(db.execute("B", params![])).unwrap();
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(log_of(&server).last().map(|entry| entry.as_str()), Some("3 B"));
    assert_clean(&db, &server, 0);
}

#[test]
fn a_dead_connection_and_the_one_in_its_place_have_acquire_timeout_together() {
    // The check has what is left of it, if that is less than its second.
    let (db, server, _reactor) = made_with(PoolConfig { acquire_timeout: Duration::from_millis(80), validation_interval: Duration::ZERO, ..config(1) });
    drop(block_on(db.connection()).unwrap());
    server.lock().unwrap().ping_waits = NEVER;
    let refused = block_on(db.connection()).err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::PoolTimeout);
    assert!(refused.message().contains("didn't answer"), "{}", refused);
    assert_clean(&db, &server, 0);
    // And so has the opening after it, though the driver would wait for ever.
    server.lock().unwrap().ping_waits = 0;
    drop(block_on(db.connection()).unwrap());
    {
        let mut server = server.lock().unwrap();
        server.failing_pings = 1;
        server.connect_waits = NEVER;
    }
    assert_eq!(block_on(db.connection()).err().map(|error| error.kind()), Some(ErrorKind::PoolTimeout));
    assert_clean(&db, &server, 0);
}

#[test]
fn many_callers_over_few_connections_all_get_one_or_give_up() {
    let (db, server, reactor) = made(3);
    server.lock().unwrap().waits = 2;
    let threads: Vec<thread::JoinHandle<usize>> = (0..16usize)
        .map(|i| {
            let (db, reactor) = (db.clone(), reactor.clone());
            thread::spawn(move || {
                let mut done = 0;
                for turn in 0..60usize {
                    // Every third gives up after up to 200 µs, at whatever it is doing then.
                    if (i + turn) % 3 == 0 {
                        let patience = Limit::new("patience", Duration::from_micros((turn as u64 * 37) % 200));
                        let _ = block_on(reactor.timeout(patience, db.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await }))));
                    } else {
                        block_on(db.execute("B", params![])).unwrap();
                        done += 1;
                    }
                }
                done
            })
        })
        .collect();
    let done: usize = threads.into_iter().map(|thread| thread.join().unwrap()).sum();
    assert_eq!(done, 16 * 40);
    assert_clean(&db, &server, 0);
}

// Futures dropped halfway.

/// Runs `begin`'s future anew for each of its waits, drops it there, and has `check` look; gives the number of waits.
fn at_each_wait<B, C>(waits: usize, begin: B, check: C) -> usize
where
    B: for<'d> Fn(&'d AsyncDatabase) -> Waiting<'d, i64>,
    C: Fn(&AsyncDatabase, &Shared, usize),
{
    let mut at = 1;
    loop {
        let (db, server, _reactor) = made(1);
        {
            let mut server = server.lock().unwrap();
            server.waits = waits;
            server.connect_waits = waits;
        }
        let mut task = Task::new(begin(&db));
        for _ in 0..at {
            if task.poll().is_some() {
                return at - 1;
            }
        }
        drop(task);
        check(&db, &server, at);
        assert_clean(&db, &server, at);
        // The pool goes on, on a connection that knows nothing of it.
        server.lock().unwrap().waits = 0;
        block_on(db.execute("NEXT", params![])).unwrap();
        assert_clean(&db, &server, at);
        at += 1;
    }
}

#[test]
fn a_statement_dropped_at_any_wait_closes_its_connection() {
    let waits = at_each_wait(
        2,
        |db| Box::pin(async move { db.insert("A", params![], "id").await }),
        |_db, server, at| {
            let log = log_of(server);
            // Two waits for the connection, and two for the reply.
            let expected: &[&str] = if at <= 2 { &[] } else { &["1 A", "1 closed"] };
            assert_eq!(log, expected, "dropped at wait {}", at);
        },
    );
    assert_eq!(waits, 4);
}

#[test]
fn a_statement_dropped_under_its_holder_breaks_the_connection() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().waits = 1;
    let mut held = block_on(db.connection()).unwrap();
    assert!(Task::new(held.execute("A", params![])).poll().is_none());
    // The next one would take A's reply for its own.
    let refused = block_on(held.execute("B", params![])).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Connection);
    assert!(refused.message().contains("dropped"), "{}", refused);
    drop(held);
    assert_eq!(log_of(&server), ["1 A", "1 closed"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_transaction_dropped_at_any_wait_leaves_none_open() {
    let waits = at_each_wait(
        1,
        |db| {
            Box::pin(async move {
                let id = db
                    .transaction(|tx| {
                        Box::pin(async move {
                            let id = tx.insert("A", params![], "id").await?;
                            // A wait for something else, with no call under way.
                            pause(1).await;
                            tx.transaction(|tx| {
                                Box::pin(async move {
                                    tx.query("B", params![]).await?;
                                    pause(1).await;
                                    Ok::<(), DbError>(())
                                })
                            })
                            .await?;
                            tx.execute("C", params![]).await?;
                            Ok::<i64, DbError>(id)
                        })
                    })
                    .await?;
                pause(1).await;
                Ok(id)
            })
        },
        |_db, server, at| {
            let log = log_of(server);
            let is_done = log.iter().any(|entry| entry == "1 COMMIT") && server.lock().unwrap().sessions[0] == Session::default();
            assert!(log.is_empty() || is_done || log.last().map(|entry| entry.as_str()) == Some("1 closed"), "dropped at wait {}: {:?}", at, log);
        },
    );
    // The connection, seven calls, and the three waits between and after them.
    assert_eq!(waits, 11);
}

#[test]
fn a_transaction_dropped_under_its_holder_breaks_the_connection() {
    // At its first wait inside the work, where no call is under way, and with the statement's reply on its way.
    for polls in [2, 3] {
        let (db, server, _reactor) = made(1);
        server.lock().unwrap().waits = 1;
        let mut held = block_on(db.connection()).unwrap();
        {
            let mut task = Task::new(held.transaction(|tx| {
                Box::pin(async move {
                    pause(1).await;
                    tx.execute("A", params![]).await
                })
            }));
            for _ in 0..polls {
                assert!(task.poll().is_none());
            }
        }
        // It would run in the transaction that nobody ends.
        assert_eq!(block_on(held.execute("B", params![])).unwrap_err().kind(), ErrorKind::Connection);
        drop(held);
        assert_eq!(log_of(&server).last().map(|entry| entry.as_str()), Some("1 closed"));
        assert_clean(&db, &server, polls);
    }
}

#[test]
fn a_savepoint_that_is_dropped_takes_its_transaction_with_it() {
    let (db, server, reactor) = made(1);
    let limit = Limit::new("patience", Duration::from_millis(20));
    // The inner work is given up between two statements, and the outer one goes on as if it had been undone.
    let refused: Result<(), DbError> = block_on(db.transaction(|tx| {
        Box::pin(async {
            let inner = tx.transaction(|tx| {
                Box::pin(async move {
                    tx.execute("A", params![]).await?;
                    pause(NEVER).await;
                    Ok::<(), DbError>(())
                })
            });
            assert!(reactor.timeout(limit, inner).await.is_err());
            Ok(())
        })
    }));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(log_of(&server), ["1 BEGIN", "1 SAVEPOINT keratine_1", "1 A", "1 closed"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_lock_dropped_at_any_wait_goes_with_its_connection() {
    let waits = at_each_wait(
        1,
        |db| {
            Box::pin(async move {
                let mut held = db.connection().await?;
                let id = held
                    .with_lock("jobs", Duration::from_secs(60), |held| {
                        Box::pin(async move {
                            pause(1).await;
                            held.insert("A", params![], "id").await
                        })
                    })
                    .await?;
                Ok::<i64, DbError>(id)
            })
        },
        |_db, server, at| {
            assert!(at == 1 || log_of(server).last().map(|entry| entry.as_str()) == Some("1 closed"), "dropped at wait {}", at);
        },
    );
    assert_eq!(waits, 5);
}

#[test]
fn a_lock_dropped_under_its_holder_breaks_the_connection() {
    let (db, server, _reactor) = made(1);
    let mut held = block_on(db.connection()).unwrap();
    {
        let mut task = Task::new(held.with_lock("jobs", Duration::ZERO, |_held| {
            Box::pin(async move {
                pause(NEVER).await;
                Ok::<(), DbError>(())
            })
        }));
        assert!(task.poll().is_none());
    }
    assert_eq!(block_on(held.execute("A", params![])).unwrap_err().kind(), ErrorKind::Connection);
    drop(held);
    assert_eq!(log_of(&server), ["1 LOCK jobs", "1 closed"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_lock_is_waited_for_and_let_go_whatever_the_work_gives() {
    let (db, server, reactor) = made(1);
    server.lock().unwrap().busy = 1;
    let name = String::from("jobs");
    block_on(async {
        let mut held = db.connection().await.unwrap();
        let started = Instant::now();
        // The work borrows what is around it, runs a transaction, and may not take another lock.
        let done: Result<usize, DbError> = held
            .with_lock(&name, Duration::from_secs(60), |held| {
                Box::pin(async {
                    held.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await })).await?;
                    let second = held.with_lock("more", Duration::ZERO, |_held| Box::pin(async move { Ok::<(), DbError>(()) })).await;
                    assert_eq!(second.unwrap_err().kind(), ErrorKind::Usage);
                    Ok(name.len())
                })
            })
            .await;
        assert_eq!(done.unwrap(), 4);
        assert!(started.elapsed() >= Duration::from_millis(100));
        let failed: Result<(), DbError> = held.with_lock(&name, Duration::ZERO, |_held| Box::pin(async move { Err(DbError::usage("no")) })).await;
        assert_eq!(failed.unwrap_err().kind(), ErrorKind::Usage);
        server.lock().unwrap().busy = NEVER;
        let busy: Result<(), DbError> = held.with_lock(&name, Duration::from_millis(30), |_held| Box::pin(async move { Ok(()) })).await;
        assert_eq!(busy.unwrap_err().kind(), ErrorKind::Concurrency);
    });
    let log: Vec<String> = log_of(&server);
    assert_eq!(log[..7], ["1 LOCK jobs", "1 LOCK jobs", "1 BEGIN", "1 A", "1 COMMIT", "1 UNLOCK jobs", "1 LOCK jobs"]);
    assert_eq!(reactor.waits().timers, 0);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_connection_that_may_hold_a_lock_still_is_closed() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().fails = Some(("UNLOCK jobs", ErrorKind::Statement));
    let mut held = block_on(db.connection()).unwrap();
    let refused: Result<(), DbError> = block_on(held.with_lock("jobs", Duration::ZERO, |_held| Box::pin(async move { Ok(()) })));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Statement);
    drop(held);
    assert_eq!(log_of(&server), ["1 LOCK jobs", "1 UNLOCK jobs", "1 closed"]);
    assert_clean(&db, &server, 0);
}

#[test]
fn a_lock_that_is_a_transaction_is_committed_and_transactions_in_it_are_savepoints() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().locks_by_transaction = true;
    let mut held = block_on(db.connection()).unwrap();
    let done: Result<u64, DbError> = block_on(held.with_lock("jobs", Duration::ZERO, |held| {
        Box::pin(async move { held.transaction(|tx| Box::pin(async move { tx.execute("A", params![]).await })).await })
    }));
    assert_eq!(done.unwrap(), 1);
    drop(held);
    assert_eq!(log_of(&server), ["1 BEGIN", "1 SAVEPOINT keratine_1", "1 A", "1 RELEASE SAVEPOINT keratine_1", "1 COMMIT"]);
    assert_clean(&db, &server, 0);
}

/// Records what it is shown, as `KIND SQL rows error`.
struct Watcher {
    seen: Arc<Mutex<Vec<String>>>,
    views: Arc<Mutex<Vec<PoolView>>>,
}

impl StatementObserver for Watcher {
    fn statement(&self, event: &StatementEvent<'_>) {
        let error = event.error.map(|error| error.kind());
        self.seen.lock().unwrap().push(format!("{} {:?} {} {:?} {:?}", event.target.system, event.kind, event.sql, event.rows, error));
    }

    fn observing(&self, pool: &PoolView) {
        self.views.lock().unwrap().push(pool.clone());
    }
}

#[test]
fn observers_hear_every_statement_and_those_that_were_dropped() {
    let (db, server, _reactor) = made(1);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let views = Arc::new(Mutex::new(Vec::new()));
    let db = db.observed(Watcher { seen: seen.clone(), views: views.clone() });
    block_on(async {
        db.transaction(|tx| Box::pin(async move { tx.execute("A :a", named_params! { a: 1 }).await })).await?;
        db.query("B", params![]).await
    })
    .unwrap();
    server.lock().unwrap().waits = 1;
    let mut task = Task::new(db.execute("C", params![]));
    assert!(task.poll().is_none());
    assert_eq!(views.lock().unwrap()[0].state(), PoolState { used: 1, idle: 0, max: 1, waiting: 0 });
    drop(task);
    let expected = [
        "made Transaction BEGIN None None",
        "made Execute A :a Some(1) None",
        "made Transaction COMMIT None None",
        "made Query B Some(2) None",
        "made Execute C None Some(Connection)",
    ];
    assert_eq!(*seen.lock().unwrap(), expected);
    assert_eq!(views.lock().unwrap()[0].target().system, "made");
}

/// Reads `made:` URLs both ways, and one without an async half `plain:` ones.
struct MadeDriver;

impl Driver for MadeDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &["made"]
    }

    fn connector(&self, _url: &str) -> Result<Box<dyn Connect>, DbError> {
        Ok(Box::new(Opener { server: Arc::new(Mutex::new(Server::default())) }))
    }

    fn async_connector(&self, _url: &str) -> Result<Box<dyn AsyncConnect>, DbError> {
        Ok(Box::new(Opener { server: Arc::new(Mutex::new(Server::default())) }))
    }
}

struct PlainDriver;

impl Driver for PlainDriver {
    fn schemes(&self) -> &'static [&'static str] {
        &["plain"]
    }

    fn connector(&self, _url: &str) -> Result<Box<dyn Connect>, DbError> {
        Err(DbError::usage("not asked for"))
    }
}

#[test]
fn a_url_opens_an_async_pool_if_its_driver_has_that_half() {
    let reactor = Reactor::start().unwrap();
    let drivers = Drivers::new().with(MadeDriver).with(PlainDriver);
    let db = drivers.open_async("made:here", &reactor, config(1)).unwrap();
    assert_eq!(db.target().system, "made");
    assert_eq!(block_on(db.execute("A", params![])).unwrap(), 1);
    let refused = drivers.open_async("plain:here", &reactor, config(1)).err().unwrap();
    assert_eq!(refused.kind(), ErrorKind::Usage);
    assert!(refused.message().contains("plain:"));
    assert_eq!(drivers.open_async("other:here", &reactor, config(1)).err().map(|error| error.kind()), Some(ErrorKind::Usage));
}

/// What a server's workers need of a future.
fn sendable<T: Send>(value: T) -> T {
    value
}

#[test]
fn the_futures_may_move_between_threads() {
    let (db, server, _reactor) = made(1);
    server.lock().unwrap().waits = 1;
    let title = String::from("x");
    let future = sendable(async {
        let id = db.transaction(|tx| Box::pin(async { tx.insert("A ?", params![title.as_str()], "id").await })).await?;
        let mut held = db.connection().await?;
        held.with_lock("jobs", Duration::ZERO, |held| Box::pin(async move { held.execute("B", params![]).await })).await?;
        held.query_each("C", params![], |_row| Ok(())).await?;
        Ok::<i64, DbError>(id)
    });
    let mut future: Waiting<'_, i64> = Box::pin(future);
    // Each poll on a thread of its own.
    let mut polls = 0;
    let given = loop {
        polls += 1;
        let polled = thread::scope(|scope| {
            scope
                .spawn(|| {
                    let waker = Waker::from(Arc::new(Bell { rung: AtomicUsize::new(0) }));
                    future.as_mut().poll(&mut Context::from_waker(&waker))
                })
                .join()
                .unwrap()
        });
        if let Poll::Ready(given) = polled {
            break given;
        }
    };
    assert_eq!(given.unwrap(), 7);
    assert_eq!(polls, 8);
}
