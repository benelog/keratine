# Decisions: what a request carries

One part of the decisions; `notes/decisions.md` lists the others.
How its bytes come is in `server.md`, and the parser's contracts are in `proofs.md`.

## What the parser refuses (#136)

The parser refuses anything that two HTTP implementations could read two ways, since that is how requests are smuggled past a proxy: `Content-Length` with `Transfer-Encoding`, conflicting lengths, whitespace before a header's colon, folded lines, two `Host` fields, a missing `Host` in HTTP/1.1, and an absolute form whose authority has no host or has user information (#136).

## A parameter read as a type (#172)

A parameter is read as a type through its `FromStr` (#172).
`path_param_as`, `param_as` and `require_param_as` are `path_param`, `param` and `require_param` with a type, as `body_as` is `body_json` with one.
A path value that doesn't parse names no resource, so it is a 404; a query or form one is a 400 that names the parameter and says what the type's `FromStr` said, so `T::Err` has to be `Display` there.
Missing is `None` in `param_as`, a 400 in `require_param_as`, and in a path a 500, since the pattern lacks the name.
An empty value, as a form sends for a field left blank, is there, so it is wrong for a number.
`param_as` drops the space around the value, as `param_i64` does; a path has none to drop.
`path_param_i64` and `param_i64` stay with the messages they had, since applications use them.

- **A closed set, `param_bool`, `param_u32` and so on.**
  Rejected: a method for each type and place, and none for an application's own enum, which `FromStr` covers.
- **`query_param_as` and `form_param_as`.**
  Left out: `param_as` reads both, the query string first, as `param_i64` does, and the client writes both, so telling them apart protects nothing.
- **A `bool` that takes `on`, `1` and `yes`.**
  Left out: Rattle's `FromStr` takes `true` and `false` alone, as Rust's does, and a type of the application's own can take more.

## A form with files: `kera-multipart` (#182)

A browser sends a form with a file as `multipart/form-data` (RFC 7578, over the syntax of RFC 2046, 5.1), and `Request::multipart` gives its parts as slices of the body.
The parser is a crate of its own over std alone, since a body of parts is no matter of Keratine's, and `keratine` passes on `Part`, which a handler reads, and `Form`, which a test sends.
What is proved of it is in `proofs.md` ("What is proved about multipart forms").

**What it refuses.**
As the request's own parser does, it refuses what two readers could take two ways, for a filter in front of the application may be the other reader: something else than a line's end or `--` after a boundary, a bare LF for a line's end, a folded or malformed field, two `Content-Disposition`s or `Content-Type`s in a part, two `name`s or `filename`s, and text after a closing quote.
RFC 2046 has a reader ignore what comes before the first boundary and after the last, and it does.
The first place where a CR LF, `--` and the boundary are ends the part, whatever follows them, as RFC 2046 (5.1.1) says a reader compares, so a line that only starts with the boundary is an error and not content.
Each error names what was wrong, and at which part, and `multipart` answers 400 with it.

**Names.**
A quote in a name ends it, and a backslash is a character like any other: HTML has a browser write `"`, CR and LF as `%22`, `%0D` and `%0A` and leave everything else, and curl 8.18 writes a quote the same way.
`name()` and `filename()` undo those three alone, since they are all that a browser writes, so a file whose real name has `%22` in it is misread, which the format can't avoid.
A client that writes `\"`, as curl did before 7.81 and Go's `mime/multipart` does, gets a 400 for a name with a quote and is read for any other.
`filename*` is refused and not ignored: RFC 7578 (4.2) forbids it, and a part that had it alone would otherwise be a text.
A name that isn't UTF-8 is refused too, and so the names are `&str`s.

**A text or a file.**
A part with a `filename` is a file, an empty one too, which is what a browser sends for a file input that was left empty.
`form_param`, `form_params` and what is built on them find a multipart form's texts, so a form that gains a file input keeps its handler, and they never find a file, even one whose bytes are text.
They find nothing in a body that doesn't parse, as for a urlencoded one that isn't UTF-8, and `multipart` says what is wrong with it.
Each call reads the whole body again, as it does for a urlencoded form, which costs 1 ms for each 1.2 MB on a busy laptop ("Splitting a multipart form (#182)" in `load.md`), so a handler for large files calls `multipart` once and reads the texts from its parts.
Keeping the parts in the `Request` was rejected: they borrow its body, and a cache of offsets would make every request carry one.

**Limits.**
A body has at most 1,000 parts, each with at most 8,192 bytes of header fields, since a body of many empty parts is cheap to send and costs its reader an entry for each; the content is bounded by `max_body_bytes` alone.
They aren't in `ServerConfig`, since a handler that needs others calls `kera_multipart::parse_within` with the request's content type and body.

**What was left out.**

- **A body read as it comes.**
  An upload larger than memory needs a request whose body the handler reads, which is another change to the server; until then such uploads go to a store by a signed URL, or through a proxy.
- **`Content-Transfer-Encoding`.**
  RFC 7578 (4.7) tells senders not to use it, and no browser does, so it is ignored with every field that isn't read, and a part sent as base64 is given as base64.
- **The `_charset_` field, and names in other encodings.**
  A page in UTF-8 sends UTF-8.
- **`multipart/mixed` inside a part**, for several files of one name, which RFC 7578 (4.3) deprecates; several parts of one name are read.

`Form` writes one, for `TestClient::post_multipart`, `Request::with_multipart`, or a client that posts what `encode` gives.
Its boundary is `kera-multipart-` and the first number of ten digits that no part has after those words, found in one pass over the parts, so it needs no randomness and a part can't end early, whatever it holds.

**Checked with a browser** on 25 December 2026: Chrome 159 sent a form of a text and four files picked in one `<input type=file multiple>`, of 9,000,000 random bytes, 30 bytes with line ends and dashes, none, and 19, under names with Korean, spaces and quotes, to a handler that hashed each part, and its SHA-256s were `sha256sum`'s for the four files.
curl 8.18's `-F` with the large one gave the same.
What both sent for a smaller form is kept in `kera-multipart/src/fixtures.rs`.
