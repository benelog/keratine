# Decisions: HPACK

One part of the decisions; `notes/decisions.md` lists the others.
HTTP/2, which takes it, is in `http2.md` for `kera-h2` and the client and in `http2-server.md` for the server.

## HPACK: `kera-hpack` (#28)

HTTP/2 compresses header fields with HPACK (RFC 7541), and whatever a peer sends passes through its decoder.
HPACK depends on nothing in HTTP/2's framing and is the part with the most state, so it is a crate of its own that depends on std alone, as the other `kera-*` crates do, and `keratine-client` (#29) and any later server take it from there.
What a peer sends is read by plain Rattle with contracts, as the HTTP/1.1 head parser is; "What is proved about HPACK" in `decisions/proofs.md` lists the claims.

The decoder:

- **One `Decoder` for each direction of a connection.**
  The dynamic table lasts from block to block, so the decoder keeps it, and every block of the connection passes through it in order.
- **An error ends the decoder.**
  A block that fails may have changed the table already, and HTTP/2 ends the connection with `COMPRESSION_ERROR` anyway, so every later block is refused with `HpackError::Failed` instead of being read against a table that the peer doesn't have.
- **The table's limit is the decoder's `SETTINGS_HEADER_TABLE_SIZE`.**
  `set_max_table_size` takes it once the peer has acknowledged it; a size update above it is refused (RFC 7541, 6.3).
  If it falls below the table's capacity, the table shrinks at once, and the next block has to start with a size update (4.2), or it is refused.
  A size update after a field is refused too.
  No limit is above 2^32 - 1, the largest value that SETTINGS can carry, so a table's size can't overflow.
- **The dynamic table is a ring buffer, std's `VecDeque` (#42).**
  RFC 7541, 2.3.2 describes the table as a FIFO: an entry is added at one end and evicted from the other, and an index counts from the newest.
  With a `Vec`, evicting the oldest by `remove(0)` moved every other entry, so a peer that made each field evict one, in a table that a server set large, made the decoder do work quadratic in the number of entries.
  `push_back`, `pop_front` and `get` on a `VecDeque` each take constant time, and the library's contracts see it as the list of its elements from the front, as they see a `Vec`, so `fits` and `Names` read the same and were proved again unchanged.
  A test fills a table of 64 KiB with 1771 entries of 37 bytes and adds 4000 in all, so each of the first 1771 is evicted, the oldest first.
- **A limit on the decoded list, 64 KiB until the caller sets one.**
  `set_max_header_list_size` takes `SETTINGS_MAX_HEADER_LIST_SIZE`, counted as HTTP/2 counts it, 32 bytes more than each name and value.
  HTTP/2 has no limit until that setting sets one, but an index of one byte can repeat an entry of 4 KiB, so a decoder without one could be made to hold thousands of times what it was sent.
- **Integers take at most five bytes after their prefix.**
  Five carry 35 bits, more than any `u32` that HTTP/2 can set, and the bound is part of `Integer` in the spec, so no input can overflow the sum.
- **Huffman code is decoded by a check against Appendix B.**
  The code is canonical, so for each length the tables `FIRST`, `COUNT`, `OFFSET` and `SYMBOLS` find the one symbol whose code it could be, and then `next_symbol` checks that symbol's code and length in `CODES` and `LENGTHS`, which are Appendix B as it is printed.
  The proof needs only that check, so the quick lookup needs no proof of its own: a mistake in it could refuse a string, never accept a wrong one.
  All six tables were generated from the RFC's text by a script, and checked against the hpack package for Python.

The encoder is dialect code, since only the program's own fields reach it, and it is proved memory safe only.

- **It starts with no dynamic table and no Huffman code,** which is always correct: each field is an index of the static table or a literal.
  `with_table_size` and `with_huffman` turn each on.
- **A smaller table than the decoder's needs no size update.**
  The encoder only evicts sooner than the decoder, and it only names entries that both still hold, so `with_table_size(256)` writes RFC 7541's C.5 and C.6 byte for byte with a decoder of 4096.
  `set_max_table_size` takes the peer's `SETTINGS_HEADER_TABLE_SIZE`, and the next block starts with the smallest size since the last block, if that was lower, and then the last (4.2).
- **What it writes:** an index where an entry has the name and the value, the lowest index first, so the static table's before the dynamic table's; otherwise the name's lowest index, or a literal name; with incremental indexing, unless the field is sensitive, which is never indexed and never sent as an index.
- **Huffman code where it is no longer than the bytes.**
  C.6.2 codes `307` in three bytes, as long as the literal, so "shorter" would not write the RFC's examples.

Rejected:

- A Huffman decoder by a table of states, 4 or 8 bits at a time, as nghttp2 and h2 do.
  It is faster, but the table would be generated and unproved, and proving it equal to Appendix B takes a lemma about every state.
  Strings in headers are short, and the lookup above takes at most 26 steps a symbol.
- A ring buffer of our own over a `Vec`, with a head and indices modulo its length, as most implementations keep the table.
  Its contracts would see slots and a head, so `Names` would need a lemma from a position in the ring to the k-th newest entry, which `VecDeque` already proves in the library.
- An encoder that picks the table's entries, or Huffman code, by what it saves.
  The decoder has to read every form, and an encoder that always does the same thing is easier to check against the RFC.
