//! A PostgreSQL server that knows just enough of the protocol for the tests of what a connection does with the
//! transaction status, a late answer, silence and a COPY: it lets anyone in, and answers each round as its test says.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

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
fn read(stream: &mut TcpStream, has_type: bool) -> Option<(u8, Vec<u8>)> {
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
