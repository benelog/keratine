//! What the proof doesn't say: that a future that waits is woken, that one that is dropped leaves nothing behind, and
//! that a closed descriptor's successor isn't taken for it.
//!
//! No test asks that something be quick. One whose wake is lost waits for ever, so each runs under `patiently`, which
//! gives it up after half a minute.

use std::collections::VecDeque;
use std::fs;
use std::future::{poll_fn, Future};
use std::io::{self, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use crate::names::Names;
use crate::reactor::Core;
use crate::system::{Event, EPOLLERR, EPOLLHUP, EPOLLIN};
use crate::{block_on, ran_out, Interest, Limit, Reactor, ReactorConfig, Sleep, Stall, TcpStream, Waits};

const NOTHING: Waits = Waits { sockets: 0, timers: 0, names: 0 };

fn hour() -> Duration {
    Duration::from_secs(3600)
}

fn millis(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// Runs `test` on a thread, and fails if it isn't over in half a minute.
fn patiently<F: FnOnce() + Send + 'static>(test: F) {
    let (done, is_done) = channel();
    thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    assert!(is_done.recv_timeout(Duration::from_secs(30)).is_ok(), "somebody waits for ever");
}

/// Waits until `is_so`, which another thread makes so.
fn until<F: FnMut() -> bool>(mut is_so: F) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_secs(25), "it never came to be so");
        thread::sleep(millis(1));
    }
}

/// A waker that counts.
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn counting() -> (Arc<Count>, Waker) {
    let count = Arc::new(Count(AtomicUsize::new(0)));
    (count.clone(), Waker::from(count))
}

impl Count {
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

fn poll_once<F: Future>(future: &mut Pin<Box<F>>, waker: &Waker) -> Poll<F::Output> {
    future.as_mut().poll(&mut Context::from_waker(waker))
}

/// A listener, and what connects to it.
fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

/// A socket of the reactor's, and its peer.
fn pair(reactor: &Reactor) -> (TcpStream, std::net::TcpStream) {
    connected_to(reactor, &listener().0)
}

/// The same over a listener that is there already, so that the socket is the first descriptor that this opens.
fn connected_to(reactor: &Reactor, listener: &TcpListener) -> (TcpStream, std::net::TcpStream) {
    let stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    (TcpStream::from_std(reactor, stream).unwrap(), peer)
}

/// Fills the socket until Linux takes no more.
fn fill(stream: &TcpStream) {
    let bytes = vec![7u8; 65536];
    loop {
        match stream.try_write(&bytes) {
            Ok(_) => {}
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                // What is on its way to the peer may still make room.
                thread::sleep(millis(20));
                if stream.try_write(&bytes).is_err() {
                    return;
                }
            }
        }
    }
}

/// The descriptors in the reactor's set but its signal, and what each is armed for, as Linux tells them.
fn registered(reactor: &Reactor) -> Vec<(i32, u32)> {
    let text = fs::read_to_string(format!("/proc/self/fdinfo/{}", reactor.ends.core.epoll.fd())).unwrap();
    let mut found = Vec::new();
    for line in text.lines().filter(|line| line.starts_with("tfd:")) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words[5] != "0" {
            found.push((words[1].parse().unwrap(), u32::from_str_radix(words[3], 16).unwrap()));
        }
    }
    found
}

/// What is left of `events` once those that Linux adds by itself are gone: an error, a hang-up and the one shot.
fn armed(reactor: &Reactor) -> Vec<u32> {
    registered(reactor).iter().map(|(_, events)| events & 0x2005).collect()
}

// `block_on`.

#[test]
fn a_wake_before_the_thread_sleeps_is_kept() {
    patiently(|| {
        let mut polls = 0;
        block_on(poll_fn(|context: &mut Context<'_>| {
            polls += 1;
            if polls == 3 {
                return Poll::Ready(());
            }
            context.waker().wake_by_ref();
            Poll::Pending
        }));
        assert_eq!(polls, 3);
    });
}

#[test]
fn a_wake_from_another_thread_ends_the_wait() {
    patiently(|| {
        let is_set = Arc::new(AtomicBool::new(false));
        let mut has_begun = false;
        block_on(poll_fn(|context: &mut Context<'_>| {
            if is_set.load(Ordering::SeqCst) {
                return Poll::Ready(());
            }
            if !has_begun {
                has_begun = true;
                let (is_set, waker) = (is_set.clone(), context.waker().clone());
                thread::spawn(move || {
                    thread::sleep(millis(20));
                    is_set.store(true, Ordering::SeqCst);
                    waker.wake();
                });
            }
            Poll::Pending
        }));
    });
}

// Many at once.

/// The futures that a wake has made ready to be polled, by their place.
struct Ready {
    places: Mutex<VecDeque<usize>>,
    changed: Condvar,
}

struct Task {
    place: usize,
    wakes: AtomicUsize,
    ready: Arc<Ready>,
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        self.ready.places.lock().unwrap().push_back(self.place);
        self.ready.changed.notify_one();
    }
}

#[test]
fn a_thousand_futures_wait_on_one_thread_and_each_is_woken() {
    patiently(|| {
        const SOCKETS: usize = 300;
        const TIMERS: usize = 700;
        const DROPPED: usize = 200;
        let reactor = Reactor::start().unwrap();
        let (listener, address) = listener();
        let mut peers = Vec::new();
        let mut futures: Vec<Pin<Box<dyn Future<Output = usize> + Send>>> = Vec::new();
        for place in 0..SOCKETS {
            let stream = std::net::TcpStream::connect(address).unwrap();
            peers.push(listener.accept().unwrap().0);
            let stream = TcpStream::from_std(&reactor, stream).unwrap();
            // Half of them have a limit, and so a timer too.
            let limit = if place % 2 == 0 { Some(Limit::new("long", hour())) } else { None };
            futures.push(Box::pin(async move {
                let mut buffer = [0u8; 8];
                assert_eq!(stream.read(&mut buffer, limit).await.unwrap(), 8);
                u64::from_le_bytes(buffer) as usize
            }));
        }
        let begun = Instant::now();
        for place in 0..TIMERS {
            let reactor = reactor.clone();
            futures.push(Box::pin(async move {
                // In no order, and long enough for all to wait at once.
                let length = millis(1500 + (place as u64 * 37) % 500);
                reactor.sleep(length).await;
                assert!(begun.elapsed() >= length);
                SOCKETS + place
            }));
        }
        let ready = Arc::new(Ready { places: Mutex::new(VecDeque::new()), changed: Condvar::new() });
        let tasks: Vec<Arc<Task>> = (0..futures.len()).map(|place| Arc::new(Task { place, wakes: AtomicUsize::new(0), ready: ready.clone() })).collect();
        for (place, future) in futures.iter_mut().enumerate() {
            let waker = Waker::from(tasks[place].clone());
            assert!(future.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        }
        // And some that are given up.
        let mut dropped = Vec::new();
        let (count, waker) = counting();
        for _ in 0..DROPPED {
            let mut sleep = Box::pin(reactor.sleep(hour()));
            assert!(poll_once(&mut sleep, &waker).is_pending());
            dropped.push(sleep);
        }
        drop(dropped);
        for (place, peer) in peers.iter_mut().enumerate() {
            peer.write_all(&(place as u64).to_le_bytes()).unwrap();
        }
        let mut done = 0;
        while done < SOCKETS + TIMERS {
            let place = {
                let mut places = ready.places.lock().unwrap();
                loop {
                    match places.pop_front() {
                        Some(place) => break place,
                        None => places = ready.changed.wait(places).unwrap(),
                    }
                }
            };
            let waker = Waker::from(tasks[place].clone());
            if let Poll::Ready(gave) = futures[place].as_mut().poll(&mut Context::from_waker(&waker)) {
                assert_eq!(gave, place);
                done += 1;
            }
        }
        assert!(tasks.iter().all(|task| task.wakes.load(Ordering::SeqCst) == 1));
        assert_eq!(count.get(), 0);
        assert_eq!(reactor.waits(), NOTHING);
        drop(futures);
        assert_eq!(registered(&reactor), []);
    });
}

// A wake that comes first.

#[test]
fn what_is_ready_at_once_waits_for_nothing() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        peer.write_all(b"here").unwrap();
        let mut buffer = [0u8; 8];
        // It has come once `peek` says so.
        until(|| stream.get_ref().peek(&mut [0u8; 1]).is_ok());
        let limit = Some(Limit::new("long", hour()));
        {
            let mut read = Box::pin(stream.read(&mut buffer, limit));
            assert!(matches!(poll_once(&mut read, Waker::noop()), Poll::Ready(Ok(4))));
        }
        assert_eq!(&buffer[..4], b"here");
        let mut write = Box::pin(stream.write_all(b"there", limit));
        assert!(matches!(poll_once(&mut write, Waker::noop()), Poll::Ready(Ok(()))));
        assert!(poll_once(&mut Box::pin(reactor.sleep(Duration::ZERO)), Waker::noop()).is_ready());
        assert_eq!(reactor.waits(), NOTHING);
        // A wait for a socket that is ready already is over too.
        peer.write_all(b"more").unwrap();
        until(|| stream.get_ref().peek(&mut [0u8; 1]).is_ok());
        block_on(stream.wait(Interest::Read, None)).unwrap();
        block_on(stream.wait(Interest::Write, None)).unwrap();
        block_on(stream.wait(Interest::Either, None)).unwrap();
    });
}

#[test]
fn what_comes_between_the_try_and_the_wait_ends_the_wait() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        for _ in 0..100 {
            let mut buffer = [0u8; 8];
            assert_eq!(stream.try_read(&mut buffer).unwrap_err().kind(), io::ErrorKind::WouldBlock);
            peer.write_all(b"now").unwrap();
            until(|| stream.get_ref().peek(&mut [0u8; 1]).is_ok());
            block_on(stream.wait(Interest::Read, None)).unwrap();
            assert_eq!(stream.try_read(&mut buffer).unwrap(), 3);
        }
    });
}

/// Polls `inner` once, and says that it isn't ready only after its waker has been called.
async fn woken_before_it_is_parked<F: Future + Unpin>(mut inner: F) -> F::Output {
    let mut has_begun = false;
    poll_fn(move |context: &mut Context<'_>| {
        if has_begun {
            return Pin::new(&mut inner).poll(context);
        }
        has_begun = true;
        let (count, waker) = counting();
        let polled = Pin::new(&mut inner).poll(&mut Context::from_waker(&waker));
        if polled.is_pending() {
            until(|| count.get() == 1);
            context.waker().wake_by_ref();
        }
        polled
    })
    .await
}

#[test]
fn a_wake_before_the_future_is_parked_is_kept() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        for _ in 0..20 {
            peer.write_all(b"x").unwrap();
            block_on(woken_before_it_is_parked(stream.wait(Interest::Read, None))).unwrap();
            until(|| stream.try_read(&mut [0u8; 8]).is_ok());
            block_on(woken_before_it_is_parked(reactor.sleep(millis(2))));
        }
        assert_eq!(reactor.waits(), NOTHING);
    });
}

#[test]
fn a_timer_set_before_the_thread_sleeps_ends_its_sleep() {
    // The thread's turn by hand, so that the timer comes at the worst time.
    patiently(|| {
        let core = Core::new().unwrap();
        let (count, waker) = counting();
        let longest = core.plan().unwrap();
        assert_eq!(longest, Duration::MAX);
        let at = Instant::now() + millis(5);
        core.set_timer(at, None, waker);
        let mut events = Vec::new();
        core.turn(&mut events, longest);
        while count.get() == 0 {
            let longest = core.plan().unwrap();
            assert!(longest <= millis(5));
            core.turn(&mut events, longest);
        }
        assert!(Instant::now() >= at);
        // The signal was cleared, so the next sleep isn't cut short.
        core.epoll.wait(&mut events, Duration::ZERO).unwrap();
        assert!(events.is_empty());
    });
}

#[test]
fn a_nearer_time_wakes_the_thread_from_its_sleep() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let mut far = Box::pin(reactor.sleep(hour()));
        assert!(poll_once(&mut far, Waker::noop()).is_pending());
        // The thread sleeps for the hour once it stops looking.
        let mut turns = 0;
        until(|| {
            thread::sleep(millis(20));
            std::mem::replace(&mut turns, reactor.ends.core.turns()) == reactor.ends.core.turns()
        });
        for length in [40, 10, 1] {
            block_on(reactor.sleep(millis(length)));
        }
        assert_eq!(reactor.waits(), Waits { timers: 1, ..NOTHING });
    });
}

// A descriptor that is used again.

#[test]
fn a_closed_descriptors_event_wakes_nobody_who_waits_for_its_successor() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let core = &reactor.ends.core;
        let (listener, _) = listener();
        let (old, mut old_peer) = connected_to(&reactor, &listener);
        let fd = old.get_ref().as_raw_fd();
        let (old_count, waker) = counting();
        let token = {
            let mut wait = Box::pin(old.wait(Interest::Read, None));
            assert!(poll_once(&mut wait, &waker).is_pending());
            old.token()
        };
        drop(old);
        let _ = old_peer.write_all(b"late");
        let (new, mut new_peer) = connected_to(&reactor, &listener);
        assert_eq!(new.get_ref().as_raw_fd(), fd, "Linux gives the lowest descriptor that is free");
        let (count, waker) = counting();
        let mut wait = Box::pin(new.wait(Interest::Read, None));
        assert!(poll_once(&mut wait, &waker).is_pending());
        // As the thread would, with an event that it took from the set just before the old one was closed.
        core.handle(&[Event { events: EPOLLIN, token }]);
        assert_eq!(count.get(), 0);
        assert!(poll_once(&mut wait, &waker).is_pending());
        new_peer.write_all(b"new").unwrap();
        block_on(wait).unwrap();
        assert_eq!(old_count.get(), 0);
    });
}

#[test]
fn a_copied_descriptor_leaves_nothing_in_the_set() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (listener, _) = listener();
        let (old, mut old_peer) = connected_to(&reactor, &listener);
        let fd = old.get_ref().as_raw_fd();
        // Linux keeps a closed descriptor in the set for as long as a copy of it is open (epoll(7)).
        let copy = old.get_ref().try_clone().unwrap();
        drop(old);
        assert_eq!(registered(&reactor), []);
        let (new, _new_peer) = connected_to(&reactor, &listener);
        assert_eq!(new.get_ref().as_raw_fd(), fd);
        let (count, waker) = counting();
        let mut wait = Box::pin(new.wait(Interest::Read, None));
        assert!(poll_once(&mut wait, &waker).is_pending());
        old_peer.write_all(b"late").unwrap();
        until(|| copy.peek(&mut [0u8; 1]).is_ok());
        thread::sleep(millis(20));
        assert_eq!(count.get(), 0);
        assert_eq!(registered(&reactor).len(), 1);
    });
}

// A drop at each wait.

#[test]
fn a_dropped_read_takes_its_wait_back_and_has_read_nothing() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        let (count, waker) = counting();
        let mut buffer = [0u8; 8];
        for limit in [None, Some(Limit::new("long", hour()))] {
            let mut read = Box::pin(stream.read(&mut buffer, limit));
            assert!(poll_once(&mut read, &waker).is_pending());
            assert_eq!(reactor.waits(), Waits { sockets: 1, timers: usize::from(limit.is_some()), ..NOTHING });
            assert_eq!(armed(&reactor), [0x2001]);
            drop(read);
            assert_eq!(reactor.waits(), NOTHING);
            assert_eq!(armed(&reactor), [0]);
        }
        peer.write_all(b"whole").unwrap();
        assert_eq!(block_on(stream.read(&mut buffer, None)).unwrap(), 5);
        assert_eq!(&buffer[..5], b"whole");
        assert_eq!(count.get(), 0);
    });
}

#[test]
fn a_dropped_write_takes_its_wait_back() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, _peer) = pair(&reactor);
        fill(&stream);
        let bytes = vec![1u8; 8 << 20];
        let limit = Some(Limit::new("long", hour()));
        let mut write = Box::pin(stream.write_all(&bytes, limit));
        assert!(poll_once(&mut write, Waker::noop()).is_pending());
        assert_eq!(reactor.waits(), Waits { sockets: 1, timers: 1, ..NOTHING });
        drop(write);
        assert_eq!(reactor.waits(), NOTHING);
        assert_eq!(armed(&reactor), [0]);
    });
}

/// A listener that has no room for one more connection, which then waits for Linux's next try.
fn full_listener() -> (TcpListener, SocketAddr, Vec<TcpStream>, Reactor) {
    let (listener, address) = listener();
    assert_eq!(std::os::linux::listen(listener.as_raw_fd() as u32, 0), 0);
    let reactor = Reactor::start().unwrap();
    let mut held = Vec::new();
    loop {
        match block_on(TcpStream::connect(&reactor, address, Some(Limit::new("short", millis(300))))) {
            Ok(stream) => held.push(stream),
            Err(error) => {
                assert!(ran_out(&error), "{}", error);
                assert_eq!(error.to_string(), format!("no connection to {} for 300 ms (short)", address));
                return (listener, address, held, reactor);
            }
        }
    }
}

#[test]
fn a_dropped_connect_closes_its_socket() {
    patiently(|| {
        let (_listener, address, held, reactor) = full_listener();
        assert_eq!(reactor.waits(), NOTHING);
        assert_eq!(registered(&reactor).len(), held.len());
        let mut connect = Box::pin(TcpStream::connect(&reactor, address, Some(Limit::new("long", hour()))));
        assert!(poll_once(&mut connect, Waker::noop()).is_pending());
        assert_eq!(reactor.waits(), Waits { sockets: 1, timers: 1, ..NOTHING });
        assert_eq!(registered(&reactor).len(), held.len() + 1);
        drop(connect);
        assert_eq!(reactor.waits(), NOTHING);
        assert_eq!(registered(&reactor).len(), held.len());
    });
}

/// Sets its flag when it is dropped.
struct Told(Arc<AtomicBool>);

impl Drop for Told {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_timeout_drops_its_future_where_it_was() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let is_dropped = Arc::new(AtomicBool::new(false));
        let told = Told(is_dropped.clone());
        let (stream, _peer) = pair(&reactor);
        let waiting = async {
            let _told = told;
            let mut buffer = [0u8; 8];
            stream.read(&mut buffer, Some(Limit::new("read_timeout", hour()))).await
        };
        let limit = Limit::new("request_timeout", millis(30));
        let elapsed = block_on(reactor.timeout(limit, waiting)).unwrap_err();
        assert_eq!(elapsed.limit(), limit);
        assert_eq!(elapsed.to_string(), "not done within 30 ms (request_timeout)");
        assert!(ran_out(&io::Error::from(elapsed)));
        assert!(is_dropped.load(Ordering::SeqCst));
        assert_eq!(reactor.waits(), NOTHING);

        let done = block_on(reactor.timeout(Limit::new("long", hour()), async {
            reactor.sleep(millis(1)).await;
            7
        }));
        assert_eq!(done, Ok(7));
        // Dropped itself, with both of its timers.
        let mut timeout = Box::pin(reactor.timeout(Limit::new("long", hour()), reactor.sleep(hour())));
        assert!(poll_once(&mut timeout, Waker::noop()).is_pending());
        assert_eq!(reactor.waits(), Waits { timers: 2, ..NOTHING });
        drop(timeout);
        assert_eq!(reactor.waits(), NOTHING);
    });
}

// Reads that never have to wait.

/// Waits until `count` bytes are there to be read.
fn until_there(stream: &TcpStream, count: usize) {
    let mut buffer = vec![0u8; count];
    until(|| matches!(stream.get_ref().peek(&mut buffer), Ok(there) if there == count));
}

#[test]
fn a_read_that_never_waits_gives_its_thread_back() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        // How many bytes each read takes, and how many of them are the budget: small ones count for 16 KiB each.
        for (size, most) in [(1, 16), (40 << 10, 7)] {
            let (stream, mut peer) = pair(&reactor);
            let (count, waker) = counting();
            let mut next = 0u8;
            for turn in 0..3 {
                for _ in 0..most {
                    let sent = vec![next; size];
                    peer.write_all(&sent).unwrap();
                    until_there(&stream, size);
                    let mut buffer = vec![0u8; size];
                    assert!(matches!(poll_once(&mut Box::pin(stream.read(&mut buffer, None)), &waker), Poll::Ready(Ok(got)) if got == size));
                    assert!(buffer == sent);
                    next = next.wrapping_add(1);
                }
                assert_eq!(count.get(), turn);
                peer.write_all(&vec![next; size]).unwrap();
                until_there(&stream, size);
                let mut buffer = vec![0u8; size];
                {
                    let mut read = Box::pin(stream.read(&mut buffer, None));
                    assert!(poll_once(&mut read, &waker).is_pending());
                    // It has woken itself, and waits for nothing.
                    assert_eq!(count.get(), turn + 1);
                    assert_eq!(reactor.waits(), NOTHING);
                }
                // Dropped there, it has read nothing.
                until_there(&stream, size);
                assert_eq!(stream.try_read(&mut buffer).unwrap(), size);
                assert!(buffer == vec![next; size]);
                next = next.wrapping_add(1);
            }
        }
    });
}

#[test]
fn a_read_that_had_to_wait_begins_a_new_budget() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        let (count, waker) = counting();
        let mut buffer = [0u8; 1];
        for turn in 1..4 {
            for _ in 0..14 {
                peer.write_all(b"a").unwrap();
                until_there(&stream, 1);
                assert!(poll_once(&mut Box::pin(stream.read(&mut buffer, None)), &waker).is_ready());
            }
            let mut read = Box::pin(stream.read(&mut buffer, None));
            assert!(poll_once(&mut read, &waker).is_pending());
            assert_eq!((count.get(), reactor.waits().sockets), (turn - 1, 1));
            peer.write_all(b"b").unwrap();
            until(|| count.get() == turn);
            assert!(poll_once(&mut read, &waker).is_ready());
        }
    });
}

#[test]
fn a_time_limit_ends_reads_that_never_wait() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        let flood = thread::spawn(move || while peer.write_all(&[7u8; 65536]).is_ok() {});
        let read = async {
            let mut buffer = vec![0u8; 16384];
            loop {
                stream.read(&mut buffer, None).await.unwrap();
                // Slower than the peer sends, so that there is always more.
                thread::sleep(millis(1));
            }
        };
        assert!(block_on(reactor.timeout(Limit::new("patience", millis(300)), read)).is_err());
        drop(stream);
        flood.join().unwrap();
    });
}

// Several waits on one socket.

#[test]
fn a_socket_wakes_all_who_wait_for_it_and_only_those() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        fill(&stream);
        let (readers, reader) = counting();
        let (writers, writer) = counting();
        let mut first = Box::pin(stream.wait(Interest::Read, None));
        let mut second = Box::pin(stream.wait(Interest::Read, None));
        let mut third = Box::pin(stream.wait(Interest::Read, None));
        let mut write = Box::pin(stream.wait(Interest::Write, None));
        for wait in [&mut first, &mut second, &mut third] {
            assert!(poll_once(wait, &reader).is_pending());
        }
        assert!(poll_once(&mut write, &writer).is_pending());
        assert_eq!(armed(&reactor), [0x2005]);
        // The one that is dropped takes nobody's place but its own.
        drop(second);
        assert!(poll_once(&mut first, &reader).is_pending());
        assert!(poll_once(&mut third, &reader).is_pending());
        peer.write_all(b"x").unwrap();
        until(|| readers.get() == 2);
        assert!(poll_once(&mut first, &reader).is_ready());
        assert!(poll_once(&mut third, &reader).is_ready());
        assert_eq!(writers.get(), 0);
        assert!(poll_once(&mut write, &writer).is_pending());
        // The writer's wait was armed again after the event that wasn't its own.
        thread::spawn(move || {
            let mut buffer = vec![0u8; 1 << 20];
            while peer.read(&mut buffer).is_ok_and(|count| count > 0) {}
        });
        until(|| writers.get() == 1);
        assert!(poll_once(&mut write, &writer).is_ready());
        assert_eq!(reactor.waits(), NOTHING);
    });
}

#[test]
fn a_later_poll_changes_whom_to_wake() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        let (old, old_waker) = counting();
        let (new, new_waker) = counting();
        let mut wait = Box::pin(stream.wait(Interest::Read, None));
        let mut sleep = Box::pin(reactor.sleep(millis(200)));
        for waker in [&old_waker, &new_waker] {
            assert!(poll_once(&mut wait, waker).is_pending());
        }
        // Unless the machine held this up for all of the 200 ms.
        let is_early = poll_once(&mut sleep, &old_waker).is_pending() && poll_once(&mut sleep, &new_waker).is_pending();
        peer.write_all(b"x").unwrap();
        until(|| new.get() == 1 + usize::from(is_early));
        assert!(!is_early || old.get() == 0);
    });
}

// Reading, writing and connecting.

#[test]
fn a_large_exchange_goes_through_both_ways_at_once() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (listener, address) = listener();
        let echo = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut buffer = vec![0u8; 100_000];
            loop {
                let count = peer.read(&mut buffer).unwrap();
                if count == 0 {
                    return;
                }
                peer.write_all(&buffer[..count]).unwrap();
            }
        });
        let limit = Some(Limit::new("long", hour()));
        let sent: Vec<u8> = (0..12_000_000u32).map(|n| (n % 251) as u8).collect();
        let stream = block_on(TcpStream::connect(&reactor, address, limit)).unwrap();
        assert_eq!(stream.get_ref().peer_addr().unwrap(), address);
        let mut read = Box::pin(async {
            let mut came = Vec::new();
            let mut buffer = vec![0u8; 100_000];
            while came.len() < sent.len() {
                let count = stream.read(&mut buffer, limit).await.unwrap();
                assert!(count > 0);
                came.extend_from_slice(&buffer[..count]);
            }
            came
        });
        let mut write = Box::pin(stream.write_all(&sent, limit));
        let mut is_written = false;
        let came = block_on(poll_fn(|context: &mut Context<'_>| {
            if !is_written {
                if let Poll::Ready(written) = write.as_mut().poll(context) {
                    written.unwrap();
                    is_written = true;
                }
            }
            read.as_mut().poll(context)
        }));
        assert!(came == sent);
        stream.get_ref().shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(block_on(stream.read(&mut [0u8; 8], limit)).unwrap(), 0);
        echo.join().unwrap();
        assert_eq!(reactor.waits(), NOTHING);
    });
}

#[test]
fn an_error_names_the_limit_that_ran_out() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, _peer) = pair(&reactor);
        let read = block_on(stream.read(&mut [0u8; 8], Some(Limit::new("read_timeout", millis(20))))).unwrap_err();
        assert_eq!(read.to_string(), "nothing came for 20 ms (read_timeout)");
        assert_eq!(read.kind(), io::ErrorKind::TimedOut);
        assert!(ran_out(&read));
        let bytes = vec![1u8; 64 << 20];
        let written = block_on(stream.write_all(&bytes, Some(Limit::new("write_timeout", Duration::from_secs(1))))).unwrap_err();
        assert_eq!(written.to_string(), "the peer took nothing more for 1 s (write_timeout)");
        let either = block_on(stream.wait(Interest::Either, Some(Limit::new("idle_timeout", millis(20))))).unwrap_err();
        assert_eq!(either.to_string(), "the peer neither sent nor took anything for 20 ms (idle_timeout)");
        assert_eq!(reactor.waits(), NOTHING);
        // The kernel's own `ETIMEDOUT` is no limit of ours.
        assert!(!ran_out(&io::Error::from_raw_os_error(110)));
    });
}

#[test]
fn a_stall_is_over_at_the_first_try_after_its_limit() {
    for (limit, slice) in [(30_000, 1000), (10_500, 1000), (2000, 200), (300, 30), (5, 1), (0, 1)] {
        assert_eq!(Stall::slice(millis(limit)), millis(slice));
    }
    assert_eq!(Stall::slice(Duration::MAX), millis(1000));
    let now = Instant::now();
    let mut stall = Stall::since(hour(), now - hour());
    assert!(stall.is_over(now) && !stall.is_over(now - millis(1)));
    stall.took();
    assert!(!stall.is_over(now) && !stall.is_over(Instant::now()));
    // Two who ask within one slice get the same time, the end of that slice or of the limit.
    for (limit, passed, next) in [(3_000_000, 2_000_300, 2_001_000), (1_000_700, 1_000_300, 1_000_700), (1_000_000, 1_500_300, 1_501_000)] {
        let since = Instant::now() - millis(passed);
        let stall = Stall::since(millis(limit), since);
        let (first, second) = (stall.next_try(), stall.next_try());
        // Unless the thread rested for long before it asked.
        if since.elapsed() < millis(next.min(passed + 400)) {
            assert_eq!((first - since, second), (millis(next), first));
        }
    }
    assert!(Stall::new(Duration::MAX).next_try() > now);
}

/// The limit is longer than what a busy scheduler makes up.
#[test]
fn a_write_goes_on_for_a_peer_that_takes_a_little_at_a_time() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (listener, address) = listener();
        // The connection takes this over and Linux leaves it so, for the writer's buffer to fill and stay full.
        assert_eq!(std::os::linux::setsockopt_rcvbuf(listener.as_raw_fd() as u32, 1, 8, Some(&65536u32.to_le_bytes()), 4), 0);
        let limit = Some(Limit::new("write_timeout", millis(3000)));
        let stream = block_on(TcpStream::connect(&reactor, address, limit)).unwrap();
        let mut peer = listener.accept().unwrap().0;
        let size = 14 << 20;
        let (told, ends) = channel::<()>();
        let taking = thread::spawn(move || {
            let mut came = vec![0u8; size];
            // Far less than a third of the writer's buffer, for longer than the limit.
            for slice in came[..15 * 32768].chunks_mut(32768) {
                thread::sleep(millis(300));
                peer.read_exact(slice)?;
            }
            peer.read_exact(&mut came[15 * 32768..])?;
            let _ = ends.recv();
            Ok::<_, io::Error>(came)
        });
        let sent: Vec<u8> = (0..size).map(|at| (at % 251) as u8).collect();
        let started = Instant::now();
        assert_eq!(block_on(stream.write_all(&sent, limit)).map_err(|error| error.to_string()), Ok(()));
        assert!(started.elapsed() > millis(4000), "{:?}", started.elapsed());
        // Now it takes nothing, and the room that Linux finds a little later puts the end off by no more than a slice.
        let started = Instant::now();
        let gave_up = block_on(stream.write_all(&sent, limit)).unwrap_err();
        assert_eq!(gave_up.to_string(), "the peer took nothing more for 3 s (write_timeout)");
        assert!(started.elapsed() < millis(5250), "{:?}", started.elapsed());
        assert_eq!(reactor.waits(), NOTHING);
        drop(told);
        assert!(taking.join().unwrap().unwrap() == sent);
    });
}

#[test]
fn a_refused_connection_and_a_reset_one_say_so() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (held, address) = listener();
        drop(held);
        let refused = block_on(TcpStream::connect(&reactor, address, None)).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(registered(&reactor), []);

        // A peer that closes with bytes unread resets the connection, which ends a wait.
        let (stream, peer) = pair(&reactor);
        block_on(stream.write_all(b"unread", None)).unwrap();
        until(|| peer.peek(&mut [0u8; 8]).is_ok_and(|count| count == 6));
        let (count, waker) = counting();
        let mut buffer = [0u8; 8];
        let mut read = Box::pin(stream.read(&mut buffer, None));
        assert!(poll_once(&mut read, &waker).is_pending());
        drop(peer);
        until(|| count.get() == 1);
        assert!(matches!(poll_once(&mut read, &waker), Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::ConnectionReset));
    });
}

#[test]
fn a_broken_socket_that_nobody_waits_for_keeps_no_thread_busy() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, peer) = pair(&reactor);
        stream.try_write(b"unread").unwrap();
        until(|| peer.peek(&mut [0u8; 8]).is_ok_and(|count| count == 6));
        drop(peer);
        thread::sleep(millis(100));
        // One for the start, and one for the break.
        assert!(reactor.ends.core.turns() <= 3, "{} turns", reactor.ends.core.turns());
        assert!(block_on(stream.read(&mut [0u8; 8], None)).is_err());
    });
}

#[test]
fn bytes_that_nobody_reads_keep_no_thread_busy() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let (stream, mut peer) = pair(&reactor);
        peer.write_all(b"unread").unwrap();
        block_on(stream.wait(Interest::Read, None)).unwrap();
        thread::sleep(millis(100));
        assert!(reactor.ends.core.turns() <= 3, "{} turns", reactor.ends.core.turns());
        assert_eq!(block_on(stream.read(&mut [0u8; 8], None)).unwrap(), 6);
    });
}

#[test]
fn an_error_alone_ends_every_wait() {
    // Linux says that a broken TCP socket can be read and written too, and promises it nowhere, so the event is made here.
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        for events in [EPOLLERR, EPOLLHUP] {
            let (stream, _peer) = pair(&reactor);
            fill(&stream);
            let (count, waker) = counting();
            let mut read = Box::pin(stream.wait(Interest::Read, None));
            let mut write = Box::pin(stream.wait(Interest::Write, None));
            assert!(poll_once(&mut read, &waker).is_pending());
            assert!(poll_once(&mut write, &waker).is_pending());
            reactor.ends.core.handle(&[Event { events, token: stream.token() }]);
            assert_eq!(count.get(), 2);
        }
    });
}

#[test]
fn an_ipv6_address_is_connected_to() {
    patiently(|| {
        // A machine without IPv6 has nothing to connect to.
        let Ok(listener) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else { return };
        let address = listener.local_addr().unwrap();
        let reactor = Reactor::start().unwrap();
        let stream = block_on(TcpStream::connect(&reactor, address, None)).unwrap();
        assert_eq!(stream.get_ref().peer_addr().unwrap(), address);
        assert_eq!(listener.accept().unwrap().1, stream.get_ref().local_addr().unwrap());
    });
}

// Names.

/// A door that the resolver's threads wait at, and how many do.
struct Gate {
    state: Mutex<(bool, usize, usize)>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 += 1;
        state.2 = state.2.max(state.1);
        while !state.0 {
            state = self.changed.wait(state).unwrap();
        }
        state.1 -= 1;
    }

    fn open(&self) {
        self.state.lock().unwrap().0 = true;
        self.changed.notify_all();
    }
}

fn gated(most_threads: usize) -> (Reactor, Arc<Gate>, Arc<Mutex<Vec<String>>>) {
    let gate = Arc::new(Gate { state: Mutex::new((false, 0, 0)), changed: Condvar::new() });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (door, heard) = (gate.clone(), asked.clone());
    let names = Names::by(
        most_threads,
        Arc::new(move |host: String, port: u16| {
            heard.lock().unwrap().push(host.clone());
            door.pass();
            if host == "nowhere" {
                return Err(io::Error::new(io::ErrorKind::Other, String::from("the name isn't known")));
            }
            Ok(vec![SocketAddr::from(([10, 0, 0, 1], port))])
        }),
    );
    (Reactor::over(names).unwrap(), gate, asked)
}

#[test]
fn names_are_looked_up_on_a_few_threads_that_end() {
    patiently(|| {
        let (reactor, gate, asked) = gated(2);
        let (count, waker) = counting();
        let hosts: Vec<String> = (0..12).map(|n| format!("host-{}", n)).collect();
        let mut futures: Vec<_> = hosts.iter().map(|host| Box::pin(reactor.look_up(host, 80, None))).collect();
        for future in &mut futures {
            assert!(poll_once(future, &waker).is_pending());
        }
        until(|| gate.state.lock().unwrap().1 == 2);
        assert_eq!(reactor.ends.names.threads(), 2);
        assert_eq!(reactor.waits(), Waits { names: 12, ..NOTHING });
        // One that is being looked up, and one whose turn hasn't come.
        drop(futures.remove(0));
        drop(futures.pop());
        assert_eq!(reactor.waits(), Waits { names: 10, ..NOTHING });
        gate.open();
        until(|| count.get() == 10);
        for future in &mut futures {
            let Poll::Ready(Ok(addresses)) = poll_once(future, &waker) else { panic!("no answer") };
            assert_eq!(addresses, [SocketAddr::from(([10, 0, 0, 1], 80))]);
        }
        assert_eq!(gate.state.lock().unwrap().2, 2);
        assert_eq!(asked.lock().unwrap().len(), 11, "the one dropped before its turn is never asked");
        assert!(!asked.lock().unwrap().contains(&String::from("host-11")));
        until(|| reactor.ends.names.threads() == 0);
        assert_eq!(reactor.waits(), NOTHING);
        // And they start again.
        assert_eq!(block_on(reactor.look_up("nowhere", 80, None)).unwrap_err().to_string(), "the name isn't known");
    });
}

#[test]
fn an_answer_before_the_future_is_parked_is_kept() {
    patiently(|| {
        let (reactor, gate, _) = gated(1);
        gate.open();
        for _ in 0..20 {
            let look_up = Box::pin(reactor.look_up("host", 1, None));
            assert_eq!(block_on(woken_before_it_is_parked(look_up)).unwrap().len(), 1);
        }
    });
}

#[test]
fn a_look_up_out_of_time_says_so() {
    patiently(|| {
        let (reactor, gate, _) = gated(1);
        let limit = Some(Limit::new("connect_timeout", millis(20)));
        let error = block_on(reactor.look_up("db.internal", 5432, limit)).unwrap_err();
        assert_eq!(error.to_string(), "no address of db.internal for 20 ms (connect_timeout)");
        assert!(ran_out(&error));
        assert_eq!(reactor.waits(), NOTHING);
        gate.open();
    });
}

#[test]
fn an_address_needs_no_thread_and_a_name_gives_what_std_does() {
    patiently(|| {
        let reactor = Reactor::start_with(ReactorConfig { lookup_threads: 0 }).unwrap();
        for host in ["127.0.0.1", "::1"] {
            let mut look_up = Box::pin(reactor.look_up(host, 80, None));
            let Poll::Ready(Ok(addresses)) = poll_once(&mut look_up, Waker::noop()) else { panic!("it waits") };
            assert_eq!(addresses, (host, 80).to_socket_addrs().unwrap().collect::<Vec<SocketAddr>>());
        }
        assert_eq!(reactor.ends.names.threads(), 0);
        let expected = ("localhost", 80).to_socket_addrs().map(|addresses| addresses.collect::<Vec<SocketAddr>>());
        let found = block_on(reactor.look_up("localhost", 80, None));
        assert_eq!(found.map_err(|error| error.to_string()), expected.map_err(|error| error.to_string()));
    });
}

// The reactor's end, and where its futures may go.

#[test]
fn the_thread_ends_with_the_last_that_holds_the_reactor() {
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let core = Arc::downgrade(&reactor.ends.core);
        let (stream, mut peer) = pair(&reactor);
        drop(reactor.clone());
        drop(reactor);
        // The socket holds it, so waits go on.
        peer.write_all(b"x").unwrap();
        block_on(stream.wait(Interest::Read, None)).unwrap();
        assert!(core.upgrade().is_some());
        drop(stream);
        until(|| core.upgrade().is_none());
    });
}

#[test]
fn the_last_may_be_dropped_by_a_waker_on_the_reactors_thread() {
    /// A task that owns the future that it is woken for, as a server's do, and gives it up when it is.
    struct Owner(Mutex<Option<Pin<Box<Sleep>>>>);
    impl Wake for Owner {
        fn wake(self: Arc<Self>) {
            let given_up = self.0.lock().unwrap().take();
            drop(given_up);
        }
    }
    patiently(|| {
        let reactor = Reactor::start().unwrap();
        let core = Arc::downgrade(&reactor.ends.core);
        let owner = Arc::new(Owner(Mutex::new(None)));
        {
            // Held, so that the wake waits until the future is there.
            let mut place = owner.0.lock().unwrap();
            let mut sleep = Box::pin(reactor.sleep(millis(50)));
            drop(reactor);
            if poll_once(&mut sleep, &Waker::from(owner.clone())).is_pending() {
                *place = Some(sleep);
            }
        }
        until(|| core.upgrade().is_none());
    });
}

fn is_send<T: Send>(_: &T) {}

#[test]
fn every_future_can_go_to_another_thread() {
    let reactor = Reactor::start().unwrap();
    let (stream, _peer) = pair(&reactor);
    let limit = Some(Limit::new("long", hour()));
    let mut buffer = [0u8; 8];
    is_send(&reactor);
    is_send(&stream);
    is_send(&reactor.sleep(hour()));
    is_send(&reactor.timeout(Limit::new("long", hour()), reactor.sleep(hour())));
    is_send(&reactor.look_up("localhost", 80, limit));
    is_send(&TcpStream::connect(&reactor, SocketAddr::from(([127, 0, 0, 1], 1)), limit));
    is_send(&stream.read(&mut buffer, limit));
    is_send(&stream.write_all(b"x", limit));
    is_send(&stream.wait(Interest::Either, limit));
}

#[test]
fn a_time_too_far_to_say_never_comes() {
    let reactor = Reactor::start().unwrap();
    let mut sleep = Box::pin(reactor.sleep(Duration::MAX));
    assert!(poll_once(&mut sleep, Waker::noop()).is_pending());
    assert_eq!(reactor.waits(), NOTHING);
}
