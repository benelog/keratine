# Decisions: HTTPS in the server

One part of the decisions; `notes/decisions.md` lists the others.
`kera-tls` itself, and its server's side, are in `tls.md`.

## HTTPS: TLS from a crate beside the server (#39)

The server listened in cleartext only, so HTTPS needed a proxy in front, and a browser, which speaks HTTP/2 only over TLS, could never reach it over HTTP/2.
`kera-tls` answers handshakes as a state machine fed bytes since #38, and this puts it under the server.

**Where TLS lives: in `keratine-tls`, beside the server.**
Decided on 20 December 2026, after measuring both ways.
One way was for `keratine-core` to take `kera-tls`, so that every application builds and proves the TLS stack whether it serves HTTPS or not; the other was a server written over a layer that a crate beside it supplies.
What the first costs: on 4 cores, with std already proved and no cache, proving the crates that `keratine-core` takes above std (kera-h2, kera-hpack, kera-json, kera-log, kera-time and keratine-core, with their tests) took 98 s and 574 s of actions, and proving the twelve crates of `kera-tls` and under it that `keratine-core` doesn't take (kera-aead, kera-ecc, kera-rsa, kera-sha, kera-webpki-algs, kera-wipe, webpki, pki-types, untrusted, base64, zeroize and kera-tls) took 111 s and 681 s of actions, so the first build of a program that serves no HTTPS would have about doubled above std.
What the second costs: `secure.rs` in `keratine-core`, about 220 lines, of which two traits, `Secure` for a listener and `SecureConnection` for one connection, are the API, and `Link` carries a connection's socket with its `Option<Box<dyn SecureConnection>>` through the HTTP/1.1 and HTTP/2 paths.
`Box<dyn T>` and `Arc<dyn T>` work in the dialect now (#38 found it), so the layer is a trait object chosen at run time per listener, with no generic parameter on `Server` and no enum that names TLS, and it proved with no change.
So the second was taken: it costs a trait, and it follows "A module names what it is tied to" and the precedent of `keratine-gzip` and `keratine-otel`, crates that know core and one thing more.
`keratine-tls` is the one crate that knows both, about 160 lines that pass `kera_tls::ServerConnection`'s calls through and give `ServerConfig::from_pem`'s errors at startup; the cost is one more label for a program that serves HTTPS.

How it fits the server ("The server" in `decisions/server.md`):

- **The handshake runs on a parked connection.**
  A connection accepted by a TLS listener gets its layer from `Secure::open` and is parked like any other; the worker that gets its event reads what came, feeds it to the layer, and sends what the layer answers, such as the server's flight.
  The flight is a few kilobytes into a new socket's empty buffer, so it goes at once; one that doesn't waits with the connection, as the next point says (#123).
- **What TLS says of its own waits with the connection too, and nothing is read until it has gone (#123).**
  A handshake's flight and the answers to KeyUpdate are sent by the worker that read what they answer; what the socket doesn't take is kept in `Link::owed`, the connection is parked with its event armed for writing alone, and the next bytes are read once it is empty.
  Until #123 the rest was finished in blocking mode, each write within `write_timeout`, which was meant for the flight; but a client may ask for KeyUpdate as often as it likes (RFC 8446, 4.6.3), and one that asked 136,000 times and read none of the answers filled its socket's buffers and then held a worker.
  Four such clients held all four workers of `example-todo` over HTTP/1.1, and `/health` in cleartext went 26 seconds unanswered, until their connections' time was up; now it is answered within 15 ms.
  Over HTTP/2 no worker was held, before or after: there the layer's bytes join the frames that wait in `unsent`, which has never blocked, and reading stops past 256 KiB of them.
  What a connection holds this way is a turn's answers, about as many bytes as the turn read, 64 KiB at most.
  The wait has no timeout of its own: the connection keeps the deadline that it has, `head_timeout` in a handshake or a head and `body_timeout` in a body, so a client can't lengthen it by asking.
  One answer in place of several, which RFC 8446 allows, was left out: it would save bytes that are bounded already, and would have `kera-tls` know what its caller has sent.
- **The handshake counts against `head_timeout`.**
  A client that stalls in it is closed when that runs out, without a word, as an idle connection is, and holds no worker meanwhile; one whose bytes no worker has read, since every worker is held, waits up to `body_timeout` more before that (#201); the first request gets `head_timeout` again from the handshake's end.
  A deadline of its own was weighed and left out: a handshake is one round trip, and one more setting would bound nothing that `head_timeout` doesn't.
- **What is decrypted goes into the same `Inbox`.**
  The proved framing and head parser (`wire.rt`, `head.rt`) read the same bytes as in cleartext, and a response goes out as records, sealed 64 KiB at a time so that a large body isn't doubled in memory; a piece is sealed once the socket has taken the one before, and the rest waits unsealed with the parked connection (#101).
  `100 Continue` and the refusals go through the layer too, in one write or not at all.
- **Closing sends close_notify where it can without waiting.**
  A connection closed after `Connection: close`, a refusal, an idle timeout or the client's own close_notify sends close_notify in one write if the socket takes it; a client that cuts the connection without one is closed as a cleartext one is.
  When the layer refuses what came, the alert goes alone, with no close_notify behind it, and cleartext sent to the TLS port gets one alert record in the clear; the server's side is shut then, and the connection lingers to drop what the client still sends, so that no reset takes the alert back (#141, "The server" in `decisions/server.md`).
- **ALPN chooses the protocol, never the first bytes.**
  The server offers `h2` and then `http/1.1`, and a connection whose handshake chose `h2` goes to `h2.rs` with what it has read, its bytes through the layer both ways; RFC 9113 (3.2) has HTTP/2 over TLS chosen by ALPN alone, so the preface's test of the first bytes is for cleartext listeners only.
  Over HTTP/2, close_notify goes after the last GOAWAY, before the server shuts its side, and is left out while bytes wait for the socket (#145, "HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`).
- **One server, several listeners.**
  `App::serve(vec![Listen::plain(..), Listen::tls(..)])` serves cleartext and TLS from one set of workers, so a health check or a proxy may keep the first; every layer's `start` runs before any port is bound, so a mistake fails with nothing listening, and `Tls::from_pem_files` has already refused a wrong chain or key when it was built.
  `Request::is_secure` and `scheme` tell a handler which listener its request came to, for a redirect or a `Secure` cookie; a proxy in front that ends TLS says so in a header, such as `X-Forwarded-Proto`, which the application reads if it trusts the proxy.
- **`h2` over TLS is on by default, `h2` in cleartext off.**
  Decided by the user on 20 December 2026: a browser gets HTTP/2 with no setting, and `Tls::http2(false)` offers `http/1.1` alone on that port, while `ServerConfig::http2` (#36) stays off; over TLS the client asks for `h2` by ALPN and the server agrees, while in cleartext the first bytes choose for any client ("HTTP/2 in the server: prior knowledge (#36)" in `decisions/http2-server.md`).

**What bounds handshakes.**
A handshake costs the server an X25519 or P-256 key exchange and an ECDSA signature, about 2.1 ms of one core in a dev build (`notes/load.md`, "HTTPS: handshakes and kept-alive requests (#39)").
It runs on a worker, so `workers` bounds the handshakes being computed at once, and a flood of ClientHellos can take at most the workers' share of the cores, slowing other requests as a flood of requests would, with no state but a parked connection's few kilobytes until its `head_timeout`.
Nothing bounds how many handshakes one peer starts, and connections in all only by `max_connections`, as for cleartext ("Limits on connections, bodies and waiting requests (#63)" in `decisions/limits.md`); a firewall or a proxy that limits connections by address is the remedy, as for any flood.
A ClientHello is at most 64 KiB (`kera-tls`), and application data is read out of the layer as each read is fed, so a peer can't make the layer hold more than a record.

**What HTTP/2 over TLS costs (#95).**
At O3 the server spent 27 to 29 µs of processor time on a `/health` request over HTTP/2 and TLS, against 18 to 19 µs over HTTP/2 in cleartext and 26 to 28 µs over HTTP/1.1 and TLS, so TLS adds about 9 µs a request whichever protocol it carries (`notes/load.md`, "HTTPS over HTTP/2 (#95)").
`keratine-tls/bench:load` measures it with `kera-h2`'s client over `kera-tls`'s stream, in the same loop as `keratine-core/bench:load`, and runs HTTP/2 in cleartext beside it, so that both meet the same load on a shared machine.
It offers `h2` alone by ALPN and counts a connection on which the server chose nothing as failed, since falling back to HTTP/1.1 would report that protocol's rate under HTTP/2's name; h2load, which would have measured with another client's TLS, wasn't installed, as for #36.

Left out, as the issue asked: reloading a certificate without a restart, several certificates chosen by `server_name`, client certificates, ACME, and redirecting cleartext to HTTPS, which is a `before` filter that the application writes; a proxy in front is still the place for those, for TLS 1.2 and RSA certificates, which `kera-tls` doesn't serve, and for large uploads from many clients to a route that takes its body whole.

Tests: `keratine-tls/src/tests.rs` serves the same app in cleartext and over TLS on the loopback with a certificate made by OpenSSL, and checks `keratine-client` over HTTP/1.1 and over HTTP/2 chosen by ALPN with four requests at once on one connection, bodies of 300,000 bytes both ways, `kera-tls`'s client offering no protocol, `http/1.1` alone, and both against `Tls::http2(false)`, close_notify after `Connection: close` and after the client's own, four clients that stall in the handshake against two workers while another is served, cleartext sent to the TLS port, clients that close halfway through a ClientHello and through a request, and a wrong chain, key or path.
A missing close_notify, planted in `Link::close`, failed four of them.
`keratine-tls/src/tests_refused.rs` (#141) has clients that write 16 MiB behind cleartext, or behind a record that doesn't open, over HTTP/1.1 and HTTP/2, with no write failing, and then read the alert and the server's end; clients that go on sending, which are let go at `head_timeout` or, over HTTP/2, after a second; and connections that count against `max_connections` and don't hold up `stop` as they linger.
All of them failed before #141, and so, in two runs of three, did an alert behind an HTTP/2 response that waits for the socket; one that comes while a worker writes, which a hundred connections with twenty requests each meet, failed when the connection was closed in that case, as it was before.
Over HTTP/2 a client of `tests_refused.rs` that needs its frames read before it goes on sends a PING behind them and waits for the acknowledgement, not for the server's first byte (#174).
That byte says nothing of the frames, since ALPN has chosen HTTP/2 as the handshake ends and the server sends its SETTINGS then, before it has read any; the test that has a refused connection give its bodies' room back (#144) took it for the sign that a request's head had been read and its room taken, and failed in 39 runs of 400 at a load average of 41 to 46, where it now fails in none.
The test of an alert behind an HTTP/2 response that waits, `an_alert_over_http2_goes_behind_the_bytes_that_waited`, slept for 200 ms after its request and then sent the record that doesn't open; it failed once on 26 December 2026, and in 40 runs of 96 with 24 at once and 10 busy loops beside them on one processor (#217).
Every one of them had 49 bytes before the alert, the server's SETTINGS, their acknowledgement and its WINDOW_UPDATE, since no worker had answered by then: the records open in the order of their numbers alone, so the alert had overtaken nothing, and the server was right.
It now waits for the response's first bytes, before which the server has sealed all of it, and failed in none of the same 96.
The same test had let its bug through: with 16 MiB to send, the server reads no more until 256 KiB are left, which often go at once, and an alert planted in front of what waits passed 20 quiet runs of 20.
So the response has 256 KiB now, over small socket buffers, and the client reads no more until `/proc/net/tcp` says that the server has taken the record, ten times over; that alert, and the close with no alert that the server had before #141, each failed 20 quiet runs of 20 and 48 of 48 under the load.
`keratine-tls/src/tests_key_update.rs` has a client of its own that sends KeyUpdate requests until the server stops reading, since `kera-tls`'s client sends none: with two such clients against two workers another is answered within a second over either protocol, and one of the two that then reads finds an answer to each of its requests, in order, and is served; over HTTP/1.1 it failed before #123.
Over HTTP/2 it passes without #123's fix, since no worker was held there; it fails when `Pieces::write_to` finishes in blocking mode what the socket doesn't take, which is the same mistake in HTTP/2's own writer.
Each request costs both sides new keys, and with Linux's own buffer sizes it took about 200,000 from each client to stop the server, and all but about 4 of the 61 seconds of processor time of the whole test; so the test makes the sockets' buffers small, and 7,000 to 8,000 are enough over HTTP/1.1 and about 18,000 over HTTP/2, where the server reads until 256 KiB of answers wait (#142).
The client's own buffers alone, at 64 KiB, left it at about 110,000, so the server's are set too, on its listener, which the test finds among its process's descriptors by its port, since an accepted socket takes over the listener's sizes; a setting of `ServerConfig` for the sake of a test was not added.
`keratine-core`'s `a_handshake_ends_when_its_flight_waits_for_the_client_and_holds_no_worker` puts a layer whose flight is 16 MiB on a server with one worker, which answers another client meanwhile, ends the handshake once the flight is read, and closes one that is never read at `head_timeout`; it failed before too.
`example-todo`'s `serves_the_api_over_https_to_keratine_client` creates and lists todos over HTTPS through `keratine-client`, and every cleartext test of `keratine-core` passes unchanged.
