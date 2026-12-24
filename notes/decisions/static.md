# Decisions: static files

One part of the decisions; `notes/decisions.md` lists the others.

## Static files built in: `kera-embed` and `keratine-static` (#52)

Rattle has no `include_bytes!`, so a program couldn't carry its stylesheet, its scripts or its icons.
The skill's advice was a route that read the file with `std::fs`, which means shipping a directory beside the executable and finding it at run time, and under `bazel run` the working directory is the runfiles tree, where the files aren't.
[til](https://github.com/benelog/til/tree/64c580b/tools/embed) wanted one executable that carries everything, as its Go version had with `embed.FS`, and built the step itself: a Rattle program that writes files into a crate's root as byte strings, a `genrule` that runs it, and a handler over the table.
Keratine takes that step, settled on the points below.

- **Two crates: the rule in `kera-embed`, the handler in `keratine-static`.**
  Building files into a program is general, so the rule, the tool that it runs and the two types that the generated crate returns, `Files` and `Embedded`, are a `kera-*` crate that a program with no web tier can take.
  The handler takes core's `Request` and `Response`, so it is a `keratine-*` crate, as `keratine-gzip` is (`gzip.md`, "Compression where no proxy compresses: `keratine-gzip` (#53)"), and for the same reasons: a program behind a proxy that serves its files builds and proves none of it, and core gains no dependency.
  `app.files("/static/*", files)` on core's `App` was rejected for that dependency; `files.serve(req)` in a route that the application registers costs one line more and shows the route like every other.
- **A macro over a glob, not a list of labels.**
  `embedded_files(name, srcs, strip_prefix)` takes files of its own package, usually `glob(["static/**"])`, and a file's path is its path in the package with `strip_prefix` taken off.
  til named each file in its `BUILD.bazel`, since a `genrule`'s command is built from labels, so a new file needed a new line; a macro sees the glob's paths as strings and builds the command from them.
  A label of another package is refused, since the macro has no path in the package to find it by.
- **The tool is a source of the `genrule`, not a tool,** as `template_sources` does with the template compiler: as a tool, Bazel would build it in the exec configuration and prove the standard library again there (`template.md`, "Templates: `kera-template`").
- **A path that a URL names as it is.**
  A path has only letters, digits and `- . _ ~ /` (RFC 3986's unreserved characters and the slash), and no empty, `.` or `..` segment, and both the macro and the tool stop the build on any other.
  So a file is reached by the URL that shows its name, the generated source needs no escaping in its string literals, and no table entry looks like a path that climbs.
- **The constants are private, and a function hands out the table.**
  `skills/rattle-coding/SKILL.md` records that another crate's static with a pointer can't be read in a proof, so each file is a private `const FILE_n: &[u8]`, and `files()` builds a `Files` over them at each call; it copies no bytes.
  Since #159 a response copies none either: it points to the file, its gzip copy or the range of either that it sends (`server.md`, "A response's body (#159)").
  `Files` sorts its entries by path and finds one by binary search, and a path that the build didn't write, `..` and all, finds nothing: there is no file system underneath to climb.
- **A byte string, as til wrote it.**
  Printable ASCII stays as it is and every other byte is `\xNN`, as `third_party/write-out-bytes.py` writes them, so a stylesheet stays readable in the generated source; til measured a crate of 130 KB of literals, the largest file 51 KB, compiling and proving in seconds.
- **The `ETag` is the SHA-256 that the build computed.**
  The bytes never change while the program runs, so the tool hashes each file with `kera-sha` and writes the digest beside it, and `keratine-static` sends it as a strong tag, `"` and 64 hex digits.
  A hash computed at startup was rejected as work that every start repeats for the same answer; a hash of the program's build time was rejected since it changes every file's tag at every release.
  The whole digest is sent: 64 bytes a response cost less than an argument about how many bits are enough.
- **`If-None-Match` is compared weakly, as RFC 9110 (13.1.2) says.**
  `"x"`, `W/"x"` and `*` each give a 304 with the `ETag` and no body, so a client that got the file as gzip through `keratine-gzip`, which weakens the tag, still revalidates; the list is read as RFC 9110's grammar of entity tags (8.8.3), so a comma inside a tag is not a separator, and a field that stops following it matches nothing from there on, which costs at worst a whole 200.
- **No `Last-Modified`, no `Cache-Control`, no directory index.**
  A file in a Bazel sandbox has no date that means anything, and the `ETag` already validates.
  A default `Cache-Control` was left out: a long `max-age` would keep a stale stylesheet after a release, since the names don't change with the content, and without one a browser revalidates and gets a 304, which is what the tag is for; a route that wants one maps the result, as `keratine-web`'s skill shows.
  A `Range` got the whole file in a 200 at first, which RFC 9110 (14.2) allows, until "Byte ranges (#86)" below.
- **The type comes from a table by extension, which an application adds to.**
  `with_type("glb", "model/gltf-binary")` adds a type or replaces the table's, case aside; any extension that neither knows is `application/octet-stream`, which `example-todo`'s `X-Content-Type-Options: nosniff` keeps a browser from guessing at.
  The table has til's types, `.webmanifest` as `application/manifest+json` among them, and the common ones for fonts, images, audio, video and WebAssembly.
  Guessing from the bytes was rejected: the extension is the author's statement, and a table is code that a reader can check.
- **No directory read at run time, even in development.**
  Offering one would bring back what the issue removes: finding the directory from the working directory, refusing paths that climb, and a second path through the code whose answers differ from the built one.
  A change to a file is a rebuild, which for the generated crate alone takes seconds.
- **gzip copies came later, from the build (#73).**
  til kept a gzip copy of each file that shrinks, made at startup; here the first version left compression to `keratine-gzip`'s filter, on each request, and "gzip copies made at build time (#73)" below replaced that for files.

`example-todo` serves its stylesheet, which was inline in its page's template, from `static/style.css` this way.

## gzip copies made at build time (#73)

#57 timed `example-todo`'s `GET /static/style.css`, 1,497 bytes, at O3: serving it took 1.7 µs and `keratine-gzip`'s filter compressed it again on every request, in 79 µs, for bytes that never change while the program runs.
So the copies are made once, where the bytes are made.

- **The embedding tool compresses, when asked: `embedded_files(..., gzip = True)`.**
  `kera_embed_tool --gzip` compresses each file with `kera_gzip::gzip`, and where the copy is shorter than the file it writes it beside the file as `const GZIP_n`, with the SHA-256 of the copy, and the entry gets `.with_gzip(GZIP_n, "...")`; `Embedded::gzip()` returns it as a `Gzipped`, with `bytes()` and `sha256()`.
  The build then pays once per change of a file, in a tool that already reads every byte, and a request pays nothing: the copy is a constant of the program, and no table or cache is filled at run time.
  A cache in the filter, keyed by the `ETag`, was rejected: the first request for each file still compresses, the filter would need shared and bounded state behind a lock that every worker takes, and it would have to trust that a strong tag names the same bytes, which holds for this crate's tags and not for every handler's.
  A Bazel rule of its own beside `embedded_files`, writing `.gz` files, was rejected: Rattle has no `include_bytes!`, so the copies would still have to go through the tool into the crate, and two rules over one glob would have to agree on paths.
  A copy made at startup, as til did, was rejected for the same reason as a hash at startup ("The `ETag` is the SHA-256 that the build computed" above): every start repeats it for the same answer.
- **It is asked for, not done for every embedded file.**
  `kera-embed` is general, and a program that embeds data for itself, or a web program whose proxy compresses, would carry copies that it never sends; with `gzip = False`, the default, the generated crate is what it was.
  The tool needs `kera-gzip` either way, which is a `kera-*` crate over std, so `kera-embed` still depends on nothing outside std and the `kera-*` crates.
- **A copy is kept if it is shorter, whatever the type.**
  The filter's `compressible` and `MIN_SIZE` save compressing at run time what doesn't pay; at build time nothing is spent per request, so the test is the one that the filter makes last, that the gzip is smaller.
  A PNG or a font, already compressed, comes out longer as gzip, with its 18 bytes of header and trailer, and gets no copy; a file of a few hundred bytes of text that shrinks gets one.
  The tool can't use the type table anyway, since `keratine-static` reads it, with the application's `with_type`, at run time.
- **`keratine-static` sends the copy, and takes `keratine-gzip` for it.**
  A request whose `Accept-Encoding` takes gzip, as `keratine_gzip::accepts_gzip` reads it (RFC 9110, 12.5.3: `gzip;q=0` refuses it, and `x-gzip` and `*` count), gets the copy's bytes with `Content-Encoding: gzip`.
  `keratine-static` depends on `keratine-gzip` for that one function rather than read `Accept-Encoding` a second way; the cost is that a program with static files links `kera-gzip`, which it doesn't call unless it adds the filter.
  Moving `accepts_gzip` into core's `Request` was the other way, and was left alone: core has no other use for it, and `keratine-gzip` keeps the one reading.
- **The copy has a strong `ETag` of its own: the SHA-256 of its bytes.**
  A strong validator names one sequence of bytes (RFC 9110, 8.8.1), and the copy is other bytes than the file, so it gets another tag, `keratine_static::gzip_etag`; both are strong, since neither changes while the program runs and `kera-gzip` writes the same bytes for the same input every time.
  The filter's way, the file's tag made weak, was rejected here: a weak tag says the representations may differ in bytes, which a tag of the copy's own bytes doesn't need to say, and a later `Range` over the copy would need a strong one.
  `If-None-Match` is compared with the tag of the representation that the request selects: a client that takes gzip and sends the copy's tag gets a 304, and one that sends the file's tag gets the copy in a 200, since it holds the other representation.
  A client that had the weak tag from the filter before this change gets one 200 and the new tag.
- **Every response for a file with a copy says `Vary: Accept-Encoding`, 304s too.**
  The same URL is sent both ways, so a cache must not give the copy to a client that didn't ask for it; RFC 9110 (15.4.5) asks a 304 for the `Vary` that its 200 would have had.
  A file with no copy goes the same way to every client, so its responses don't say it; `keratine-gzip`'s filter, if the application has it, still adds `Vary` to every response, and finds it already there on these.
  A 304 of the copy has no `Content-Encoding`, as it has no body.
- **The filter needs no change.**
  It leaves a response with `Content-Encoding` alone, so it passes the copy on, and it still compresses what a handler makes, as it did; a test puts both together and finds the copy's bytes and its strong tag in the response.
  A file that doesn't shrink, sent to a client that takes gzip, is still offered to the filter, which compresses it if it is text of 512 bytes or more and then sends it as it is, since the gzip is no smaller; such text is rare, and marking the response so that the filter skips it would need a field that HTTP doesn't have (`Content-Encoding: identity` is not one that a server sends).
- **What it costs is the copy's bytes in the program.**
  `example-todo`'s stylesheet of 1,497 bytes has a copy of 667, the same bytes as the filter wrote, and the O3 executable grew by 4,496 bytes, the copy's literal and the code that sends it; at O3, 3,000 compressed requests by `curl` took 7% longer than 3,000 plain ones, against 56% before, and a profile found no sample in `kera_gzip` (`notes/load.md`, "Static files sent as the build's gzip copies (#73)").

How it is checked: `kera-embed/check` builds its files with and without `gzip = True` and finds a copy only of the file that shrinks, equal to `kera_gzip::gzip` of the file; `keratine-static`'s tests send the copy, its tag, its 304s and its `Vary` for each way of writing `Accept-Encoding`, and `//keratine-static:gunzip_test` runs `gunzip` on the body that a client gets and compares it with the file.

## Byte ranges (#86)

A client that resumes a download, or a browser that seeks in an audio or video file, sends `Range`, and got the whole file every time.
RFC 9110 (14) defines `Range`, `206 Partial Content`, `Content-Range`, `If-Range` and `416 Range Not Satisfiable`, and `keratine-static` now answers them, for GET, as below.

- **One range is a 206, none is a 416, and anything else is the whole file in a 200.**
  `byte_range(value, length)` reads the field as RFC 9110's `ranges-specifier` (14.1.1) with the unit `bytes`, case aside, and says `Part`, `Unsatisfiable` or `Whole`.
  One satisfiable range, of an int-range such as `bytes=0-499`, an open-ended one such as `bytes=9500-`, or a suffix such as `bytes=-500` (14.1.2), is a 206 with `Content-Range: bytes FIRST-LAST/LENGTH` and those bytes.
  A list in which no range has a byte of the representation, such as `bytes=3-` of a file of 3 bytes or `bytes=-0`, is a 416 with `Content-Range: bytes */LENGTH` (14.4) and no body.
  A list in which only one range is satisfiable is answered with that one, as the RFC says a 206 holds the satisfiable ranges.
  200s and 206s say `Accept-Ranges: bytes` (14.3), so a client knows before it asks.
- **Several ranges get the whole file, not `multipart/byteranges`.**
  RFC 9110 (14.2) lets a server ignore `Range`, and a multipart answer would need a boundary, a head for each part and a length summed over them, for clients that are rare: a resumed download and a seeking player each ask for one range.
  The whole file is at most the bytes that a 200 sends anyway, and it is in memory, so the cost of ignoring several ranges is bounded by the file; coalescing ranges that touch into one was left out for the same reason.
- **A field that doesn't follow the grammar is ignored, and nothing panics.**
  Every byte of `Range` and `If-Range` comes from a client, so `byte_range` returns `Whole` for another unit, a missing `=`, a range with no `-`, a byte that isn't a digit, a last position before its first (14.1.1 calls that invalid), and a list with no range at all, and the client gets a 200.
  Two `Range` fields are ignored too, since `Range` is no list and two fields are no valid one.
  A position too long for a `u64` counts as `u64::MAX`, which leaves each answer as the true number would: a first position past the end, a last position clamped to the end, a suffix that takes the whole file.
  Reading is one pass with no allocation, so a long list of small ranges, the attack of RFC 9110 (17.15), costs a scan of a field that the server's limit on heads already bounds, and then a whole 200.
  A HEAD's `Range` is ignored, as RFC 9110 (14.2) asks, since ranges are defined for GET alone.
- **A range is over the bytes that are sent: the gzip copy's, when it is sent.**
  RFC 9110 (14.1.2) counts a range in the selected representation's bytes, and a client that takes gzip selects the copy (`gzip.md`, "gzip copies made at build time (#73)"), so its 206 has the copy's bytes with `Content-Encoding: gzip`, the copy's strong `ETag`, and `Content-Range` over the copy's length, and its 416 names that length.
  So a download resumed with the same `Accept-Encoding` gets the rest of the same bytes, and its `If-Range` with the copy's tag holds.
  Ignoring `Accept-Encoding` when `Range` is present, to give ranges of the file alone, was rejected: the same URL would then send the copy whole and the file in parts, under two tags, and a client that resumed the copy with a range would get the file's bytes after the copy's.
  The 416 of a copy has no `Content-Encoding`, as its 304 has none, since it has no body to decode.
- **`If-Range` holds only for the strong tag of the representation that is sent.**
  RFC 9110 (13.1.5) compares it strongly, so `W/"..."` never holds, and the tag compared is the copy's for a client that takes gzip and the file's for one that doesn't: a client that resumes with the tag of the other representation gets the whole one that it now selects, in a 200.
  A date never holds, since no file has a `Last-Modified` for it to be compared with (13.1.5 asks a date to be compared with one); a client that saved a date gets the whole file, which is what an `If-Range` that fails sends.
  An `If-Range` that doesn't hold sends the whole file even when the range would have been a 416, since the `Range` is then ignored; two `If-Range` fields don't hold.
  `If-None-Match` is read first, as RFC 9110 (13.2.2) orders the preconditions, so a client that has the file gets its 304 whatever `Range` it sends.
- **An empty file's suffix range gets the empty file in a 200.**
  RFC 9110 (14.1.2) calls `bytes=-1` satisfiable for a representation of no bytes, but a 206's `Content-Range` names a first and a last byte and can't say none, so the whole, empty, file goes; `bytes=0-` of it is a 416.
- **The status line of a 416 has no reason phrase.**
  `keratine-core`'s `Status::reason` has none for 416, so HTTP/1.1 writes `416 ` and nothing after it, which RFC 9112 (4) allows, since a client reads the code alone; `keratine-static` uses `Status(206)` and `Status(416)` as `keratine-gzip` uses `Status(206)`, and core gained no constant for them.
- **`keratine-gzip`'s filter passes a 206 on.**
  It leaves a 206, and any response with `Content-Range`, alone (`gzip.md`, "A range is of the bytes sent"), so a range of a file with no copy goes out as the file's bytes with no `Content-Encoding`, which the 206 itself says.
  When the filter compresses a whole 200 of such a file, the response still says `Accept-Ranges: bytes`, and its tag is weak; an `If-Range` with that tag never holds, so a client that resumes with it gets the whole response again, and one that sends `Range` alone gets a 206 of the file's bytes, which says that it is not gzip.

How it is checked: `keratine-static`'s tests answer a range, an open-ended and a suffix range, several, ranges past the end with a 416, fields that don't follow the grammar, `If-Range` with the tag and with every other validator, `If-None-Match` before `Range`, a HEAD, a range of the copy and of the file with the copy's and the file's tags, and a 206 through `keratine-gzip`'s filter; `byte_range` is read over the examples of RFC 9110 (14.1.2) and at the edges, an empty representation and positions too long for a `u64`.

## Files over 65,536 bytes (#164)

Rattle refuses to prove a string, a constant or a static with an array of over 65,536 scalars, or of over 10,000 other elements (`compiler/proving/proof-terms/README.md`, "Constants and statics").
A larger file stopped the build of the crate that `embedded_files` wrote with `error: no proof can be generated yet for so long a string, constant or static`, under megabytes of output, and nothing in it named the file.

The first answer, below, was to refuse such a file; "Large files in pieces (#173)" replaced it, and the limit that it left is of another kind.

- **The tool stopped on such a file, and named each one with its size.**
  It reads every byte already, so it knows the size, which a Bazel macro can't, and it stops before the compiler starts, in under a second.
- **`proved = False` lifts the limit.**
  The macro gives the tool no limit when that is among the arguments for its `rattle_library`, since an unproved build has none.
  A `select()` for `proved` is taken as proved: a macro can't see what it gives, and the message is better than the compiler's error if it gives `True`.

Whether a larger file can be embedded at all was looked at, with files of random bytes, on 8 cores, `--local_resources=cpu=2` and other builds beside them.
It can, in either of two ways, and `Embedded::bytes()` and `Response` need no change for them, since both give one `&'static [u8]`.
The limit is on each array, not on the bytes that a static holds (`is_too_long` in `compiler/proving/goals/src/mentions.rt`).

- **A static of pieces, read flat.**
  `static F: [[u8; 65536]; 17] = [*b"...", ...]`, with zeros after the file's end, and `F.as_flattened().get(..1060921)` give the whole file as it lies in the executable, with no copy.
  A file of 1,060,921 bytes proved this way with no answer, and so did a program above it that printed the file's SHA-256, which was the one that `sha256sum` gave; the executable had 1.3 MB.
  The crate's theorem took 5.2 GB of memory at its peak and the build 47 seconds, or 158 when the machine was busier.
  With 4,194,305 bytes the theorem had passed 11 GB after 98 seconds, and was stopped, since the machine had no more memory to give.
- **Constants of 65,536 bytes, joined when they are first asked for.**
  A `OnceLock` holds a `Vec` that is filled from the pieces and `leak`ed.
  1 MiB in 16 constants proved with no answer, in 22 to 68 seconds with 2.3 GB at the peak, but the program was not run; it would hold the file twice, once in the executable and once on the heap.
- **For comparison, a file of 65,536 bytes** through `embedded_files` took 0.8 GB and about 20 seconds.

The first way is the one that was taken up, since it copies nothing.

## Large files in pieces (#173)

`embedded_files` refused a file of over 65,536 bytes, so an ordinary bundle of JavaScript, a font or a photograph needed a second server.
Now the tool writes one, and a gzip copy that is as long, as a static of pieces of 65,536 bytes, the last with zeros after the file's end, and `files()` reads it as `&FILE_0.as_flattened()[..LENGTH]`.
A file that fits in one byte string is written as it was, and `Embedded`, the `ETag`, ranges and `keratine-static` didn't change, since they see one `&'static [u8]` either way.
The slice is an index, not a `get(..)` with an empty slice where it fails: the tool wrote both numbers, so a wrong one is a bug in it, and it should stop the program when it starts and not send an empty file.

- **What stays is a limit on the memory of the proof, `max_bytes`, for all the files of a crate and their copies together.**
  One theorem proves the crate, and what it takes grows with the bytes in it, however they are divided: two files of 524,000 bytes took about what one of 1,048,000 did.
  So a limit on each file would say nothing about a crate with several, and a limit on both would be two numbers for one cost.
  The gzip copies count, since they are bytes of the same theorem.
  Small files count too, so a crate of many small files with over 524,288 bytes together, which was built before, is refused until it says `max_bytes`; eight files of 65,536 bytes and just under took 1.28 GB, less than one file of their sum but well over a small crate.
- **The default is 524,288 bytes, and the caller raises it.**
  Rattle's rules reckon with 4.4 GB for the theorem of a crate of 3,000 lines, and reserve four fifths of that from Bazel, which hands out two thirds of the machine's memory.
  At 512 KiB the most that was seen is 2.9 GB, so a crate at the default runs wherever the other proofs do, beside as many of them as Bazel starts.
  At 1 MiB it is 5.2 GB, more than is reserved, and on a laptop or a CI machine with 8 or 16 GB, where Bazel runs two or three proofs at once, the end may be a process that the kernel kills, with nothing that names the file.
  A default of 1 MiB was rejected for that: a build that stops in a second, with the sizes and `max_bytes` in its message, costs one line in `BUILD.bazel`, once.
  There is no limit on `max_bytes` itself, since the caller knows the machine.
- **Above the default, the macro reserves the memory.**
  It sets `proof_megabytes` to 5,200 for each MiB of `max_bytes`, so that Bazel starts less beside the proof, unless the caller gives a number.
  A macro sees no file's size, so it goes by `max_bytes`, which is a reason to raise it only as far as the files need.
  The macro doesn't do so for the programs above the crate, whose verdicts read it too; those stayed under the 5 GB that the rules reckon with.
- **`proved = False` lifts the limit,** as before, and the pieces are written the same way.
- **Pieces of 4,096 bytes instead were tried,** in case shorter arrays took less: 5.26 GB for the 1,048,000 bytes, so nothing is gained.

Measured on 24 December 2026, with files of random bytes, `--threads 12` as the rules give it, on 8 cores at a load average of 5 to 35 from other builds.
The peak is the theorem's process, its swapped pages included, sampled as it ran.
It differed between runs of the same crate by almost twice, so the highest is what counts, and a size with one run may have a higher one.

| The files of the crate | Runs | The theorem's peak | Its time |
|---|---|---|---|
| 131,000 bytes | 1 | 0.90 GB | 18 s |
| 262,000 bytes | 1 | 1.19 GB | 30 s |
| 524,000 bytes | 7 | 1.76 to 1.78 GB in six, 2.94 in one | 18 to 75 s |
| two of 262,000 bytes | 1 | 1.64 GB | 38 s |
| eight of 65,536 bytes and just under | 1 | 1.28 GB | 15 s |
| 786,000 bytes | 1 | 2.31 GB | 42 s |
| 917,000 bytes | 1 | 4.59 GB | 38 s |
| 983,000 bytes | 1 | 2.74 GB | 41 s |
| 1,048,000 bytes | 6 | 2.98 to 5.20 GB | 32 to 84 s |
| two of 524,000 bytes | 6 | 2.88 to 4.12 GB | 39 to 108 s |
| 1,048,576 bytes, a whole MiB | 1 | 5.12 GB | 39 s |
| 1,572,000 bytes | 1 | 7.46 GB | 47 s |

More than that wasn't measured here; #164 stopped a proof of 4 MiB that had passed 11 GB, and 5.2 GB for each MiB would make it about 21 GB, which is extrapolated.
The other steps of the crate stayed under 1.5 GB at 1 MiB.
The verdict of a program that prints the digest of the file of 1 MiB took 3.5 GB, and of one over two such crates, with 2 MiB together, 4.7 GB, in one run each, so dividing files over crates makes each theorem smaller and not the verdict; both programs printed the digests that `sha256sum` gave.

How it is checked: `kera-embed/check` embeds, each in a proved crate and with its copy, a file of 65,536 bytes and one of 140,000, whose copy has over 65,536 too, and compares their digests with `sha256sum`'s and the copies with `kera_gzip::gzip`'s; it builds the longer one with `proved = False` over a `max_bytes` that it passes.
`kera-embed/tool`'s tests read the pieces that it writes, and the refusal with the names and the sizes.
The crates of 1 MiB were made by hand and are in no test.
