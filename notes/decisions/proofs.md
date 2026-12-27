# Decisions: what is proved

One part of the decisions; `notes/decisions.md` lists the others.

## What is proved about HTTP

Everything that looks at a request's bytes or writes a response's head is plain Rattle with contracts, in `keratine-core/src/wire.rt`, `head.rt` and `percent.rt`, and the build proves each contract against the definitions in `keratine-core/specs/`.
`server.rs` and `poll.rs` stay in the dialect and only move bytes between the socket and those functions.
Every function there is `#[total]`: it ends and never panics, whatever the bytes, so no request can abort the server through the parser.

What each contract says, in the words of `specs/`:

- **A head is framed at its first empty line.**
  `Inbox::take_head` returns `Some(head)` only if the bytes it held were `head` followed by what it keeps, and `head` ends in CR LF CR LF with no CR LF CR LF earlier (`IsHead`).
  It returns `None` only if there is no CR LF CR LF in what it holds, and then it keeps everything.
  The search starts where the last one stopped, which the ghost invariant `Clear` makes sound, so a head that arrives a byte at a time is still searched in linear time.
- **A body takes exactly its bytes.**
  `Inbox::take` returns exactly `count` bytes from the front, or nothing.
- **What the contracts call the inbox is the bytes not taken yet.**
  Its model is `drop start bytes`: since #117 the bytes that have been taken stay in the buffer, before `start`, until moving the rest over them pays, and the ghost invariant `fits` keeps `start` within it.
  No contract that a caller sees changed with that, which is why `server.rs` and `keratine-client` didn't.
- **A chunked body is the chunks' data.**
  Each `Data` step took a size line, the data and a CR LF, and nothing else, and the body grew by exactly that data (`ChunkLine`).
  The size line has one to fifteen hexadecimal digits whose value is the data's length, then nothing or an extension after `;`, and no CR, LF or NUL but its CR LF.
  The `Last` step took a size line of 0 and a trailer section: lines with no CR, LF or NUL, then an empty line (`Section`).
  `take_chunk_keeping`, which the client uses, also adds exactly that section to the caller's buffer, and the section's field lines take at most the limit it was given; `take_chunk` is it with the section dropped and a limit of 16 KiB.
  Every other step took nothing, and the body never grows past its limit.
- **So is a chunked body that goes to its handler as it comes (#188).**
  A chunk may be longer than what the server holds, so its line, its data and its CR LF are taken each by itself.
  `take_chunk_line` gives `Size(size)` only if what it took was a size line that says `size`, which is at least 1, and `End` only if it was a size line of 0 and a trailer section; `take_chunk_end` gives `true` only if it took a CR LF, and `None` only if fewer than two bytes have come.
  Any other answer took nothing.
  That `server.rs` takes exactly `size` bytes between the two, by `Inbox::take`, whose contract says so, and never more than the route's limit, is dialect code and tested.
- **An accepted head has no ambiguity.**
  If `parse_head` accepts a head, no LF in it is followed by a space or a tab (`unfolded`), the method is a token, the target starts with `/`, every field's name is a token and its value has no CR, LF or NUL (`AllFields`).
  Every `Content-Length` field gives the same decimal length, and that is the length that `parse_head` returns (`OneLength`); there is no length unless there is such a field.
  No accepted head has both `Content-Length` and `Transfer-Encoding` (`lengths_and_codings`), a chunked one has no length, and an HTTP/1.1 one has a `Host`.
  No accepted head, of either version, has two fields called `Host` (`repeated`), whatever they say, as RFC 9112, 3.2, asks (#115): a handler reads the first, where a proxy in front may have read the last.
- **An HTTP/1.0 request asks for no `100 Continue`.**
  `parse_head` never says of an HTTP/1.0 head that its client waits for one, whatever its `Expect` says (`no_interim`), since RFC 9110, 10.1.1, has the field ignored there, and its client, which knows no 1xx, may take a 100 for the answer (#135).
- **An absolute form gives the path that follows its authority, and the authority.**
  What `origin_form` gives of a target is the target itself and no authority, or the target is `http://` or `https://` in any case, the authority given, which has no `/`, `?` or `#`, and then what `rooted` turns into the path given: a path as it is, a query with `/` put before it, or nothing, which is `/` (`TargetOf`, `AbsoluteForm`).
  So `http://a?x=/ping` is `/?x=/ping` and not `/ping`, as RFC 3986, 3.2, ends an authority (#116).
  A fragment there is refused, which no request target has (RFC 9112, 3.2.2).
- **An accepted authority can be a `Host`.**
  If `parse_head` gives an authority, it has no `/`, `?` or `#`, it isn't empty and doesn't start with the `:` of a port, every byte is a visible ASCII character that isn't `@`, and so it has no CR, LF or NUL (`IsHost`, #136).
  RFC 9110 has a recipient reject an `http` URI with no host (4.2.1), which `http:///x` and `http://:80/x` are, and has it take user information for an error (4.2.4); a URI is made of visible ASCII alone (RFC 3986, 2).
  The clause doesn't claim the rest of the grammar, such as the brackets of an IPv6 address or a port of digits, just as nothing checks them in a `Host` field.
- **That authority is the one `Host` that a handler sees.**
  `with_host` gives a `Host` field that says the authority, and then every field that came but those called `Host`, in their order (`with_host` in `specs/Head.antt`), so there is exactly one, and if the fields and the authority are clean, so is what it gives.
  RFC 9112, 3.2.2, has a server ignore the `Host` that came with an absolute form; a proxy that does so takes `GET http://a/x` with `Host: b` for `a`, where a handler had read `b` (#136).
  `parse_head` gives the fields as they came, with the authority beside them, and `server.rs` calls `with_host`.
  Replacing the field inside `parse_head` was rejected: its clauses about `Host` would then speak of the field it had put there, and no longer say that an HTTP/1.1 request that came with no `Host`, or any request with two, is refused whatever its target.
  Over HTTP/2 a `host` that differs from `:authority` stays refused, as RFC 9113, 8.3.1, asks.
  `parse_head` says what an authority is like, and not that it is the request line's: that claim stays on `origin_form`, a private function, as does the path's, since naming the request line's target in `parse_head`'s contract would restate how a request line is split, for what two calls pass on.
- **No value can add a header to a response.**
  `head_bytes` writes a status line and fields as lines that are not empty and have no CR, LF or NUL, each ended by CR LF, and then an empty line (`Section`).
  A line that has one is left out, so a header value taken from a request can't end its line early, add a header, or end the head and start a body.
- **Percent decoding undoes percent encoding.**
  `percent_encode` and `percent_decode` each return what their twin in `specs/Percent.antt` gives, and `round_trip`'s contract is that decoding what `percent_encode` wrote gives back the text, with or without `+` as a space.

What these claims assume:

- They are about the bytes that the functions are given.
  That `server.rs` passes them what the socket delivered, in order, and serves the request that `parse_head` returned, with `with_host`'s fields when it has an authority, is plain dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `parse_head` doesn't claim that it accepts every valid head, only what an accepted one is like; tests check that it accepts the usual ones.
  Nor does it claim anything of `Connection`, or of `Expect` in HTTP/1.1, which only decide whether to keep the connection open or to send `100 Continue`.
- The strings turn into Rust `String`s in `server.rs`, which refuses a name, a value or a target that isn't UTF-8.
- Rattle's own trust base applies: its prover, AnTT, the backend and the library's contracts, as `rattle/docs/THREAT_MODEL.md` describes.

**Taking a small piece moves nothing (#117).**
`take_chunk`, `take_head` and `take` dropped what they took with `split_off`, which copies all that follows, up to the 64 KiB of a turn's reads, once for each chunk or request that a client sent in one go.
Now a piece of less than half of the inbox is copied out itself and `start` moves past it; the rest moves to the front once it is no more than what has been taken, and before new bytes are added, when it is only what the last bytes left unfinished.
So the copies are bounded by the bytes that came, which is an argument here and not a contract, since the contracts say what the functions give and not what they cost; `small_chunks_and_requests_are_taken_without_moving_the_rest` takes 175,000 chunks and 30,000 heads out of one inbox within 2 seconds, where the old code took 8.
A piece of half the inbox or more still goes with the buffer that it came in, so a large body reaches its handler with no copy, as before, and a buffer whose bytes have mostly been taken is let go, so a connection doesn't keep a large chunk's memory.
A `VecDeque`, whose front is dropped for nothing, was rejected: its bytes aren't one slice, which every parser here reads.

Rejected: proving the request parser equal to a twin of the whole grammar, as `zlib` does for DEFLATE.
The claims above are the ones that stop smuggling and injection, and each is short enough to read in one place; a twin of RFC 9112 would be longer than the parser, and a reader would have to trust it instead.

## What is proved about MySQL

Everything that looks at the bytes a MySQL server sends is plain Rattle with contracts, in `keratine-mysql/src/frame.rt`, `fields.rt`, `rows.rt` and `replies.rt`, and the build proves each contract against the definitions in `keratine-mysql/specs/`.
`packet.rs` stays in the dialect and only moves bytes between the connection's `Wire`, which is TCP or TLS, and an `Inbox`, and `session.rs` decides what to send and turns the values that `rows.rt` splits out into `Value`s.
Every function in those four modules is `#[total]`: it ends and never panics, whatever the bytes, so no server and nothing on the network between can abort the program there.
This matters most when TLS is off, since then anyone on the path can write those bytes.

What each contract says, in the words of `specs/`:

- **A packet is its frames, and nothing more.**
  `Inbox::take_packet` returns a payload only if the bytes it held were `bytes` followed by what it keeps, and `bytes` are frames numbered from the sequence number it was given, each a 3-byte length, that number and exactly that many bytes, where every frame but the last carries 0xffffff bytes and the last fewer, and the payload is their bodies joined (`Packet`).
  It moves the sequence number past those frames, counting modulo 256.
  When it returns nothing, or refuses a frame that has another number, it keeps every byte and the number as they were.
  `frame::frame`, which frames what the driver sends, gives exactly such bytes for its payload, so a payload of 0xffffff bytes is followed by an empty frame.
- **A field takes exactly its bytes.**
  Each read of `Reader`, whose contracts see it as the bytes not yet read, takes a front of what is left and leaves the rest: `take` takes `count` bytes or refuses, and nothing is read past the end of the payload.
  A 2-, 3-, 4- or 8-byte integer is that many bytes, the lowest first (`Int`).
  A length-encoded integer is one byte below 0xfb, or 0xfc, 0xfd or 0xfe and then two, three or eight bytes (`LenInt`); 0xfb is NULL where a text row allows it, and 0xff is refused.
  A length-encoded string is such an integer and then exactly that many bytes (`LenBytes`); a length past the end of the payload is refused.
- **A row has one value per column, or is refused.**
  `text_row` returns exactly as many cells as the result has columns, and the payload is exactly those cells one after another, each 0xfb for NULL or a length-encoded string, with nothing left over (`TextRow`).
  `binary_row` returns one cell per column type, and the payload is 0x00, a NULL bitmap of `(columns + 9) / 8` bytes, and then exactly the values that aren't NULL, each as its column's type says: the fixed size of the integer and float types, a length byte and that many bytes for dates and times, or a length-encoded string (`BinaryValues`).
  A row with a byte too many or too few is refused, where the old reader ignored what was left.

What these claims assume:

- They are about the bytes that the functions are given.
  That `packet.rs` passes `Inbox` what the transport delivered, in order, and hands each payload to the parser that the protocol's state calls for, is dialect code that a reader checks; Rattle proves it memory safe, not that it does this.
- `binary_row` doesn't claim which cells are NULL: that a cell is `None` exactly when its bit in the bitmap is set is tested, not proved.
  Nor do the contracts say anything of the values' meaning: turning a cell into an integer, a float, a date's text or a string is `session.rs`, in the dialect, from cells whose sizes the contracts fixed.
- `replies.rt` (the greeting, OK, ERR, EOF, column definitions, the reply to COM_STMT_PREPARE and a switch of plugin) claims only that it is total; each field it reads is read through `Reader`, so the field claims above hold for it.
- None of this makes a server honest: a server, or anyone on a network without TLS, can still send wrong values in well-formed packets.
- Rattle's own trust base applies, as for HTTP.

Rejected: reading a packet with `read_exact` on the socket and the framing beside the IO, as before, which left the length, the sequence number and the continuation to dialect code that no contract stated.
A take that returns nothing until a whole packet has arrived lets the framing be a pure function of the bytes; `packet.rs` reads at least 16 KiB at a time, and more when more is waiting, so a packet of many frames isn't taken apart again for every read.

## What is proved about JSON

`Request::body_json` hands any client's bytes to `kera-json`, so its parser is held to what the HTTP parser is.
`kera-json/src/parse.rt` and `write.rt` are plain Rattle, and the build proves their contracts against the twins in `kera-json/specs/Parse.antt` and `Write.antt`.
`value.rs`, which has `Json::parse`, `to_compact`, `to_pretty`, the accessors and the `Clone`, `PartialEq` and `Debug` impls, stays in the dialect and calls them, with no `requires` for it to meet.

What the contracts say:

- **The parser ends and never panics.**
  Every function in `parse.rt` is `#[total]`, whatever the bytes.
  Arrays and objects nest at most 128 levels: `array` and `object` fail at depth 128, and `value`'s contract is stated against the twin `value (128 - depth)`, whose argument is how many more levels it allows, so the bound is part of what is proved, not a comment.
- **What an accepted text is.**
  `parse` returns `Ok(json)` exactly when the twin `parse` gives `json`, and an error exactly when it gives nothing.
  The twin is RFC 8259's grammar written as functions on bytes: whitespace is space, tab, CR and LF; one value, then nothing but whitespace to the end of the text; `true`, `false` and `null`; strings whose control characters are escaped, whose escapes are the RFC's, whose `\u` escapes pair surrogates and refuse a lone one, and whose decoded bytes are UTF-8; numbers with an optional minus, an integer part with no leading zero, and an optional fraction and exponent; arrays and objects with commas between their items.
  An object keeps its fields in order, duplicate names included.
- **What `write` writes.**
  `write` appends what its twin gives: compact, or each item on a line of its own indented two spaces a level.
  A string escapes `"`, `\`, the control characters, and U+2028 and U+2029, which end a line in JavaScript.
- **Writing and parsing back gives the value.**
  `text`, which `to_compact` and `to_pretty` call, has the contract `reads_back`: if the value is `Readable 128`, the twin `parse` of the text is the value.
  `Readable` asks for at most 128 levels of arrays and objects, strings and names that are UTF-8, integers that fit in an `i64`, and no floats.
  Every Rust `String` is UTF-8 and every `i64` fits, but the twin's values are unbounded lists and integers, so the contract states those as premises instead of reading them from the code's range facts.
  A build with the writer's `\n` escape changed to `\r`, in the code and its twin alike, fails this proof, so it is not vacuous; changing the depth check from `>=` to `>`, or accepting text after the value, fails the parser's.

What is claimed about numbers, whose text and `f64` don't map one to one:

- A numeral with no fraction and no exponent is an `Int` if its value fits in an `i64`, from -9223372036854775808 to 9223372036854775807 (`integer` and `signed` in `specs/Parse.antt`).
- Any other numeral, one with a fraction or an exponent or one too large for an `i64`, is a `Float` whose value is `float_of binary64` of the numeral: Rattle's spec of `str::parse::<f64>`, the nearest `f64` with ties to even.
  So `1.0` is a float and `1` an integer, many numerals give the same float, and one too large for an `f64`, such as `1e400`, gives an infinity.
- An `Int` is written in decimal, so it reads back as the same `Int`; that is in `reads_back`.
- A finite `Float` is written as the shortest digits that read back as it, which is what `f64`'s `Display` gives (`float_digits` in Rattle's specs, with no exponent), followed by `.0` if they have no point, so that it reads back as a float and not as an integer.
  NaN and the infinities have no JSON text and are written as `null`, as JavaScript does, so they read back as `Null`.
- What is not proved is that a finite float reads back as itself.
  The writer's half and the parser's half are each proved against their twins, so the gap is a statement about Rattle's specs alone: that `float_of binary64` of `float_text x` is `x`.
  Rattle proves `reads_back` for `Display`'s digits themselves; what is missing is that the twin's grammar accepts those digits, which needs the shape of `float_digits`, and that `.0` leaves `float_of`'s rounding unchanged, which needs `round` to depend only on the ratio it is given.
  `Readable` leaves floats out instead of assuming either.

What these claims assume:

- `reads_back` is about the twin's values, which the code's `Json` values are; that `PartialEq` on `Json` is that equality is dialect code that a reader checks.
- The error that `parse` returns names a `Problem` and a byte position, and the contracts say nothing of which one.
- Rattle's own trust base applies, as for HTTP.

Rejected: a parser written against a twin of RFC 8259's ABNF instead of these functions.
The functions are the grammar, a short read each, and stating the parser against them kept the proofs to one lemma for each branch of the code.

## What is proved about HPACK

Everything that reads what a peer's HPACK encoder sent is plain Rattle with contracts, in `kera-hpack/src/reader.rt`, `huffman.rt`, `table.rt` and `block.rt`, and the build proves each contract against the definitions in `kera-hpack/specs/Hpack.antt`.
`lib.rs` only keeps a `Decoder`'s state between blocks and turns the decoded triples into `Field`s, and the encoder is dialect code.
Every function in those four modules is `#[total]`: it ends and never panics, whatever the bytes, so no peer can abort the program through a header block.
These are the attacks that RFC 7541, section 7, names: a block that decodes to far more than it weighs, a table larger than the decoder allowed, an index past the table, and Huffman code with bad padding or EOS.

What each contract says, in the words of `specs/Hpack.antt`:

- **Decoding never reads past its input.**
  Each read of `Reader`, whose contracts see it as the bytes not yet read, takes a front of what is left and leaves the rest.
  `integer` returns a value only if the bytes it took are what `Integer` says: a prefix below 2^N - 1 is the value and takes nothing more, and one equal to it is followed by one to five bytes, each but the last with its high bit set, and the value is 2^N - 1 plus their seven bits each, the lowest first.
  `string` took a byte, an integer with a 7-bit prefix whose value is the length of exactly the bytes that follow, and those bytes, and it returns them, or, if the first byte's high bit is set, what they decode to (`Literal`).
  A representation takes a front too, so each pass of `decode_block`'s loop takes at least one byte, which is why it ends.
- **An accepted Huffman string is codes and then at most 7 bits of EOS.**
  `huffman::decode` returns `text` only if the input's bits, read as one number, are the codes of `text` one after another and then `pad` bits, at most 7, each 1 (`Huffman`).
  EOS's code is thirty ones, so those are its first bits.
  The codes are Appendix B's, as `CODES` and `LENGTHS` hold them, and `text` holds bytes, so EOS, symbol 256, isn't among them; and no code is the start of another, so no other text fits the same bits.
- **The dynamic table never passes its limit.**
  `Table`'s ghost field `fits` says that its size is the sum of its entries' sizes, each 32 bytes more than its name and value (`sizes`), and that the size is at most the capacity, which is at most the limit, which is at most 2^32 - 1.
  Every function that changes a table is proved to keep it: `insert` evicts the oldest until the entry fits and empties the table for one that can't, `set_capacity` refuses a size above the limit, and `set_limit` evicts down to a lower one.
- **An index that decoding accepts names an entry.**
  `Table::get` returns a name and a value only if the index is from 1 to 61, the static table's, or is 62 plus `k` for a `k` below the number of dynamic entries, and the name and the value are the `k`-th newest entry's (`Names`).
- **A decoded list stays within its limit.**
  `decode_block` returns fields only if their sizes, each 32 bytes more than its name and value, add up to at most the limit it was given (`list_size`).

A bug planted in each place was refused by the clause it breaks: padding left unchecked, or allowed 8 bits; a symbol taken without checking its code, or its code's length; an integer that keeps the continuation bit, or takes a sixth byte; a size update one above the limit; an insert that evicts too little; an index one past its entry, and index 62 answered from the static table; the list's limit check weakened to leave out the field's own size; and eviction that stops a byte early.
Once the dynamic table became a `VecDeque` (#42), `fits` and `Names` proved again with their text unchanged, and the two plants were refused again: an eviction that stops a byte early by `evict`'s `returns` clause, and an index one past its entry by `get`'s.

What these claims assume, and what they leave out:

- `get` doesn't claim which static entry an index from 1 to 61 names: a constant array of string pairs has no value that a spec can name, only a proof.
  The static table's entries are tested, since Appendix C's examples use them.
- Nothing claims that the decoder accepts every valid block, nor that the canonical lookup in `next_symbol` finds every code; Appendix C and a string of all 256 bytes test that.
- Which representation a first byte selects, and that a literal with incremental indexing is the entry it adds, is code that a reader checks against RFC 7541, section 6, and that Appendix C tests.
- The encoder is proved memory safe and no more; that the decoder reads back what it writes is tested, with every example of Appendix C.
- Rattle's own trust base applies, as for HTTP.

Rejected: a twin of the whole decoder, a function in `specs/` from a block and a table to fields and a table, as JSON's parser has.
It would restate `block.rt` with its six forms, and the claims above are the ones that stop the attacks; each fits in a few lines.

## What is proved about HTTP/2 frames

Every byte that an HTTP/2 peer sends is first split into frames and read by `kera-h2/src/frame.rt`, which is plain Rattle with contracts, and the build proves each against the definitions in `kera-h2/specs/Frame.antt`.
Every function there is `#[total]`, so no frame can panic the client on its way in.
What the frames then do to the client's streams and to the flow-control windows is `kera-h2/src/streams.rt`, plain Rattle with contracts too, below; the connection that acts on what it gives is `connection.rs`, dialect code that its tests check ("HTTP/2 in the client" in `decisions/http2.md`).

What each contract says, in the words of `specs/Frame.antt`, where `at bytes i` is the byte at `i`:

- **A frame header is its nine bytes, read as RFC 9113's figure draws them.**
  `read_header` gives a header only if nine bytes have come, and then its length is the first three bytes, the most significant first, its type the fourth, its flags the fifth, and its stream the last four without the high bit, which is reserved (`Header`); with fewer than nine bytes it gives none.
- **A frame is cut where its length says, and never longer than the limit.**
  `split_frame` gives a frame only if its header is the buffer's first nine bytes, its length is at most `SETTINGS_MAX_FRAME_SIZE`, the buffer holds the nine bytes and the whole payload, and the payload is exactly the `length` bytes after the header, so the next frame starts right after it.
  It refuses a header whose length is above the limit as soon as the header has come, before the payload, so a peer can't make the buffer wait for more than one frame of the size allowed; and it waits for more bytes only when fewer than nine, or fewer than the header's length after them, have come.
- **Padding is removed as 6.1 says.**
  `unpad` gives the payload itself when PADDED is off; when it is on, the payload is a byte `pad` and then at least `pad` more bytes, and what it gives is those bytes less the last `pad` (`Unpadded`).
  `header_block` gives that, less the first five bytes when the PRIORITY flag is on, which there have to be (`Prioritized`).
- **Fixed payloads have their fixed lengths and fields.**
  `settings` gives entries only for a payload whose length is a multiple of six, and they are its six-byte groups in order, each an identifier of two bytes and a value of four (`settings`); `window_update` takes exactly four bytes and gives them without the reserved bit (`u31_at`), `rst_stream` four bytes as a code (`u32_at`), `ping` exactly eight, `priority` exactly five, and `goaway` at least eight, the last stream without the reserved bit and then the code.

A bug planted in each of five places at once was refused by the clause it breaks, and by no other: the stream read with the reserved bit (`% 255` for `% 128`), as was WINDOW_UPDATE's increment; the check against the frame size left out (`whole`); padding cut from the payload rather than from what follows its first byte (`unpad`'s); and a setting's identifier read with its bytes swapped, which `settings`' loop invariant refused.
These contracts proved with no answer in `proofs/` beyond that invariant.

What these claims assume, and what they leave out:

- They are about the bytes that the functions are given; that `Connection::receive` gives them what came, in order, and acts on the header and payload that `split_frame` gave, is dialect code that its tests check.
- Which frame types may come on which stream, and what each does to a stream's state and to the windows, is proved in `streams.rt`, below; that `connection.rs` asks it about every frame and does what it says is tested.
- The frames that the client writes are dialect code in `write.rs`, checked by reading them back with `split_frame` in the tests.
- Rattle's own trust base applies, as for HTTP.

### The stream states and the windows (#46)

`kera-h2/src/streams.rt` holds the states of RFC 9113's 5.1 for the client's streams and the flow-control windows of 5.2 and 6.9.
Every function there is `#[total]` and has a contract against `kera-h2/specs/Streams.antt`, which writes the RFC's numbers as the RFC gives them: 2^31 - 1, and the codes of section 7.
5.1's closed is three states there, `Ended` (both sides sent END_STREAM), `Cancelled` (this side reset the stream, or gave it up) and `ResetByPeer`, since what may still come on a closed stream depends on how it closed.
A window is a type whose fields only `streams.rt` changes, so its invariant holds of every window that `connection.rs` has.

What each contract says, with the clause's name:

- **A frame does to a stream what 5.1 says.**
  `receive(state, frame)` gives the verdict on DATA, HEADERS, RST_STREAM and WINDOW_UPDATE: on an idle stream, a connection error `PROTOCOL_ERROR`, for HEADERS too, since a client with push off opens every stream itself (`idle`); on a stream that this side reset, nothing, since what comes after RST_STREAM is ignored (`reset_here`); DATA or HEADERS after the peer's END_STREAM or RST_STREAM, a stream error `STREAM_CLOSED` (`stream_closed`), and WINDOW_UPDATE after its RST_STREAM too (`after_peer_reset`); WINDOW_UPDATE after both sides ended, and RST_STREAM on any closed stream, ignored, since 5.1 lets them come late and 5.4.2 forbids answering RST_STREAM with one (`late`).
  On a stream that is open or half-closed (local), DATA and HEADERS are taken, and END_STREAM moves open to half-closed (remote) and half-closed (local) to closed (`content`); RST_STREAM on a stream that is open or half-closed either way closes it as reset by the peer, but for NO_ERROR after the whole response, which only stops the request's body (8.1) and closes it as ended (`reset`); WINDOW_UPDATE there is taken and moves nothing (`window_update`).
  Together the clauses fix the verdict for every state and frame.
  PRIORITY is not asked about, since it may come in every state and moves none.
- **This side sends only where 5.1 lets it.**
  `opened` puts a stream that HEADERS opens in open, or half-closed (local) with END_STREAM; `send` gives a next state only for a stream that is open or half-closed (remote) (`only`), and END_STREAM moves them to half-closed (local) and to closed (`moves`).
  `reset_here`, for a stream error that this side finds, sends RST_STREAM unless the stream is idle or this side reset it already (`once`, `sends`), and `cancel`, for a caller that gives up, sends it only on a stream that hasn't closed (`active`, `only`).
- **No window passes 2^31 - 1.**
  `SendWindow`'s invariant is that its size is at most 2^31 - 1, and at least its initial size less 2^31 - 1, so that it fits an `i64`; `ReceiveWindow`'s is that what the peer may send and what waits to be announced add up to at most the window this side gave, which is at most 2^31 - 1.
  Every function that makes or changes a window is proved to keep its invariant.
- **A WINDOW_UPDATE that would take a window past it is refused.**
  `grant` refuses an increment of 0 with `PROTOCOL_ERROR` (`zero`) and one that would take the window past 2^31 - 1 with `FLOW_CONTROL_ERROR` (`past`), either way leaving the window as it was, and adds any other to it (`grows`); `resize`, for a new `SETTINGS_INITIAL_WINDOW_SIZE`, moves the window by the difference from the last, and refuses with `FLOW_CONTROL_ERROR` a size above 2^31 - 1 or one that would take the window past it (6.9.2).
- **DATA is never sent beyond a window that the peer gave.**
  `spend` gives the length of the next DATA frame: no more than what is wanted, the peer's frame size, and each of the connection's and the stream's windows (`within`); both windows lose it (`spent`); and it gives 0 only when nothing is wanted, the frame size is 0, or a window is used up (`most`).
- **DATA beyond the window that this side gave is refused.**
  `take` counts DATA's whole length, padding too, against the window (`within`), and refuses one longer than what is left with `FLOW_CONTROL_ERROR`, leaving the window as it was (`beyond`).
- **What is given back never exceeds what came.**
  `give_back` adds to the window the bytes the caller gives back, or what came and hasn't been given back if that is less (`given`), so a caller that gives back more than it took can't raise the window; it announces them by WINDOW_UPDATE once half the window waits, with an increment from 1 to 2^31 - 1 that the window grows by, and announces none of 0 (`announced`).

The build proved them all with no answer in `proofs/`: the clauses are case tables over enums and sums of integers, which the default tactic settles, `ℤ` for the `i64` of the sending windows included.
So each was tried with a bug, and each bug was refused by the clause it breaks and by no other, but where noted: in `receive`, an idle stream's frames ignored (`idle`), DATA in half-closed (local) taken without its END_STREAM (`content`), RST_STREAM's NO_ERROR read the wrong way round (`reset`), WINDOW_UPDATE after both ends refused (`late`), WINDOW_UPDATE on an open stream moving it (`window_update`), DATA taken after the peer's END_STREAM (`stream_closed`), every frame after the peer's RST_STREAM ignored (`stream_closed` and `after_peer_reset`), and frames after this side's RST_STREAM refused (`reset_here`, and `late`, which says the same of RST_STREAM), each planted alone; `send` taking DATA in half-closed (local) (`only`), `reset_here` sending RST_STREAM twice (`once`), `cancel` resetting a stream that had ended (`only`), `opened` with END_STREAM read the wrong way round, `is_closed`, `peer_ended` and `peer_may_send` each with a state too many; a WINDOW_UPDATE past 2^31 - 1 by one byte taken (`past`, and the invariant), one of 0 taken (`zero`), `resize` without its check of the new size (`past`, and the invariant), `room` that gave nothing for a window of 1 (`above`), `new` of either window without its bound (the invariant, and for `SendWindow` its own `ensures`); `spend` without the stream's window (`within`, and the stream's invariant) or the frame size (`within`); `take` refusing with the wrong code (`beyond`) or taking half the length (`within`); and `give_back` without its bound on what came (`given`, `announced` and the invariant) or announcing without raising the window (`given`, `announced`).

What these claims assume, and what they leave out:

- That `connection.rs` asks `receive` about every DATA, HEADERS, RST_STREAM and WINDOW_UPDATE on a stream, keeps the state it gives, ends the stream or the connection with the code that a verdict names, counts DATA against both windows before it keeps it, and writes the number of bytes that `spend` gave, is dialect code that the tests check, as is which of its own errors, such as a malformed response, reset a stream.
- A stream that the caller has released is forgotten, and a frame on it is taken as on `Cancelled`, which is right for one that the release reset; for one that had closed with both ends, 5.1 would have DATA on it be a stream error, which this ignores instead.
- The frames on stream 0, the order of HEADERS and CONTINUATION, the response's fields and the limits against floods are tested, not proved.
## What is proved about HTTP/2 requests

What a client sends a server that speaks HTTP/2 (#36) passes, after `frame.rt` and HPACK's decoder, through `kera-h2/src/rules.rt` and `kera-h2/src/request.rt`, plain Rattle with contracts against `kera-h2/specs/Rules.antt` and `kera-h2/specs/Request.antt`, which the build proves.
Every function there is `#[total]`, so nothing a client sends can panic them.

`rules.rt`, where each answer of `server.rs` about a frame's place in the protocol comes from:

- **The preface.**
  `preface` gives `Whole` only if at least 24 bytes have come and the first 24 are `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`, `Partial` only if fewer have come and all of them are the preface's start, and `Other` only if some byte among the first 24 differs; so `advance` hands a connection to HTTP/2 only on the whole preface, and to HTTP/1.1 only on bytes that can't be one.
- **Which identifiers open a stream** (5.1.1): `opens_stream` is true exactly when the identifier is odd and above every one the client has used.
- **A stream's states** (5.1): `opened`, `receive`, `send_end` and `remote_ended` each equal the RFC's table as `Rules.antt` writes it, and `receive`'s `after_end` says that a stream the client has ended takes neither HEADERS nor DATA, which is what keeps a body from growing after the request was given out.
- **The windows** (6.9.1): `grow_window` gives a window only if it is the old one plus the increment and at most 2^31 - 1, and refuses only a sum above that; `take_window` gives one only if it is the old one less the frame's length and not below 0, and refuses only a frame longer than the window.
- **The settings' ranges** (6.5.2): `setting_fault` is `PROTOCOL_ERROR` for `SETTINGS_ENABLE_PUSH` above 1 and for `SETTINGS_MAX_FRAME_SIZE` outside 2^14 to 2^24 - 1, `FLOW_CONTROL_ERROR` for `SETTINGS_INITIAL_WINDOW_SIZE` above 2^31 - 1, and nothing for any other.

`request.rt`, where a request's head is read from the fields that HPACK decoded; each clause of `request_head` speaks of a head that it accepts:

- **`regular`:** every field left after the pseudo-fields has a name that is a token in lower case, a value with no NUL, CR or LF and no space or tab at either end, is none of `connection`, `keep-alive`, `proxy-connection`, `transfer-encoding` and `upgrade`, and is `te` only as `trailers`; since `:` is not a token's byte, no pseudo-field is among them.
- **`method`** and **`scheme`:** each is a token.
- **`path`:** `*`, or a path that starts with `/`, with no NUL, CR, LF, space or tab.
- **`authority`:** if there is one, it is not empty and has no NUL, CR, LF, space or tab.
- **`length`:** every `content-length` field is one to nineteen decimal digits that spell `content_length`, and there is such a field exactly when `content_length` is `Some`; so two lengths that differ, or one that isn't a number, are refused.
- `fields_allowed`, which trailers go through too, accepts only fields that are all `regular`, and the helpers (`is_lower_token`, `is_token`, `is_clean_value`, `is_path`, `is_connection_specific`, `same_bytes`) each equal their spec.

Bugs were planted, one at a time, in each function, 32 in all, and each was refused by the clause it breaks: among them `receive` taking DATA after `RemoteEnded` (refused by `after_end`), `grow_window` allowing 2^31 (`grown`), `take_window` letting a window reach -1 (`taken`), `preface` taking 16 bytes for the whole (`whole`), `transfer-encoding` left out of the fields of HTTP/1.1's connections, `A` to `Z` taken as lower case, the last byte of a value left unchecked, `content-length` fields left unchecked against each other (refused at the loop's invariant, which carries the clause), and `request_head` without its checks of the path, the method, the scheme, the authority or the fields (each refused by its clause).
Three goals of `same_bytes` are answered by hand, with two lemmas in `kera-h2/proofs/Request.antt`; every other goal proved by the default tactic once each loop had its invariant.

What these claims assume, and what they leave out:

- They speak of what is accepted, not of why something is refused: a `request_head` that refused everything would meet them, and the tests show that it accepts what RFC 9113 allows.
- That each pseudo-field comes once and before the fields, and that a request has no pseudo-field but the four, are checked by the code and its tests and by h2spec, not claimed.
- That `server.rs` asks these functions where it should, acts on their answers, and gives the windows back as `decisions/http2-server.md` says, is dialect code with tests, as the client's `connection.rs` is.
- Rattle's own trust base applies, as for HTTP.

## What is proved about multipart forms

A form's body is whatever a client sent, so `kera-multipart/src/split.rt`, which finds the parts, `pieces.rt`, which finds them in a body that comes in pieces, and `head.rt`, which reads a part's head and the `Content-Type`'s boundary, are plain Rattle with contracts against `kera-multipart/specs/Split.antt`, `Pieces.antt` and `Head.antt`, which the build proves (#182, #192).
Every function in them is `#[total]`, so no body and no content type can panic them.

- **The body is its parts, and nothing is left out.**
  `sections` gives parts only if the body is a boundary, and then for each part the end of the boundary's line, the part's fields, an empty line, its content, and a CR LF, `--` and the boundary; and after the last one `--`, spaces and tabs, and the body's end or a CR LF (`Form`, `Parts`).
  So each part's fields and content are the body's bytes between two boundaries, all of them, in their order.
  What comes before the first boundary, and after the CR LF of the last, is what RFC 2046 has a reader ignore, and the first boundary is at the body's front, or else is the first that follows a CR LF (`Opens`).
- **A part ends at the first boundary, and its fields at the first empty line.**
  In what follows a boundary's line, no delimiter is at any place before the part's end, and no CR LF CR LF in the part before the end of its fields (`FirstAt`), so no content that is given holds the delimiter.
- **The limits hold.**
  At most `max_parts` parts are given (`few`), and none with more than `max_head` bytes of fields (`short`).
- **What a head gives lies in the head.**
  The name, the file name and the content type that `read_head` gives, and the boundary that `boundary_of` gives, are each bytes that stand one after another in what was read (`Within`).
- **A boundary is one.**
  `boundary_of` gives 1 to 70 bytes, each of RFC 2046's `bchars` (`IsBoundary`).

**A body in pieces (#192)** meets the same words, however it is cut.
`Pieces` in `pieces.rt` is given the pieces by `push`, tells a head, a run of content or a part's end by each `next`, and says by `finish` whether the body was whole.
The logic keeps no history of a value, so the contracts speak of every history: `Reached boundary max_parts max_head came told reader` says that a reader which was given `came` and has told `told` of it may be in the state `reader`, and each call takes any `came` and `told` that its reader had to those that it has after.

- `new` gives a reader that has been given nothing and has told nothing.
- `push` adds the piece to `came`, and leaves `told`.
- `next` leaves `came`, and adds to `told` what it gives (`tell`): a head begins a part, a run of content is added to that part, and its end puts it after the others.
- **What was told is the form, with nothing left out.**
  If `finish` says `Ok`, no part is unfinished, and the parts told are a `Form` of `came`, the pieces one after another: the same `Form` that `sections` promises of a whole body, each part ending at the first delimiter, with its limits (`form`).
- **So it is what `sections` gives.**
  Whatever parts are a `Form` of the same bytes are those that were told (`only`), since a body is a form of one list of parts at most; `proofs/Unique.antt` has that, and `Opens` had to say for it that the text before the first boundary is ignored only where the body doesn't begin with one.
- **What is held is bounded.**
  Once `next` gives `None`, the reader holds at most `max_head + 4` bytes and the delimiter's length (`bounded`), whatever came, so it can't meet the claims above by keeping everything to the end.

So the chain from `new` through any calls of `push` and `next` to `finish` says it of any way to cut the body, and no step says how; what `Reached` is made of needs no reading, since `new` gives it and `finish` turns it into `Form`.
That chain is put together here and not by the build, which proves each call.

What these claims assume, and what they leave out:

- That a body of which `sections` makes parts is accepted in pieces too is tested and not proved, and so is the reverse, as are the reasons that the two give for a refusal.
- `reader.rs`, which reads the heads, keeps a text until it is whole within its limit and keeps an error, is dialect code with tests: that a text is all of its runs is said by the tests alone.
- `Within` doesn't say that the name is the value of the parameter called `name`: a reader that gave another piece of the head, or an empty one, would meet it, and the tests show that it is the right one.
  Nor do the contracts say which heads are refused, that a boundary is the one the content type names, or that a well-formed body is accepted; the tests check these, with what curl and Chrome sent, that body cut at every byte, and seven other bytes at every place of it.
  A twin of the parameters' grammar was left out for its length: it would say again what `next_param` does.
- `part.rs`, which checks that the names are UTF-8, undoes `%22`, `%0D` and `%0A` and makes the errors, and `form.rs` and `writer.rs`, which write a form, are dialect code with tests.
- Rattle's own trust base applies, as for HTTP.

Twenty bugs were planted, one at a time, and the build refused each: among them a search that steps by two or that skips the needle's last byte, content that starts a byte early, a rest that starts too early, a part too many, no limit on the fields, `x` taken for a space after a boundary, anything taken for the form's end, a delimiter without its dashes, a boundary of 71 bytes or with a `;`, a parameter's value, a file name and a content type from elsewhere than the head, a parameter read past the text's end, and a loop that doesn't move on.
Some were refused at the clause, the invariant, the measure or the index that they break, and the others inside the handwritten answer to one, which names the facts that the bug took away.

Eleven more were planted in `pieces.rt`, one at a time, and each was refused, in the function that it was in: a delimiter cut between two pieces told as content, content without its last byte, a delimiter cut in a head's empty line not waited for, a head past the limit let through, a search that goes on past bytes that could begin a head's end, a `push` that loses what was held, a `finish` that takes unfinished content or something after the last `--` for whole, a part too many, a preamble dropped with the front of the first delimiter, and one `-` taken for two.
The first also failed six of the crate's tests, the fixtures cut in two among them.
