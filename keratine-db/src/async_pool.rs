//! The pool of an `AsyncDatabase`: `Pool`'s rules, with wakers in place of threads that sleep.
//!
//! The rules are those of #66 and #78: a connection that comes back goes on top of the resting ones and one waiter is woken
//! for it, but whoever asks first takes it. What a future adds is that a waiter may be dropped, woken or not, and that a
//! connection may be dropped in the middle of anything.
//! `notes/decisions/async.md` ("`keratine-db`'s async half (#207)") says why it is so.

use std::collections::BTreeMap;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use kera_async::{Limit, Reactor, Sleep};

use crate::pool::{Viewed, CHECK_MILLIS};
use crate::{AsyncConnect, AsyncConnection, DbError, DbTarget, ErrorKind, PoolConfig, PoolState};

/// An open connection that waits in the pool, since `since`.
struct Resting {
    connection: Box<dyn AsyncConnection>,
    since: Instant,
}

struct Idle {
    connections: Vec<Resting>,
    open: usize,
    /// Callers that wait, by the order in which they came, each until it has a connection or gives up. The waker is gone
    /// once it has been used, until the caller has looked and found nothing.
    waiting: BTreeMap<u64, Option<Waker>>,
    /// The last number given to a caller that waits.
    last: u64,
}

impl Idle {
    /// The waker of the caller that has waited longest among those that aren't woken yet.
    fn next_waker(&mut self) -> Option<Waker> {
        self.waiting.values_mut().find_map(|waker| waker.take())
    }
}

/// The connections themselves: the ones that rest, the count of the ones that are out, and who waits for one.
pub(crate) struct AsyncPool {
    connector: Box<dyn AsyncConnect>,
    pub(crate) target: DbTarget,
    pub(crate) reactor: Reactor,
    config: PoolConfig,
    /// Never held while a waker is cloned, woken or dropped, or a connection is, since those run others' code.
    idle: Mutex<Idle>,
}

impl Viewed for AsyncPool {
    fn state(&self) -> PoolState {
        let idle = self.idle.lock().unwrap();
        let resting = idle.connections.len();
        PoolState { used: idle.open.saturating_sub(resting), idle: resting, max: self.config.max_connections, waiting: idle.waiting.len() }
    }

    fn target(&self) -> &DbTarget {
        &self.target
    }
}

impl AsyncPool {
    pub(crate) fn new<C: AsyncConnect + 'static>(connector: C, reactor: &Reactor, mut config: PoolConfig) -> AsyncPool {
        let target = connector.target();
        if let Some(limit) = connector.connection_limit() {
            config.max_connections = config.max_connections.min(limit);
        }
        config.max_connections = config.max_connections.max(1);
        let idle = Idle { connections: Vec::new(), open: 0, waiting: BTreeMap::new(), last: 0 };
        AsyncPool { connector: Box::new(connector), target, reactor: reactor.clone(), config, idle: Mutex::new(idle) }
    }

    /// Takes back a connection that a caller is done with, or with `None` the place of one that was closed.
    fn give_back(&self, connection: Option<Box<dyn AsyncConnection>>) {
        let woken = {
            let mut idle = self.idle.lock().unwrap();
            match connection {
                Some(connection) => idle.connections.push(Resting { connection, since: Instant::now() }),
                None => idle.open = idle.open.saturating_sub(1),
            }
            idle.next_waker()
        };
        if let Some(waker) = woken {
            waker.wake();
        }
    }
}

/// One of the pool's `max_connections`, and the connection in it once there is one. Dropped, it closes the connection and
/// gives the place back, whatever was being done with it; only one that `may_rest` goes back to the pool as it is.
pub(crate) struct Place {
    pub(crate) pool: Arc<AsyncPool>,
    pub(crate) connection: Option<Box<dyn AsyncConnection>>,
    pub(crate) may_rest: bool,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut connection = self.connection.take();
        if !self.may_rest {
            // Closed before its place is free, so that no more are ever open than the pool may have.
            connection = None;
        }
        self.pool.give_back(connection);
    }
}

/// Waits for a place: that of the connection that came back last, with the time since when it rests, or an empty one if the
/// pool may open another; an error once `patience` is over.
struct Turn<'a> {
    pool: &'a Arc<AsyncPool>,
    patience: &'a mut Sleep,
    /// Its place among those that wait, from its first poll that found nothing.
    key: Option<u64>,
}

impl Turn<'_> {
    /// Takes what there is, or takes its place among those that wait, which it keeps until it has something: another that
    /// came later may have been first to the connection that it was woken for.
    fn take(&mut self, waker: Waker) -> Option<(Place, Option<Instant>)> {
        let pool = self.pool;
        let (taken, _unused) = {
            let mut idle = pool.idle.lock().unwrap();
            let taken = match idle.connections.pop() {
                Some(Resting { connection, since }) => Some((Some(connection), Some(since))),
                None if idle.open < pool.config.max_connections => {
                    idle.open += 1;
                    Some((None, None))
                }
                None => None,
            };
            let unused = if taken.is_some() {
                self.key.take().and_then(|key| idle.waiting.remove(&key)).flatten()
            } else {
                let key = match self.key {
                    Some(key) => key,
                    None => {
                        // 2^64 of them are never reached.
                        idle.last = idle.last.wrapping_add(1);
                        idle.last
                    }
                };
                self.key = Some(key);
                idle.waiting.insert(key, Some(waker)).flatten()
            };
            (taken, unused)
        };
        taken.map(|(connection, since)| (Place { pool: pool.clone(), connection, may_rest: false }, since))
    }
}

impl Future for Turn<'_> {
    type Output = Result<(Place, Option<Instant>), DbError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        // Before the time, since a connection may have come back just as the time ran out.
        if let Some(taken) = self.take(context.waker().clone()) {
            return Poll::Ready(Ok(taken));
        }
        match Pin::new(&mut *self.patience).poll(context) {
            Poll::Ready(()) => Poll::Ready(Err(DbError::new(ErrorKind::PoolTimeout, "no database connection became free in time"))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Turn<'_> {
    /// Leaves its place among those that wait. If it had been woken for a connection that it now doesn't take, the next one
    /// is woken in its stead.
    fn drop(&mut self) {
        let Some(key) = self.key.take() else { return };
        let (woken, _unused) = {
            let mut idle = self.pool.idle.lock().unwrap();
            let left = idle.waiting.remove(&key);
            let is_free = !idle.connections.is_empty() || idle.open < self.pool.config.max_connections;
            let woken = if is_free && matches!(left, Some(None)) { idle.next_waker() } else { None };
            (woken, left)
        };
        if let Some(waker) = woken {
            waker.wake();
        }
    }
}

/// What `future` gives, or `None` once `patience` is over first.
async fn before<F: Future>(patience: &mut Sleep, future: F) -> Option<F::Output> {
    let mut future = Box::pin(future);
    poll_fn(|context: &mut Context<'_>| {
        if let Poll::Ready(output) = future.as_mut().poll(context) {
            return Poll::Ready(Some(output));
        }
        match Pin::new(&mut *patience).poll(context) {
            Poll::Ready(()) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

fn out_of_time(message: &str) -> DbError {
    DbError::new(ErrorKind::PoolTimeout, message)
}

/// A place with an open connection for one caller: the one that came back last, a new one if the pool may open it, or the
/// next to come back before `acquire_timeout` is over.
///
/// As in `Pool::acquire`, a connection that has rested is checked first, for a second at most, and once one was found dead,
/// a new one has what is left of `acquire_timeout`; one that is opened because none rests has the connector's own limit.
pub(crate) async fn acquire(pool: &Arc<AsyncPool>) -> Result<Place, DbError> {
    let mut patience = pool.reactor.sleep(pool.config.acquire_timeout);
    let mut found_dead = false;
    loop {
        let (mut place, since) = Turn { pool, patience: &mut patience, key: None }.await?;
        if let (Some(connection), Some(since)) = (&mut place.connection, since) {
            if since.elapsed() < pool.config.validation_interval {
                return Ok(place);
            }
            let limit = Limit::new("the check of a resting connection", Duration::from_millis(CHECK_MILLIS));
            match before(&mut patience, pool.reactor.timeout(limit, connection.ping())).await {
                Some(Ok(Ok(()))) => return Ok(place),
                Some(_) => found_dead = true,
                None => return Err(out_of_time("a resting database connection didn't answer in time")),
            }
            continue;
        }
        let opening = pool.connector.connect_async(&pool.reactor);
        let opened = if found_dead {
            match before(&mut patience, opening).await {
                Some(opened) => opened,
                None => return Err(out_of_time("a resting database connection was dead, and no new one was open in time")),
            }
        } else {
            opening.await
        };
        place.connection = Some(opened?);
        return Ok(place);
    }
}
