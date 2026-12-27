# kera-multipart

Reads and writes `multipart/form-data` (RFC 7578), the format of a web form with files, over nothing but Rattle's standard library.
It is a crate of [Keratine](https://github.com/benelog/keratine), and a program can take it without the web framework.

`parse` reads a body that is in memory, and its parts are slices of it.

```rust
use kera_multipart::{parse, Form};

let form = Form::new()
    .with_text("title", "a cat")
    .with_file("photo", "cat.png", "image/png", vec![1, 2, 3]);
let (content_type, body) = form.encode();

for part in parse(&content_type, &body)? {
    match part.filename() {
        Some(filename) => println!("{}: {} bytes called {}", part.name(), part.content().len(), filename),
        None => println!("{} = {:?}", part.name(), part.text()),
    }
}
```

| A form | Whole, in memory | In pieces, for files of any size |
|---|---|---|
| read | `parse` | `FormReader`, which is given the body as it comes |
| written | `Form` | `FormOutline` and its `FormWriter`, which never see a file's content |

- **Never use a part's `filename()` as a path.**
  It is text that the client chose, such as `../../etc/passwd`.
- **The length of a body in memory is the caller's to bound.**
  The number of parts, the length of their header fields and, in a `FormReader`, that of a text have limits, which `Limits` changes.
- **A form that two readers could take two ways is refused**, with a `MultipartError` that says what was wrong and at which part.
- **The crate does no I/O**, except that `FormOutline::new` reads `/dev/urandom` for its boundary, so it serves a program that blocks and one that awaits.

The build proves the whole crate memory safe, and that no body can panic the functions that take it apart.
It proves too that the parts are the body between its boundaries with nothing left out, wherever the body was cut into pieces.
What a part's name and file name are read as is tested and not proved, and so is the writer, against the readers and against what curl and Chrome sent.

[The guide](https://github.com/benelog/keratine/blob/main/plugins/keratine-foundation/skills/keratine-foundation/references/multipart.md) has the rest, with an example of each type, and [the decisions](https://github.com/benelog/keratine/blob/main/notes/decisions/requests.md) say why it is built this way.
The proofs' claims are in [`proofs.md`](https://github.com/benelog/keratine/blob/main/notes/decisions/proofs.md), under "What is proved about multipart forms".

A program that takes Keratine as a Bazel module takes this crate from there too, as `@keratine//kera-multipart:kera_multipart`, and from nowhere else: Keratine's server uses it, and Rattle refuses two crates of one name in a program.
