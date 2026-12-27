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

- **`Content-Transfer-Encoding`.**
  RFC 7578 (4.7) tells senders not to use it, and no browser does, so it is ignored with every field that isn't read, and a part sent as base64 is given as base64.
- **The `_charset_` field, and names in other encodings.**
  A page in UTF-8 sends UTF-8.
- **`multipart/mixed` inside a part**, for several files of one name, which RFC 7578 (4.3) deprecates; several parts of one name are read.

`Form` writes one, for `TestClient::post_multipart`, `Request::with_multipart`, or a client that posts what `encode` gives.
Its boundary is `kera-multipart-` and the first number of ten digits that no part has after those words, found in one pass over the parts, so it needs no randomness and a part can't end early, whatever it holds.
It holds its files and copies them into the body; the section on `FormOutline` below is the way without either.

A NUL in a name or a file name is written as it is, by `Form` and `FormOutline` alike, and `parse` and `FormReader` refuse such a part with `BadField` (#222).
The writer does what HTML has a browser do ("multipart/form-data encoding"), and the reader what holds of every header field here, that its value has no CR, LF or NUL (RFC 9110, 5.5, calls them dangerous), since a C program that reads the name after it ends it there.
The format has no way to say a NUL that a reader would undo: `%00` is no escape of HTML's, so it would arrive as those three characters, in a form that was changed with nobody told.
An error from `with_text` and `with_file` would end their chain of calls for a character that no file's name can have, so the documentation of both types says it instead.

## A form read as it comes: `FormReader` (#192)

`parse` takes a body that is in memory, so a file in a browser's form had to fit there, though one sent as the body itself no longer did (#188).
`kera_multipart::FormReader` is given the body's pieces, cut anywhere, and says what is in them: a text whole, a file's head, runs of its content, and its end.
`Upload::form(&req, state, found, end)` in `keratine-core` puts it behind a route of `App::upload`, as `Upload::fold` does a closure for the bytes themselves.
`parse` stays as it was, for a body in memory.

**Given pieces, and not a reader over an `io::Read`.**
The server gives a sink what has come (#188), and a parser that asks for more would block a worker, or need a thread and a pipe between the two.
So `push(piece)` takes a piece, `next()` gives the next thing in it or `None`, and `finish()` says whether the form was whole.

- **`next` and not a callback in `push`:** the caller's loop can stop, fail with an error of its own, and hold its own state by `&mut`.
  `Upload::form` is the callback for who wants one, and there the loop can't be left half read.
- **What `next` gives borrows from the reader**, so a piece of a file is never copied for the caller.
  The reader copies each piece once, behind what it held back, so that everything is found in one run of bytes; that is a `memcpy` of 64 KiB beside whatever the caller does with it, and two sources for a slice would have doubled the parser and its proof.
- **A part that isn't wanted is passed over by ignoring what is told of it.**
  A method that skips would be one more state, and the bytes have to be read for the delimiter anyway.

**What is held back.**

- Of a file, the last bytes that could begin the delimiter, fewer than the delimiter has; everything before them is given at once, so a file comes as fast as its body.
- Of a part's head, all of it until its empty line has come, at most `Limits::head_bytes`, and then as many bytes as say that no delimiter begins in that empty line.
  How far the search has gone is kept, so a head that comes a byte at a time isn't read from its front at each.
- Of blanks after a boundary, nothing, however many come.
- A text, until it is whole, within `Limits::text_bytes`, 64 KiB by default: it is a value to use and not to store, a client chooses the order of the parts, and one that sends a long text first would otherwise choose the server's memory.
  A text past it is `Reason::TextTooLong`; `parse` doesn't ask, since its texts are slices.
  It is counted by itself, not with the other texts: those are the application's once it has them, and 1,000 parts bound them.

**The same parts and the same refusals as `parse`.**
What the pieces come to is proved to be what `sections` gives (`proofs.md`, "What is proved about multipart forms").
The refusals are tests: what curl and Chrome sent, cut at every byte into two pieces, in pieces of one byte, ended at every byte, and with seven other bytes or none at every place, gives what `parse` gives, the reason and the part included.
Where two things are wrong with a body, the reader says the first that it comes to, and `parse` may say the other, since it finds all the parts before it reads a head: a bad name in a body that is cut off later is `NoName` here and `Unfinished` there, and a head that never ends is `HeadTooLong` here once it is.
Holding an error back until the whole body has come, to say what `parse` would, was rejected: it is an upload taken for nothing.

**What a handler is told, and when.**
`Upload::form` answers 400 to a request whose content type is no form's before its body comes, and to a body that isn't one at the first thing that is wrong.
By then `found` may have had parts of it, and whether the form is whole is known only at its end, so what a file leaves before `end` runs is undone in the state's `Drop`, as for `Upload::fold`.
`FormReader` keeps an error and gives it again at every call, `finish` included, so a caller that goes on after one can't take the form for whole.

Rejected:

- **`req.form_param` and `multipart` on a route of `App::upload`:** they read `body()`, which is empty there, and a text may come after the file that it is about.
- **Writing the files to a temporary directory and giving their paths**, as PHP and Java's servlets do: a disk to fill, to clean and to be told the place of, as for the body itself (#188).
- **`Upload::form` with limits:** a fifth argument that few would give; a `BodySink` with a `FormReader::within` of its own is some twenty lines, and it can say `NotYet` too.

**Measured** with `example-stream`'s `/form-sha256` on 25 December 2026: a form with a file of 1 GiB from curl, over HTTP/1.1 with a length and in chunks and over HTTP/2, and from Chrome 159, gave the file's `sha256sum`, in a server whose resident memory never passed 7.1 MB ("A 1 GiB file in a form, taken as it comes (#192)" in `load.md`).

**Checked with a browser** on 25 December 2026: Chrome 159 sent a form of a text and four files picked in one `<input type=file multiple>`, of 9,000,000 random bytes, 30 bytes with line ends and dashes, none, and 19, under names with Korean, spaces and quotes, to a handler that hashed each part, and its SHA-256s were `sha256sum`'s for the four files.
curl 8.18's `-F` with the large one gave the same.
What both sent for a smaller form is kept in `kera-multipart/src/fixtures.rs`.

## A form written as it is sent: `FormOutline` and `FormWriter` (#220)

`Form` holds each file and copies it into the body, so a form with a file of 1 GiB took more than 2 GiB.
`FormOutline` says what is in a form but for its files' contents, and becomes the `FormWriter` that makes the body: `next()` gives bytes to send as they are, or says that the content of a file goes here, which the caller passes on as it reads it.
`Form` stays, for what fits in memory: it needs no randomness, can't fail, and gives the same bytes for the same form.
The two write names, heads and boundary lines by the same functions in `form.rs`, and a test has them give the same bytes under the same boundary.

**The caller passes on a file's content, and the writer never sees it.**
It is told only how many bytes go, by `content(count)`, and that they have ended, by `end_file()`, so nothing is copied, and it serves a caller that blocks, a future, and a body that is pulled a piece at a time.

- **Taking an `io::Read` for each file was rejected**, for the reason that `FormReader` takes none: a read blocks its thread, which a plain client may do and a future may not (#221), so the crate would have needed a second trait for those.
  With a reader at hand the loop is a dozen lines, which `FormOutline`'s documentation has.
- **`next` says `FormStep::File` until `end_file`**, so whoever is asked for the next piece keeps no place of its own in the form.
- **The end is a call of its own, and not a `content(0)`**, as `read` would say it: a source that has nothing for the moment would end its file early, and with no size said nobody would notice.

**What is in the form is said first, and then written: two types.**
The length has to be known before the first byte goes, and so do all the parts that it counts.
With one type, a part could be added after the end was written, which could only be ignored or be an error.
A writer with a method for each part, `text(name, value)` and `file(…)` that return the bytes before a content, was the other shape: it takes parts that are found on the way, which nobody has asked for, and leaves adding up the length, and holding the contents to it, to each caller.
The outline holds its texts and its files' heads, which are in memory already where they are made, and what is between two contents comes as one run of bytes.

**A random boundary, of 128 bits.**
`Form` reads all the contents for a boundary that is in none of them, and here they haven't been read.
So it is `kera-multipart-` and 32 hexadecimal digits from `/dev/urandom`, 47 of the 70 characters that RFC 2046 (5.1.1) allows and none that needs quotes: in 1 TiB of content, 2⁴⁰ places, one stands by chance with a probability of 2⁻⁸⁸, and whoever made a file can't have put it there.

- `FormOutline::new` is an error where `/dev/urandom` can't be read, and has no other source as `kera-otlp`'s ids do, since a guessed boundary lets a file end its part and add others.
- The caller can't choose the boundary, for the same reason.
- It guards against a content that was made before the form.
  One that is made by someone who has seen the boundary, such as the server that the form is being sent to, could hold it, so an outline is for one form, and its clone for sending that form again.
- Searching each run of a content for the boundary was rejected: the writer would have to see the contents, at the cost of reading them, against a chance that never comes.

**The length, and a content that isn't as long as was said.**
`length()` is the whole body's if each `with_file` gave the size of its content, and `None` otherwise, or for a sum past a `u64`; the sizes are `u64`, as a file's metadata gives them.
The writer holds a content to its size.
One that is longer is an error at the `content` that would pass it, before its bytes are sent, and one that is shorter is an error at `end_file`.
The error stays: `next` never gives the rest, so the body lacks the line that ends a form, its reader refuses it as unfinished, and it has never more bytes than `length()` said, so none of them can be taken for the next request on the connection.
Cutting a longer content at its size was rejected, since the file would arrive as another than it is with nobody told; a file that grows while it is read, such as a log, is read with `Read::take` at its size.
Filling up a shorter one was rejected for the same reason.
A `content` or an `end_file` where no file's content goes is a bug of the caller's, and is an error that stays too, not a panic.

**Checked** on 27 December 2026: the loop of the documentation, in a scratch program, wrote a form with a text and a file of 1 GiB to a disk with 472 KB resident at its highest, and the body had the length that was said.
Python 3's `email` parser, which is no code of ours, read such a form with a file of 9,000,000 random bytes and gave the file's `sha256sum`.
The body of 1 GiB, posted from that disk by curl to `example-stream`'s `/form-sha256` over HTTP/1.1 and HTTP/2, gave the file's `sha256sum` too.
`keratine-client` sends such a body as it is made since #221, with the step of that loop as the closure of a `RequestBody` ("A request's body as it is made (#221)" in `client.md`).
`keratine` doesn't pass these types on as it does `Form` and `FormReader`, since an application reads forms and its tests write small ones.

## A request's body as it comes (#188)

A body was read whole before its handler ran, so an upload had to fit in memory, and one longer than `max_body_bytes` could only go past the server.
`App::upload(method, path, max_bytes, handler)` registers a route whose handler runs on the head alone and gives an `Upload`: a sink, `BodySink`, that the server gives each piece of the body to, and that makes the response at the end.
It is the mirror of the `BodySource` that makes a response's body (`responses.md`, "A body made as it is sent (#180)"), and the server treats the two alike: between two pieces the connection is parked, and no worker waits for a client.
`upload.rs` has the sink and what surrounds it, `server.rs` feeds it over HTTP/1.1 and `h2.rs` over HTTP/2.
Every other route is as it was, with its body in memory whole within `max_body_bytes`.

**A sink, and not a reader.**

- **The handler reads an `io::Read`.**
  Rejected: it is the simplest to write, but the read blocks, so a worker is held for as long as the client takes to send, and as many slow clients as there are workers stop the server.
  It would need a bound on the uploads at once and a 503 past it, where a sink needs neither.
- **The server writes the body to a temporary file, and the handler gets that.**
  Rejected: the server would have a disk to fill, to clean and to be told the place of, on platforms where the disk is memory, and nothing of the body could be looked at before its last byte.
  A sink that writes a file is a few lines of the application's.
- **`Request::body` as an enum, with every handler able to get either.**
  Rejected: every handler, filter and helper that reads a body would have to say what it does with one that hasn't come, for the sake of a few routes; a route that is marked keeps the difference where it matters.

**What a sink says.**
`take` is given a piece and says `Taken::More`, `Taken::NotYet` or `Taken::Answer(response)`, or fails with an `HttpError`, which is answered as a handler's is.
`finish` is called once the body has ended, and gives the response.

- **`NotYet` is there, as `Piece::Wait` is for a source.**
  A sink that passes the body on, to a slower server or a queue, would otherwise wait inside `take`, which holds a worker for nearly as long as the upload.
  It has taken the piece whole all the same, so the server keeps no half of one, and it clones the `BodyWaker` that `take` is given and wakes it when it has room; until then nothing is read, and `finish` isn't called either if that piece was the last.
  A wake that comes late, for a `NotYet` that is over, may end the next one early, so a sink that is given a piece before it is ready has to keep it or say `NotYet` again; the wakers aren't numbered, as they aren't for a source, since what they save is one spurious call.
- **One closure isn't enough, as it is for `Response::stream`.**
  A closure that is called with a piece and then with none has to hold its state in an `Option` to consume it at the end, as `Sha256::finish` does, so every use would start with an `unwrap`.
  `Upload::fold(state, piece, end)` takes the state and two closures, `|&mut S, &[u8]| -> Result<(), HttpError>` and `|S| -> HandlerResult`, which is what hashing, counting or writing a file needs; what answers early, or says `NotYet`, or undoes something in `Drop`, writes the trait.
- **`Upload::answer(response)`** is for a handler that needs no body, as one that knows the file by its hash.

**What happens on the head.**
The 413 for a `Content-Length` past the route's limit and the 503 for want of room come first, as for any body, before a filter runs.
Then `before` filters, `guarded` and the handler run, with an empty `body()`, so a client with no right to upload is refused before it has sent anything.
`100 Continue` goes out only once the handler has given a sink, over both protocols, so a client that waits for it never sends a body that nobody takes.
For a body in memory the 100 comes before the filters, since they run once it has come, unless no route takes the body ("A body that no route takes (#232)" below).
A request with no body goes the way of every other, and its sink gets `finish` with no piece before it.

**A handler that answers before the body has come**, or fails, or a body that passes the limit midway, leaves bytes on their way.
Over HTTP/1.1, if the whole body came with the head or with the piece in hand, the connection goes on with the next request; otherwise the response says `Connection: close`, and the server drops what comes for as long as it does after a 413 (#131), at most `body_timeout`, holding no worker, so that a client which sends before it reads still sees the answer.
Reading on to the end of the body to keep the connection was rejected: it is the bytes of an upload for the price of a handshake.
Over HTTP/2 the stream is answered and reset with `NO_ERROR`, and the connection goes on.

**The body's end.**
The sink is dropped, with no `finish`, when the client leaves halfway, when the limit is passed, when the client stops sending, after an error and after an `Answer`; so `Drop` is where a file half written is removed, and only `finish` may take a body for whole.
A `Content-Length` that isn't reached, a chunked body whose last chunk never came and a stream that is reset are all "the client left".
The drop runs on a worker, never on the poller, which a sink that removes a file or gives a database's connection back would hold up; the poller hands it on as it does a source.
After `stop_timeout` has run out there may be no worker free, and the thread that called `stop` drops what no worker has in hand; for those that a worker has, it waits up to 250 ms more, so that a program which exits then has undone what it began, unless a sink is stuck.
Without that wait `stop` returned while a worker that had seen the cut still held the sink, in 5 runs of 480 of the test on a machine kept busy with sixteen at once.
A stop until then, and a drain, let an upload go on, and its response says `Connection: close`.
A client that has reset the connection is noticed while the sink isn't ready too, by `EPOLLERR` and `EPOLLHUP`; one that has only ended its side is noticed when the sink is ready again, since what it sent before is still to be read.

**Memory.**
An upload counts against `max_buffered_bytes` for what the server holds of it and not for its length: its `Content-Length` if that is less, and 64 KiB otherwise, which is what one turn reads over HTTP/1.1 and a stream's first window over HTTP/2, from its head to its answer.
Over HTTP/2 one whose window has grown counts for the window that it has, at most 4 MiB ("A window that grows (#196)" below).
So it is refused at the head or not at all, and an upload that has begun is never cut for another's sake.
The budget is never less than those 64 KiB when a route takes a body in pieces, as it is never less than `max_body_bytes`.
A piece is what has come, so it is cut anywhere, is at most about 64 KiB and is never empty.
Over HTTP/1.1 the chunks that have come are joined into one piece, since a client may send a byte in each, and what has come of a chunk that hasn't ended goes on, since a chunk may be as long as the body; `wire.rt` has the framing for it, `take_chunk_line` and `take_chunk_end`, with contracts (`proofs.md`).

**Holding the client back.**
The next bytes are read when the sink has returned, so over HTTP/1.1 the socket's buffers fill and the client waits.
Over HTTP/2 the stream's window of 65,535 bytes is given back when the worker comes back for the next piece, so a slow sink stops its own stream at one window.
The connection's window of 16 MiB is given back as the bytes come and not as they are taken, so a slow sink never holds back another stream: at most `max_concurrent_streams` windows, each counted in the budget, are held for that.
Tying the connection's window to the sinks as well was rejected: sixteen slow uploads would have stopped every other request of a proxy's one connection.

**A window that grows (#196).**
One window a round trip was 640 KB/s at 100 ms, however fast the line, where HTTP/1.1 has the kernel's window, which grows, and moved 14 MB/s ("An upload from far away (#196)" in `load.md`).
So the window of a stream whose sink takes the body doubles while it is what holds the client back, from 65,535 bytes up to 4 MiB, and an upload over HTTP/2 now goes at 18 MB/s there.
The rule is that of QUIC's flow control in Google's quiche: if half of the window has been given back in less than two round trips, the client is waiting for the window, since it sends one in each.
A sink that is slower than the line, and a line that is slower than the window, take longer, so their uploads stay small; so does one whose rest fits the window as it is.
The round trip is how long the client took to acknowledge the server's SETTINGS, which every client does at once, so no PING is sent; a client that is late with it gets a larger window sooner, which is counted as any other.
A client that never acknowledges keeps the first window.

- **What the window lets the client send is counted before the client is told.**
  Each growth takes as much of `max_buffered_bytes` first, through `kera_h2::Room::take_spare`, and gives it back with the rest once the request is answered; where there is none, the window stays and the upload goes on as before.
  A growth is taken only while no more than half of the budget is held with it, so that a few fast uploads don't have the next request refused with a 503 for bytes that only make them faster.
  A window never shrinks, so a sink that keeps up at first and then stops holds up to 4 MiB, all of it counted.
- **The body waits in chunks of a piece each**, so a sink still gets 64 KiB at most, and a chunk's memory goes to the next piece as it is taken (#199, below).
- **A grown window is given back 32 KiB at a time, as the first is, and not by halves.**
  By halves it moved half a window a round trip: what came just short of a half waited for the bytes of the next round trip to bring it over, and 4 MiB gave 16.8 MB/s where it now gives 25.
- **The connection's window is 16 MiB, for every connection.**
  It is given back as DATA comes, so it never bounded what is held, only how much all uploads of a connection send in a round trip: at 1 MiB, four uploads at once had 5 MB/s together at 100 ms, whatever their own windows.
  What is held is bounded by the streams' windows and `max_body_bytes`, as before.

How others choose, as their sources were on 25 December 2026: Go's `http2` server gives every stream 1 MiB and the connection 1 MiB, both settings; nginx starts a stream at 64 KiB (`http2_body_preread_size`) and opens it to 2^31 - 1 once it reads the body, which it can since it writes what comes to a file, or to its buffer's size where the body isn't buffered, and gives the connection 2^31 - 1.

Rejected:

- One larger window for every upload, as Go's: at 1 MiB, 128 slow uploads would take the whole budget of a container of 512 MiB, where they take 8 MiB of it, and it still bounds a fast one at 10 MB/s.
- A setting of the route or of `ServerConfig`: the right number depends on each client's distance, which who writes the route doesn't know, and `max_buffered_bytes` already says how much memory there is.
  `kera_h2::ServerConfig::max_piece_window` is there for a program that takes `kera-h2` alone.

**The memory that stays after an upload (#199).**
The server's resident memory rose from one upload over HTTP/2 to the next, to 101 MB after 200 of them on the default 32 workers, though no upload held more than its window of 4 MiB.
It was no leak but Rattle's allocator, which has a heap for each thread (`library/heap/README.md` in its repository):

- A block belongs to the heap of the thread that allocated it, whoever frees it, and that heap sees the free only once it asks for more memory of that size.
- A heap keeps the last empty page of each size for its next block, and above 8 KiB such a page is 512 KiB, or 2 MiB once the first has filled.
- Only the heap's own thread gives that back, and only if it asks, with `std::alloc::release_kept`; an idle program keeps it.

An upload's pieces met all three: the worker that read the socket allocated each chunk, in blocks of 16, 32 and 64 KiB as it grew, and whichever worker had the sink freed it, some 3,000 blocks for 64 MiB.
So each worker's heap came to hold pages of three sizes, up to 7.5 MB, and 32 of them some 240 MB, a bound that only `workers` moves, and far above `max_buffered_bytes` where that is small: 64 MiB in a container of 256 MiB.
What showed it, in a scratch build of `example-stream` whose global allocator counts what is allocated and not freed: 31,140 bytes in 301 blocks after the 20th upload of 64 MiB and after the 300th, at 26.6 and 40.0 MB of resident memory, and 8.3 MB of it once each worker had called `release_kept`.
One worker, whose heap both allocates and frees, stays at 2 MB with 100 uploads.

Now the server keeps the buffers of the pieces, in its `Budget`, for the next piece of any upload.
A chunk takes 64 KiB at once, in place of growing, so that one buffer serves every piece; `kera-h2` asks its `Room` for one (`Room::buffer`) and hands back those that nobody took (`Room::take_back`), and the worker hands back each that the sink has read.
An upload of 64 MiB allocates two or three where it allocated 3,000, and the server stands at 13 MB after 200 ("Memory over many uploads (#199)" in `load.md`).

- **What bounds it now:** the buffers in use, whose bytes `max_buffered_bytes` counts, one more for each worker whose sink reads a piece, and those that wait for the next, no more than were in use at one time and no more than an eighth of `max_buffered_bytes` or 64 MiB.
  They are kept while the server is idle, as the heaps' pages were, and `max_buffered_bytes` doesn't count them.
  A body shorter than a piece counts for less than a buffer, so it takes none and grows as before.
  Those past the eighth go back to the heaps, so where the budget is small and full of uploads, the workers' heaps still come to hold pages of 64 KiB blocks, one size in place of three, some 2.5 MB each.
  With at most 64 kept, sixteen uploads at once, which needed some 400, took the server to 91 MB after 50 turns, nearly as before; now it stands at 48 MB after 100, 28 of them in buffers.
- **HTTP/1.1 needed nothing:** the worker that reads a piece gives it to the sink and frees it, so its heap uses the same block again.
- **A body that is taken whole, and a large response,** still go through the heaps, and blocks over 256 KiB through a store that all threads share, which keeps freed blocks of up to 64 MiB, at most 880 MiB of them by its own README.
  They level off: with bodies of 10 MiB one at a time the server stood at 36 MB after 100, with eight at once at 49 MB, and with responses of 10 MiB at 25 and 26 MB, all between uses.
  How much the shared store keeps depends on the sizes and not on `max_buffered_bytes`: of blocks from 8 to 64 MiB it keeps two of each doubling or fewer, and of each doubling below that sixteen, so many bodies of a few megabytes at once can leave it over 200 MB.
  That was read from its source, not measured, and is left as it is.

Rejected:

- `release_kept` on a worker that has nothing to do: it gives back the blocks that all threads share too, looks at every page of its heap, and does nothing while the uploads go on, when the memory is needed.
- A buffer for each connection: every connection's would be allocated and freed by whichever workers it met, as before, only less often, and a thousand quiet connections would hold one each.
- One thread that allocates, or frees, for all: a hand-over between threads for each piece.

Tests: `the_buffers_of_an_uploads_pieces_serve_the_next_ones`, which fails with none kept if the worker drops the piece, and with 64 kept if each piece takes a new one, and `the_budget_keeps_no_more_buffers_than_it_says`, in `keratine-core/src/upload_tests.rs`; `a_rooms_buffers_come_back_from_a_body_in_pieces_however_it_ends` in `kera-h2/src/server_tests.rs`.

**A whole body's window (#198).**
A body that is taken whole before its handler runs had the first window alone too, and 10 MiB took 23 seconds at a round trip of 100 ms; four at once on one connection didn't all come within `body_timeout` ("A body taken whole from far away (#198)" in `load.md`).
Now the window of the connection's oldest body that is still coming lets the client send as much as has come and 64 KiB more, up to the rest of its `content-length`, so it at least doubles in each round trip, as TCP's own window does at its start, and the 10 MiB take 1.4 s.

- **It takes no memory that isn't counted.**
  The room for the whole length was taken from `max_buffered_bytes` with the head, and the window never lets the client send more than that length.
- **Only the oldest body's window grows.**
  The others keep their first window, given back while the connection's bodies come to no more than `max_body_bytes`, so a connection holds what it could before: `max_body_bytes`, the oldest's own length and a window for each of the others.
  Their turn comes as the one before has come whole, a round trip each, and four of 10 MiB at once take 3 s.
- **A client that announces a length and sends nothing** gets no larger window, and holds what it did: its room, until `body_timeout`.
  While it is the oldest, the bodies behind it on its connection go at the rate that all had before.
- **A body with no `content-length` keeps its first window.**
  Its room is taken as DATA comes, so what a larger window lets the client send would have to be counted before the client is told, and one that then finds no room is a 503 in the middle; such a body is rare over HTTP/2, where only a client that makes it as it sends leaves the length out, and a route of `app.upload` takes it with a window that grows.

Rejected:

- The whole rest at once, with the head: it takes no more memory, but 13 of 18 runs took 2 to 10 seconds, with the server's TCP window small for seconds, where growing with what has come was fast in 24 of 26; it also gives a client that has sent nothing all that it asked for.
- Larger windows for every body of a connection while they come to no more than `max_body_bytes` together: what has been promised to a client that then sends nothing would have to count against the others, which it would hold back until `body_timeout`, or not count, and the connection could hold more than before.
- The rule of an upload's window, which grows while it is given back within two round trips: that finds out whether a sink keeps up and takes room for each step, and here there is neither a sink nor room to take.

Tests, in `kera-h2/src/server_tests.rs`: `the_window_of_the_oldest_whole_body_grows_with_what_has_come`, `padding_takes_nothing_from_the_window_of_a_whole_body`, and `whole_bodies_at_once_hold_no_more_than_the_room_counts_and_the_connection_may`, whose client has twelve bodies of 1 MiB, some with no length, sends the youngest first and as much as it may, and stops each a byte short: after every frame what the server holds is no more than the room counts, and what it may yet come to hold no more than the bound above.
With the window of every body growing, the last one failed by two bytes and `bodies_held_at_once_are_bounded` with it; with the room not taken at the head it failed too.
`keratine-core`'s `whole_bodies_at_once_over_http2_hold_no_more_than_the_budget_counts` has four on a socket, against `max_buffered_bytes`, the oldest silent until the others can't go on.

**`body_timeout` bounds each wait, and not the body.**
A gigabyte takes an hour on a slow line, and no one number fits every upload.
So it is the time that a client may send nothing, counted from the last piece that the sink took, and the sink's own time isn't the client's; past it the request gets a 408, by the application's own error page, since its handler has begun.
A client that sends a byte a minute holds a connection of `max_connections` and up to 64 KiB of the budget, and no worker, as one that reads a response a byte at a time does; a least rate was rejected for uploads as it was for downloads (`limits.md`, "Responses that wait for their clients (#122)").

**Filters, errors and observers.**
A request whose sink has begun has one answer whatever ends it, and it goes through `on_error` for an error, the `after` filters and `RequestObserver::finished`, as if the handler had run for as long.
An upload whose client left gets no answer, and so no `finished`.
Its pieces go to whichever worker is free, and two uploads take turns on one, so the observers' rule that a request stays on its thread needed a word more: `set_aside` and `take_up` (`observers.md`).
A 413 or a 503 at the head is `refused`, as before.

**How `kera-h2` gives a body in pieces.**
`HeadCheck::takes_pieces` says at the head whether the caller takes the body in pieces and how long it may be, which has to be known before DATA comes, since it decides the limit, the room and the window.
Such a request comes out at once as `Event::Head`; the caller answers it, or calls `accept_body`, which sends the 100, and then `take_body` for each piece, `BodyPart::Piece { bytes, is_last }`.
A body past its limit or late is told by `take_body` and not by an event, so that the caller hears of it where it has the sink in hand, and in order with the pieces before it.
An `Err` says that the stream has gone, and the stream keeps its place among `max_concurrent_streams` until the caller has let the sink go and calls `refuse`, so a client that opens and resets uploads can't have more sinks at work than streams.
Rejected: a call for each frame as it comes, since the connection's lock would be held while the caller's code ran.

**Tests.**
`keratine-core/src/upload_tests.rs` has each of the above over both protocols, on real sockets: a body of 5 MiB in pieces with a request pipelined behind it, a chunked one whose framing comes a byte at a time, whose chunks are longer than a turn and whose trailers are dropped, the limits, a refusal at the head and the 100, an early answer, a client that leaves in each of six ways with the drop on a worker, forty slow uploads on two workers beside a route that answers, a sink that isn't ready, the 408 after one wait and not after six, a stop that lets them end and one that cuts them, and the budget.
`a_far_uploads_window_grows_and_a_sink_that_stops_leaves_no_more_than_the_budget_counts` has a client acknowledge SETTINGS a second late, as one that is far away does, and its sink stop halfway: what the client could send and the sink hasn't taken, more than four first windows, is no more than the budget counts, which is no more than half of it.
With the growth not counted it failed with `4128705 left, 65535 counted`, and with growth from the other half of the budget too it failed as well; it passed 24 runs of 24 beside twelve busy loops.
`kera-h2/src/server_tests.rs` has the protocol's side, `keratine-tls` a body of 12 MB over TLS and in cleartext, and `keratine-otel` the statements of two uploads that share workers, each in its own request's span.

**Measured** with `example-stream`'s `/sha256`, which hashes what `curl -T` sends, on 25 December 2026: 1 GiB arrived whole, by its `sha256sum`, over HTTP/1.1 with a length and in chunks and over HTTP/2, in a server whose resident memory never passed 6.1 MB, and a hundred slow uploads at once left its 32 workers free to answer `/` in half a millisecond ("A 1 GiB upload, taken as it comes (#188)" in `load.md`).

## A body that no route takes (#232)

A request with `Expect: 100-continue` that no route takes, for its path or for its method, is answered by its head: the filters run on it with an empty body, the router's 404, 405 or `OPTIONS`' 204 follows, and no 100 goes out.
Until #232 it got its 100 and sent its whole body before the filters ran, and only then the 404, so a client that had mistyped the path of an upload sent all of it for nothing, and one that made the body as it went could not send it again.
RFC 9110 (10.1.1) has a server answer at once with a final status if the method, the target and the header section are enough to tell it, as they are here: no body changes what the router says.

**It goes the way of an upload that its handler refuses.**
`Router::has_route` is asked at the head, only for a request that waits, and `App::begin` then runs all that a request passes, in the order that it always has: observers, `before` filters from the outside in, the router, `on_error`, `after` filters, the log and the observers again.
So a filter's 401 still comes in place of the 404 that would tell a client what exists, a CORS preflight is answered, and a filter that answers such a path itself does so.
The server decides only when `begin` runs and with what body, and never writes a 404 of its own.

**What a `before` filter finds of the body.**
It is empty for such a request, where it was whole, and so it is for an `after` filter, an error page and an observer.
A filter that answers such a path from the body, or checks a signature over it before the router looks, finds nothing there if the client waits; such a path wants a route, for which the body comes as before.
Nothing else tells the filter, but it can read the field and see that `body()` is empty.

Only a request that waits is answered so:

- **Without the field** the body is on its way, and the request is handled as before, its body read whole and the filters given it.
  Answering it at the head would save its room in `max_buffered_bytes` and cost an HTTP/1.1 connection that is kept now, and every filter would have to do without the body of every such request, where now only those do whose client asked.
- **With the field, but with some of its body behind its head already**, over HTTP/1.1: the client doesn't wait, so it got no 100 before and is handled as one without the field, its connection kept.
  Over HTTP/2 the head is judged alone, in its own frame, as the 100 was sent there without a look at what followed, so such a request is answered by its head as well; what came of the body is dropped, and the connection goes on in any case.
- **HTTP/1.0** has no 100, and its field is ignored (#135).

**Its length and its room are no matter.**
Such a request got a 413 for a `Content-Length` past `max_body_bytes`, or a 503 when `max_buffered_bytes` had no room, before any filter ran.
Now it gets the filters' answer or the router's, since nothing of its body is held.
An upload is mostly longer than `max_body_bytes`, so the 413 had whoever mistyped its path look for a limit, where the path was what was wrong.

**After the answer** an HTTP/1.1 connection closes, as after an upload that is refused before its body came, since the head announced a body and the server can't tell what follows from it; HTTP/2 stops the stream with `NO_ERROR` and goes on.

Over HTTP/2 the way there is a method of `kera_h2::HeadCheck`, `wants_body`, which `open` asks of a head that waits, before the length and the room, and whose default is yes.
What it doesn't want is given out as `Event::Head`, and the stream drops its DATA as after a refusal.

Rejected:

- *A 404 from the head, before the filters*: the 401, the preflight, the `after` filters, `on_error` and the observers would all be passed over.
- *The same for every request with a body*, waiting or not: above.
- *A filter that says that it wants the body*, as `before_whole` beside `before`: every request that waits would have to look for such a filter on its path, and it would bring back the whole body for a 404, for a filter that nobody has asked for; it can be added beside this if someone does.
- *`takes_pieces` giving such a head a limit without end*, with nothing new in `kera-h2`: a body in pieces takes room for its window, so the 404 would be a 503 when there is none, and always for a body longer than the whole of `max_buffered_bytes`, where that is less than a window.

**A route that takes its body whole, and whose `before` filter answers 401, isn't served by this.**
The filters would have to run before the 100 and the handler after the body, and a filter that checks a signature over the body, as a webhook's does, would find it empty on a path that has a route, where this leaves it whole.
So it needs what was rejected above, a filter that says whether it needs the body, and `begin` in two halves, with an observer's `set_aside` between them; a route that has to refuse before the body comes can be an `App::upload` meanwhile.

**Tests.**
`keratine-core/src/unrouted_tests.rs` asks over both protocols with a client that sends its head and reads.
It reads the 404, the 405 and the 204 with their `Allow` and no 100, of a short body, a long one and one of no known length, while another request's body holds all the room; compares all that such a request passes, note by note, with what the same one passes once its body has come; and has each of the requests that are handled as before.
`kera-h2`'s `a_body_that_the_caller_does_not_want_is_not_asked_for` has the protocol's side.
`keratine-client/src/continue_tests.rs` has the client leave its source unasked, and `keratine-cors`' own filter answer a preflight, by a thread and by a future over both protocols.
Bugs were planted, one at a time with the crates unproved:

| Bug | What failed |
|---|---|
| The client is asked for the body (one bug for each protocol) | `a_client_that_waits_is_answered_by_its_head_where_no_route_takes_the_body`, `it_passes_what_it_passed_once_its_body_had_come` and the client's two, and over HTTP/2 also `a_stream_answered_by_its_head_is_stopped_with_no_error` and `kera-h2`'s |
| The server answers 404 itself, with no filter (one for each) | the same, but for the stream that is stopped, which it is |
| Only a path without a route counts, or only a method without one | the first two, and the client's two |
| The answer comes after the length is looked at, over HTTP/1.1, or the length and the room, over HTTP/2 | the first and one of the client's, by a 413 and a 503 |
| A request without the field is answered so too (one for each), or one whose body came with its head | `one_that_waits_for_nothing_is_answered_once_its_body_has_come` |
| The `before` filters, the `after` filters, `on_error` or the observers are passed over (four bugs) | `it_passes_what_it_passed_once_its_body_had_come` |

The tests here and the client's two ran ten times with 24 of each at once on two processors beside eight busy loops, 1,680 runs without a failure.
Against `example-stream` on 27 December 2026, `curl` 8.18.0 with `Expect: 100-continue` and a file of 64 MiB read the 404 of a path with no route and the 405 of `/export`, with its `Allow`, with no 100 before either, over HTTP/1.1 and with `--http2-prior-knowledge`; `/sha256` still gave its 100, took the file and gave its hash.
`//keratine-client:upload --expect` got the same 404 and 405 over HTTP/1.1 with 0 bytes read of the file.
