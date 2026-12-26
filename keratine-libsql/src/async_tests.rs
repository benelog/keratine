//! The driver's futures dropped at each of their waits, over a server made for these tests that keeps its streams as
//! `sqld` does: each has a transaction of its own, a baton that is good for one request, and an end by its `close` alone.

use std::future::Future;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use kera_async::{block_on, Reactor};
use kera_json::Json;
use keratine_db::{params, AsyncConnect, AsyncDatabase, DbError, ErrorKind, PoolConfig, TransactionOptions, Value, Waiting};

use crate::tests::{options, read_body};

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
                for step in steps {
                    stream.run(&sql_of(step.get("stmt")), &mut kept.written);
                }
                let results = vec![RESULT; steps.len()].join(",");
                let errors = vec!["null"; steps.len()].join(",");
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
        let answered = reply(&mut kept.lock().unwrap(), &body);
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

/// A pool of one connection to a new server.
fn made(reactor: &Reactor) -> (AsyncDatabase, Shared, u16) {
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
    (options(port).async_pool(reactor, 1), kept, port)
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
        let (db, kept, _) = made(&reactor);
        // The kept HTTP connection that a drop finds in the middle of a server's life.
        block_on(db.query("SELECT 1", params![])).unwrap();
        let (waited, output) = up_to(waits, work(&db, &reactor));
        match output {
            Some(output) => {
                output.unwrap();
                Err(waited)
            }
            None => Ok((db, kept)),
        }
    };
    // On a busy machine an answer may be there before it is asked for, which takes no wait, so the number differs.
    let most = (0..5).filter_map(|_| drop_at(usize::MAX).err()).max().unwrap();
    for waits in 1..=most {
        // The last few of them may be rare.
        let Some((db, kept)) = (0..20).find_map(|_| drop_at(waits).ok()) else { continue };
        let state = db.state();
        assert_eq!((state.used, state.waiting), (0, 0), "dropped at wait {}", waits);
        block_on(async {
            db.execute("LATER", params![]).await?;
            db.transaction(|tx| Box::pin(async move { tx.execute("LATER IN ITS OWN", params![]).await })).await
        })
        .unwrap();
        // What the dropped request still does has been done, once the server has answered or given it up.
        thread::sleep(Duration::from_millis(5));
        let kept = kept.lock().unwrap();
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
    let (_, kept, port) = made(&reactor);
    let options = options(port);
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

#[test]
fn a_batch_goes_a_thousand_rows_at_a_time() {
    let reactor = Reactor::start().unwrap();
    let rows: Vec<Vec<Value>> = (0..2001).map(|n| vec![Value::Int(n)]).collect();
    for is_awaited in [false, true] {
        let (db, kept, port) = made(&reactor);
        let changed = if is_awaited { block_on(db.execute_many("INSERT A", &rows)) } else { options(port).pool(1).execute_many("INSERT A", &rows) };
        assert_eq!(changed.unwrap(), 2001);
        let sent: Vec<usize> = kept.lock().unwrap().streams.iter().map(|stream| stream.ran.len()).collect();
        assert_eq!(sent, [1000, 1000, 1]);
    }
}

#[test]
fn a_url_opens_the_async_half() {
    let reactor = Reactor::start().unwrap();
    let (_, kept, port) = made(&reactor);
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
