use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::task::Context;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kera_async::{block_on, Reactor};
use kera_tls::{CaFile, ServerConfig, ServerStream, TlsConfig, TrustAnchors};
use keratine_db::{DbError, ErrorKind, Limit};
use keratine_db_testing::{certificate, drop_at};

use crate::{anchors_of, now, Wire};

fn limit() -> Limit {
    Limit::ConnectTimeout(Duration::from_secs(20))
}

/// More than both sockets hold: Linux lets one hold 4 MiB to send and 32 MiB that nobody has read, by default at most.
const TOO_MUCH: usize = 40 << 20;

/// Runs a test over each kind of connection: without a reactor, and with one.
fn over_both(test: impl Fn(Option<&Reactor>)) {
    test(None);
    test(Some(&Reactor::start().unwrap()));
}

/// What `serve` gives, with the port to reach it.
fn server<T: Send + 'static>(serve: impl FnOnce(TcpStream) -> T + Send + 'static) -> (u16, JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (port, std::thread::spawn(move || serve(listener.accept().unwrap().0)))
}

fn secured(stream: TcpStream) -> ServerStream<TcpStream> {
    let config = Arc::new(ServerConfig::from_pem(certificate::LEAF_PEM.as_bytes(), certificate::LEAF_KEY_PEM.as_bytes()).unwrap());
    kera_tls::accept(stream, &config).unwrap()
}

fn tls_config() -> TlsConfig {
    TlsConfig::new("localhost", Arc::new(TrustAnchors::from_pem(certificate::CA_PEM).unwrap()))
}

async fn connect(reactor: Option<&Reactor>, port: u16, over_tls: bool) -> Result<Wire, DbError> {
    let mut wire = Wire::connect(reactor, "Test", "127.0.0.1", port, limit()).await?;
    if over_tls {
        wire.start_tls(&tls_config()).await?;
    }
    Ok(wire)
}

async fn read_exactly(wire: &mut Wire, count: usize) -> Result<Vec<u8>, DbError> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 7];
    while bytes.len() < count {
        let read = wire.read(&mut buffer).await?;
        assert!(read > 0, "the end after {} bytes", bytes.len());
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok(bytes)
}

/// Runs `future` as a program does: by `now` over a connection that blocks, and otherwise with a thread for it.
fn run<T>(reactor: Option<&Reactor>, future: impl std::future::Future<Output = Result<T, DbError>>) -> Result<T, DbError> {
    if reactor.is_some() { block_on(future) } else { now(future) }
}

fn echo<S: Read + Write>(mut stream: S) {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).unwrap();
    let mut bytes = vec![0u8; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut bytes).unwrap();
    bytes.reverse();
    stream.write_all(&bytes).unwrap();
}

#[test]
fn bytes_go_both_ways_whole_and_in_order() {
    over_both(|reactor| {
        for over_tls in [false, true] {
            let (port, served) = server(move |stream| if over_tls { echo(secured(stream)) } else { echo(stream) });
            // More than a piece, and no multiple of one.
            let sent: Vec<u8> = (0..200_003u32).map(|n| (n % 251) as u8).collect();
            let got = run(reactor, async {
                let mut wire = connect(reactor, port, over_tls).await?;
                assert_eq!((wire.is_tls(), wire.tls_cipher_suite().is_some()), (over_tls, over_tls));
                wire.write_all(&(sent.len() as u32).to_be_bytes()).await?;
                wire.write_all(&sent).await?;
                assert_eq!(wire.read(&mut []).await?, 0);
                read_exactly(&mut wire, sent.len()).await
            });
            let mut got = got.unwrap();
            got.reverse();
            assert!(got == sent);
            served.join().unwrap();
        }
    });
}

#[test]
fn the_servers_end_is_told_from_a_cut() {
    over_both(|reactor| {
        // An end of TCP, one of TLS with close_notify, and one of TLS without.
        for (over_tls, says_so) in [(false, true), (true, true), (true, false)] {
            let (port, served) = server(move |stream| {
                if over_tls {
                    let mut stream = secured(stream);
                    if says_so {
                        stream.close().unwrap();
                    }
                }
            });
            let read = run(reactor, async { connect(reactor, port, over_tls).await?.read(&mut [0u8; 10]).await });
            match read {
                Ok(count) => assert!(count == 0 && says_so),
                Err(error) => assert!(!says_so && error.message().contains("lost the Test connection: ") && error.message().contains("close_notify"), "{}", error),
            }
            served.join().unwrap();
        }
    });
}

#[test]
fn a_wait_that_runs_out_names_its_limit_and_the_server() {
    over_both(|reactor| {
        for over_tls in [false, true] {
            let (told, ends) = channel::<()>();
            let (port, served) = server(move |stream| {
                let _kept = if over_tls { Err(secured(stream)) } else { Ok(stream) };
                let _ = ends.recv();
            });
            let mut wire = run(reactor, connect(reactor, port, over_tls)).unwrap();
            wire.set_limit(Some(Limit::ReadTimeout(Duration::from_millis(300))));
            let started = Instant::now();
            let silent = run(reactor, wire.read(&mut [0u8; 10])).unwrap_err();
            assert_eq!(silent.message(), "the Test server sent nothing for 300 ms (read_timeout), and may still finish the statement");
            let stuck = run(reactor, wire.write_all(&vec![7u8; TOO_MUCH])).unwrap_err();
            assert_eq!((stuck.kind(), stuck.message()), (ErrorKind::Connection, "the Test server took nothing more for 300 ms (read_timeout)"));
            // Nothing more is tried on it, so nothing more waits.
            let refused = run(reactor, wire.write_all(b"more")).unwrap_err();
            assert_eq!(refused.message(), stuck.message());
            drop(wire);
            // `a_server_that_takes_nothing_is_given_up_after_one_limit` holds the write to its time, which this leaves to a busy
            // machine's sealing.
            assert!(started.elapsed() < Duration::from_millis(3000), "{:?}", started.elapsed());
            drop(told);
            served.join().unwrap();
        }
    });
}

/// The limit of the tests of a server that takes little or nothing, long enough that a busy scheduler doesn't make it up.
const LONG_MS: u64 = 4000;

/// More than the client's socket holds, up to 4 MiB, with the server's little and what the server takes slowly.
const MUCH: usize = 14 << 20;

/// `server`, with a small buffer for what comes, which Linux leaves at that size, so that the client's fills and stays full.
fn narrow_server<T: Send + 'static>(serve: impl FnOnce(TcpStream) -> T + Send + 'static) -> (u16, JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bytes = 65536u32.to_le_bytes();
    assert_eq!(std::os::linux::setsockopt_rcvbuf(listener.as_raw_fd() as u32, 1, 8, Some(&bytes), 4), 0);
    let port = listener.local_addr().unwrap().port();
    (port, std::thread::spawn(move || serve(listener.accept().unwrap().0)))
}

/// Runs `test` over each kind of connection, with TLS and without, all at once, since they do little but wait. It says what
/// it found, if that was wrong, so that one which fails doesn't hide the others.
fn over_all_at_once(test: fn(Option<&Reactor>, bool) -> Result<(), String>) {
    let mut running = Vec::new();
    for waits in [false, true] {
        for over_tls in [false, true] {
            running.push(std::thread::spawn(move || {
                let reactor = if waits { Some(Reactor::start().unwrap()) } else { None };
                test(reactor.as_ref(), over_tls).map_err(|wrong| format!("on a reactor: {}, over TLS: {}, {}", waits, over_tls, wrong))
            }));
        }
    }
    let wrong: Vec<String> = running.into_iter().filter_map(|one| one.join().unwrap().err()).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Reads `count` bytes, or what there is if the client gives up: 32 KiB each 400 ms for one and a half times the limit, and
/// then the rest as fast as it comes. Linux wakes a writer only once a third of its full buffer is free, which this doesn't
/// reach within the limit.
fn take_slowly(mut stream: impl Read, count: usize) -> Vec<u8> {
    let mut came = Vec::new();
    let mut buffer = vec![0u8; 32768];
    for turn in 1..=15 {
        std::thread::sleep(Duration::from_millis(LONG_MS / 10));
        while came.len() < turn * buffer.len() {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => return came,
                Ok(read) => came.extend_from_slice(&buffer[..read]),
            }
        }
    }
    while came.len() < count {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => came.extend_from_slice(&buffer[..read]),
        }
    }
    came
}

#[test]
fn a_server_that_takes_a_little_at_a_time_gets_all_of_it() {
    over_all_at_once(|reactor, over_tls| {
        let (port, served) = narrow_server(move |stream| if over_tls { take_slowly(secured(stream), MUCH) } else { take_slowly(stream, MUCH) });
        let mut wire = run(reactor, connect(reactor, port, over_tls)).unwrap();
        wire.set_limit(Some(Limit::ReadTimeout(Duration::from_millis(LONG_MS))));
        let sent: Vec<u8> = (0..MUCH).map(|n| (n % 251) as u8).collect();
        let started = Instant::now();
        let written = run(reactor, wire.write_all(&sent));
        let took = started.elapsed();
        drop(wire);
        let came = served.join().unwrap();
        match written {
            Ok(()) if took > Duration::from_millis(LONG_MS * 5 / 4) && came == sent => Ok(()),
            written => Err(format!("took {:?}: {:?}, with {} bytes come", took, written.map_err(|error| String::from(error.message())), came.len())),
        }
    });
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

#[test]
fn a_server_that_takes_nothing_is_given_up_after_one_limit() {
    over_all_at_once(|reactor, over_tls| {
        let (told, ends) = channel::<()>();
        let (port, served) = narrow_server(move |stream| {
            let _kept = if over_tls { Err(secured(stream)) } else { Ok(stream) };
            let _ = ends.recv();
        });
        let mut wire = run(reactor, connect(reactor, port, over_tls)).unwrap();
        wire.set_limit(Some(Limit::ReadTimeout(Duration::from_millis(LONG_MS))));
        let (watching, stops) = channel::<()>();
        let watcher = std::thread::spawn(move || filled_at(port, stops));
        let started = Instant::now();
        let written = run(reactor, wire.write_all(&vec![7u8; MUCH])).map_err(|error| String::from(error.message()));
        let gave_up = Instant::now();
        drop(watching);
        let took = gave_up.saturating_duration_since(watcher.join().unwrap());
        drop(told);
        served.join().unwrap();
        // A second wait would end after twice the limit.
        let is_in_time = gave_up - started >= Duration::from_millis(LONG_MS) && took < Duration::from_millis(LONG_MS * 7 / 4);
        match written {
            Err(why) if is_in_time && why == "the Test server took nothing more for 4 s (read_timeout)" => Ok(()),
            written => Err(format!("took {:?} once the socket was full: {:?}", took, written)),
        }
    });
}

#[test]
fn a_handshake_that_runs_out_names_its_limit_too() {
    over_both(|reactor| {
        let (told, ends) = std::sync::mpsc::channel::<()>();
        let (port, served) = server(move |stream| {
            let _ = ends.recv();
            drop(stream);
        });
        let mut wire = run(reactor, connect(reactor, port, false)).unwrap();
        wire.set_limit(Some(Limit::ConnectTimeout(Duration::from_millis(300))));
        let silent = run(reactor, wire.start_tls(&tls_config())).unwrap_err();
        let expected = "the TLS handshake with the Test server failed: the Test server sent nothing for 300 ms (connect_timeout)";
        assert_eq!((silent.kind(), silent.message()), (ErrorKind::Connection, expected));
        drop(told);
        served.join().unwrap();
    });
}

/// Every byte that comes until the client's end.
fn all_of(mut stream: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 65536];
    while let Ok(count) = stream.read(&mut buffer) {
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    bytes
}

#[test]
fn a_goodbye_goes_only_after_whole_messages() {
    over_both(|reactor| {
        for over_tls in [false, true] {
            let (port, served) = server(move |stream| if over_tls { all_of(secured(stream)) } else { all_of(stream) });
            let mut wire = run(reactor, connect(reactor, port, over_tls)).unwrap();
            run(reactor, wire.write_all(b"message")).unwrap();
            wire.goodbye(b"bye");
            // Once, and nothing after it.
            wire.goodbye(b"bye");
            assert!(run(reactor, wire.write_all(b"more")).is_err());
            drop(wire);
            assert_eq!(served.join().unwrap(), b"messagebye");
        }
    });
    // A write that was dropped sent a part of its bytes.
    let reactor = Reactor::start().unwrap();
    for over_tls in [false, true] {
        let (told, starts) = std::sync::mpsc::channel::<()>();
        let (port, served) = server(move |stream| {
            let read = |stream: &mut dyn Read| {
                let _ = starts.recv();
                all_of(stream)
            };
            if over_tls { read(&mut secured(stream)) } else { read(&mut { stream }) }
        });
        let mut wire = block_on(connect(Some(&reactor), port, over_tls)).unwrap();
        assert!(drop_at(wire.write_all(&vec![7u8; TOO_MUCH]), 1).is_none());
        // Now there is room again, and still nothing goes.
        told.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(block_on(wire.write_all(b"more")).unwrap_err().message().contains("nothing more is sent"));
        wire.goodbye(b"bye");
        drop(wire);
        let got = served.join().unwrap();
        assert!(got.len() < TOO_MUCH && got.iter().all(|&byte| byte == 7), "{} bytes", got.len());
    }
}

#[test]
fn a_read_that_is_dropped_has_taken_nothing() {
    let reactor = Reactor::start().unwrap();
    for over_tls in [false, true] {
        let (told, starts) = std::sync::mpsc::channel::<()>();
        let (port, served) = server(move |stream| {
            let send = |stream: &mut dyn Write| {
                starts.recv().unwrap();
                stream.write_all(b"answer").unwrap();
                let _ = starts.recv();
            };
            if over_tls { send(&mut secured(stream)) } else { send(&mut { stream }) }
        });
        let mut wire = block_on(connect(Some(&reactor), port, over_tls)).unwrap();
        assert!(drop_at(wire.read(&mut [0u8; 10]), 1).is_none());
        told.send(()).unwrap();
        assert_eq!(block_on(read_exactly(&mut wire, 6)).unwrap(), b"answer");
        drop(told);
        served.join().unwrap();
    }
}

#[test]
fn a_connection_that_cannot_be_made_says_why() {
    over_both(|reactor| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let refused = run(reactor, Wire::connect(reactor, "Test", "127.0.0.1", port, limit())).err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::Connection);
        assert!(refused.message().starts_with(&format!("cannot connect to 127.0.0.1:{}: ", port)), "{}", refused);
        // A certificate that nobody trusts here, and a server that ends in the middle of the handshake.
        let (port, served) = server(|stream| {
            let config = Arc::new(ServerConfig::from_pem(certificate::LEAF_PEM.as_bytes(), certificate::LEAF_KEY_PEM.as_bytes()).unwrap());
            kera_tls::accept(stream, &config).err().map(|error| error.to_string())
        });
        let mut wire = run(reactor, connect(reactor, port, false)).unwrap();
        let other = TlsConfig::new("other.example", Arc::new(TrustAnchors::from_pem(certificate::CA_PEM).unwrap()));
        let failed = run(reactor, wire.start_tls(&other)).unwrap_err();
        assert!(failed.message().starts_with("the TLS handshake with the Test server failed: "), "{}", failed);
        assert!(!wire.is_tls());
        // The server is told, by an alert.
        assert!(served.join().unwrap().unwrap().contains("the TLS peer sent"));
        let (port, served) = server(drop);
        let mut wire = run(reactor, connect(reactor, port, false)).unwrap();
        served.join().unwrap();
        assert!(run(reactor, wire.start_tls(&tls_config())).is_err());
        assert!(run(reactor, wire.write_all(b"in clear")).is_err());
    });
}

#[test]
fn a_call_that_blocks_waits_for_its_socket_alone() {
    let reactor = Reactor::start().unwrap();
    let bug = now(async {
        reactor.sleep(Duration::from_secs(60)).await;
        Ok(())
    });
    assert_eq!(bug.unwrap_err().kind(), ErrorKind::Connection);
    assert_eq!(reactor.waits().timers, 0);
    assert_eq!(now(async { Ok(7) }).unwrap(), 7);
}

/// A file of this test's own, with `text`.
fn file(name: &str, text: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/keratine-wire-{}-{}.pem", base, name, std::process::id());
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_ca_file_that_cannot_be_used_fails_the_login_as_a_lost_connection_does() {
    let path = file("broken", certificate::CA_PEM);
    let ca = CaFile::named(&path);
    assert_eq!(anchors_of(&ca).unwrap().len(), 1);
    std::fs::remove_file(&path).unwrap();
    for (text, why) in [(None, format!("cannot read {}: ", path)), (Some("-----BEGIN CERTIFICATE-----\n!\n"), String::from("not a PEM text: ")), (Some(""), format!("no certificate in {}", path))] {
        if let Some(text) = text {
            file("broken", text);
        }
        let refused = anchors_of(&ca).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Connection);
        assert!(refused.message().starts_with(&format!("cannot read the certificates to trust: {}", why)), "{}", refused);
    }
    file("broken", certificate::CA_PEM);
    assert_eq!(anchors_of(&ca).unwrap().len(), 1);
}

#[test]
fn only_a_connection_on_a_reactor_gives_its_thread_back_while_bytes_come() {
    // `now` takes a future that isn't ready for a bug, so a blocking read that paused would be an error here.
    over_both(|reactor| {
        for over_tls in [false, true] {
            let (port, served) = server(move |stream| {
                let bytes = vec![7u8; 4 << 20];
                if over_tls { secured(stream).write_all(&bytes).unwrap() } else { { stream }.write_all(&bytes).unwrap() }
            });
            let mut wire = run(reactor, connect(reactor, port, over_tls)).unwrap();
            let mut pauses = 0;
            let mut reading = Box::pin(async {
                let mut buffer = vec![0u8; 16384];
                let mut left = 4usize << 20;
                while left > 0 {
                    let count = wire.read(&mut buffer).await?;
                    assert!(count > 0, "the end with {} bytes left", left);
                    left -= count;
                    // Slower than they come.
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            });
            let counted = std::future::poll_fn(|context: &mut Context<'_>| {
                let polled = reading.as_mut().poll(context);
                pauses += usize::from(polled.is_pending());
                polled
            });
            run(reactor, counted).unwrap();
            // Once in 256 KiB, and a read's worth more.
            assert!(if reactor.is_some() { pauses >= 14 } else { pauses == 0 }, "{} pauses", pauses);
            served.join().unwrap();
        }
    });
}
