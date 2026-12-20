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

### Later speed-ups

- `crc32` builds its table of 256 entries at each call, one byte at a time; a table made once in a `const`, or slicing by 8, would be faster.
- The matcher compares a byte at a time; comparing eight at a time, as a `u64`, would be faster on long matches.

Nothing in the crate is secret, so `tools/constant-time.sh` doesn't cover it.
