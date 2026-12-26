//! What an async handler over SQLite does best with a query (#212), three ways that take turns:
//!
//! - `plain`: a `Database`, whose call holds the thread that polls the handler for as long as it takes.
//! - `turn`: `keratine-sqlite`'s async half, which runs SQLite on that thread too, and gives it back while it waits for a lock.
//! - `thread`: each connection on a thread of its own, which runs the statement and wakes the future (`threaded.rs`).
//!
//! ```sh
//! bazel run --config=release //keratine-sqlite/bench:ways -- [DIR] [ROUNDS] [MILLIS]
//! ```
//!
//! DIR is where the database file goes, the temporary directory if it isn't given; a commit syncs the file to the disk, so a
//! directory in memory leaves that out. Each part takes ROUNDS turns of each way (15), of MILLIS each (200), the order moved by
//! one each round, and prints the median and the quartiles of the turns, and the load average as it began and ended.

mod threaded;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use kera_log::{Level, Logger};
use keratine::{with_async, App, HandlerResult, HttpError, Request, Response, Server, ServerConfig};
use keratine_db::{params, AsyncDatabase, Connection, Database, DbError, PoolConfig, TransactionOptions};
use keratine_sqlite::SqliteOptions;

use threaded::Threaded;

const PROCESS_CPU_TIME: u32 = 2;
const ROWS: i64 = 1000;
const READ: &str = "SELECT id, name FROM item WHERE id = ?";
const WRITE: &str = "INSERT INTO written (name) VALUES (?)";
const WAYS: [&str; 3] = ["plain", "turn", "thread"];

/// The process's CPU time so far, in seconds, its load clients' included.
fn cpu_seconds() -> f64 {
    let mut timespec = [0u8; 16];
    if std::os::linux::clock_gettime(PROCESS_CPU_TIME, &mut timespec) != 0 {
        eprintln!("clock_gettime failed");
        std::process::exit(1);
    }
    let mut seconds = [0u8; 8];
    let mut nanoseconds = [0u8; 8];
    seconds.copy_from_slice(&timespec[..8]);
    nanoseconds.copy_from_slice(&timespec[8..]);
    i64::from_le_bytes(seconds) as f64 + i64::from_le_bytes(nanoseconds) as f64 / 1e9
}

fn load_average() -> String {
    let text = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    text.split(' ').next().unwrap_or("?").to_string()
}

/// One file, open in each way, all of whose writers share one turn.
#[derive(Clone)]
struct Store {
    options: SqliteOptions,
    plain: Database,
    turn: AsyncDatabase,
    thread: AsyncDatabase,
}

impl Store {
    fn open(path: &str, reactor: &Reactor, connections: usize) -> Result<Store, DbError> {
        let options = SqliteOptions::file(path);
        let config = || PoolConfig { max_connections: connections, ..PoolConfig::default() };
        let store = Store {
            options: options.clone(),
            plain: Database::new(options.clone(), config()),
            turn: AsyncDatabase::new(options.clone(), reactor, config()),
            thread: AsyncDatabase::new(Threaded(options), reactor, config()),
        };
        Ok(store)
    }

    async fn read(&self, way: &str, id: i64) -> Result<String, DbError> {
        let row = match way {
            "plain" => self.plain.query_one(READ, params![id])?,
            "turn" => self.turn.query_one(READ, params![id]).await?,
            _ => self.thread.query_one(READ, params![id]).await?,
        };
        match row {
            Some(row) => row.get::<String>("name"),
            None => Err(DbError::statement("no such item")),
        }
    }

    async fn write(&self, way: &str) -> Result<u64, DbError> {
        match way {
            "plain" => self.plain.execute(WRITE, params!["written"]),
            "turn" => self.turn.execute(WRITE, params!["written"]).await,
            _ => self.thread.execute(WRITE, params!["written"]).await,
        }
    }
}

async fn read(store: &Store, req: &Request) -> HandlerResult {
    let id = req.param_as::<i64>("id")?.unwrap_or(1);
    Ok(Response::text(store.read(req.path_param("way")?, id).await.map_err(HttpError::internal)?))
}

async fn write(store: &Store, req: &Request) -> HandlerResult {
    let written = store.write(req.path_param("way")?).await.map_err(HttpError::internal)?;
    Ok(Response::text(written.to_string()))
}

fn serve(store: &Store, workers: usize) -> Server {
    let mut app = App::new();
    app.logger(Logger::console(Level::Warn));
    app.config(ServerConfig { workers, ..ServerConfig::default() });
    app.get("/health", |_: &Request| Ok(Response::text("ok")));
    app.get_async("/read/{way}", with_async(store, |store, req| Box::pin(read(store, req))));
    app.get_async("/write/{way}", with_async(store, |store, req| Box::pin(write(store, req))));
    app.start_at("127.0.0.1:0").expect("a free port")
}

/// One kept-alive HTTP/1.1 connection.
struct Client {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl Client {
    fn open(port: u16) -> Client {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("a connection");
        let _ = stream.set_nodelay(true);
        Client { stream, buffer: Vec::new() }
    }

    /// How long the answer took, which has to be a 200.
    fn get(&mut self, path: &str) -> Duration {
        let sent = Instant::now();
        self.stream.write_all(format!("GET {} HTTP/1.1\r\nHost: localhost\r\n\r\n", path).as_bytes()).expect("a write");
        let mut chunk = [0u8; 4096];
        self.buffer.clear();
        loop {
            let count = self.stream.read(&mut chunk).expect("a read");
            assert!(count > 0, "the server closed the connection");
            self.buffer.extend_from_slice(&chunk[..count]);
            let text = String::from_utf8_lossy(&self.buffer).to_ascii_lowercase();
            let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
            let length = head.lines().find_map(|line| line.strip_prefix("content-length:")).and_then(|value| value.trim().parse::<usize>().ok());
            if body.len() >= length.unwrap_or(0) {
                assert!(head.starts_with("http/1.1 200"), "{}: {}", path, text);
                return sent.elapsed();
            }
        }
    }
}

/// The value a `part` in 100 of the way up `values`, or 0 if there are none.
fn percentile(values: &mut Vec<f64>, part: usize) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    values.get((values.len() * part / 100).min(values.len().saturating_sub(1))).copied().unwrap_or(0.0)
}

fn micros(length: Duration) -> f64 {
    length.as_nanos() as f64 / 1000.0
}

/// Runs `turn` for each way `rounds` times, taking turns, and prints the median and the quartiles of each figure it gives.
fn compare<F: FnMut(&str) -> Vec<f64>>(title: &str, figures: &[&str], rounds: usize, mut turn: F) {
    let before = load_average();
    let mut all: Vec<Vec<Vec<f64>>> = WAYS.iter().map(|_| figures.iter().map(|_| Vec::new()).collect()).collect();
    for round in 0..rounds {
        for step in 0..WAYS.len() {
            let way = (round + step) % WAYS.len();
            for (figure, value) in turn(WAYS[way]).into_iter().enumerate() {
                all[way][figure].push(value);
            }
        }
    }
    println!("\n{} ({} rounds, load average {} to {})", title, rounds, before, load_average());
    for (way, name) in WAYS.iter().enumerate() {
        for (figure, label) in figures.iter().enumerate() {
            let values = &mut all[way][figure];
            let (low, middle, high) = (percentile(values, 25), percentile(values, 50), percentile(values, 75));
            println!("  {:<7} {:<44} {:>10.1}  ({:.1} to {:.1})", name, label, middle, low, high);
        }
    }
}

/// One caller with no server: what a query costs by itself.
fn one_caller(store: &Store, rounds: usize, length: Duration) {
    compare("A read by key, one after the other, with no server", &["µs a read", "µs of processor time a read"], rounds, |way| {
        let (cpu, started) = (cpu_seconds(), Instant::now());
        let mut done = 0i64;
        while started.elapsed() < length {
            for _ in 0..20 {
                block_on(store.read(way, done % ROWS + 1)).expect("a row");
                done += 1;
            }
        }
        vec![micros(started.elapsed()) / done as f64, (cpu_seconds() - cpu) * 1e6 / done as f64]
    });
}

/// The same through a server with its default workers.
fn many_callers(store: &Store, rounds: usize, length: Duration) {
    let workers = ServerConfig::default().workers;
    let server = serve(store, workers);
    let port = server.port();
    let mut clients: Vec<Client> = (0..32).map(|_| Client::open(port)).collect();
    let title = format!("A read by key over HTTP/1.1, {} connections, {} workers", clients.len(), workers);
    compare(&title, &["requests a second", "µs of processor time a request, client's too", "p50, µs", "p99, µs"], rounds, |way| {
        let path = format!("/read/{}?id=7", way);
        let (cpu, started) = (cpu_seconds(), Instant::now());
        let mut taken: Vec<f64> = Vec::new();
        thread::scope(|scope| {
            let running: Vec<_> = clients
                .iter_mut()
                .map(|client| {
                    let path = &path;
                    scope.spawn(move || {
                        let mut taken = Vec::new();
                        while started.elapsed() < length {
                            taken.push(micros(client.get(path)));
                        }
                        taken
                    })
                })
                .collect();
            for thread in running {
                taken.extend(thread.join().unwrap());
            }
        });
        let (elapsed, count) = (started.elapsed().as_secs_f64(), taken.len() as f64);
        vec![count / elapsed, (cpu_seconds() - cpu) * 1e6 / count, percentile(&mut taken, 50), percentile(&mut taken, 99)]
    });
    drop(clients);
    server.stop();
}

/// Another connection holds a write transaction for `length` while four requests write, on a server with two workers, and a fifth
/// client asks for `/health` every 2 ms.
fn behind_a_writer(store: &Store, rounds: usize, length: Duration, is_apart: bool) {
    let server = serve(store, 2);
    let port = server.port();
    // A connection that shares no turn meets SQLite's lock itself, as one of another process does.
    let options = if is_apart { SqliteOptions::file(&store.path()) } else { store.options.clone() };
    let mut holder = options.open().expect("a connection");
    let mut prober = Client::open(port);
    let mut writers: Vec<Client> = (0..4).map(|_| Client::open(port)).collect();
    let who = if is_apart { "another process" } else { "a connection of the same pool or its clone" };
    let title = format!("Four writes wait {} ms for {}, 2 workers", length.as_millis(), who);
    let figures = ["/health answered meanwhile", "/health, the slowest, ms", "the last write after the lock's end, ms"];
    compare(&title, &figures, rounds, |way| {
        let path = format!("/write/{}", way);
        // So that the pool has its connections open, as a server that has run for a while has.
        for writer in writers.iter_mut() {
            writer.get(&path);
        }
        holder.begin(&TransactionOptions::new()).expect("the write transaction");
        let began = Instant::now();
        let is_over = AtomicBool::new(false);
        let ended = Mutex::new(began);
        let (mut answered, mut slowest, mut last) = (0.0, 0.0f64, 0.0f64);
        thread::scope(|scope| {
            let probing = scope.spawn(|| {
                thread::sleep(Duration::from_millis(10));
                let mut taken = Vec::new();
                while !is_over.load(Ordering::SeqCst) {
                    let one = prober.get("/health").as_secs_f64() * 1000.0;
                    taken.push((one, is_over.load(Ordering::SeqCst)));
                    thread::sleep(Duration::from_millis(2));
                }
                taken
            });
            let writing: Vec<_> = writers
                .iter_mut()
                .map(|writer| {
                    let path = &path;
                    scope.spawn(move || {
                        writer.get(path);
                        Instant::now()
                    })
                })
                .collect();
            thread::sleep(length.saturating_sub(began.elapsed()));
            is_over.store(true, Ordering::SeqCst);
            *ended.lock().unwrap() = Instant::now();
            holder.commit().expect("the commit");
            for (one, was_over) in probing.join().unwrap() {
                slowest = slowest.max(one);
                if !was_over {
                    answered += 1.0;
                }
            }
            let ended = *ended.lock().unwrap();
            for writer in writing {
                last = last.max(writer.join().unwrap().saturating_duration_since(ended).as_secs_f64() * 1000.0);
            }
        });
        vec![answered, slowest, last]
    });
    drop((prober, writers));
    server.stop();
}

/// Writers that never stop, each write a transaction of its own that is synced to the disk, while another client asks for
/// `/health` every 2 ms: the locks here are short, and there is always one to wait for.
fn beside_writers(store: &Store, rounds: usize, length: Duration, workers: usize, writers: usize) {
    let server = serve(store, workers);
    let port = server.port();
    let mut prober = Client::open(port);
    let mut clients: Vec<Client> = (0..writers).map(|_| Client::open(port)).collect();
    let title = format!("{} clients write one row after another, {} workers", writers, workers);
    let figures = ["writes a second", "µs of processor time a write, clients' too", "/health p50, ms", "/health p99, ms"];
    compare(&title, &figures, rounds, |way| {
        let path = format!("/write/{}", way);
        let (cpu, started) = (cpu_seconds(), Instant::now());
        let start = Arc::new(Barrier::new(writers + 1));
        let (mut written, mut probes) = (0u64, Vec::new());
        thread::scope(|scope| {
            let running: Vec<_> = clients
                .iter_mut()
                .map(|client| {
                    let (path, start) = (&path, start.clone());
                    scope.spawn(move || {
                        start.wait();
                        let mut written = 0u64;
                        while started.elapsed() < length {
                            client.get(path);
                            written += 1;
                        }
                        written
                    })
                })
                .collect();
            start.wait();
            while started.elapsed() < length {
                probes.push(prober.get("/health").as_secs_f64() * 1000.0);
                thread::sleep(Duration::from_millis(2));
            }
            for thread in running {
                written += thread.join().unwrap();
            }
        });
        let elapsed = started.elapsed().as_secs_f64();
        vec![written as f64 / elapsed, (cpu_seconds() - cpu) * 1e6 / written as f64, percentile(&mut probes, 50), percentile(&mut probes, 99)]
    });
    drop((prober, clients));
    server.stop();
}

impl Store {
    fn path(&self) -> String {
        self.plain.target().namespace.clone().unwrap_or_default()
    }
}

fn remove(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path, suffix));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let directory = args.first().cloned().unwrap_or_else(|| std::env::temp_dir().to_string_lossy().to_string());
    let rounds = args.get(1).and_then(|value| value.parse().ok()).unwrap_or(15usize).max(1);
    let length = Duration::from_millis(args.get(2).and_then(|value| value.parse().ok()).unwrap_or(200u64).max(1));
    let path = format!("{}/keratine-sqlite-ways-{}.db", directory, std::process::id());
    remove(&path);
    let reactor = Reactor::start().expect("a thread");
    let workers = ServerConfig::default().workers;
    let store = Store::open(&path, &reactor, workers).expect("a database");
    store
        .plain
        .transaction(|tx| {
            tx.execute_batch("CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT NOT NULL); CREATE TABLE written (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")?;
            for id in 1..=ROWS {
                tx.execute("INSERT INTO item (id, name) VALUES (?, ?)", params![id, format!("item number {}", id)])?;
            }
            Ok::<(), DbError>(())
        })
        .expect("the tables");
    println!("{}, {} ms a turn", path, length.as_millis());
    one_caller(&store, rounds, length);
    many_callers(&store, rounds, length);
    behind_a_writer(&store, rounds, length, false);
    behind_a_writer(&store, rounds, length, true);
    beside_writers(&store, rounds, length, 2, 8);
    beside_writers(&store, rounds, length, workers, 64);
    drop(store);
    remove(&path);
}
