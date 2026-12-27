//! Clients that ask the server for KeyUpdate (RFC 8446, 4.6.3) over and over and read none of its answers (#123).
//!
//! `kera-tls`'s client sends no KeyUpdate of its own, so this has one that does nothing else: TLS 1.3 with
//! TLS_AES_128_GCM_SHA256 and X25519, a fixed scalar, and no look at the server's certificate.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::linux;
use std::thread;
use std::time::{Duration, Instant};

use kera_aead::Aes128Gcm;
use kera_sha::{hkdf_sha256_expand, hkdf_sha256_extract, hmac_sha256, Sha256};
use keratine::ServerConfig;

use crate::tests::{server, tls_port};

/// What the floods set the sockets' buffers to, which Linux doubles; with its own sizes it takes about 200,000 requests
/// from each client to fill them, and new keys on both sides for each (#142).
pub(crate) const SMALL: u32 = 16 * 1024;
/// The same for a flooding client's receive buffer. Doubled, it is the 64 KiB window that the client has offered by then;
/// with half of it the client took longer to read the answers at the end, though no more of them had been sent.
pub(crate) const SMALL_WINDOW: u32 = 32 * 1024;

const HANDSHAKE: u8 = 22;
const APPLICATION_DATA: u8 = 23;

fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.finish()
}

fn expand(secret: &[u8], label: &[u8], context: &[u8], length: usize) -> Vec<u8> {
    let mut info = vec![0, length as u8, 6 + label.len() as u8];
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    hkdf_sha256_expand(secret, &info, length).unwrap()
}

/// One direction's traffic secret, with its key, its nonce's base and the count of its records.
pub(crate) struct Keys {
    secret: Vec<u8>,
    key: Aes128Gcm,
    iv: Vec<u8>,
    count: u64,
}

impl Keys {
    fn new(secret: Vec<u8>) -> Keys {
        let key = Aes128Gcm::from_slice(&expand(&secret, b"key", b"", 16)).unwrap();
        let iv = expand(&secret, b"iv", b"", 12);
        Keys { secret, key, iv, count: 0 }
    }

    fn next(&self) -> Keys {
        Keys::new(expand(&self.secret, b"traffic upd", b"", 32))
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&self.iv);
        for (byte, count) in nonce[4..].iter_mut().zip(self.count.to_be_bytes()) {
            *byte ^= count;
        }
        self.count += 1;
        nonce
    }

    pub(crate) fn seal(&mut self, kind: u8, content: &[u8]) -> Vec<u8> {
        let mut inner = content.to_vec();
        inner.push(kind);
        let length = inner.len() + 16;
        let mut record = vec![APPLICATION_DATA, 3, 3, (length >> 8) as u8, length as u8];
        let nonce = self.nonce();
        let sealed = self.key.seal(&nonce, &record, &inner).unwrap();
        record.extend_from_slice(&sealed);
        record
    }

    pub(crate) fn open(&mut self, header: &[u8], body: &[u8]) -> (u8, Vec<u8>) {
        let nonce = self.nonce();
        let mut inner = self.key.open(&nonce, header, body).unwrap();
        let kind = inner.pop().unwrap();
        (kind, inner)
    }
}

pub(crate) fn read_record(stream: &mut TcpStream) -> ([u8; 5], Vec<u8>) {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header).unwrap();
    let mut body = vec![0u8; (header[3] as usize) << 8 | header[4] as usize];
    stream.read_exact(&mut body).unwrap();
    (header, body)
}

fn with_length(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![(bytes.len() >> 8) as u8, bytes.len() as u8];
    out.extend_from_slice(bytes);
    out
}

fn extension(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0, kind];
    out.extend_from_slice(&with_length(body));
    out
}

/// A connection whose handshake is done, with the client's and the server's application keys.
pub(crate) fn connect(port: u16, is_h2: bool) -> (TcpStream, Keys, Keys) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let scalar = [7u8; 32];

    let mut share = vec![0, 0x1d];
    share.extend_from_slice(&with_length(&kera_ecc::x25519_public_key(&scalar)));
    let mut extensions = extension(10, &with_length(&[0, 0x1d]));
    extensions.extend_from_slice(&extension(13, &with_length(&[4, 3])));
    extensions.extend_from_slice(&extension(43, &[2, 3, 4]));
    extensions.extend_from_slice(&extension(51, &with_length(&share)));
    if is_h2 {
        extensions.extend_from_slice(&extension(16, &with_length(b"\x02h2")));
    }
    let mut hello = vec![3, 3];
    hello.extend_from_slice(&[9u8; 32]);
    hello.extend_from_slice(&[0, 0, 2, 0x13, 0x01, 1, 0]);
    hello.extend_from_slice(&with_length(&extensions));
    let mut transcript = vec![1, 0];
    transcript.extend_from_slice(&with_length(&hello));
    let mut record = vec![HANDSHAKE, 3, 1];
    record.extend_from_slice(&with_length(&transcript));
    stream.write_all(&record).unwrap();

    let (header, answer) = read_record(&mut stream);
    assert_eq!((header[0], answer[0]), (HANDSHAKE, 2));
    // With no session id, the extensions start after 4 + 2 + 32 + 1 + 2 + 1 + 2 bytes; key_share is the one with 36.
    let at = (44..answer.len()).find(|&i| answer[i..].starts_with(&[0, 51, 0, 36, 0, 0x1d, 0, 32])).unwrap() + 8;
    let mut theirs = [0u8; 32];
    theirs.copy_from_slice(&answer[at..at + 32]);
    transcript.extend_from_slice(&answer);

    let shared = kera_ecc::x25519_shared_secret(&scalar, &theirs).unwrap();
    let nothing = digest(b"");
    let early = hkdf_sha256_extract(&[0u8; 32], &[0u8; 32]);
    let handshake = hkdf_sha256_extract(&expand(&early, b"derived", &nothing, 32), &shared);
    let hash = digest(&transcript);
    let client_secret = expand(&handshake, b"c hs traffic", &hash, 32);
    let mut opening = Keys::new(expand(&handshake, b"s hs traffic", &hash, 32));
    // The server's flight, to its Finished, which is the last 36 bytes.
    let mut flight = Vec::new();
    loop {
        let (header, body) = read_record(&mut stream);
        if header[0] == APPLICATION_DATA {
            let (kind, content) = opening.open(&header, &body);
            assert_eq!(kind, HANDSHAKE);
            flight.extend_from_slice(&content);
            if flight.len() > 36 && flight[flight.len() - 36..].starts_with(&[20, 0, 0, 32]) {
                break;
            }
        }
    }
    transcript.extend_from_slice(&flight);
    let hash = digest(&transcript);
    let mut finished = vec![20, 0, 0, 32];
    finished.extend_from_slice(&hmac_sha256(&expand(&client_secret, b"finished", b"", 32), &hash));
    stream.write_all(&Keys::new(client_secret).seal(HANDSHAKE, &finished)).unwrap();
    let master = hkdf_sha256_extract(&expand(&handshake, b"derived", &nothing, 32), &[0u8; 32]);
    (stream, Keys::new(expand(&master, b"c ap traffic", &hash, 32)), Keys::new(expand(&master, b"s ap traffic", &hash, 32)))
}

pub(crate) fn set_buffers(socket: u32, sending: u32, receiving: u32) {
    const SOL_SOCKET: u32 = 1;
    const SO_SNDBUF: u32 = 7;
    const SO_RCVBUF: u32 = 8;
    assert_eq!(linux::setsockopt_sndbuf(socket, SOL_SOCKET, SO_SNDBUF, Some(&sending.to_le_bytes()), 4), 0);
    assert_eq!(linux::setsockopt_rcvbuf(socket, SOL_SOCKET, SO_RCVBUF, Some(&receiving.to_le_bytes()), 4), 0);
}

/// The server's listening socket on `port`, whose buffer sizes the connections that it accepts take over. The server runs
/// in this process and nothing has connected yet, so it is the one descriptor here with that port.
pub(crate) fn listener(port: u16) -> u32 {
    const AF_INET: u16 = 2;
    for descriptor in 0..1024 {
        let mut address = [0u8; 128];
        let mut size = [128, 0, 0, 0];
        if linux::getsockname(descriptor, &mut address, &mut size) == 0
            && address[..2] == AF_INET.to_le_bytes()
            && address[2..4] == port.to_be_bytes()
        {
            return descriptor;
        }
    }
    panic!("no socket listens on port {}", port);
}

/// Sends KeyUpdate requests until the server reads no more of them, and gives the client's keys after them, how many
/// went or began to, and what of the last ones the socket didn't take.
fn flood(stream: &mut TcpStream, mut keys: Keys) -> (Keys, usize, Vec<u8>) {
    stream.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut count = 0;
    while count < 1_000_000 {
        let mut requests = Vec::new();
        for _ in 0..1000 {
            requests.extend_from_slice(&keys.seal(HANDSHAKE, &[24, 0, 0, 1, 1]));
            keys = keys.next();
            count += 1;
        }
        while !requests.is_empty() {
            match stream.write(&requests) {
                Ok(taken) => {
                    requests.drain(..taken);
                }
                Err(error) => {
                    assert!(matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut), "{:?}", error);
                    return (keys, count, requests);
                }
            }
        }
    }
    panic!("the server took a million requests with none of its answers read");
}

/// As many clients as workers ask for KeyUpdate and read nothing, while another client is answered.
fn others_are_answered_while_clients_flood(is_h2: bool) {
    let long = Duration::from_secs(60);
    let server = server(ServerConfig { workers: 2, head_timeout: long, ..ServerConfig::default() });
    let port = tls_port(&server);
    set_buffers(listener(port), SMALL, SMALL);
    let threads: Vec<_> = (0..2)
        .map(|_| {
            thread::spawn(move || {
                let (mut stream, mut sealing, opening) = connect(port, is_h2);
                set_buffers(stream.as_raw_fd() as u32, SMALL, SMALL_WINDOW);
                if is_h2 {
                    let begun = sealing.seal(APPLICATION_DATA, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0");
                    stream.write_all(&begun).unwrap();
                }
                let (sealing, count, rest) = flood(&mut stream, sealing);
                (stream, sealing, opening, count, rest)
            })
        })
        .collect();
    let mut flooders: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    for _ in 0..3 {
        let started = Instant::now();
        let mut other = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        other.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        other.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        other.read_to_end(&mut answer).unwrap();
        assert!(answer.starts_with(b"HTTP/1.1 200 OK\r\n") && answer.ends_with(b"ok"));
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
    }
    if !is_h2 {
        // A flooder that reads after all finds an answer to each of its requests, in order, and is served as before.
        let (mut stream, mut sealing, mut opening, count, mut rest) = flooders.pop().unwrap();
        let mut reading = stream.try_clone().unwrap();
        let reader = thread::spawn(move || {
            let mut answers = 0;
            loop {
                let (header, body) = read_record(&mut reading);
                match opening.open(&header, &body) {
                    (HANDSHAKE, content) => {
                        assert_eq!(content, [24, 0, 0, 1, 0]);
                        opening = opening.next();
                        answers += 1;
                    }
                    (kind, content) => return (answers, kind, content),
                }
            }
        });
        rest.extend_from_slice(&sealing.seal(APPLICATION_DATA, b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n"));
        stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.write_all(&rest).unwrap();
        let (answers, kind, content) = reader.join().unwrap();
        assert_eq!((answers, kind), (count, APPLICATION_DATA));
        assert!(content.starts_with(b"HTTP/1.1 200 OK\r\n") && content.ends_with(b"ok"));
    }
    // So that the stop doesn't wait for them to read.
    drop(flooders);
    server.stop();
}

#[test]
fn clients_that_ask_for_key_updates_and_read_none_hold_no_worker_over_http1() {
    others_are_answered_while_clients_flood(false);
}

#[test]
fn clients_that_ask_for_key_updates_and_read_none_hold_no_worker_over_http2() {
    others_are_answered_while_clients_flood(true);
}
