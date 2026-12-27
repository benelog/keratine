//! The driver's futures dropped at each of their waits, over a server made for these tests that keeps its streams as
//! `sqld` does: each has a transaction of its own, a baton that is good for one request, and an end by its `close` alone.

use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use kera_json::Json;
use keratine_db::{params, AsyncConnect, AsyncConnection, AsyncDatabase, DbError, ErrorKind, PoolConfig, TransactionOptions, Value, Waiting};

use crate::endings::MOST;
use crate::session::first_rows;
use crate::tests::{options, read_body};
use crate::LibsqlOptions;

/// One stream, as the server keeps it.
#[derive(Clone, Debug, Default)]
struct Stream {
    /// How many requests it has had, which its baton names.
    turn: usize,
    /// Every statement that reached it, in order.
    ran: Vec<String>,
    /// What the open transaction has written, if one is open.
    pending: Option<Vec<String>>,
    is_closed: bool,
}

#[derive(Default)]
struct Kept {
    streams: Vec<Stream>,
    /// What was written, by itself or by a COMMIT.
    written: Vec<String>,
    /// How many requests named a stream by a baton that was no longer good.
    refused: usize,
    /// How many requests to run `HANG`, which is never answered, the client has given up.
    given_up: usize,
    /// How long each row of a batch takes.
    a_row_takes: Duration,
    /// The key that a row of a batch is refused for, if one is.
    taken: Option<i64>,
    /// How many requests are answered; those after them are run, and their connection closed.
    answers: Option<usize>,
}

type Shared = Arc<Mutex<Kept>>;

impl Stream {
    fn run(&mut self, sql: &str, written: &mut Vec<String>) {
        self.ran.push(String::from(sql));
        if sql.starts_with("BEGIN") {
            self.pending = Some(Vec::new());
        } else if sql == "COMMIT" {
            written.append(&mut self.pending.take().unwrap_or_default());
        } else if sql == "ROLLBACK" {
            self.pending = None;
        } else if !sql.starts_with("SELECT") && !sql.contains("SAVEPOINT") {
            match &mut self.pending {
                Some(pending) => pending.push(String::from(sql)),
                None => written.push(String::from(sql)),
            }
        }
    }
}

const RESULT: &str = "{\"cols\":[{\"name\":\"id\"}],\"rows\":[[{\"type\":\"integer\",\"value\":\"7\"}]],\"affected_row_count\":1,\"last_insert_rowid\":\"7\"}";

const TAKEN: &str = "{\"message\":\"SQLite error: UNIQUE constraint failed: t.a\",\"code\":\"SQLITE_CONSTRAINT\"}";

fn ok(kind: &str, more: &str) -> String {
    format!("{{\"type\":\"ok\",\"response\":{{\"type\":\"{}\"{}}}}}", kind, more)
}

fn sql_of(statement: Option<&Json>) -> String {
    String::from(statement.and_then(|statement| statement.get("sql")).and_then(|sql| sql.as_str()).unwrap_or("?"))
}

/// The reply to one pipeline, or `None` for a baton that isn't good.
fn reply(kept: &mut Kept, body: &str) -> Option<String> {
    let json = Json::parse(body).unwrap();
    let at = match json.get("baton").and_then(|baton| baton.as_str()) {
        Some(baton) => {
            let (at, turn) = baton.split_once('.').unwrap();
            let (at, turn) = (at.parse::<usize>().unwrap(), turn.parse::<usize>().unwrap());
            if kept.streams[at].turn != turn || kept.streams[at].is_closed {
                kept.refused += 1;
                return None;
            }
            at
        }
        None => {
            kept.streams.push(Stream::default());
            kept.streams.len() - 1
        }
    };
    let stream = &mut kept.streams[at];
    let mut results = Vec::new();
    for request in json.get("requests").and_then(|requests| requests.as_array()).unwrap() {
        results.push(match request.get("type").and_then(|kind| kind.as_str()).unwrap() {
            "execute" => {
                stream.run(&sql_of(request.get("stmt")), &mut kept.written);
                ok("execute", &format!(",\"result\":{}", RESULT))
            }
            "sequence" => {
                stream.run(&sql_of(Some(request)), &mut kept.written);
                ok("sequence", "")
            }
            "batch" => {
                let steps = request.get("batch").and_then(|batch| batch.get("steps")).and_then(|steps| steps.as_array()).unwrap();
                let mut results: Vec<Option<bool>> = Vec::new();
                for step in steps {
                    let after = step.get("condition").and_then(|condition| condition.get("step")).and_then(|step| step.as_i64());
                    if after.is_some_and(|after| results[after as usize] != Some(true)) {
                        results.push(None);
                        continue;
                    }
                    let args = step.get("stmt").and_then(|statement| statement.get("args")).and_then(|args| args.as_array());
                    let key = args.and_then(|args| args.first()).and_then(|arg| arg.get("value")).and_then(|value| value.as_str()).and_then(|value| value.parse::<i64>().ok());
                    let is_refused = key.is_some() && key == kept.taken;
                    if !is_refused {
                        stream.run(&sql_of(step.get("stmt")), &mut kept.written);
                    }
                    results.push(Some(!is_refused));
                }
                let errors = results.iter().map(|ran| if *ran == Some(false) { TAKEN } else { "null" }).collect::<Vec<&str>>().join(",");
                let results = results.iter().map(|ran| if *ran == Some(true) { RESULT } else { "null" }).collect::<Vec<&str>>().join(",");
                ok("batch", &format!(",\"result\":{{\"step_results\":[{}],\"step_errors\":[{}]}}", results, errors))
            }
            "get_autocommit" => ok("get_autocommit", &format!(",\"is_autocommit\":{}", stream.pending.is_none())),
            _ => {
                stream.is_closed = true;
                stream.pending = None;
                ok("close", "")
            }
        });
    }
    stream.turn += 1;
    let baton = if stream.is_closed { String::from("null") } else { format!("\"{}.{}\"", at, stream.turn) };
    Some(format!("{{\"baton\":{},\"base_url\":null,\"results\":[{}]}}", baton, results.join(",")))
}

fn answer(mut socket: TcpStream, kept: Shared) {
    let _ = socket.set_nodelay(true);
    loop {
        let body = read_body(&mut socket);
        if body.is_empty() {
            return;
        }
        if body.contains("HANG") {
            let _ = socket.set_read_timeout(None);
            assert_eq!(socket.read(&mut [0u8; 1]).unwrap_or(0), 0);
            kept.lock().unwrap().given_up += 1;
            return;
        }
        // As `sqld` does, it runs no request whose client is gone by then.
        thread::sleep(Duration::from_millis(2));
        let _ = socket.set_nonblocking(true);
        let is_gone = matches!(socket.peek(&mut [0u8; 1]), Ok(0));
        let _ = socket.set_nonblocking(false);
        if is_gone {
            return;
        }
        let a_row_takes = kept.lock().unwrap().a_row_takes;
        if body.contains("\"batch\"") {
            // A batch that has begun is run to its end, whether its client is there or not.
            thread::sleep(a_row_takes * body.matches("\"stmt\"").count() as u32);
        }
        let (answered, is_cut) = {
            let mut kept = kept.lock().unwrap();
            let answered = reply(&mut kept, &body);
            (answered, kept.answers.is_some_and(|answers| kept.streams.len() > answers))
        };
        if is_cut {
            return;
        }
        let (status, body) = match &answered {
            Some(body) => ("200 OK", body.as_str()),
            None => ("400 Bad Request", "Received a baton that has already been used"),
        };
        // In pieces, so that whoever reads it waits several times.
        let head = format!("HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", status, body.len());
        let (first, second) = body.as_bytes().split_at(body.len() / 2);
        for piece in [head.as_bytes(), first, second] {
            thread::sleep(Duration::from_millis(1));
            if socket.write_all(piece).is_err() {
                return;
            }
        }
    }
}

/// A pool of one connection to a new server, and the options that it was made from.
fn made(reactor: &Reactor) -> (AsyncDatabase, Shared, LibsqlOptions) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let kept: Shared = Arc::new(Mutex::new(Kept::default()));
    let shared = kept.clone();
    thread::spawn(move || {
        while let Ok((socket, _)) = listener.accept() {
            let shared = shared.clone();
            thread::spawn(move || answer(socket, shared));
        }
    });
    let options = options(port);
    (options.clone().async_pool(reactor, 1), kept, options)
}

/// Waits until `is_so`, for less than the 20 s after which the client itself gives an answer up.
fn until<F: FnMut() -> bool>(what: &str, mut is_so: F) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_secs(10), "{} never came", what);
        thread::sleep(Duration::from_millis(1));
    }
}

/// Wakes the thread that runs a test's future.
struct Alarm {
    rung: Mutex<bool>,
    changed: Condvar,
}

impl Wake for Alarm {
    fn wake(self: Arc<Self>) {
        *self.rung.lock().unwrap() = true;
        self.changed.notify_one();
    }
}

impl Alarm {
    fn wait(&self) {
        let mut rung = self.rung.lock().unwrap();
        while !*rung {
            let (guard, timeout) = self.changed.wait_timeout(rung, Duration::from_secs(20)).unwrap();
            rung = guard;
            assert!(*rung || !timeout.timed_out(), "nobody wakes the future");
        }
        *rung = false;
    }
}

/// How often `future` waited, and what it gave, unless it waited `waits` times and was dropped there.
fn up_to<F: Future>(waits: usize, future: F) -> (usize, Option<F::Output>) {
    let alarm = Arc::new(Alarm { rung: Mutex::new(false), changed: Condvar::new() });
    let waker = Waker::from(alarm.clone());
    let mut future = Box::pin(future);
    let mut waited = 0;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return (waited, Some(output));
        }
        waited += 1;
        if waited >= waits {
            return (waited, None);
        }
        alarm.wait();
    }
}

/// Runs `work` on a server of its own and drops it at its first wait, then at its second, and so on to its last.
/// After each drop a statement and a transaction run over the same pool, and none of what they do may be in a stream that
/// the dropped one had. `check` is given what the server has then. Returns how often `work` waits.
fn at_each_wait<W, C>(work: W, check: C) -> usize
where
    W: for<'a> Fn(&'a AsyncDatabase, &'a Reactor) -> Waiting<'a, ()>,
    C: Fn(&Kept, usize),
{
    let reactor = Reactor::start().unwrap();
    // Dropped at its wait number `waits`, on a new server; or how often it waited, if it got through before that.
    let drop_at = |waits: usize| {
        let (db, kept, options) = made(&reactor);
        // The kept HTTP connection that a drop finds in the middle of a server's life.
        block_on(db.query("SELECT 1", params![])).unwrap();
        let (waited, output) = up_to(waits, work(&db, &reactor));
        match output {
            Some(output) => {
                output.unwrap();
                Err(waited)
            }
            None => Ok((db, kept, options)),
        }
    };
    // On a busy machine an answer may be there before it is asked for, which takes no wait, so the number differs.
    let most = (0..5).filter_map(|_| drop_at(usize::MAX).err()).max().unwrap();
    for waits in 1..=most {
        // The last few of them may be rare.
        let Some((db, kept, options)) = (0..20).find_map(|_| drop_at(waits).ok()) else { continue };
        let state = db.state();
        assert_eq!((state.used, state.waiting), (0, 0), "dropped at wait {}", waits);
        block_on(async {
            db.execute("LATER", params![]).await?;
            db.transaction(|tx| Box::pin(async move { tx.execute("LATER IN ITS OWN", params![]).await })).await
        })
        .unwrap();
        // The server ends no stream by itself here, so what was dropped has been ended by the driver.
        until("the end of the dropped stream", || options.endings.waits() == (0, false));
        thread::sleep(Duration::from_millis(5));
        let kept = kept.lock().unwrap();
        assert!(kept.streams.iter().all(|stream| stream.is_closed), "dropped at wait {}: {:?}", waits, kept.streams);
        for stream in &kept.streams {
            if stream.ran.iter().any(|sql| sql.starts_with("LATER")) {
                assert!(stream.ran == ["LATER"] || stream.ran == ["BEGIN", "LATER IN ITS OWN", "COMMIT"], "dropped at wait {}: {:?}", waits, kept.streams);
            }
        }
        // No request named a stream by a baton that a dropped one had used.
        assert_eq!(kept.refused, 0, "dropped at wait {}", waits);
        for later in ["LATER", "LATER IN ITS OWN"] {
            assert_eq!(kept.written.iter().filter(|sql| *sql == later).count(), 1, "dropped at wait {}: {:?}", waits, kept.written);
        }
        check(&kept, waits);
    }
    most
}

#[test]
fn a_statement_dropped_at_any_wait_leaves_no_stream() {
    let waits = at_each_wait(
        |db, _| Box::pin(async move { db.insert("INSERT A", params![1], "id").await.map(|id| assert_eq!(id, 7)) }),
        |kept, at| {
            // It may have run, whole, and the server closed its stream with it.
            assert!(kept.streams.iter().all(|stream| stream.is_closed), "dropped at wait {}: {:?}", at, kept.streams);
            assert!(kept.written.iter().filter(|sql| sql.starts_with("INSERT A")).count() <= 1, "dropped at wait {}", at);
        },
    );
    assert!(waits >= 2, "{}", waits);
}

#[test]
fn a_transaction_dropped_at_any_wait_commits_nothing_and_nothing_runs_in_it() {
    let waits = at_each_wait(
        |db, reactor| {
            Box::pin(async move {
                db.transaction(|tx| {
                    Box::pin(async move {
                        tx.insert("INSERT A", params![1], "id").await?;
                        // A wait for something else, with no call under way.
                        reactor.sleep(Duration::from_millis(1)).await;
                        let inner: Result<(), DbError> = tx
                            .transaction(|tx| {
                                Box::pin(async move {
                                    tx.query("SELECT 2", params![]).await?;
                                    reactor.sleep(Duration::from_millis(1)).await;
                                    Err(DbError::statement("only the inner one"))
                                })
                            })
                            .await;
                        assert!(inner.is_err());
                        tx.execute_many("INSERT B", &[vec![Value::Int(1)], vec![Value::Int(2)]]).await?;
                        Ok::<(), DbError>(())
                    })
                })
                .await
            })
        },
        |kept, at| {
            let written = kept.written.iter().filter(|sql| sql.starts_with("INSERT")).count();
            let was_told = kept.streams.iter().any(|stream| stream.ran.len() > 3 && stream.ran.iter().any(|sql| sql == "COMMIT"));
            // All of it if its COMMIT had gone out, and otherwise nothing.
            assert_eq!(written, if was_told { 3 } else { 0 }, "dropped at wait {}: {:?}", at, kept.streams);
        },
    );
    // BEGIN, INSERT, SAVEPOINT, SELECT, ROLLBACK TO, the batch, COMMIT, and a sleep in each of the two.
    assert!(waits >= 12, "{}", waits);
}

#[test]
fn a_lock_dropped_at_any_wait_commits_nothing_and_nothing_runs_under_it() {
    let waits = at_each_wait(
        |db, reactor| {
            Box::pin(async move {
                let mut connection = db.connection().await?;
                connection
                    .with_lock("nightly", Duration::from_secs(5), |tx| {
                        Box::pin(async move {
                            tx.execute("INSERT A", params![]).await?;
                            reactor.sleep(Duration::from_millis(1)).await;
                            Ok::<(), DbError>(())
                        })
                    })
                    .await
            })
        },
        |kept, at| {
            let locked: Vec<&Vec<String>> = kept.streams.iter().map(|stream| &stream.ran).filter(|ran| ran.iter().any(|sql| sql == "BEGIN IMMEDIATE")).collect();
            assert!(locked.len() <= 1, "dropped at wait {}: {:?}", at, kept.streams);
            let was_told = locked.iter().any(|ran| ran.iter().any(|sql| sql == "COMMIT"));
            let written = kept.written.iter().filter(|sql| *sql == "INSERT A").count();
            assert_eq!(written, if was_told { 1 } else { 0 }, "dropped at wait {}: {:?}", at, kept.streams);
        },
    );
    assert!(waits >= 5, "{}", waits);
}

/// The pool calls nothing on a connection that has had a call dropped, and the driver wouldn't run it either.
#[test]
fn a_connection_whose_exchange_was_dropped_has_lost_its_transaction() {
    let reactor = Reactor::start().unwrap();
    let (_, kept, options) = made(&reactor);
    let mut connection = block_on(options.connect_async(&reactor)).unwrap();
    block_on(connection.begin(&TransactionOptions::new())).unwrap();
    assert_eq!(connection.in_transaction(), Some(true));
    assert!(up_to(1, connection.execute("DROPPED", &[])).1.is_none());
    assert_eq!(block_on(connection.execute("REFUSED", &[])).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(block_on(connection.commit()).unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(block_on(connection.execute("ON ITS OWN", &[])).unwrap(), 1);
    let kept = kept.lock().unwrap();
    assert_eq!((kept.refused, kept.written.as_slice()), (0, &[String::from("ON ITS OWN")][..]), "{:?}", kept.streams);
    assert!(kept.streams.iter().all(|stream| !stream.ran.iter().any(|sql| sql == "REFUSED")), "{:?}", kept.streams);
}

/// Opens a transaction of its own on each of `count` connections, which the caller drops as they are.
fn opened(options: &LibsqlOptions, reactor: &Reactor, count: usize) -> Vec<Box<dyn AsyncConnection>> {
    let open = |_| {
        let mut connection = block_on(options.connect_async(reactor)).unwrap();
        block_on(connection.begin(&TransactionOptions::new())).unwrap();
        connection
    };
    (0..count).map(open).collect()
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// Its request ends the stream as well, so a server that gave it up would keep the lock.
#[test]
fn a_commit_that_is_dropped_is_finished() {
    let reactor = Reactor::start().unwrap();
    let (_db, kept, options) = made(&reactor);
    for _ in 0..5 {
        let mut connection = opened(&options, &reactor, 1).remove(0);
        block_on(connection.execute("INSERT A", &[])).unwrap();
        assert!(up_to(1, connection.commit()).1.is_none());
    }
    until("the end of the last", || options.endings.waits() == (0, false));
    let kept = kept.lock().unwrap();
    assert!(kept.written.len() == 5 && kept.streams.iter().all(|stream| stream.is_closed), "{:?}", kept.streams);
}

/// The end of a program that dropped a transaction whose server says nothing more.
#[test]
fn what_ends_transactions_ends_by_itself_and_lets_the_reactor_go() {
    let before = threads();
    let reactor = Reactor::start().unwrap();
    let (db, kept, options) = made(&reactor);
    let with_server = threads();
    assert_eq!(with_server, before + 2);
    let mut connection = opened(&options, &reactor, 1).remove(0);
    assert!(up_to(1, connection.execute("HANG", &[])).1.is_none());
    assert_eq!(options.endings.waits(), (1, true));
    drop((connection, db, options, reactor));
    until("the end of the request", || kept.lock().unwrap().given_up == 1);
    // The thread that accepts is all that is left: that of each socket, the reactor's and the one that ended it are gone.
    until("the end of the threads", || threads() == before + 1);
}

/// The statement that hangs is dropped first, and holds none of the others up.
#[test]
fn transactions_are_ended_at_the_same_time_and_again_after_a_rest() {
    let reactor = Reactor::start().unwrap();
    let (_db, kept, options) = made(&reactor);
    let open = || kept.lock().unwrap().streams.iter().filter(|stream| !stream.is_closed).count();
    let mut hanging = opened(&options, &reactor, 1).remove(0);
    let others = opened(&options, &reactor, 3);
    assert!(up_to(1, hanging.execute("HANG", &[])).1.is_none());
    for other in others {
        // The thread sleeps by the time that the next one comes.
        thread::sleep(Duration::from_millis(20));
        drop(other);
    }
    until("the end of the others", || open() == 1);
    assert_eq!(kept.lock().unwrap().given_up, 0);
    until("the end of the first", || options.endings.waits() == (0, false));
    until("the end of its request", || kept.lock().unwrap().given_up == 1);
    drop(opened(&options, &reactor, 1));
    until("the end of a later one", || open() == 1 && options.endings.waits() == (0, false));
    assert_eq!(kept.lock().unwrap().refused, 0);
}

#[test]
fn no_more_transactions_are_ended_at_once_than_a_hundred() {
    let reactor = Reactor::start().unwrap();
    let (_db, kept, options) = made(&reactor);
    let mut connections = opened(&options, &reactor, MOST + 20);
    for connection in &mut connections {
        assert!(up_to(1, connection.execute("HANG", &[])).1.is_none());
        assert!(options.endings.waits().0 <= MOST);
    }
    until("the end of all", || options.endings.waits() == (0, false));
    // Some of those past the limit had no HTTP connection yet when they were dropped, and were never sent.
    until("the end of their requests", || kept.lock().unwrap().given_up >= MOST);
}

/// `execute_many` of a row for each of `keys` over a pool of either half, and how many rows each request ran.
fn batch(is_awaited: bool, reactor: &Reactor, keys: std::ops::Range<i64>, read_timeout: u64, set: fn(&mut Kept)) -> (Result<u64, DbError>, Vec<usize>) {
    let rows: Vec<Vec<Value>> = keys.map(|n| vec![Value::Int(n)]).collect();
    let (_, kept, options) = made(reactor);
    let options = options.read_timeout(Duration::from_secs(read_timeout));
    set(&mut kept.lock().unwrap());
    let changed = if is_awaited { block_on(options.async_pool(reactor, 1).execute_many("INSERT A", &rows)) } else { options.pool(1).execute_many("INSERT A", &rows) };
    let ran = kept.lock().unwrap().streams.iter().map(|stream| stream.ran.len()).collect();
    (changed, ran)
}

/// As long as the driver waits for an answer by itself, in seconds.
const TIMEOUT: u64 = 20;

#[test]
fn a_batch_grows_from_a_hundred_rows_and_has_a_thousand_in_a_transaction() {
    let reactor = Reactor::start().unwrap();
    let rows: Vec<Vec<Value>> = (0..2001).map(|n| vec![Value::Int(n)]).collect();
    for is_awaited in [false, true] {
        let (changed, sent) = batch(is_awaited, &reactor, 0..2001, TIMEOUT, |_| {});
        assert_eq!(changed.unwrap(), 2001);
        // How far it grows is the machine's to say; a hundred rows in two seconds let it grow.
        assert!(sent[0] == 100 && sent[1] > 100 && sent.iter().sum::<usize>() == 2001 && sent.iter().all(|rows| *rows <= 1000), "{:?}", sent);
        let (db, kept, options) = made(&reactor);
        let changed = if is_awaited {
            block_on(db.transaction(|tx| Box::pin(async { tx.execute_many("INSERT A", &rows).await })))
        } else {
            options.pool(1).transaction(|tx| tx.execute_many("INSERT A", &rows))
        };
        assert_eq!(changed.unwrap(), 2001);
        let kept = kept.lock().unwrap();
        assert_eq!((kept.streams.len(), kept.streams[0].turn, kept.written.len()), (1, 5, 2001));
    }
}

/// A thousand rows take a server three seconds, and the client waits two for an answer.
fn a_batch_passes_that_takes_longer_than_an_answer_may(is_awaited: bool) {
    let reactor = Reactor::start().unwrap();
    let (changed, sent) = batch(is_awaited, &reactor, 0..1000, 2, |kept| kept.a_row_takes = Duration::from_millis(3));
    assert_eq!(changed.unwrap(), 1000);
    assert_eq!(sent.iter().sum::<usize>(), 1000);
}

#[test]
fn a_batch_passes_that_takes_longer_than_an_answer_may_by_calls_that_block() {
    a_batch_passes_that_takes_longer_than_an_answer_may(false);
}

#[test]
fn a_batch_passes_that_takes_longer_than_an_answer_may_by_futures() {
    a_batch_passes_that_takes_longer_than_an_answer_may(true);
}

/// Ten milliseconds a row are two hundred in the two seconds that a request should take, however long it may.
#[test]
fn a_long_wait_makes_the_requests_of_a_batch_no_larger() {
    let reactor = Reactor::start().unwrap();
    let (changed, sent) = batch(false, &reactor, 0..320, 600, |kept| kept.a_row_takes = Duration::from_millis(10));
    assert_eq!(changed.unwrap(), 320);
    assert!(sent[0] == 100 && sent.iter().all(|rows| *rows <= 200), "{:?}", sent);
}

// How many rows the first request of a batch has (#231)

/// `execute_many` of rows that each take the server `a_row_takes`, over a pool of either half whose options are the default
/// ones, but for a wait of `read_timeout` seconds if there is one; and how many rows each request ran.
fn sized_by_the_wait(is_awaited: bool, read_timeout: Option<u64>, rows: i64, a_row_takes: Duration) -> (Result<u64, DbError>, Vec<usize>) {
    let reactor = Reactor::start().unwrap();
    let (_, kept, options) = made(&reactor);
    let options = match read_timeout {
        Some(seconds) => options.read_timeout(Duration::from_secs(seconds)),
        None => options,
    };
    kept.lock().unwrap().a_row_takes = a_row_takes;
    let rows: Vec<Vec<Value>> = (0..rows).map(|n| vec![Value::Int(n)]).collect();
    let changed = if is_awaited { block_on(options.async_pool(&reactor, 1).execute_many("INSERT A", &rows)) } else { options.pool(1).execute_many("INSERT A", &rows) };
    let ran = kept.lock().unwrap().streams.iter().map(|stream| stream.ran.len()).collect();
    (changed, ran)
}

/// A hundred rows take the server four seconds, and the client waits two for an answer.
#[test]
fn a_batch_passes_whose_first_hundred_rows_would_outlast_a_short_wait() {
    let both = [false, true].map(|is_awaited| {
        thread::spawn(move || {
            let (changed, sent) = sized_by_the_wait(is_awaited, Some(2), 110, Duration::from_millis(40));
            assert_eq!(changed.unwrap(), 110, "{:?}", sent);
            assert!(sent[0] == 10 && sent.iter().sum::<usize>() == 110, "{:?}", sent);
        })
    });
    for one in both {
        one.join().unwrap();
    }
}

#[test]
fn the_first_request_of_a_batch_has_a_hundred_rows_by_default_and_with_a_longer_wait() {
    for is_awaited in [false, true] {
        for read_timeout in [None, Some(600), Some(0)] {
            let (changed, sent) = sized_by_the_wait(is_awaited, read_timeout, 101, Duration::ZERO);
            assert_eq!((changed.unwrap(), sent), (101, vec![100, 1]), "{:?}", read_timeout);
        }
    }
}

#[test]
fn a_row_of_the_first_request_has_a_fifth_of_a_second_of_the_wait() {
    for (millis, rows) in [(20_000, 100), (19_999, 99), (600_000, 100), (10_000, 50), (2000, 10), (1000, 5), (399, 1), (1, 1), (0, 1)] {
        assert_eq!(first_rows(Duration::from_millis(millis)), rows, "{} ms", millis);
    }
    assert_eq!(first_rows(Duration::MAX), 100);
}

#[test]
fn an_error_in_a_batch_keeps_the_rows_before_it_and_says_how_many() {
    let reactor = Reactor::start().unwrap();
    for is_awaited in [false, true] {
        // In the second request, with a third to come.
        let (changed, ran) = batch(is_awaited, &reactor, 0..3000, TIMEOUT, |kept| kept.taken = Some(150));
        let error = changed.unwrap_err();
        assert!(error.is_unique_violation() && ran == [100, 50], "{} {:?}", error, ran);
        assert_eq!(
            error.message(),
            "SQLite error: UNIQUE constraint failed: t.a (SQLITE_CONSTRAINT) (150 of the 3000 rows of this execute_many are done and kept; the one after them failed, and no other was run)"
        );
    }
}

#[test]
fn a_batch_whose_answer_is_lost_says_which_rows_nothing_is_known_of() {
    let reactor = Reactor::start().unwrap();
    for is_awaited in [false, true] {
        let (changed, ran) = batch(is_awaited, &reactor, 0..150, TIMEOUT, |kept| kept.answers = Some(1));
        let error = changed.unwrap_err();
        // The server ran them all, which the driver can't know.
        assert!(error.kind() == ErrorKind::Connection && ran == [100, 50], "{} {:?}", error, ran);
        assert!(
            error.message().ends_with("(100 of the 150 rows of this execute_many are done and kept; of the 50 after them the server may have run any number, and may go on)"),
            "{}",
            error
        );
    }
}

#[test]
fn a_value_that_cannot_be_sent_ends_a_batch_after_the_rows_before_it() {
    let reactor = Reactor::start().unwrap();
    let mut rows: Vec<Vec<Value>> = (0..200).map(|n| vec![Value::Int(n)]).collect();
    rows[120] = vec![Value::Float(f64::INFINITY)];
    for is_awaited in [false, true] {
        let (db, kept, options) = made(&reactor);
        let changed = if is_awaited { block_on(db.execute_many("INSERT A", &rows)) } else { options.pool(1).execute_many("INSERT A", &rows) };
        let error = changed.unwrap_err();
        assert_eq!((error.kind(), kept.lock().unwrap().written.len()), (ErrorKind::Usage, 120));
        assert!(error.message().ends_with("(120 of the 200 rows of this execute_many are done and kept, and none after them was run)"), "{}", error);
    }
}

#[test]
fn a_url_opens_the_async_half() {
    let reactor = Reactor::start().unwrap();
    let (_, kept, options) = made(&reactor);
    let port = options.port.unwrap();
    let drivers = keratine_db::Drivers::new().with(crate::LibsqlDriver);
    let db = drivers.open_async(&format!("http://127.0.0.1:{}", port), &reactor, PoolConfig::default()).unwrap();
    assert_eq!((db.target().system.as_str(), db.target().port), ("sqlite", Some(port)));
    assert_eq!(block_on(db.query_one("SELECT 1", params![])).unwrap().unwrap().get::<i64>("id").unwrap(), 7);
    let refused = block_on(db.transaction_with(TransactionOptions::new().read_only(), |tx| Box::pin(async move { tx.execute("NO", params![]).await })));
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::Usage);
    assert_eq!(kept.lock().unwrap().streams.len(), 1);
    let refused = drivers.open_async("http://127.0.0.1:1?unknown=1", &reactor, PoolConfig::default());
    assert_eq!(refused.err().map(|error| error.kind()), Some(ErrorKind::Usage));
}
