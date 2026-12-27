//! A PostgreSQL server that knows just enough of the protocol for the tests of what a connection does with the
//! transaction status, a late answer, silence and a COPY: it lets anyone in, and answers each round as its test says.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use kera_tls::{ServerConfig, ServerStream};
use keratine_db_testing::certificate::{LEAF_KEY_PEM, LEAF_PEM};

/// What the server says to one round, which a Query or a Sync ends: these bytes, after a wait.
pub(crate) struct Answer {
    pub(crate) after: Duration,
    pub(crate) bytes: Vec<u8>,
}

impl Answer {
    pub(crate) fn at_once(messages: &[Vec<u8>]) -> Answer {
        Answer { after: Duration::ZERO, bytes: messages.concat() }
    }
}

pub(crate) fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&(body.len() as i32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// CommandComplete with `tag`.
pub(crate) fn complete(tag: &str) -> Vec<u8> {
    message(b'C', format!("{}\0", tag).as_bytes())
}

/// ReadyForQuery with the transaction status `status`.
pub(crate) fn ready(status: u8) -> Vec<u8> {
    message(b'Z', &[status])
}

/// ErrorResponse of severity ERROR with `state`.
pub(crate) fn error(state: &str) -> Vec<u8> {
    message(b'E', format!("SERROR\0VERROR\0C{}\0Mrefused\0\0", state).as_bytes())
}

/// The next message, or `None` when the client has gone; a StartupMessage has no type, and comes as type 0.
pub(crate) fn read(stream: &mut impl Read, has_type: bool) -> Option<(u8, Vec<u8>)> {
    let mut kind = [0u8; 1];
    if has_type {
        stream.read_exact(&mut kind).ok()?;
    }
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).ok()?;
    let mut body = vec![0u8; i32::from_be_bytes(length) as usize - 4];
    stream.read_exact(&mut body).ok()?;
    Some((kind[0], body))
}

/// Where the server is in a `COPY … FROM STDIN`, whose answer up to its error is the server's own.
#[derive(PartialEq, Eq)]
enum Copy {
    No,
    /// It waits for the data, and drops a Sync or a Flush.
    Waits { simple: bool },
    /// It has sent its error, and drops everything up to a Sync.
    Skips,
}

/// Lets one client in, answers its rounds with `answers` in turn, and says nothing after the last of them. Returns each
/// round that it got: the SQL of its Query or its Parse, or `SYNC` for a Sync alone. A `COPY … FROM STDIN` it runs as
/// PostgreSQL does: into `a_view`, it asks for the data and refuses the view before it reads any.
pub(crate) fn converse(listener: TcpListener, answers: Vec<Answer>) -> JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read(&mut stream, false).unwrap();
        stream.write_all(&[message(b'R', &[0, 0, 0, 0]), ready(b'I')].concat()).unwrap();
        let mut answers = answers.into_iter();
        let mut rounds = Vec::new();
        let mut parsed: Option<String> = None;
        let mut copy = Copy::No;
        let asks = message(b'G', &[0, 0, 0]);
        while let Some((kind, body)) = read(&mut stream, true) {
            let ends_script = copy == Copy::Waits { simple: true } && kind == b'f';
            match (&copy, kind) {
                (Copy::Waits { .. }, b'S' | b'H') => continue,
                (Copy::Waits { .. }, b'f') => {
                    stream.write_all(&error("57014")).unwrap();
                    copy = if ends_script { Copy::No } else { Copy::Skips };
                    if !ends_script {
                        continue;
                    }
                }
                // The session ends at anything else, as "protocol synchronization was lost".
                (Copy::Waits { .. }, _) => break,
                (Copy::Skips, b'S') => copy = Copy::No,
                (Copy::Skips, _) => continue,
                (Copy::No, _) => {}
            }
            match kind {
                b'Q' => {
                    let sql = String::from_utf8(body[..body.len() - 1].to_vec()).unwrap();
                    rounds.push(sql.clone());
                    if sql.contains("FROM STDIN") {
                        stream.write_all(&asks).unwrap();
                        if !sql.contains("a_view") {
                            copy = Copy::Waits { simple: true };
                            continue;
                        }
                        stream.write_all(&error("42809")).unwrap();
                    }
                }
                b'E' if matches!(&parsed, Some(sql) if sql.contains("FROM STDIN")) => {
                    stream.write_all(&[message(b'1', &[]), message(b'2', &[]), message(b'n', &[]), asks.clone()].concat()).unwrap();
                    copy = Copy::Waits { simple: false };
                    if matches!(&parsed, Some(sql) if sql.contains("a_view")) {
                        stream.write_all(&error("42809")).unwrap();
                        copy = Copy::Skips;
                    }
                    continue;
                }
                // The CopyFail that ended a script's COPY, whose round was counted at its Query; any other is dropped.
                b'f' if ends_script => {}
                b'S' => rounds.push(parsed.take().unwrap_or("SYNC".to_string())),
                b'P' => {
                    // The statement's name, then its SQL, each ended by a NUL.
                    let text = String::from_utf8(body).unwrap();
                    parsed = text.split('\0').nth(1).map(|sql| sql.to_string());
                    continue;
                }
                b'X' => break,
                _ => continue,
            }
            if let Some(answer) = answers.next() {
                std::thread::sleep(answer.after);
                // A client that has gone away hears nothing.
                let _ = stream.write_all(&answer.bytes);
            }
        }
        rounds
    })
}

/// `stream` once a client's TLS handshake over it has passed.
pub(crate) fn secured(stream: TcpStream) -> ServerStream<TcpStream> {
    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
    kera_tls::accept(stream, &config).unwrap()
}

/// Takes one client's SSLRequest and agrees to it.
pub(crate) fn agree_to_tls(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().unwrap();
    read(&mut stream, false).unwrap();
    stream.write_all(b"S").unwrap();
    stream
}

/// Lets two clients in. From the first it reads nothing more, and it says nothing, until the second has gone, whose every
/// round it answers with `DELETE 0`. Returns how many the second sent.
pub(crate) fn deaf(listener: TcpListener, over_tls: bool) -> JoinHandle<usize> {
    std::thread::spawn(move || {
        if over_tls { deaf_to_the_first(|| secured(agree_to_tls(&listener))) } else { deaf_to_the_first(|| listener.accept().unwrap().0) }
    })
}

fn deaf_to_the_first<S: Read + Write>(accept: impl Fn() -> S) -> usize {
    let let_in = || {
        let mut stream = accept();
        read(&mut stream, false).unwrap();
        stream.write_all(&[message(b'R', &[0, 0, 0, 0]), ready(b'I')].concat()).unwrap();
        stream
    };
    let _first = let_in();
    let mut second = let_in();
    let mut rounds = 0;
    while let Some((kind, _)) = read(&mut second, true) {
        match kind {
            b'X' => break,
            b'S' => {
                rounds += 1;
                second.write_all(&[message(b'1', &[]), message(b'2', &[]), complete("DELETE 0"), ready(b'I')].concat()).unwrap();
            }
            _ => {}
        }
    }
    rounds
}

/// Agrees to one client's SSLRequest, and says nothing to its ClientHello, until it goes.
pub(crate) fn silent_before_tls(listener: TcpListener) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut agree_to_tls(&listener), &mut std::io::sink());
    })
}

/// What `serve_all` has seen.
#[derive(Default)]
pub(crate) struct Seen {
    /// Each statement, after the transaction status that its session had: `T UPDATE a`. A Terminate is `X`.
    pub(crate) rounds: Vec<String>,
    /// How many sessions are there now.
    pub(crate) open: usize,
}

/// Lets everyone in, over TLS or not, and answers every statement `after` a time, in pieces with a pause between, so that the
/// client has to wait for each. `SELECT 7` gives a row whose `n` is 7, and BEGIN, COMMIT and ROLLBACK do what they say.
pub(crate) fn serve_all(listener: TcpListener, over_tls: bool, after: Duration) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let shared = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (mut stream, seen) = (stream.unwrap(), shared.clone());
            let _ = stream.set_nodelay(true);
            seen.lock().unwrap().open += 1;
            std::thread::spawn(move || {
                if !over_tls {
                    let _ = serve_one(stream, after, &seen);
                } else if read(&mut stream, false).is_some() && stream.write_all(b"S").is_ok() {
                    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
                    if let Ok(stream) = kera_tls::accept(stream, &config) {
                        let _ = serve_one(stream, after, &seen);
                    }
                }
                seen.lock().unwrap().open -= 1;
            });
        }
    });
    seen
}

/// `messages` in five pieces, which end where messages do and where they don't.
fn in_pieces(stream: &mut impl Write, messages: &[Vec<u8>]) -> std::io::Result<()> {
    let bytes = messages.concat();
    for piece in bytes.chunks(bytes.len() / 5 + 1) {
        std::thread::sleep(Duration::from_millis(2));
        stream.write_all(piece)?;
    }
    Ok(())
}

/// The messages of a row whose one column `n`, of type int4, is `n`.
fn row(n: &str) -> Vec<Vec<u8>> {
    let described = [&[0u8, 1][..], b"n\0", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 23, 0, 4, 0xff, 0xff, 0xff, 0xff, 0, 0]].concat();
    let data = [&[0u8, 1][..], &(n.len() as i32).to_be_bytes(), n.as_bytes()].concat();
    vec![message(b'T', &described), message(b'D', &data), complete("SELECT 1")]
}

fn serve_one<S: Read + Write>(mut stream: S, after: Duration, seen: &Mutex<Seen>) -> std::io::Result<()> {
    let mut status = b'I';
    let mut parsed = String::new();
    if read(&mut stream, false).is_none() {
        return Ok(());
    }
    in_pieces(&mut stream, &[message(b'R', &[0, 0, 0, 0]), ready(status)])?;
    while let Some((kind, body)) = read(&mut stream, true) {
        let text = String::from_utf8_lossy(&body).to_string();
        let sql = match kind {
            b'P' => {
                parsed = String::from(text.split('\0').nth(1).unwrap_or(""));
                continue;
            }
            b'Q' => String::from(text.trim_end_matches('\0')),
            b'S' => std::mem::take(&mut parsed),
            b'X' => String::from("X"),
            _ => continue,
        };
        seen.lock().unwrap().rounds.push(format!("{} {}", status as char, sql));
        if kind == b'X' {
            break;
        }
        std::thread::sleep(after);
        let mut answer = if kind == b'S' { vec![message(b'1', &[]), message(b'2', &[])] } else { Vec::new() };
        match sql.as_str() {
            "BEGIN" => status = b'T',
            "COMMIT" | "ROLLBACK" => status = b'I',
            _ => {}
        }
        match sql.strip_prefix("SELECT ") {
            Some(n) => answer.extend(row(n)),
            None => answer.push(complete("UPDATE 1")),
        }
        answer.push(ready(status));
        in_pieces(&mut stream, &answer)?;
    }
    Ok(())
}
