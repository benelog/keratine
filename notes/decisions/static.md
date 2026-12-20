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
  `Files` sorts its entries by path and finds one by binary search, and a path that the build didn't write, `..` and all, finds nothing: there is no file system underneath to climb.
- **A byte string, as til wrote it.**
  Printable ASCII stays as it is and every other byte is `\xNN`, as `third_party/write-out-bytes.py` writes them, so a stylesheet stays readable in the generated source; til measured a crate of 130 KB of literals, the largest file 51 KB, compiling and proving in seconds.
- **The `ETag` is the SHA-256 that the build computed.**
  The bytes never change while the program runs, so the tool hashes each file with `kera-sha` and writes the digest beside it, and `keratine-static` sends it as a strong tag, `"` and 64 hex digits.
  A hash computed at startup was rejected as work that every start repeats for the same answer; a hash of the program's build time was rejected since it changes every file's tag at every release.
  The whole digest is sent: 64 bytes a response cost less than an argument about how many bits are enough.
- **`If-None-Match` is compared weakly, as RFC 9110 (13.1.2) says.**
  `"x"`, `W/"x"` and `*` each give a 304 with the `ETag` and no body, so a client that got the file as gzip through `keratine-gzip`, which weakens the tag, still revalidates; the list is read as RFC 9110's grammar of entity tags (8.8.3), so a comma inside a tag is not a separator, and a field that stops following it matches nothing from there on, which costs at worst a whole 200.
- **No `Last-Modified`, no `Cache-Control`, no `Range`, no directory index.**
  A file in a Bazel sandbox has no date that means anything, and the `ETag` already validates.
  A default `Cache-Control` was left out: a long `max-age` would keep a stale stylesheet after a release, since the names don't change with the content, and without one a browser revalidates and gets a 304, which is what the tag is for; a route that wants one maps the result, as `keratine-web`'s skill shows.
  A `Range` gets the whole file in a 200, which RFC 9110 (14.2) allows, as every other response of core does.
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
