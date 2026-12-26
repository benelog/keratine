//! The way that #212 measured and rejected: each connection of an `AsyncDatabase` is a thread of its own, which runs its statements
//! by the plain half and wakes the future. It is no further than the measurement needs.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;

use kera_async::Reactor;
use keratine_db::{AsyncConnect, AsyncConnection, Connect, Connection, DbError, DbTarget, Row, TransactionOptions, Value, Waiting};

/// Connections of `C`, each on a thread of its own.
pub struct Threaded<C>(pub C);

type Work = Box<dyn FnOnce(&mut Box<dyn Connection>) + Send>;

struct ThreadedConnection {
    work: Sender<Work>,
    is_in_transaction: Arc<AtomicBool>,
}

/// Where the thread leaves a result, and whom it wakes for it.
struct Slot<T> {
    result: Option<Result<T, DbError>>,
    waker: Option<Waker>,
}

/// Leaves `result` in `slot` and wakes who waits for it.
fn fill<T>(slot: &Mutex<Slot<T>>, result: Result<T, DbError>) {
    let waker = {
        let mut slot = slot.lock().unwrap();
        slot.result = Some(result);
        slot.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// What comes into `slot`.
async fn filled<T>(slot: Arc<Mutex<Slot<T>>>) -> Result<T, DbError> {
    poll_fn(|context: &mut Context<'_>| {
        let mut slot = slot.lock().unwrap();
        match slot.result.take() {
            Some(result) => Poll::Ready(result),
            None => {
                slot.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }
    })
    .await
}

fn empty<T>() -> Arc<Mutex<Slot<T>>> {
    Arc::new(Mutex::new(Slot { result: None, waker: None }))
}

impl ThreadedConnection {
    fn run<T, F>(&self, body: F) -> Pin<Box<dyn Future<Output = Result<T, DbError>> + Send>>
    where
        T: Send + 'static,
        F: FnOnce(&mut Box<dyn Connection>) -> Result<T, DbError> + Send + 'static,
    {
        let slot = empty();
        let theirs = slot.clone();
        let is_in_transaction = self.is_in_transaction.clone();
        let work: Work = Box::new(move |connection| {
            let result = body(connection);
            is_in_transaction.store(matches!(connection.in_transaction(), Ok(Some(true))), Ordering::SeqCst);
            fill(&theirs, result);
        });
        if self.work.send(work).is_err() {
            fill(&slot, Err(DbError::connection("the connection's thread has ended")));
        }
        Box::pin(filled(slot))
    }
}

impl AsyncConnection for ThreadedConnection {
    fn execute<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, u64> {
        let (sql, params) = (String::from(sql), params.to_vec());
        self.run(move |connection| connection.execute(&sql, &params))
    }

    fn query<'a>(&'a mut self, sql: &'a str, params: &'a [Value]) -> Waiting<'a, Vec<Row>> {
        let (sql, params) = (String::from(sql), params.to_vec());
        self.run(move |connection| connection.query(&sql, &params))
    }

    fn execute_batch<'a>(&'a mut self, sql: &'a str) -> Waiting<'a, ()> {
        let sql = String::from(sql);
        self.run(move |connection| connection.execute_batch(&sql))
    }

    fn insert<'a>(&'a mut self, sql: &'a str, params: &'a [Value], key: &'a str) -> Waiting<'a, i64> {
        let (sql, params, key) = (String::from(sql), params.to_vec(), String::from(key));
        self.run(move |connection| connection.insert(&sql, &params, &key))
    }

    fn begin<'a>(&'a mut self, options: &'a TransactionOptions) -> Waiting<'a, ()> {
        let options = options.clone();
        self.run(move |connection| connection.begin(&options))
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.is_in_transaction.load(Ordering::SeqCst))
    }
}

impl<C: Connect + Clone + 'static> Connect for Threaded<C> {
    fn connect(&self) -> Result<Box<dyn Connection>, DbError> {
        self.0.connect()
    }

    fn target(&self) -> DbTarget {
        self.0.target()
    }

    fn connection_limit(&self) -> Option<usize> {
        self.0.connection_limit()
    }
}

impl<C: Connect + Clone + 'static> AsyncConnect for Threaded<C> {
    fn connect_async<'a>(&'a self, _reactor: &'a Reactor) -> Waiting<'a, Box<dyn AsyncConnection>> {
        let options = self.0.clone();
        let (work, works) = channel::<Work>();
        let opened = empty::<()>();
        let theirs = opened.clone();
        let started = thread::Builder::new().spawn(move || {
            let mut connection = match options.connect() {
                Ok(connection) => connection,
                Err(error) => return fill(&theirs, Err(error)),
            };
            fill(&theirs, Ok(()));
            // Until the `ThreadedConnection` is dropped.
            while let Ok(work) = works.recv() {
                work(&mut connection);
            }
        });
        Box::pin(async move {
            started.map_err(|error| DbError::connection(&error.to_string()))?;
            filled(opened).await?;
            let connection: Box<dyn AsyncConnection> = Box::new(ThreadedConnection { work, is_in_transaction: Arc::new(AtomicBool::new(false)) });
            Ok(connection)
        })
    }
}
