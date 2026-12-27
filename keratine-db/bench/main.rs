//! Handlers that wait, plain ones beside `async fn` ones, for `//keratine-core/bench:load` to measure (#213).
//!
//! ```sh
//! handlers service PORT                                 # another service, which answers /wait?ms=100 so late
//! handlers serve PORT WORKERS POOL URL [SERVICE_URL]    # the handlers, over a pool of POOL connections for each kind
//! handlers check URL                                    # what a server of one worker does, and what a client that leaves leaves
//! ```
//!
//! `serve` has each of these as `/plain/…` and as `/async/…`, and `/health`, a plain handler that waits for nothing:
//!
//! - `/slow?ms=100`, a query that takes so long in the database, by the server's own sleep.
//! - `/row?id=1`, a query by key, which takes well under a millisecond.
//! - `/rows?times=100`, a thousand rows so many times over, read one after the other.
//! - `/transaction?ms=100&id=1`, an update of row `id`, a slow query and the same update again, in one transaction.
//! - `/call?ms=100`, a request to the service.
//!
//! URL names any of the four databases. Both kinds of handler have a pool of their own, which opens nothing until it is used.
//! The tables `kera_bench_row` and `kera_bench_counter` are dropped and made again, so give it a scratch database.

mod check;

use std::io::Write;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use kera_async::Reactor;
use kera_log::{Level, Logger};
use keratine::{with, with_async, App, HandlerResult, HttpError, Request, Response, ServerConfig};
use keratine_client::{Client, ClientConfig};
use keratine_db::{params, AsyncDatabase, Database, DbError, Drivers, PoolConfig, Row, Value};
use keratine_libsql::LibsqlDriver;
use keratine_mysql::MySqlDriver;
use keratine_postgres::PostgresDriver;
use keratine_sqlite::SqliteDriver;

pub type Failure = Box<dyn std::error::Error>;

const ROWS: i64 = 1000;
const READ: &str = "SELECT title FROM kera_bench_row WHERE id = ?";
/// The thousand rows, once for each row of the same table up to a number.
const READ_MANY: &str = "SELECT a.id AS id, a.title AS title FROM kera_bench_row a, kera_bench_row b WHERE b.id <= ?";
const COUNT: &str = "UPDATE kera_bench_counter SET n = n + 1 WHERE id = ?";

/// How a database is made to take its time.
#[derive(Clone, Copy, PartialEq)]
pub enum Slow {
    PostgreSql,
    MySql,
    /// libSQL has no sleep, so it counts: about 10,000 rows a millisecond.
    LibSql,
    /// SQLite works on the thread that asks, so what takes the time is something else that the handler waits for.
    Elsewhere,
}

impl Slow {
    fn of(url: &str) -> Slow {
        match url.split(':').next().unwrap_or("") {
            "postgres" | "postgresql" => Slow::PostgreSql,
            "mysql" => Slow::MySql,
            "sqlite" => Slow::Elsewhere,
            _ => Slow::LibSql,
        }
    }

    fn sql(self, millis: u64) -> Option<String> {
        match self {
            Slow::PostgreSql => Some(format!("SELECT 1 AS n FROM pg_sleep({}.{:03})", millis / 1000, millis % 1000)),
            Slow::MySql => Some(format!("SELECT SLEEP({}.{:03}) AS n", millis / 1000, millis % 1000)),
            Slow::LibSql => Some(format!(
                "WITH RECURSIVE counted(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM counted WHERE i < {}) SELECT MAX(i) AS n FROM counted",
                millis.saturating_mul(10_000).max(1)
            )),
            Slow::Elsewhere => None,
        }
    }
}

#[derive(Clone)]
pub struct State {
    pub plain: Database,
    pub later: AsyncDatabase,
    pub reactor: Reactor,
    slow: Slow,
    client: Arc<Client>,
    service: Arc<String>,
}

impl State {
    pub fn open(url: &str, pool: usize, service: &str) -> Result<State, Failure> {
        let drivers = Drivers::new().with(PostgresDriver).with(MySqlDriver).with(LibsqlDriver).with(SqliteDriver);
        let reactor = Reactor::start()?;
        let config = || PoolConfig { max_connections: pool, ..PoolConfig::default() };
        let state = State {
            plain: drivers.open(url, config())?,
            later: drivers.open_async(url, &reactor, config())?,
            reactor,
            slow: Slow::of(url),
            client: Arc::new(Client::new().with_config(ClientConfig { max_idle_per_origin: 1 << 14, ..ClientConfig::default() })),
            service: Arc::new(service.to_string()),
        };
        state.prepare()?;
        Ok(state)
    }

    fn prepare(&self) -> Result<(), DbError> {
        self.plain.execute_batch(
            "DROP TABLE IF EXISTS kera_bench_row; DROP TABLE IF EXISTS kera_bench_counter;
             CREATE TABLE kera_bench_row (id BIGINT PRIMARY KEY, title VARCHAR(100) NOT NULL);
             CREATE TABLE kera_bench_counter (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)",
        )?;
        let rows: Vec<Vec<Value>> = (1..=ROWS).map(|id| vec![Value::Int(id), Value::Text(format!("the title of row {}", id))]).collect();
        self.plain.execute_many("INSERT INTO kera_bench_row (id, title) VALUES (?, ?)", &rows)?;
        let counters: Vec<Vec<Value>> = (1..=ROWS).map(|id| vec![Value::Int(id), Value::Int(0)]).collect();
        self.plain.execute_many("INSERT INTO kera_bench_counter (id, n) VALUES (?, ?)", &counters)?;
        Ok(())
    }

    pub fn app(&self, workers: usize) -> App {
        let mut app = App::new();
        app.logger(Logger::console(Level::Info)); // says where it listens; requests are not logged
        app.config(ServerConfig { workers, http2: true, ..ServerConfig::default() });
        app.get("/health", |_: &Request| Ok(Response::text("ok")));
        app.get("/plain/slow", with(self, plain_slow));
        app.get("/plain/row", with(self, plain_row));
        app.get("/plain/rows", with(self, plain_rows));
        app.get("/plain/transaction", with(self, plain_transaction));
        app.get("/plain/call", with(self, plain_call));
        app.get_async("/async/slow", with_async(self, |state, req| Box::pin(async_slow(state, req))));
        app.get_async("/async/row", with_async(self, |state, req| Box::pin(async_row(state, req))));
        app.get_async("/async/rows", with_async(self, |state, req| Box::pin(async_rows(state, req))));
        app.get_async("/async/transaction", with_async(self, |state, req| Box::pin(async_transaction(state, req))));
        app.get_async("/async/call", with_async(self, |state, req| Box::pin(async_call(state, req))));
        app
    }
}

fn millis(req: &Request) -> Result<u64, HttpError> {
    Ok(req.param_as::<u64>("ms")?.unwrap_or(100).min(60_000))
}

fn id(req: &Request) -> Result<i64, HttpError> {
    Ok(req.param_as::<i64>("id")?.unwrap_or(1))
}

fn plain_slow(state: &State, req: &Request) -> HandlerResult {
    let millis = millis(req)?;
    match state.slow.sql(millis) {
        Some(sql) => drop(state.plain.query_one(&sql, params![])?),
        None => thread::sleep(Duration::from_millis(millis)),
    }
    Ok(Response::text("done"))
}

async fn async_slow(state: &State, req: &Request) -> HandlerResult {
    let millis = millis(req)?;
    match state.slow.sql(millis) {
        Some(sql) => drop(state.later.query_one(&sql, params![]).await?),
        None => state.reactor.sleep(Duration::from_millis(millis)).await,
    }
    Ok(Response::text("done"))
}

fn plain_row(state: &State, req: &Request) -> HandlerResult {
    let row = state.plain.query_one(READ, params![id(req)?])?.ok_or_else(|| HttpError::not_found("no such row"))?;
    Ok(Response::text(row.get::<String>("title")?))
}

async fn async_row(state: &State, req: &Request) -> HandlerResult {
    let row = state.later.query_one(READ, params![id(req)?]).await?.ok_or_else(|| HttpError::not_found("no such row"))?;
    Ok(Response::text(row.get::<String>("title")?))
}

fn plain_rows(state: &State, req: &Request) -> HandlerResult {
    let mut length = 0usize;
    let count = state.plain.query_each(READ_MANY, params![req.param_as::<i64>("times")?.unwrap_or(100)], |row| {
        length += row.get::<String>("title")?.len();
        Ok(())
    })?;
    Ok(Response::text(format!("{} rows, {} bytes", count, length)))
}

async fn async_rows(state: &State, req: &Request) -> HandlerResult {
    let mut length = 0usize;
    let times = req.param_as::<i64>("times")?.unwrap_or(100);
    let each = |row: &Row| {
        length += row.get::<String>("title")?.len();
        Ok(())
    };
    let count = state.later.query_each(READ_MANY, params![times], each).await?;
    Ok(Response::text(format!("{} rows, {} bytes", count, length)))
}

fn plain_transaction(state: &State, req: &Request) -> HandlerResult {
    let (millis, id) = (millis(req)?, id(req)?);
    let slow = state.slow.sql(millis);
    state.plain.transaction(|tx| {
        tx.execute(COUNT, params![id])?;
        match &slow {
            Some(sql) => drop(tx.query_one(sql, params![])?),
            None => thread::sleep(Duration::from_millis(millis)),
        }
        tx.execute(COUNT, params![id])
    })?;
    Ok(Response::text("done"))
}

async fn async_transaction(state: &State, req: &Request) -> HandlerResult {
    let (millis, id) = (millis(req)?, id(req)?);
    let slow = state.slow.sql(millis);
    let (slow, reactor) = (&slow, &state.reactor);
    state
        .later
        .transaction(|tx| {
            Box::pin(async move {
                tx.execute(COUNT, params![id]).await?;
                match slow {
                    Some(sql) => drop(tx.query_one(sql, params![]).await?),
                    None => reactor.sleep(Duration::from_millis(millis)).await,
                }
                tx.execute(COUNT, params![id]).await
            })
        })
        .await?;
    Ok(Response::text("done"))
}

fn plain_call(state: &State, req: &Request) -> HandlerResult {
    let answer = state.client.get(&format!("{}/wait?ms={}", state.service, millis(req)?))?;
    Ok(Response::text(answer.text()?.to_string()))
}

async fn async_call(state: &State, req: &Request) -> HandlerResult {
    let url = format!("{}/wait?ms={}", state.service, millis(req)?);
    let answer = state.client.get_async(&state.reactor, &url).await?;
    Ok(Response::text(answer.text()?.to_string()))
}

async fn wait(reactor: &Reactor, req: &Request) -> HandlerResult {
    reactor.sleep(Duration::from_millis(millis(req)?)).await;
    Ok(Response::text("waited"))
}

fn service(port: usize) -> Result<(), Failure> {
    let reactor = Reactor::start()?;
    let mut app = App::new();
    app.logger(Logger::console(Level::Info)); // says where it listens; requests are not logged
    app.config(ServerConfig { max_connections: 1 << 15, ..ServerConfig::default() });
    app.get_async("/wait", with_async(&reactor, |reactor, req| Box::pin(wait(reactor, req))));
    app.start_at(&format!("127.0.0.1:{}", port))?.join();
    Ok(())
}

fn number(arguments: &[String], at: usize, name: &str) -> Result<usize, Failure> {
    let given = arguments.get(at).map(String::as_str).unwrap_or("");
    given.parse().map_err(|error| format!("{} `{}`: {}", name, given, error).into())
}

fn run() -> Result<(), Failure> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let text = |at: usize| arguments.get(at).map(String::as_str);
    match (text(0), text(1), text(4)) {
        (Some("service"), Some(_), _) => service(number(&arguments, 1, "the port")?),
        (Some("serve"), Some(_), Some(url)) => {
            let (port, workers) = (number(&arguments, 1, "the port")?, number(&arguments, 2, "the workers")?);
            let state = State::open(url, number(&arguments, 3, "the pool")?, text(5).unwrap_or("http://127.0.0.1:9"))?;
            state.app(workers).start_at(&format!("127.0.0.1:{}", port))?.join();
            Ok(())
        }
        (Some("check"), Some(url), _) => check::run(url),
        _ => Err("usage: handlers service PORT | serve PORT WORKERS POOL URL [SERVICE_URL] | check URL".into()),
    }
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "handlers: {}", error);
        std::process::exit(1);
    }
}
