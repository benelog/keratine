use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{Connect, Connection, DbError, DbTarget, ErrorKind};

/// How many connections a pool keeps, how long a caller waits for one, and how often a resting one is checked.
#[derive(Clone, Debug)]
pub struct PoolConfig {
    pub max_connections: usize,
    /// How long a caller waits for a connection to come back, and for the pool to find out that a resting one is dead
    /// and to open another in its place. A connection that is opened because none rests takes the connector's own
    /// timeout instead.
    pub acquire_timeout: Duration,
    /// A connection that came back to the pool less than this ago is handed out without asking the driver whether
    /// it is alive, which costs a round trip to the server; zero checks every time.
    pub validation_interval: Duration,
}

/// The longest that the check of a resting connection waits for its answer, in milliseconds.
pub(crate) const CHECK_MILLIS: u64 = 1000;

/// The default connections for each processor, and the bounds of that default (#66).
const CONNECTIONS_PER_CORE: usize = 4;
const MIN_DEFAULT_CONNECTIONS: usize = 10;
/// Under PostgreSQL's default `max_connections` of 100 and MySQL's of 151, with room for another client.
const MAX_DEFAULT_CONNECTIONS: usize = 64;

/// The default of `PoolConfig::max_connections`: four for each processor that the process may use, as the server
/// has workers by default, so that with both defaults no handler waits for a connection on up to 16 processors; at
/// least 10, which it was before, and at most 64; 32 if Linux doesn't say.
/// The processors are those that its threads may run on, no more than its control group's CPU quota allows (#67).
fn default_max_connections() -> usize {
    match kera_cgroup::available_parallelism() {
        Ok(cores) => cores.get().saturating_mul(CONNECTIONS_PER_CORE).clamp(MIN_DEFAULT_CONNECTIONS, MAX_DEFAULT_CONNECTIONS),
        Err(_) => 32,
    }
}

impl Default for PoolConfig {
    fn default() -> PoolConfig {
        PoolConfig { max_connections: default_max_connections(), acquire_timeout: Duration::from_secs(30), validation_interval: Duration::from_millis(500) }
    }
}

/// An open connection that waits in the pool, since `since`.
struct Resting {
    connection: Box<dyn Connection>,
    since: Instant,
}

struct Idle {
    connections: Vec<Resting>,
    open: usize,
    /// Callers blocked until a connection comes back.
    waiting: usize,
}

/// How a pool's connections stand at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolState {
    /// Connections handed out, or being opened for a caller.
    pub used: usize,
    /// Open connections that wait in the pool.
    pub idle: usize,
    /// The most connections the pool opens.
    pub max: usize,
    /// Callers waiting for a connection to come back, because all `max` are used.
    pub waiting: usize,
}

/// What a view asks of a pool, a `Database`'s or an `AsyncDatabase`'s.
pub(crate) trait Viewed: Send + Sync {
    fn state(&self) -> PoolState;
    fn target(&self) -> &DbTarget;
}

/// A pool's state and target, without its connections or its observer, for a metrics reader to keep.
#[derive(Clone)]
pub struct PoolView {
    pool: Arc<dyn Viewed>,
}

impl PoolView {
    pub(crate) fn new(pool: Arc<dyn Viewed>) -> PoolView {
        PoolView { pool }
    }

    pub fn state(&self) -> PoolState {
        self.pool.state()
    }

    pub fn target(&self) -> &DbTarget {
        self.pool.target()
    }
}

/// The connections themselves: the ones that rest, and the count of the ones that are out.
pub(crate) struct Pool {
    connector: Box<dyn Connect>,
    pub(crate) target: DbTarget,
    config: PoolConfig,
    idle: Mutex<Idle>,
    returned: Condvar,
}

impl Viewed for Pool {
    fn state(&self) -> PoolState {
        Pool::state(self)
    }

    fn target(&self) -> &DbTarget {
        &self.target
    }
}

impl Pool {
    /// A pool that opens connections through `connector` as callers need them, at most `config.max_connections`
    /// and no more than the connector's `connection_limit`.
    pub(crate) fn new<C: Connect + 'static>(connector: C, mut config: PoolConfig) -> Pool {
        let target = connector.target();
        if let Some(limit) = connector.connection_limit() {
            config.max_connections = config.max_connections.min(limit);
        }
        config.max_connections = config.max_connections.max(1);
        Pool {
            connector: Box::new(connector),
            target,
            config,
            idle: Mutex::new(Idle { connections: Vec::new(), open: 0, waiting: 0 }),
            returned: Condvar::new(),
        }
    }

    pub(crate) fn state(&self) -> PoolState {
        let idle = self.idle.lock().unwrap();
        let resting = idle.connections.len();
        PoolState { used: idle.open.saturating_sub(resting), idle: resting, max: self.config.max_connections, waiting: idle.waiting }
    }

    /// A connection for one caller: the one that came back last, a new one if the pool may open it, or the next
    /// to come back before `acquire_timeout` is over.
    ///
    /// A connection that has rested is checked first, for a second at most and no longer than what is left of
    /// `acquire_timeout`, and once one was found dead, so is a new one's opening bound by it: a server that has gone
    /// silent would otherwise hold the caller until TCP gives up.
    pub(crate) fn acquire(&self) -> Result<Box<dyn Connection>, DbError> {
        let deadline = Instant::now() + self.config.acquire_timeout;
        let mut found_dead = false;
        let mut idle = self.idle.lock().unwrap();
        loop {
            if let Some(mut resting) = idle.connections.pop() {
                drop(idle);
                if resting.since.elapsed() < self.config.validation_interval {
                    return Ok(resting.connection);
                }
                // A socket's timeout can't be zero.
                let limit = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(CHECK_MILLIS)).max(Duration::from_millis(1));
                if resting.connection.is_alive(limit) {
                    return Ok(resting.connection);
                }
                drop(resting);
                self.give_back(None);
                found_dead = true;
                if Instant::now() >= deadline {
                    return Err(DbError::new(ErrorKind::PoolTimeout, "a resting database connection didn't answer in time"));
                }
                idle = self.idle.lock().unwrap();
                continue;
            }
            if idle.open < self.config.max_connections {
                idle.open += 1;
                drop(idle);
                let opened = if found_dead {
                    self.connector.connect_within(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
                } else {
                    self.connector.connect()
                };
                return match opened {
                    Ok(connection) => Ok(connection),
                    Err(error) => {
                        self.give_back(None);
                        Err(error)
                    }
                };
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(DbError::new(ErrorKind::PoolTimeout, "no database connection became free in time"));
            }
            idle.waiting += 1;
            idle = self.returned.wait_timeout(idle, deadline - now).unwrap().0;
            idle.waiting -= 1;
        }
    }

    /// Takes back a connection that a caller is done with, or with `None` the place of one that was closed.
    pub(crate) fn give_back(&self, connection: Option<Box<dyn Connection>>) {
        let mut idle = self.idle.lock().unwrap();
        match connection {
            Some(connection) => idle.connections.push(Resting { connection, since: Instant::now() }),
            None => idle.open -= 1,
        }
        drop(idle);
        self.returned.notify_one();
    }
}
