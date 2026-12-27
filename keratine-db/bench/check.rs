//! What a server of one worker does while its handlers wait for the database, and what a client that leaves in the middle of
//! a transaction leaves behind, over a real server.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use keratine_db::{params, Database, DbError};

use crate::{Failure, State};

const SLOW_MILLIS: u64 = 300;
const AT_ONCE: usize = 4;

/// Sends a GET on a new connection and gives the connection, whose answer hasn't been read.
fn ask(port: u16, path: &str) -> std::io::Result<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.write_all(format!("GET {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n", path).as_bytes())?;
    Ok(stream)
}

/// Whether the answer is a 200.
fn is_ok(mut stream: TcpStream) -> std::io::Result<bool> {
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    Ok(answer.starts_with(b"HTTP/1.1 200"))
}

/// Four requests at once for `path`, and `/health` every 2 ms until the last of them is answered. Gives how often `/health`
/// was answered, the slowest of those, and how long the four took.
fn beside(port: u16, path: &str) -> Result<(usize, Duration, Duration), Failure> {
    let began = Instant::now();
    let is_over = AtomicBool::new(false);
    let (probes, are_right) = thread::scope(|scope| {
        let asking: Vec<_> = (0..AT_ONCE)
            .map(|each| scope.spawn(move || ask(port, &format!("{}&id={}", path, each + 1)).and_then(is_ok).unwrap_or(false)))
            .collect();
        thread::sleep(Duration::from_millis(20));
        let is_over = &is_over;
        let probing = scope.spawn(move || {
            let mut taken = Vec::new();
            while !is_over.load(Ordering::SeqCst) {
                let sent = Instant::now();
                if !ask(port, "/health").and_then(is_ok).unwrap_or(false) {
                    return None;
                }
                taken.push(sent.elapsed());
                thread::sleep(Duration::from_millis(2));
            }
            Some(taken)
        });
        let mut are_right = true;
        for each in asking {
            are_right &= each.join().unwrap();
        }
        is_over.store(true, Ordering::SeqCst);
        (probing.join().unwrap(), are_right)
    });
    let took = began.elapsed();
    let probes = probes.ok_or("/health wasn't answered with a 200")?;
    if !are_right {
        return Err(format!("{} wasn't answered with a 200", path).into());
    }
    Ok((probes.len(), probes.iter().copied().max().unwrap_or(Duration::ZERO), took))
}

fn counted(db: &Database, id: i64) -> Result<i64, DbError> {
    db.query_one("SELECT n FROM kera_bench_counter WHERE id = ?", params![id])?.ok_or_else(|| DbError::statement("no counter"))?.get::<i64>("n")
}

/// A client that sends `/async/transaction` and goes away while its slow query runs: nothing of the transaction stays, its
/// connection is back or closed, and the next writer of the same row gets it.
fn leaving(state: &State, port: u16, millis: u64) -> Result<(), Failure> {
    let id = 100;
    let before = counted(&state.plain, id)?;
    let stream = ask(port, &format!("/async/transaction?ms={}&id={}", millis, id))?;
    thread::sleep(Duration::from_millis(millis / 3));
    let held = state.later.state();
    let is_open = held.used == 1;
    drop(stream);
    let left = Instant::now();
    while state.later.state().used > 0 {
        if left.elapsed() > Duration::from_secs(10) {
            return Err("the connection of a client that left is still in use after 10 s".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
    let given_back = left.elapsed();
    let is_closed = state.later.state().idle == held.idle;
    let changed = state.plain.execute("UPDATE kera_bench_counter SET n = n + 10 WHERE id = ?", params![id])?;
    let written = left.elapsed();
    let after = counted(&state.plain, id)?;
    println!(
        "a client left {} ms into a transaction of {} ms: its connection was out of use after {} ms ({}), the next writer of its row was done after {} ms, and the counter went from {} to {}",
        millis / 3,
        millis,
        given_back.as_millis(),
        if is_closed { "closed" } else { "kept" },
        written.as_millis(),
        before,
        after
    );
    if !is_open || changed != 1 || after != before + 10 {
        return Err("the transaction of a client that left wasn't undone, or wasn't open".into());
    }
    Ok(())
}

pub fn run(url: &str) -> Result<(), Failure> {
    let state = State::open(url, AT_ONCE, "")?;
    println!("{} on {}, 1 worker, {} connections in each pool", state.later.target().system, state.later.target().host.as_deref().unwrap_or("this machine"), AT_ONCE);
    let server = state.app(1).start_at("127.0.0.1:0")?;
    let port = server.port();
    for path in ["/plain/slow", "/async/slow", "/plain/transaction", "/async/transaction"] {
        // So that the pool has its connections open, as a server that has run for a while has.
        beside(port, &format!("{}?ms=10", path))?;
        let (answered, slowest, took) = beside(port, &format!("{}?ms={}", path, SLOW_MILLIS))?;
        println!(
            "{:<19} {} at once of {} ms took {:>5} ms; /health was answered {:>3} times meanwhile, the slowest in {} ms",
            path,
            AT_ONCE,
            SLOW_MILLIS,
            took.as_millis(),
            answered,
            slowest.as_millis()
        );
        if path.starts_with("/async") && slowest > Duration::from_millis(SLOW_MILLIS / 3) {
            return Err(format!("/health waited for {}", path).into());
        }
    }
    for millis in [300, 3000] {
        leaving(&state, port, millis)?;
    }
    server.stop();
    println!("all checks passed");
    Ok(())
}
