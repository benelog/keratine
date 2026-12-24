# Forms with files: `kera-multipart`

`kera-multipart` reads and writes `multipart/form-data` (RFC 7578), what a browser sends for a form with a file and `curl -F` for any, over Rattle's std alone.
A body is in memory whole, and its parts are slices of it.
In a Keratine application, `req.multipart()?` calls it, and the keratine-web skill covers that.

```rust
// BUILD.bazel: deps = ["@keratine//kera-multipart:kera_multipart", "@rattle//library/std"]

use kera_multipart::{is_form_data, parse, parse_within, Form, Limits, MultipartError, Part, Reason};

let parts: Vec<Part> = parse("multipart/form-data; boundary=AaB03x", &body)?;
for part in &parts {
    match part.filename() {
        Some(filename) => println!("{}: {} bytes called {}", part.name(), part.content().len(), filename),
        None => println!("{} = {}", part.name(), part.text().unwrap_or("not UTF-8")),
    }
}
```

| `Part` | |
|---|---|
| `name() -> Cow<str>` | The field's name; several parts can have one name |
| `filename() -> Option<Cow<str>>` | `Some` for a file, and `Some("")` for a file input that was left empty |
| `is_file() -> bool` | Whether it has a file name |
| `content_type() -> Option<&str>` | What the client says the file is; a text has none |
| `content() -> &[u8]` | The bytes |
| `text() -> Option<&str>` | The content, if it is UTF-8 |

- **Never use `filename()` as a path.** It is text that the client chose, such as `../../etc/passwd`. Keep the bytes under a name of the program's own, and the client's name as data beside it. The content type is the client's word too.
- `parse_within(content_type, &body, &Limits { parts: 50, ..Limits::default() })` sets the limits: `parts`, 1,000 by default, and `head_bytes`, 8,192 bytes of header fields a part. The length of the body is the caller's to bound.
- `is_form_data(content_type)` says whether `parse` is the one to call.
- A `MultipartError` prints what was wrong, as `part 2: there is no name`, and has `reason() -> Reason`, an enum, and `part() -> Option<usize>`, counted from 1.
- It refuses what two readers could take two ways: a repeated `name`, `filename` or `Content-Disposition`, a folded line, a bare LF, `filename*`, and a name that isn't UTF-8.
- `name()` and `filename()` undo `%22`, `%0D` and `%0A`, the escapes that browsers write, and nothing else. A client that writes a quote as `\"` is refused.
- Nothing decodes a `Content-Transfer-Encoding`, and nothing reads a body as it comes.

`Form` writes one:

```rust
let form = Form::new()
    .with_text("title", "a cat")
    .with_file("photo", "cat.png", "image/png", bytes);    // the content is a Vec<u8>, a &str, or what else becomes a Vec<u8>
let (content_type, body): (String, Vec<u8>) = form.encode();
```

Its boundary is one that no part has, so `encode` needs no randomness and can't fail, and the same form gives the same bytes.

The parser is proved to be total, so no body can panic it, and the parts to be the body between its boundaries with nothing left out.
