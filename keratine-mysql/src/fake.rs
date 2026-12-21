//! A MySQL server that knows just enough of the protocol for the tests of the statement cache: a greeting, a login,
//! `SELECT @@max_prepared_stmt_count`, and prepared statements, whose preparations, executions and closes it counts.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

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

struct Peer {
    stream: TcpStream,
    inbox: Inbox,
    sequence: u8,
}

impl Peer {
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

    fn play(&mut self, steps: Vec<Step>) -> Vec<Vec<u8>> {
        let mut read = Vec::new();
        for step in steps {
            match step {
                Step::Send(payload) => self.send(&payload),
                Step::Read => read.extend(self.read()),
            }
        }
        let _ = self.stream.set_read_timeout(Some(Duration::from_millis(500)));
        while let Some(packet) = self.read() {
            read.push(packet);
        }
        read
    }
}

fn column(name: &str, kind: u8) -> Vec<u8> {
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

/// The greeting, whose scramble is `abcdefghijklmnopqrst`, of a server that offers `plugin`.
fn greeting(plugin: &str) -> Vec<u8> {
    // protocol 41, secure connection, plugin auth and its length-encoded data, transactions, multi-results and
    // deprecated EOF, which is what the driver asks for.
    let capabilities: u32 = 0x1 | 0x4 | 0x200 | 0x2000 | 0x8000 | 0x2_0000 | 0x4_0000 | 0x8_0000 | 0x20_0000 | 0x100_0000;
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

/// Greets one client with caching_sha2_password, reads its handshake response and plays `steps`; returns every packet
/// that the client sent after that response, up to the end of the connection or half a second of silence.
pub(crate) fn log_in(listener: TcpListener, steps: Vec<Step>) -> JoinHandle<Vec<Vec<u8>>> {
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut peer = Peer { stream, inbox: Inbox::new(), sequence: 0 };
        peer.send(&greeting("caching_sha2_password"));
        peer.read().unwrap();
        peer.play(steps)
    })
}

/// `log_in` from after the handshake response, for a test that calls the driver's `authenticate` itself.
pub(crate) fn play(listener: TcpListener, steps: Vec<Step>) -> JoinHandle<Vec<Vec<u8>>> {
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        Peer { stream, inbox: Inbox::new(), sequence: 0 }.play(steps)
    })
}

/// Serves one connection on `listener`, and says what it saw when the client quits.
pub(crate) fn serve(listener: TcpListener, script: Script) -> JoinHandle<Seen> {
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut peer = Peer { stream, inbox: Inbox::new(), sequence: 0 };
        peer.send(&greeting("mysql_native_password"));
        peer.read().unwrap(); // the handshake response
        peer.send(&OK);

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
        let (stream, _) = listener.accept().unwrap();
        let mut peer = Peer { stream, inbox: Inbox::new(), sequence: 0 };
        peer.send(&greeting("mysql_native_password"));
        peer.read().unwrap();
        peer.send(&OK);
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
