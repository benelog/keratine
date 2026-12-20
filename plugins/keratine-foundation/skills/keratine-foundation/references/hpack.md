# HPACK: `kera-hpack`

`kera-hpack` is HPACK (RFC 7541), the header compression of HTTP/2, over Rattle's std alone.
It knows nothing of HTTP/2's frames: a program gives it the bytes of a header block, after joining HEADERS and its CONTINUATION frames, and takes fields back.

```starlark
deps = [
    "@keratine//kera-hpack:kera_hpack",
    "@rattle//library/std",
]
```

```rust
use kera_hpack::{Decoder, Encoder, Field, HpackError, Indexing};
```

## One decoder and one encoder a connection

The dynamic table lasts from block to block, so every block that one side of a connection sends passes through the same `Decoder`, in the order the blocks arrive, and every block sent passes through the same `Encoder`.
A decoder made per block, or shared by two connections, decodes the second block wrong.

```rust
let mut encoder = Encoder::new().with_table_size(4096).with_huffman(true);
let mut block = Vec::new();
encoder.encode(&[Field::new(":method", "GET"), Field::new(":path", "/")], &mut block);

let mut decoder = Decoder::new();
decoder.set_max_header_list_size(16384);
let fields: Vec<Field> = decoder.decode(&block)?;    // Result<Vec<Field>, HpackError>
```

| Call | What it does |
|---|---|
| `Decoder::new()` | A table of `DEFAULT_TABLE_SIZE`, 4096 bytes, and a list limit of `DEFAULT_MAX_HEADER_LIST_SIZE`, 64 KiB |
| `Decoder::with_max_table_size(n)` | A table of at most `n` bytes |
| `decoder.set_max_table_size(n)` | The limit this side sent as `SETTINGS_HEADER_TABLE_SIZE`, once the peer acknowledged it; if it is lower, the next block has to start with a size update |
| `decoder.set_max_header_list_size(n)` | The limit this side sent as `SETTINGS_MAX_HEADER_LIST_SIZE`, counted as `Field::size` does |
| `decoder.decode(&block)` | The block's fields, in order |
| `Encoder::new()` | No dynamic table and no Huffman code, which any decoder reads |
| `.with_table_size(n)`, `.with_huffman(true)` | A dynamic table of `n` bytes, and Huffman code where it is shorter |
| `encoder.set_max_table_size(peer)` | The peer's `SETTINGS_HEADER_TABLE_SIZE`; the next block starts with the size updates it owes |
| `encoder.encode(&fields, &mut out)` | Appends a block to `out` |
| `encoder.encode_field(name, value, Indexing::Without, &mut out)` | One field, with its indexing chosen: `Incremental`, `Without` or `Never` |

`Field` has `name` and `value` as `Vec<u8>`, since HTTP/2 field values may hold any byte but a few, and `sensitive`.
`Field::sensitive("authorization", token)` is sent never-indexed, so it stays out of every dynamic table on the way.

## Errors

Every `HpackError` is a `COMPRESSION_ERROR` in HTTP/2, which ends the connection: after one, the decoder's table is unknown, and it refuses every later block with `HpackError::Failed`.
`error.message()` gives a sentence for a log.

| Variant | What the block did |
|---|---|
| `Truncated` | Ended inside a field |
| `IntegerTooLong` | Held an integer longer than five bytes after its prefix |
| `BadIndex` | Named index 0 or an entry past the table |
| `BadHuffman` | Held a Huffman string with bad padding, EOS, or a code that isn't one |
| `TableSizeTooLarge` | Asked for a table larger than the decoder allows |
| `LateSizeUpdate` | Put a size update after a field |
| `MissingSizeUpdate` | Didn't start with the update a lowered limit needs |
| `ListTooLarge` | Decoded to more than the list limit |
| `Failed` | Came after a block that failed |

## What is proved

The decoder is plain Rattle with contracts, and every function in it is total, so no block can panic the program.
The build proves that it never reads past a block, accepts Huffman code only with at most 7 bits of EOS's padding, keeps its dynamic table within the limit, accepts only indices that name an entry, and returns a list only within the caller's limit.
The encoder is proved memory safe only, and RFC 7541's Appendix C tests both.
