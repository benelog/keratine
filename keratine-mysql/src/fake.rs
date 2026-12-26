//! MySQL servers that know just enough of the protocol for the tests: one that counts what is prepared, executed and
//! closed, one that answers as its test says, one that goes deaf, and one that lets everyone in and answers in pieces.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use kera_tls::{ServerConfig, ServerStream};
use keratine_db_testing::certificate::{LEAF_KEY_PEM, LEAF_PEM};

use crate::fields::{put_lenenc, put_lenenc_bytes};
use crate::frame::{self, Inbox};

/// What the server saw.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) prepares: Vec<String>,
    pub(crate) executes: usize,
    pub(crate) closes: usize,
}

/// How the server behaves.
#[derive(Clone, Copy)]
pub(crate) struct Script {
    /// What it says of max_prepared_stmt_count.
    pub(crate) max_statements: u64,
    /// Whether it forgets every statement after its first execution, as a server that restarted would.
    pub(crate) forgets: bool,
}

struct Peer<S> {
    stream: S,
    inbox: Inbox,
    sequence: u8,
}

impl<S: Read + Write> Peer<S> {
    fn read(&mut self) -> Option<Vec<u8>> {
        let mut chunk = [0u8; 4096];
        loop {
            if let Ok(Some(payload)) = self.inbox.take_packet(&mut self.sequence) {
                return Some(payload);
            }
            match self.stream.read(&mut chunk) {
                Ok(0) | Err(_) => return None,
                Ok(count) => self.inbox.extend(&chunk[..count]),
            }
        }
    }

    fn send(&mut self, payload: &[u8]) {
        let bytes = frame::frame(payload, &mut self.sequence);
        self.stream.write_all(&bytes).unwrap();
    }
}

impl<S: Read + Write> Peer<S> {
    fn play(&mut self, steps: Vec<Step>) -> Vec<Vec<u8>> {
        let mut read = Vec::new();
        for step in steps {
            match step {
                Step::Send(payload) => self.send(&payload),
                Step::Read => read.extend(self.read()),
            }
        }
        while let Some(packet) = self.read() {
            read.push(packet);
        }
        read
    }
}

pub(crate) fn column(name: &str, kind: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for part in ["def", "", "", "", name, ""] {
        put_lenenc_bytes(&mut out, part.as_bytes());
    }
    out.push(0x0c);
    out.extend_from_slice(&63u16.to_le_bytes());
    out.extend_from_slice(&20u32.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0]);
    out
}

pub(crate) const OK: [u8; 7] = [0x00, 0, 0, 0x02, 0x00, 0, 0];

/// The greeting, whose scramble is `abcdefghijklmnopqrst`, of a server that offers `plugin`,
/// and has the capabilities `more` beside the usual ones.
fn greeting(plugin: &str, more: u32) -> Vec<u8> {
    // protocol 41, secure connection, plugin auth and its length-encoded data, transactions, multi-results and
    // deprecated EOF, which is what the driver asks for.
    let capabilities: u32 = 0x1 | 0x4 | 0x200 | 0x2000 | 0x8000 | 0x2_0000 | 0x4_0000 | 0x8_0000 | 0x20_0000 | 0x100_0000 | more;
    let mut greeting = vec![10u8];
    greeting.extend_from_slice(b"8.4.0-fake\0");
    greeting.extend_from_slice(&7u32.to_le_bytes());
    greeting.extend_from_slice(b"abcdefgh");
    greeting.push(0);
    greeting.extend_from_slice(&(capabilities as u16).to_le_bytes());
    greeting.push(45);
    greeting.extend_from_slice(&2u16.to_le_bytes());
    greeting.extend_from_slice(&((capabilities >> 16) as u16).to_le_bytes());
    greeting.push(21);
    greeting.extend_from_slice(&[0u8; 10]);
    greeting.extend_from_slice(b"ijklmnopqrst\0");
    greeting.extend_from_slice(plugin.as_bytes());
    greeting.push(0);
    greeting
}

/// A step of a login that `log_in` plays: a packet that the server sends, or one that it waits for.
pub(crate) enum Step {
    Send(Vec<u8>),
    Read,
}

/// Greets one client with caching_sha2_password, over TLS or not, reads its handshake response and plays `steps`; returns
/// every packet that the client sent after that response, up to the end of the connection.
pub(crate) fn log_in(listener: TcpListener, over_tls: bool, steps: Vec<Step>) -> JoinHandle<Vec<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut peer = welcome(&listener, "caching_sha2_password", if over_tls { OFFERS_TLS } else { 0 });
        if !over_tls {
            peer.read().unwrap();
            return peer.play(steps);
        }
        let mut peer = after_tls(peer);
        peer.read().unwrap();
        peer.play(steps)
    })
}

/// Takes one client and greets it.
fn welcome(listener: &TcpListener, plugin: &str, more: u32) -> Peer<TcpStream> {
    let (stream, _) = listener.accept().unwrap();
    let mut peer = Peer { stream, inbox: Inbox::new(), sequence: 0 };
    peer.send(&greeting(plugin, more));
    peer
}

/// Greets one client, offering TLS, and sends another packet right behind the greeting; says whether the client then began a
/// TLS handshake.
pub(crate) fn hasty_before_tls(listener: TcpListener) -> JoinHandle<bool> {
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut sequence = 0;
        let mut bytes = frame::frame(&greeting("mysql_native_password", OFFERS_TLS), &mut sequence);
        bytes.extend_from_slice(&frame::frame(&OK, &mut 2));
        stream.write_all(&bytes).unwrap();
        // SSLRequest is a packet of 32 bytes, and a ClientHello would come behind it.
        stream.read_exact(&mut [0u8; 36]).unwrap();
        matches!(stream.read(&mut [0u8; 1]), Ok(1))
    })
}

/// Serves one connection on `listener`, and says what it saw when the client quits.
pub(crate) fn serve(listener: TcpListener, script: Script) -> JoinHandle<Seen> {
    std::thread::spawn(move || {
        let mut peer = let_in(&listener, 0, |peer| peer);

        let mut seen = Seen::default();
        let mut next_id: u32 = 1;
        let mut known: Vec<u32> = Vec::new();
        while let Some(command) = { peer.sequence = 0; peer.read() } {
            match command[0] {
                0x03 => {
                    peer.send(&[1]);
                    peer.send(&column("@@max_prepared_stmt_count", 8));
                    let mut row = Vec::new();
                    put_lenenc_bytes(&mut row, script.max_statements.to_string().as_bytes());
                    peer.send(&row);
                    peer.send(&[0xfe, 0, 0, 0x02, 0x00, 0, 0]);
                }
                0x16 => {
                    let sql = String::from_utf8(command[1..].to_vec()).unwrap();
                    let parameters = sql.matches('?').count() as u16;
                    seen.prepares.push(sql);
                    let id = next_id;
                    next_id += 1;
                    known.push(id);
                    let mut ok = vec![0x00];
                    ok.extend_from_slice(&id.to_le_bytes());
                    ok.extend_from_slice(&0u16.to_le_bytes());
                    ok.extend_from_slice(&parameters.to_le_bytes());
                    ok.extend_from_slice(&[0, 0, 0]);
                    peer.send(&ok);
                    for _ in 0..parameters {
                        peer.send(&column("?", 253));
                    }
                }
                0x17 => {
                    seen.executes += 1;
                    let id = u32::from_le_bytes([command[1], command[2], command[3], command[4]]);
                    if known.contains(&id) {
                        let mut ok = vec![0x00];
                        put_lenenc(&mut ok, 1);
                        put_lenenc(&mut ok, 0);
                        ok.extend_from_slice(&[0x02, 0x00, 0, 0]);
                        peer.send(&ok);
                        if script.forgets {
                            known.clear();
                        }
                    } else {
                        let mut err = vec![0xff];
                        err.extend_from_slice(&1243u16.to_le_bytes());
                        err.extend_from_slice(b"#HY000Unknown prepared statement handler");
                        peer.send(&err);
                    }
                }
                0x19 => {
                    seen.closes += 1;
                    let id = u32::from_le_bytes([command[1], command[2], command[3], command[4]]);
                    known.retain(|&other| other != id);
                }
                0x01 => break,
                _ => peer.send(&OK),
            }
        }
        seen
    })
}

/// What the server says to one command: these packets, after a wait.
pub(crate) struct Answer {
    pub(crate) after: Duration,
    pub(crate) packets: Vec<Vec<u8>>,
}

impl Answer {
    pub(crate) fn at_once(packet: Vec<u8>) -> Answer {
        Answer { after: Duration::ZERO, packets: vec![packet] }
    }
}

/// An OK packet with the status flags `status`.
pub(crate) fn ok(status: u16) -> Vec<u8> {
    let mut packet = vec![0x00, 0, 0];
    packet.extend_from_slice(&status.to_le_bytes());
    packet.extend_from_slice(&[0, 0]);
    packet
}

/// An ERR packet, which carries no status.
pub(crate) fn err(code: u16, message: &str) -> Vec<u8> {
    let mut packet = vec![0xff];
    packet.extend_from_slice(&code.to_le_bytes());
    packet.extend_from_slice(b"#HY000");
    packet.extend_from_slice(message.as_bytes());
    packet
}

/// Logs one client in, answers its commands with `answers` in turn, and says nothing after the last of them. Returns the
/// commands that it got, as the byte that names each and its text; COM_STMT_CLOSE and COM_QUIT have no answer.
pub(crate) fn converse(listener: TcpListener, answers: Vec<Answer>) -> JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut peer = let_in(&listener, 0, |peer| peer);
        let mut answers = answers.into_iter();
        let mut commands = Vec::new();
        while let Some(command) = { peer.sequence = 0; peer.read() } {
            match command[0] {
                0x01 => break,
                0x19 => continue,
                _ => {}
            }
            commands.push(match command[0] {
                0x03 => String::from_utf8(command[1..].to_vec()).unwrap(),
                0x0e => "PING".to_string(),
                0x1b => format!("OPTION {}", command[1]),
                other => format!("command {}", other),
            });
            if let Some(answer) = answers.next() {
                std::thread::sleep(answer.after);
                for packet in &answer.packets {
                    // A client that has gone away hears nothing.
                    let bytes = frame::frame(packet, &mut peer.sequence);
                    let _ = peer.stream.write_all(&bytes);
                }
            }
        }
        commands
    })
}

/// `stream` once a client's TLS handshake over it has passed.
fn secured(stream: TcpStream) -> ServerStream<TcpStream> {
    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
    kera_tls::accept(stream, &config).unwrap()
}

/// CLIENT_SSL.
const OFFERS_TLS: u32 = 0x800;

/// `peer` once it has asked for TLS and its handshake has passed.
fn after_tls(mut peer: Peer<TcpStream>) -> Peer<ServerStream<TcpStream>> {
    // SSLRequest, a packet of 32 bytes, and no more: the ClientHello comes right behind it.
    peer.stream.read_exact(&mut [0u8; 36]).unwrap();
    Peer { stream: secured(peer.stream), inbox: Inbox::new(), sequence: peer.sequence + 1 }
}

/// Greets one client and logs it in, once it has come through `secure`.
fn let_in<S: Read + Write>(listener: &TcpListener, more: u32, secure: impl Fn(Peer<TcpStream>) -> Peer<S>) -> Peer<S> {
    let mut peer = secure(welcome(listener, "mysql_native_password", more));
    peer.read().unwrap(); // the handshake response
    peer.send(&OK);
    peer
}

/// Lets two clients in. It reads the start of the first one's first command, answers it only if it prepares a statement, and
/// then reads nothing more and says nothing until the second has gone, whose every command it answers with an OK. Returns how many
/// the second sent.
pub(crate) fn deaf(listener: TcpListener, over_tls: bool) -> JoinHandle<usize> {
    std::thread::spawn(move || {
        if !over_tls {
            return deaf_to_the_first(&listener, 0, |peer| peer);
        }
        deaf_to_the_first(&listener, OFFERS_TLS, after_tls)
    })
}

fn deaf_to_the_first<S: Read + Write>(listener: &TcpListener, more: u32, secure: impl Fn(Peer<TcpStream>) -> Peer<S>) -> usize {
    let mut first = let_in(listener, more, &secure);
    // The head of the first command and the byte that names it.
    let mut start = [0u8; 5];
    first.stream.read_exact(&mut start).unwrap();
    if start[4] == 0x16 {
        first.stream.read_exact(&mut vec![0u8; start[0] as usize - 1]).unwrap();
        first.sequence = 1;
        // Statement 1, with no columns and one parameter.
        first.send(&[0x00, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        first.send(&column("?", 253));
    }
    let mut second = let_in(listener, more, &secure);
    let mut commands = 0;
    while let Some(command) = { second.sequence = 0; second.read() } {
        if command[0] == 0x01 {
            break;
        }
        commands += 1;
        second.send(&OK);
    }
    commands
}

/// Greets one client, takes its SSLRequest, and says nothing to its ClientHello, until it goes.
pub(crate) fn silent_before_tls(listener: TcpListener) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut peer = welcome(&listener, "mysql_native_password", OFFERS_TLS);
        let _ = std::io::copy(&mut peer.stream, &mut std::io::sink());
    })
}

/// Greets one client, and reads nothing of its login; the connection stays open as long as the handle does.
pub(crate) fn greet(listener: TcpListener) -> JoinHandle<TcpStream> {
    std::thread::spawn(move || {
        welcome(&listener, "mysql_native_password", 0).stream
    })
}

/// What `serve_all` has seen.
#[derive(Default)]
pub(crate) struct Sessions {
    /// Each command, after whether its session was in a transaction, as `T`, or not, as `I`: `T UPDATE a`. A statement's
    /// preparation is `PREPARE` and its SQL, and COM_QUIT is `X`.
    pub(crate) commands: Vec<String>,
    /// How many sessions are there now.
    pub(crate) open: usize,
}

/// Lets everyone in, over TLS or not, and answers every command `after` a time, in pieces with a pause between, so that the
/// client has to wait for each.
///
/// `SELECT 7` gives a row whose `n` is 7, `SELECT ?` one with its integer parameter, and either from a cursor two such rows, a
/// fetch for each. START TRANSACTION, COMMIT and ROLLBACK do what they say, and a CALL is refused.
pub(crate) fn serve_all(listener: TcpListener, over_tls: bool, after: Duration) -> Arc<Mutex<Sessions>> {
    let seen = Arc::new(Mutex::new(Sessions::default()));
    let shared = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (stream, seen) = (stream.unwrap(), shared.clone());
            let _ = stream.set_nodelay(true);
            seen.lock().unwrap().open += 1;
            std::thread::spawn(move || {
                let mut peer = Peer { stream, inbox: Inbox::new(), sequence: 0 };
                let greeted = peer.send_in_pieces(&[greeting("mysql_native_password", if over_tls { OFFERS_TLS } else { 0 })]);
                if greeted.is_ok() && !over_tls {
                    let _ = serve_one(peer, after, &seen);
                } else if greeted.is_ok() && peer.stream.read_exact(&mut [0u8; 36]).is_ok() {
                    let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
                    if let Ok(stream) = kera_tls::accept(peer.stream, &config) {
                        let _ = serve_one(Peer { stream, inbox: Inbox::new(), sequence: 2 }, after, &seen);
                    }
                }
                seen.lock().unwrap().open -= 1;
            });
        }
    });
    seen
}

impl<S: Read + Write> Peer<S> {
    /// Sends `packets` in five pieces, which end where packets do and where they don't.
    fn send_in_pieces(&mut self, packets: &[Vec<u8>]) -> std::io::Result<()> {
        let mut bytes = Vec::new();
        for packet in packets {
            bytes.extend_from_slice(&frame::frame(packet, &mut self.sequence));
        }
        for piece in bytes.chunks(bytes.len() / 5 + 1) {
            std::thread::sleep(Duration::from_millis(2));
            self.stream.write_all(piece)?;
        }
        Ok(())
    }
}

/// The packet that ends rows, with the status flags `status`.
fn end(status: u16) -> Vec<u8> {
    let mut packet = ok(status);
    packet[0] = 0xfe;
    packet
}

/// A row whose one column is the integer `n`, for a prepared statement or not.
fn row(n: &str, is_binary: bool) -> Vec<u8> {
    if is_binary {
        return [&[0u8, 0][..], &n.parse::<i64>().unwrap().to_le_bytes()].concat();
    }
    let mut row = Vec::new();
    put_lenenc_bytes(&mut row, n.as_bytes());
    row
}

fn serve_one<S: Read + Write>(mut peer: Peer<S>, after: Duration, seen: &Mutex<Sessions>) -> std::io::Result<()> {
    if peer.read().is_none() {
        return Ok(());
    }
    peer.send_in_pieces(&[OK.to_vec()])?;
    let mut status = 0x2u16;
    let mut prepared = String::new();
    // What a cursor has left to give.
    let (mut left, mut kept) = (0, String::new());
    while let Some(command) = { peer.sequence = 0; peer.read() } {
        let text = || String::from_utf8_lossy(&command[1..]).to_string();
        let what = match command[0] {
            0x01 => String::from("X"),
            0x03 => text(),
            0x0e => String::from("PING"),
            0x16 => format!("PREPARE {}", text()),
            0x17 => prepared.clone(),
            0x19 => continue,
            0x1b => format!("OPTION {}", command[1]),
            0x1c => String::from("FETCH"),
            other => format!("command {}", other),
        };
        seen.lock().unwrap().commands.push(format!("{} {}", if status & 1 == 1 { 'T' } else { 'I' }, what));
        std::thread::sleep(after);
        let answer = match command[0] {
            0x01 => break,
            0x16 => {
                prepared = text();
                let parameters = prepared.matches('?').count() as u8;
                let mut packets = vec![vec![0x00, 1, 0, 0, 0, 0, 0, parameters, 0, 0, 0, 0]];
                packets.extend((0..parameters).map(|_| column("?", 253)));
                packets
            }
            0x1c => {
                left -= 1;
                vec![row(&kept, true), end(status | if left == 0 { 0xc0 } else { 0x40 })]
            }
            0x03 | 0x17 => {
                let is_binary = command[0] == 0x17;
                let statements: Vec<&str> = what.split("; ").collect();
                let mut packets = Vec::new();
                for (at, sql) in statements.iter().enumerate() {
                    match *sql {
                        "START TRANSACTION" => status |= 1,
                        "COMMIT" | "ROLLBACK" => status &= !1,
                        _ => {}
                    }
                    let flags = status | if at + 1 < statements.len() { 0x8 } else { 0 };
                    let Some(n) = sql.strip_prefix("SELECT ") else {
                        packets.push(if sql.starts_with("CALL ") { err(1644, "signalled") } else { ok(flags) });
                        continue;
                    };
                    let n = match n {
                        "@@max_prepared_stmt_count" => String::from("16382"),
                        // The one parameter, a BIGINT, is the end of the command.
                        "?" => i64::from_le_bytes(command[command.len() - 8..].try_into().unwrap()).to_string(),
                        n => String::from(n),
                    };
                    packets.extend([vec![1], column("n", 8)]);
                    if is_binary && command[5] == 1 {
                        (left, kept) = (2, n);
                        packets.push(end(flags | 0x40));
                    } else {
                        packets.extend([row(&n, is_binary), end(flags)]);
                    }
                }
                packets
            }
            _ => vec![ok(status)],
        };
        peer.send_in_pieces(&answer)?;
    }
    Ok(())
}
