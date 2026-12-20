# Decisions: static files

One part of the decisions; `notes/decisions.md` lists the others.

## Static files built in: `kera-embed` and `keratine-static` (#52)

Rattle has no `include_bytes!`, so a program couldn't carry its stylesheet, its scripts or its icons.
The skill's advice was a route that read the file with `std::fs`, which means shipping a directory beside the executable and finding it at run time, and under `bazel run` the working directory is the runfiles tree, where the files aren't.
[til](https://github.com/benelog/til/tree/64c580b/tools/embed) wanted one executable that carries everything, as its Go version had with `embed.FS`, and built the step itself: a Rattle program that writes files into a crate's root as byte strings, a `genrule` that runs it, and a handler over the table.
Keratine takes that step, settled on the points below.

- **Two crates: the rule in `kera-embed`, the handler in `keratine-static`.**
  Building files into a program is general, so the rule, the tool that it runs and the two types that the generated crate returns, `Files` and `Embedded`, are a `kera-*` crate that a program with no web tier can take.
  The handler takes core's `Request` and `Response`, so it is a `keratine-*` crate, as `keratine-gzip` is (`server.md`, "Compression where no proxy compresses: `keratine-gzip` (#53)"), and for the same reasons: a program behind a proxy that serves its files builds and proves none of it, and core gains no dependency.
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
- **No gzip copies yet.**
  til kept a gzip copy of each file that shrinks, made at startup, and served it to a client that takes gzip.
  Here `keratine-gzip`'s filter, after the route, compresses a text file of 512 bytes or more on each request, weakens its tag, and the 304 still follows from the weak comparison, which a test checks; for `example-todo`'s stylesheet of 1,497 bytes that is one compression of a small file per request that isn't a 304.
  Copies made by the tool at build time, which would cost no start and no request, are left for later: they need `keratine-static` to read `Accept-Encoding` as `keratine-gzip` does, and a decision on which `ETag` each copy sends.

`example-todo` serves its stylesheet, which was inline in its page's template, from `static/style.css` this way.
