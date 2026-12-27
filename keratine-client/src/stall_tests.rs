//! What becomes of a request that the server stops taking, or takes slowly, by a thread (#230) and by a future (#233), over
//! HTTP/1.1 and HTTP/2, in cleartext and over TLS.
//!
//! The times are long, so that a busy scheduler doesn't make them up, and the servers of a test run at once.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor, Waits};
use kera_h2::{frame, write};

use crate::connection::Tcp;
use crate::tests::{h2_client, pattern, LEAF_KEY_PEM, LEAF_PEM};
use crate::tests_async::secure_client;
use crate::*;

/// How long the server may take nothing, in milliseconds.
const LIMIT_MS: u64 = 4000;

/// More than both sockets hold, the client's up to 4 MiB and the server's little, and what the server takes slowly.
const BODY: usize = 14 << 20;

fn limit() -> Duration {
    Duration::from_millis(LIMIT_MS)
}

/// The protocol, and whether it goes over TLS.
#[derive(Clone, Copy, Debug)]
struct Over {
    is_h2: bool,
    is_secure: bool,
}

const ALL: [Over; 4] = [
    Over { is_h2: false, is_secure: false },
    Over { is_h2: false, is_secure: true },
    Over { is_h2: true, is_secure: false },
    Over { is_h2: true, is_secure: true },
];

impl Over {
    fn client(&self) -> Client {
        let long = Duration::from_secs(60);
        let config = ClientConfig { connect_timeout: long, write_timeout: limit(), head_timeout: long, body_timeout: long, http2: self.is_h2, ..ClientConfig::default() };
        if self.is_secure {
            secure_client(config)
        } else if self.is_h2 {
            h2_client().with_config(config)
        } else {
            Client::new().with_config(config)
        }
    }

    fn url(&self, port: u16) -> String {
        format!("{}://localhost:{}/", if self.is_secure { "https" } else { "http" }, port)
    }
}

/// How a server takes the body, before it takes what is left as fast as it comes.
#[derive(Clone, Copy, Debug)]
enum Takes {
    /// Nothing, until the client has given up.
    Nothing,
    /// `bytes` after each `pause`, `times` over.
    Slowly { times: usize, pause: Duration, bytes: usize },
}

/// A server of one connection, which gives back the body that came, or what there was of it when the client gave up.
fn serve(over: Over, takes: Takes) -> (u16, Sender<()>, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The connection takes its buffer over, which Linux then leaves at that size, so that the client's fills and stays full.
    let is_drip = matches!(takes, Takes::Slowly { bytes, .. } if bytes < 32768);
    set_buffer(&listener, if is_drip { 16384 } else { 65536 });
    let port = listener.local_addr().unwrap().port();
    let (over_sender, is_over) = channel::<()>();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let socket = stream.try_clone().unwrap();
        let is_over = move || {
            let _ = is_over.recv_timeout(Duration::from_secs(60));
        };
        // Or the rest would take minutes.
        let hurries = move || set_buffer(&socket, 1 << 20);
        if over.is_secure {
            let protocol: &[u8] = if over.is_h2 { kera_h2::ALPN } else { b"http/1.1" };
            let config = kera_tls::ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap().alpn_protocols(&[protocol]).unwrap();
            take(kera_tls::accept(stream, &Arc::new(config)).unwrap(), over.is_h2, takes, is_over, hurries)
        } else {
            take(stream, over.is_h2, takes, is_over, hurries)
        }
    });
    (port, over_sender, handle)
}

/// How many bytes Linux keeps of what comes and hasn't been read, twice over.
fn set_buffer<S: AsRawFd>(socket: &S, bytes: u32) {
    assert_eq!(std::os::linux::setsockopt_rcvbuf(socket.as_raw_fd() as u32, 1, 8, Some(&bytes.to_le_bytes()), 4), 0);
}

/// `is_over` waits until the client has given up, and `hurries` has the socket take more at a time from then on.
fn take<S: Read + Write>(mut stream: S, is_h2: bool, takes: Takes, is_over: impl Fn(), hurries: impl Fn()) -> Vec<u8> {
    if is_h2 {
        // The windows let all of the body go at once.
        let mut out = Vec::new();
        write::settings(&mut out, false, &[(kera_h2::SETTINGS_INITIAL_WINDOW_SIZE, 0x7fff_ffff)]);
        write::window_update(&mut out, 0, 0x7fff_ffff - 65535);
        stream.write_all(&out).unwrap();
    }
    let mut came = Vec::new();
    match takes {
        Takes::Nothing => {
            is_over();
            return came;
        }
        Takes::Slowly { times, pause, bytes } => {
            for turn in 1..=times {
                thread::sleep(pause);
                while came.len() < turn * bytes {
                    // No more than its turn's, or it would then take nothing for several.
                    let left = turn * bytes - came.len();
                    if !read_some(&mut stream, &mut came, left) {
                        return came;
                    }
                }
            }
            hurries();
        }
    }
    let body = if is_h2 { h2_body(&mut stream, &mut came) } else { http1_body(&mut stream, &mut came) };
    // Until the client closes, so that it reads the answer.
    while read_some(&mut stream, &mut came, READ) {}
    body
}

/// How much is read at a time where it doesn't matter.
const READ: usize = 65536;

fn read_some<S: Read>(stream: &mut S, came: &mut Vec<u8>, most: usize) -> bool {
    let mut buffer = [0u8; READ];
    match stream.read(&mut buffer[..most.min(READ)]) {
        Ok(0) | Err(_) => false,
        Ok(count) => {
            came.extend_from_slice(&buffer[..count]);
            true
        }
    }
}

fn http1_body<S: Read + Write>(stream: &mut S, came: &mut Vec<u8>) -> Vec<u8> {
    let start = came.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
    while came.len() < start + BODY {
        if !read_some(stream, came, READ) {
            return came[start..].to_vec();
        }
    }
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
    came[start..].to_vec()
}

fn h2_body<S: Read + Write>(stream: &mut S, came: &mut Vec<u8>) -> Vec<u8> {
    let mut body = Vec::new();
    let mut at = kera_h2::PREFACE.len();
    loop {
        while let Some(found) = frame::split_frame(&came[at..], 1 << 24).unwrap() {
            at += 9 + found.header.length as usize;
            if found.header.kind != frame::DATA {
                continue;
            }
            body.extend_from_slice(found.payload);
            if found.header.flags & frame::END_STREAM != 0 {
                let mut block = Vec::new();
                kera_hpack::Encoder::new().encode(&[kera_h2::Field::new(":status", "200")], &mut block);
                let mut out = Vec::new();
                write::headers(&mut out, found.header.stream, &block, false, 16384);
                write::data(&mut out, found.header.stream, b"ok", true);
                stream.write_all(&out).unwrap();
                return body;
            }
        }
        if !read_some(stream, came, READ) {
            return body;
        }
    }
}

/// Who sends the request.
#[derive(Clone, Copy, Debug)]
enum By {
    Thread,
    Future,
}

/// Sends `request` with a body that is in memory, or with the one that `made` makes as it is sent.
fn send(client: &Client, by: By, request: Request, body: Vec<u8>, made: Option<RequestBody>) -> Result<Response, ClientError> {
    match (by, made) {
        (By::Thread, None) => client.send(&request.body(body)),
        (By::Thread, Some(made)) => client.upload(&request, made),
        (By::Future, made) => {
            let reactor = Reactor::start().unwrap();
            let answered = match made {
                None => block_on(client.send_async(&reactor, &request.body(body))),
                Some(made) => block_on(client.upload_async(&reactor, &request, made)),
            };
            assert_eq!(reactor.waits(), Waits { sockets: 0, timers: 0, names: 0 });
            answered
        }
    }
}

/// What a check says that it found, if that was wrong, so that one which fails doesn't hide the others.
type Found = Result<(), String>;

/// Runs the checks for each protocol, all at once, since they do little but wait.
fn over_each(by: By, checks: &[fn(Over, By) -> Found]) {
    let mut running = Vec::new();
    for &check in checks {
        running.extend(ALL.map(|over| thread::spawn(move || check(over, by).map_err(|wrong| format!("{:?} {:?}, {}", by, over, wrong)))));
    }
    let wrong: Vec<String> = running.into_iter().filter_map(|one| one.join().unwrap().err()).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Watches how much Linux holds of what the client sends to `port`, until `ends` is dropped, and gives when that had come to
/// nine tenths of the most that it was. So a test needn't count the time in which a busy machine seals what is sent.
fn filled_at(port: u16, ends: Receiver<()>) -> Instant {
    let peer = format!("0100007F:{:04X}", port);
    let mut held: Vec<(Instant, u64)> = Vec::new();
    while let Err(RecvTimeoutError::Timeout) = ends.recv_timeout(Duration::from_millis(50)) {
        let sockets = std::fs::read_to_string("/proc/net/tcp").unwrap();
        // Of all that have this peer, since one that was closed a minute ago may have had the port before.
        let unsent = sockets.lines().filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (unsent, _) = fields.get(4).filter(|_| fields.get(2) == Some(&peer.as_str()))?.split_once(':')?;
            u64::from_str_radix(unsent, 16).ok()
        });
        held.push((Instant::now(), unsent.max().unwrap_or(0)));
    }
    let most = held.iter().map(|(_, unsent)| *unsent).max().unwrap_or(0);
    assert!(most > 1 << 20, "the socket held {} bytes at most", most);
    held.iter().find(|(_, unsent)| *unsent >= most / 10 * 9).unwrap().0
}

fn is_given_up_in_time(over: Over, by: By, is_made: bool) -> Found {
    let (port, sender, server) = serve(over, Takes::Nothing);
    let client = over.client();
    let request = Request::put(&over.url(port)).unwrap();
    let (body, made) = if is_made { (Vec::new(), Some(RequestBody::stream(None, || Ok(Some(vec![b'x'; 65536]))))) } else { (vec![b'x'; BODY], None) };
    let (watching, ends) = channel::<()>();
    let watcher = thread::spawn(move || filled_at(port, ends));
    let started = Instant::now();
    let failed = send(&client, by, request, body, made);
    let gave_up = Instant::now();
    drop(watching);
    let took = gave_up.saturating_duration_since(watcher.join().unwrap());
    drop((client, sender));
    server.join().unwrap();
    // A second wait would end after twice the limit.
    let is_in_time = gave_up - started >= limit() && took < limit() * 7 / 4;
    match failed {
        Err(ClientError::TimedOut(Phase::Write)) if is_in_time => Ok(()),
        failed => Err(format!("made as it is sent: {}, took {:?} once the socket was full: {:?}", is_made, took, failed.map(|response| response.status()))),
    }
}

fn in_memory(over: Over, by: By) -> Found {
    is_given_up_in_time(over, by, false)
}

fn made_as_it_is_sent(over: Over, by: By) -> Found {
    is_given_up_in_time(over, by, true)
}

#[test]
fn a_request_that_the_server_takes_none_of_is_given_up_after_one_limit() {
    over_each(By::Thread, &[in_memory, made_as_it_is_sent]);
}

#[test]
fn a_future_gives_such_a_request_up_after_one_limit_too() {
    over_each(By::Future, &[in_memory, made_as_it_is_sent]);
}

fn passes(over: Over, by: By, takes: Takes, is_made: bool) -> Found {
    let (port, sender, server) = serve(over, takes);
    let client = over.client();
    let body = pattern(BODY);
    let made = is_made.then(|| {
        let (body, mut at) = (body.clone(), 0);
        RequestBody::stream(Some(BODY as u64), move || {
            let piece = body[at..].chunks(65536).next().map(|piece| piece.to_vec());
            at += piece.as_ref().map_or(0, |piece| piece.len());
            Ok(piece)
        })
    });
    let started = Instant::now();
    let answered = send(&client, by, Request::put(&over.url(port)).unwrap(), body.clone(), made);
    let took = started.elapsed();
    drop((client, sender));
    let came = server.join().unwrap();
    match answered.map(|response| response.status()) {
        Ok(200) if took > limit() * 3 / 2 && came == body => Ok(()),
        answered => Err(format!("{:?}, made as it is sent: {}, took {:?}: {:?}, with {} bytes come", takes, is_made, took, answered, came.len())),
    }
}

/// Linux wakes a writer only once a third of its full buffer is free, which this server doesn't reach within the limit.
fn a_little() -> Takes {
    Takes::Slowly { times: 17, pause: Duration::from_millis(LIMIT_MS / 10), bytes: 32768 }
}

fn a_little_at_a_time(over: Over, by: By) -> Found {
    passes(over, by, a_little(), false)
}

fn a_little_of_what_is_made(over: Over, by: By) -> Found {
    passes(over, by, a_little(), true)
}

/// The client's buffer is full again long before the limit's end, and nothing more goes until after that.
fn much_and_then_nothing(over: Over, by: By) -> Found {
    passes(over, by, Takes::Slowly { times: 3, pause: Duration::from_millis(LIMIT_MS * 6 / 10), bytes: 2 << 20 }, false)
}

/// So slowly that 64 KiB take longer than the limit, which over HTTP/1.1 go before the next are sealed. Its window opens in
/// steps of a part of its buffer, so that is small here, for the client to see that it takes something within the limit.
fn drop_by_drop(over: Over, by: By) -> Found {
    passes(over, by, Takes::Slowly { times: 30, pause: Duration::from_millis(LIMIT_MS / 12), bytes: 4096 }, false)
}

#[test]
fn a_server_that_takes_a_request_slowly_for_longer_than_the_limit_gets_all_of_it() {
    over_each(By::Thread, &[a_little_at_a_time, a_little_of_what_is_made, much_and_then_nothing, drop_by_drop]);
}

#[test]
fn such_a_server_gets_all_of_a_futures_request_too() {
    over_each(By::Future, &[a_little_at_a_time, a_little_of_what_is_made, much_and_then_nothing, drop_by_drop]);
}

/// The socket stops blocking for a moment as a future begins to watch it, in which a thread's write comes back at once.
#[test]
fn a_write_that_came_back_at_once_goes_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    stream.set_nonblocking(true).unwrap();
    let shared = stream.try_clone().unwrap();
    let mut tcp = Tcp::new(stream);
    tcp.set_write_timeout(limit()).unwrap();
    let body = pattern(BODY);
    let other = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        shared.set_nonblocking(false).unwrap();
        thread::sleep(Duration::from_millis(100));
        let mut came = vec![0u8; BODY];
        server.read_exact(&mut came).unwrap();
        came
    });
    let mut gone = 0;
    assert_eq!(tcp.write_waiting(&body, &mut gone).map_err(|error| error.kind()), Ok(()));
    assert!(gone == BODY && other.join().unwrap() == body);
}
