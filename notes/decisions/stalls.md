# Decisions: a peer that stops taking what is sent

One part of the decisions; `notes/decisions.md` lists the others.
What each caller makes of it is in its own file: `client.md` ("A server that stops taking a request (#230)") and `network-drivers.md` ("`read_timeout` bounds a write too (#163)").

## A write under a limit: `Stall` (#233)

`write_timeout` of `keratine-client`, `read_timeout` of the MySQL and PostgreSQL drivers and the `Limit` of `kera_async::TcpStream::write` are for a peer that takes nothing more.
Until #233 each but the client's blocking calls, which #230 had mended, also gave up a peer that took a little at a time.
Tests showed it first, with a server that takes 32 KiB each 400 ms and a limit of 4 s: both halves of `keratine-db-wire` gave it up after 4.0 to 4.1 s, over TCP and over TLS, and so did a future of `keratine-client` over HTTP/1.1, for a body in memory and for one that is made as it is sent.
Over HTTP/2 a future had the opposite fault: it tried once more at the end of the limit, so it passed that server, and held one that takes nothing for 8.0 to 8.3 s.

**What Linux does**, which makes a wait for its wake no measure of the peer:

- It wakes a writer, a thread or an `epoll` set, only once a third of the socket's full buffer is free, over 800 KiB of the 2.5 MiB that a socket on the loopback begins with, though a new write takes any room that there is.
- It gives a write that ran out of time as a short one and no error if any of it had gone, however long before.
- It finds room for some 47 KB in a full socket a fifth of a second later though nobody reads, when it probes the peer's window, and none after that.

**The rule is in one place, `kera_async::Stall`**, since six loops need it: a writer waits in slices of a tenth of its limit, a second at most, tries again after each, and gives up when a try that began after the limit was over finds no room.

- *Any room that a try finds begins the limit again.*
  So a peer is given up only if it has taken nothing for as long as the limit, whatever Linux said meanwhile.
- *The first slice finds the room of the probe*, or the second or third where they are short, so a peer that takes nothing is given up a slice or two late: at 4.4 s for a limit of 4, or 32 for 30.
  Under a limit of a second or less the probe comes well after its beginning and begins it again, so 300 ms, with 300 of silence before it in the same test, took 0.66 to 0.97 s where it had taken 0.60 to 0.63.
- *A thread waits in the socket's own timeout, set to a slice*, and what a short write took counts from its end, which is off by a slice at most.
- *A future waits for the wake or for the slice's end, whichever is first*, by a timer of the reactor, and then tries.
- *The slices' ends are counted from when the socket got stuck*, so that the futures that share an HTTP/2 connection all wait for the same time, and one that is woken for something else needn't move its timer.
- *Over HTTP/2 the last look tries as well*, in `check_stall`, since a look may come without a try before it.

It is public in `kera-async`, for a program that writes with `try_write` and `wait`, whose limit goes on meaning Linux's wake.

**What it doesn't see** is what the peer's kernel keeps to itself.
Linux opens a receiver's window again only in steps of a good part of its buffer, so a server with a buffer of 64 KiB that read 32 KiB each 2.4 s was given up at a limit of 4 s: no byte could go in all that time.

**What a future's slices cost** where many connections are stuck: 1,000 of them, each with a limit of 30 s and so a try a second, took 2 to 4% of one processor, and 10,000 took 10%, about 10 µs a try with the wakes of two threads ("Writes that are stuck (#233)" in `load.md`).
A shorter limit costs more, up to a hundred tries a second and connection for one of 100 ms.
Over HTTP/2 each future that waits on a stuck connection tries for itself, at most 100 by the client's own limit on streams; that wasn't measured.
A socket that isn't stuck pays nothing: the timer is there only once a try has found no room.

**What was rejected:**

- *The drivers' rule of #163*: parts of 64 KiB, each with the whole limit, and a short write that took as long is the timeout.
  A part whose rest waits for a third of the buffer is short however much the server took.
- *One last try at the limit's end, without slices.*
  It takes the room of the probe for progress and waits as long again, as HTTP/2's futures did, and a thread, whose short writes hide the time too, waited three and four times the limit.
- *`TCP_NOTSENT_LOWAT`*, which has Linux keep less than so many unsent bytes and wake the writer at half of them.
  A Python script had it wake each 1.6 s where the same slow server had left a writer asleep for 12 s, so it would do for most servers; but Rattle's std has no call for it, a peer that takes less than that half within the limit would still be given up, and every large body would wake its writer more often, not only a stuck one.
- *A smaller send buffer (`SO_SNDBUF`)* woke as often in the same script.
  It also bounds what is under way to the peer, so 64 KiB, of which Linux makes 128, let no more than about a megabyte a second go at a round trip of 100 ms, and setting it turns Linux's own sizing off.
- *A slice for one future of an HTTP/2 connection*, which tries for all: the one that is dropped, or kept and not polled, would have to hand it on, which is why those futures have no reader's turn either (#210).
- *Fewer tries, one early for the probe's room and one at the end*: the early one's time would have to be Linux's timer, which it sets by the round trip.

**What the tests say.**
Each runs with a limit of 3 or 4 s and a server whose receive buffer is small and fixed, so that a busy machine makes up neither: `a_write_goes_on_for_a_peer_that_takes_a_little_at_a_time` in `kera-async`, `a_server_that_takes_a_little_at_a_time_gets_all_of_it` and `a_server_that_takes_nothing_is_given_up_after_one_limit` in `keratine-db-wire`, over both of its halves, in cleartext and over TLS, and `stall_tests.rs` in `keratine-client`, by a thread and by a future, over HTTP/1.1 and HTTP/2, in cleartext and over TLS.
A slow server gets all of 14 MiB, byte for byte, and one that takes nothing is given up within 1¾ of the limit, counted from when the client's socket was full, which `/proc/net/tcp` tells, and not from the call, since a loaded machine takes seconds to seal such a body.

Bugs were planted, one at a time with the crates unproved, and refused:

| Bug | Refused by |
|---|---|
| `TcpStream::write` waits for the wake alone, as before | The slow server, on a reactor, over TCP and TLS |
| It tries only at the limit's end | The server that takes nothing, on a reactor, after 8.0 s |
| The blocking `Socket` has #163's rule | The slow server, blocking, over TCP and TLS |
| Its slice is the whole limit | The server that takes nothing, blocking, after 16.0 s, and 12.1 over TLS |
| Its limit is for all of a write | The slow server, blocking, over TCP |
| A future over HTTP/1.1 waits for the wake alone, for a body in memory or for one that is made (two bugs) | The slow server, by a future, over TCP and TLS |
| It tries only at the limit's end (two bugs) | The server that takes nothing, by a future, after 7.9 s |
| The limit is for all of a body that is made | The slow server, by a thread and by a future |
| The limit is for all of a part of 64 KiB of a body in memory | A server that takes 4 KiB each third of a second, by a future |
| A future over HTTP/2 is given up with no try at the end | The slow server, for both kinds of body, over TCP and TLS |
| It tries only at the limit's end, as before | The server that takes nothing, after 8.0 s |
| The limit is for all of the outbox | The slow servers, over TCP and TLS |

One bug passed at first, the limit for all of a part of 64 KiB, since no part took as long as the limit; the server that takes 4 KiB at a time was added for it, with a buffer small enough that its window opens in small steps.

The proof says that all of it is memory safe, as for the rest of these crates, and nothing of when a peer is given up.
