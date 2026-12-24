# Decisions: compression

One part of the decisions; `notes/decisions.md` lists the others.

## gzip: `kera-gzip` (#51)

`kera-gzip` compresses: `gzip(&[u8]) -> Vec<u8>` gives one RFC 1952 member, `deflate` the raw RFC 1951 stream inside it, and `crc32` the checksum that ends it.
It came from [til](https://github.com/benelog/til/tree/64c580b/gzip), where it was `til_gzip`, since Cloud Run's front end doesn't compress what a container answers and nothing stood in front of it that would.
It is general code over std alone, so it is a `kera-*` crate, and a program that is not a Keratine one can take it; a gzip filter for the server (#53) calls `gzip` on a response's body.
Its code moved unchanged but for a line of its documentation, about 900 lines of the dialect, with 750 of tests to which a test of zlib's streams was added, and Rattle proves it memory safe with no module left out and no contract.

### What it took from zlib

- **LZ77 over a 32 KiB window, with hash chains,** after zlib's `longest_match`: a hash of the next three bytes picks the chain, and each position links to the last earlier one with the same hash.
  The tables are sized to the input, 256 to 32,768 entries, since filling a large table costs more than compressing a short body.
- **Level 6's settings,** from zlib's `configuration_table`: a chain is followed for at most 128 links, and for a quarter of them once a match of 8 is in hand (`good_length`); a search stops at a match of 128 (`nice_length`); and a match shorter than 16 (`max_lazy`) is tried again one byte later, and loses to a longer one there, which goes out after a literal (lazy matching).
- **A match of three bytes more than 4,096 back is dropped,** as zlib's `TOO_FAR` does, since its distance code costs more than three literals.
- **A block ends after 16,384 literals and matches,** as zlib's `lit_bufsize` makes it at the default memory level.
- **Each block is the smallest of stored, fixed and dynamic Huffman,** counted in bits before any is written, as zlib's `_tr_flush_block` does.
- **Code lengths are limited as zlib limits them:** a Huffman tree is built, the leaves deeper than 15 bits (7 for the code-length code) come up to the limit, and for each unit of excess in the Kraft sum one leaf above the limit moves a level down; at least two symbols get a code, so every code is complete, which a strict inflater may require.
- **The header is the same each time:** no name, MTIME 0, XFL 0 and OS 255 (unknown), so the same input always gives the same bytes, and a compressed static file can be compared or cached by its bytes.

What it doesn't take: zlib's `deflate_fast` and the levels that use it, a streaming interface, the window that slides through one buffer (the input is one slice, so the matcher indexes it directly), and `Z_RLE` and the other strategies.

### What it gives

Measured on 20 December 2026 on the 8-core machine of `notes/load.md`, with `bazel run //kera-gzip/check -- OUT_DIR FILE...`, which writes each file's gzip and times it in CPU time.

- `htmx.min.js`, 50,917 bytes, comes out at 16,377, against 16,350 from GNU `gzip -6`, 16,387 from zlib 1.3.1 at level 6 (through Python, with gzip's 18 bytes of header and trailer counted) and 16,435 from Go's `compress/gzip`, which til measured.
- It took 4.7 to 5.1 ms of CPU time in a dev build and 4.1 to 7.7 ms at O3 (`check_o3`), on a machine with a load average near 40, against 3.2 ms for zlib at level 6; `notes/load.md` ("gzip: kera-gzip") has the runs.
- 385 files, the first 400 tracked by git in this repository (less the symbolic links), four executables from `/usr/bin` and 300,000 random bytes, 17,463,511 bytes in all, came out at 6,965,632 bytes, against 6,973,310 from GNU `gzip -6 -n`; `gunzip -c` gave every one of them back byte for byte.

In til, it was also checked against `gunzip` on 43 files and against Python's zlib on about 41,700 generated inputs, with no mismatch, by scripts that were not kept.
Here the check against another inflater is `check` and `gunzip`, which `kera-gzip/check/main.rs` describes, and the tests' own inflater reads three streams that zlib 1.3.1 wrote, so it is not checked only against the writer it tests.

### No inflater, for now

The crate only compresses.
A strict inflater is in the tests alone: it refuses whatever RFC 1951 doesn't allow and codes that aren't complete, and round-trips every block type, matches at distance 1 and 32,768, and every match length.

An inflater in the crate would let `keratine-client` send `Accept-Encoding` (`notes/decisions/client.md` leaves compression out of the first version), and would let a contract say `inflate(deflate(x)) == x`, the round trip that is worth proving.
It is left out because reading what a peer sends is another piece of work than writing: it has to return a `Result` on any bytes, and it needs a bound on what a small body may expand to, since a few kilobytes of DEFLATE can stand for gigabytes.
The tests' inflater was written to check this crate's output, reads a bit at a time and has no such bound, so it isn't moved out as it is.

### One level

There is one setting, zlib's level 6, and no `Level` parameter.
On `htmx.min.js`, zlib's level 1 gives 19,259 bytes in 1.2 ms and its level 9 16,355 bytes in 3.9 ms, so a faster level would cost about a fifth more bytes for a third of the time, and a better one would save 0.2%.
A filter that compresses each response is where a fast level would pay, and a level would be a struct of the four settings above; the fastest levels would also need zlib's `deflate_fast`, which inserts fewer positions into the chains and doesn't match lazily.
`keratine-gzip`'s filter (#53) now calls `gzip` per response, and on `example-todo`'s page with a thousand todos it took 2.3 ms of CPU time, twice the rest of the request, where zlib's level 6 takes 1.2 ms and its level 1 0.6 ms for 2.7% more bytes; on the same JSON, level 1 wrote 9% more (`notes/load.md`, "gzip filter: keratine-gzip").
So a fast level is worth an issue, but the speed-ups below come first: they would bring level 6 toward zlib's own time at no cost in bytes, and a fast level on a matcher twice as slow as zlib's would take about the time of zlib's level 6.
Until then there is still no `Level`, which only the filter would call and which it doesn't need to work.

### The CRC table, made once (#85)

`crc32` built its table of 256 entries at every call, eight shifts for each, so every `gzip` paid for it, and so does every dynamic response that `keratine-gzip` compresses.
The table is now a `static`, computed by the same function, made a `const fn`, when the crate is compiled: it is 1 KiB of the executable's read-only data, `kera_gzip::crc::TABLE` in `nm`, and the loop of `crc32` at O3 reads it with no other work per call.

- **The compiler computes it, and Rattle doesn't prove that run,** but the tests' CRCs of known inputs, from Greg Cook's catalogue and zlib, would fail on a wrong table, and so would every gzip that `gunzip` reads.
- **The rule needs `const_eval = True`.**
  Without it the theorem step refused the static (`skills/rattle-coding/SKILL.md`, "Lessons from Keratine's builds"); with it, the crate's steps wait for the codegen interfaces of std, its only dependency.
- **A table of 256 numbers written out was rejected,** since the short function that computes it is its definition and can be read; and **a table made on the first call**, behind a `OnceLock` or an atomic, was rejected, since every call would then test it, and the compiler's copy costs nothing at run time.

It was measured with `check_o3` and `check` built before and after the change and run in turns, twelve pairs at O3 twice and ten in a dev build, on the 8-core machine while three other sessions built; `notes/load.md` ("gzip CRC table: kera-gzip (#85)") has the runs.
Building the table cost about 0.9 µs a call at O3 and 3 µs in a dev build: `crc32` of 1.5 KB went from a median of 6.2 µs to 5.3 at a load average of 6.9 to 8.3, from 8.0 to 6.4 at one of 21 to 25, and from 9.9 µs to 6.7 in a dev build.
That is about 3% of a `gzip` of 1.5 KB at O3, which took 31 to 64 µs and whose spread hides it, and 5% in a dev build, where the median went from 64 µs to 61; at 64 KB, which takes 5 to 8 ms at O3, it is lost in both.
So the fixed cost that #53 saw on small bodies was mostly elsewhere.

### Later speed-ups

- `crc32` reads its table a byte at a time, and each byte waits for the load that the one before it needs, so it takes 3.5 ns a byte at O3, about 5 µs of a 1.5 KB `gzip`'s 33; slicing by 8 would take several bytes at a step.
- The matcher's two chain tables hold a `usize` per entry and are filled at each call: 32 KiB for a body of 1.5 KB and 512 KiB for one of 64 KB, where zlib's entries have 16 bits; positions as `u32`, or `u16` offsets in the window, would fill a half or a quarter.
- `write_block` builds the fixed code's 288 and 30 lengths as two `Vec`s for every block, to cost the fixed form, which could be a `static` as the CRC table is; and a block's tokens start in an empty `Vec` that grows by doubling.
- The matcher compares a byte at a time; comparing eight at a time, as a `u64`, would be faster on long matches.

Nothing in the crate is secret, so `tools/constant-time.sh` doesn't cover it.

## Compression where no proxy compresses: `keratine-gzip` (#53)

The server sends a body as the handler made it, and behind nginx or Caddy the proxy compresses.
Cloud Run's front end terminates TLS and doesn't compress what a container answers, so there an application compresses or sends everything in full.
[til](https://github.com/benelog/til/blob/64c580b/src/compress.rs), which runs there, wrote a filter of 60 lines over `after`, and `keratine-gzip` is that filter, moved with its tests, and settled on the points below.

- **A crate of its own, beside keratine-core.**
  Decided on 20 December 2026.
  Core already takes `kera-json` and `kera-log`, and could have taken `kera-gzip` and offered `app.compress()`, as it offers `app.log_requests()`.
  A crate of its own was taken, as `keratine-otel` is one, so that a program behind a proxy builds and proves none of it, and core takes only what the web tier itself needs; the cost is one more label.
  The filter needs nothing of core's but `after`, `Request` and `Response`, so core has no hook to add for it.
- **The name says what it is tied to.**
  It takes core's `Request` and `Response`, so it is a `keratine-*` crate and not a `kera-*` one, and it writes one coding, gzip, as `keratine-otel` names OpenTelemetry and `keratine-sqlite` names SQLite.
  `keratine-compress` was rejected, since it would promise codings that it doesn't have; brotli or zstd would be a crate beside it, tied to its own coder.
- **One call, and it is a filter.**
  `app.after(keratine_gzip::filter)` turns it on.
  The application's `after` filters run after those of its groups, in the order they were added (#156), so it goes last, after those that set headers or change a body; `example-todo` adds it in `main`, after `routes::build`.
  A function that adds the filter for the application, as `keratine_gzip::enable(&mut app)`, was rejected, since it would hide the filter's place in that order, which decides what it sees.
- **What is compressed is til's rule, with one more test.**
  The request's `Accept-Encoding` takes gzip, the response has no `Content-Encoding`, its status allows a body (not 1xx, 204 or 304) and is not 206, its body has at least 512 bytes, and its type is text, JSON, JavaScript, XML, a web manifest, XHTML or SVG.
  Added here: the gzip has to be smaller than the body, or the body goes as it is, so a body that doesn't shrink costs one compression and no bytes.
  A body that isn't in memory whole, for which `Response::body` gives `None`, goes as it is too, with its `Vary` (`responses.md`, "A body made as it is sent (#180)").
- **`Accept-Encoding` is read as RFC 9110 (12.5.3) writes it.**
  Every field of the name is one list, a weight of 0 with up to three zeros after the point refuses gzip, `x-gzip` counts as `gzip` (8.4.1.3), and `*` covers gzip when gzip isn't named.
  til read only the first field and knew neither `x-gzip` nor `*`; a weight that isn't a number counts as accepting, as it did in til.
- **Every response says `Vary: Accept-Encoding`.**
  It is added, not set, since a page may vary by `Cookie` too, and left out only when a `Vary` already names `Accept-Encoding` or `*`.
  A response that isn't compressed says it too, since the same URL may be compressed another time, and a cache must not hand gzip to a client that didn't ask for it.
- **Nothing is compressed twice.**
  A response with `Content-Encoding` is left alone, and a proxy in front follows the same rule, so one behind a proxy that compresses sends gzip that the proxy passes on.
  A handler that compresses ahead sets `Content-Encoding` itself, as `keratine-static` does when it sends the gzip copy that the build made of a file (`static.md`, "gzip copies made at build time (#73)"); `accepts_gzip`, `compressible` and `MIN_SIZE` are public for it.
- **A HEAD is compressed as its GET would be.**
  RFC 9110 (9.3.2) says that a server SHOULD send the same header fields for a HEAD as for a GET, and MAY leave out those whose value is known only while making the content.
  Core answers a HEAD with the GET route, whose body the server leaves out, so the filter compresses that body, and `Content-Length` and `Content-Encoding` are those of the GET: a client that sizes a download by its HEAD gets the size that the GET sends.
  Leaving a HEAD alone was rejected: it would save one compression, on a request that is rare and whose route has already made the whole body, and would give the fields of another representation than the GET's.
- **A range is of the bytes sent.**
  Core doesn't answer `Range`: it sends a 200 with the whole body, which RFC 9110 (14.2) allows a server to do, so a `Range` request gets the whole compressed body.
  A handler that answers a 206 itself sends a range of a representation that it chose, so the filter leaves a 206, and any response with `Content-Range`, alone; compressing a range would give bytes that are a range of nothing.
  Ranges over a compressed file, if static files (#52) answer them, are ranges of the gzip bytes, which `keratine-static` takes from the build's copy and marks with `Content-Encoding`.
- **A strong `ETag` becomes weak when the body is compressed.**
  A strong validator names one representation's bytes (RFC 9110, 8.8.1), and the gzip is other bytes of the same content, so `"x"` goes out as `W/"x"`, as nginx does.
  `If-None-Match` compares weakly (13.1.2), so a client that holds either form still gets a 304 from a handler that compares as the RFC says; a 304 has no body and keeps its `ETag` as the handler wrote it.
  Apache's way, a suffix such as `"x-gzip"`, was rejected, since every `If-None-Match` then needs the suffix taken off before it can match, and a server that forgets gets no 304s.
- **No settings.**
  The size and the types are constants, as in til, and the level is `kera-gzip`'s one; a setting can come when an application needs one.

What it costs is in `notes/load.md` ("gzip filter: keratine-gzip"): about 0.25 ms of CPU time for `example-todo`'s page with three todos, and 2.3 ms for its page with a thousand, 155,803 bytes that go out as 5,245.
