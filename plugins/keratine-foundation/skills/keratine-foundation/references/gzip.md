# gzip: `kera-gzip`

`kera-gzip` compresses to gzip (RFC 1952) and to raw DEFLATE (RFC 1951), over Rattle's std alone.
It only compresses: Keratine has no inflater, for gzip or for DEFLATE.

```starlark
deps = [
    "@keratine//kera-gzip:kera_gzip",
    "@rattle//library/std",
]
```

## The three functions

| Call | What it gives |
|---|---|
| `kera_gzip::gzip(data: &[u8]) -> Vec<u8>` | One gzip member: a 10-byte header with no name, MTIME 0 and OS 255, the DEFLATE stream, the CRC-32 and the length modulo 2^32 |
| `kera_gzip::deflate(data: &[u8]) -> Vec<u8>` | The raw DEFLATE stream, with no header and no checksum; it is what `gzip` puts between its header and its trailer |
| `kera_gzip::crc32(data: &[u8]) -> u32` | The CRC-32 of gzip, zip and PNG |

None of them returns a `Result`: every input compresses, and none panics.
The same input always gives the same bytes, so a compressed file can be cached or compared by its bytes.

```rust
// A response body, as a filter would send it with `Content-Encoding: gzip`; in a Keratine application,
// keratine-gzip's filter does this for every response that gains from it.
let packed = kera_gzip::gzip(body.as_bytes());

// A body for `Content-Encoding: deflate` is zlib's format (RFC 1950), not raw DEFLATE: it needs a 2-byte header
// and an Adler-32 that this crate doesn't write, so send gzip.
```

## What it writes

- LZ77 over a 32 KiB window with hash chains and lazy matching, at the effort of zlib's level 6.
- Each block is the smallest of stored, fixed and dynamic Huffman, so data that doesn't compress grows by 5 bytes every 16 KiB or so, and by the 18 bytes of gzip's header and trailer.
- `htmx.min.js`, 50,917 bytes, becomes 16,377, against 16,350 from `gzip -6`, in about 5 ms of CPU time, which is about 11 MB a second.

## What it leaves out

- **Decompression.** There is no `gunzip` or `inflate`.
- **Levels.** There is one setting, zlib's level 6.
- **Streaming.** The input is one slice and the output one `Vec`, so a body is compressed whole.
- **The optional header fields**: a name, a comment, a time, extra fields.

`notes/decisions/gzip.md` in Keratine's repository says why.
