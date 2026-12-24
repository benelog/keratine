# Files built into a program: `kera-embed`

Rattle has no `include_bytes!`, and a file read at run time has to ship beside the executable and be found there; under `bazel run` the working directory is the runfiles tree, where a package's files aren't.
`kera-embed` writes a package's files into a crate at build time instead, so the executable carries them.

```starlark
load("@keratine//kera-embed:embed.bzl", "embedded_files")

# A crate named app_files, whose files are found by their paths with "data/" taken off.
embedded_files(name = "app_files", srcs = glob(["data/**"]), strip_prefix = "data/")

rattle_binary(
    name = "tool",
    deps = [":app_files", "@keratine//kera-embed:kera_embed", "@rattle//library/std"],
)
```

```rust
let files: kera_embed::Files = app_files::files();
match files.find("words/en.txt") {
    Some(file) => println!("{} bytes, SHA-256 {}", file.bytes().len(), file.sha256()),
    None => eprintln!("not built in"),
}
for file in files.iter() {          // sorted by path
    println!("{}", file.path());
}
```

## What `embedded_files` takes

- `name` is the crate's name, so it has only letters, digits and `_`, and it must not end in `_files` beside a `rattle_library` of the stem's name, since `rattle_library(name = "x")` declares a target `x_files` of its own.
- `srcs` are files of the calling package, by their paths in it, usually a `glob`. A label of another package (`//other:file`, `:target`) is refused: the path that a file is found by comes from its path in the package.
- `strip_prefix` is taken off the front of each path, `"static/"` with its slash. A file that doesn't start with it stops the build.
- Each path has only letters, digits and `- . _ ~ /`, no empty segment and no `.` or `..` segment, so that a URL names it as it is; the build stops on any other.
- `gzip = True` compresses each file with `kera_gzip::gzip` at build time and keeps the copy where it is shorter than the file; the default, `False`, makes none.
- `max_bytes` is the most bytes that the files have together, their gzip copies included; the default is 524,288. The build stops on more and names the largest files with their sizes. A larger number, such as `max_bytes = 1048576`, takes a proof with up to 5.2 GB of memory for each MiB, about a minute for one, so raise it to what the files need, or serve the largest from elsewhere. Above the default the crate reserves that memory from Bazel, unless `proof_megabytes` is given.
- Other arguments, such as `visibility`, go to the crate's `rattle_library`. `proved = False` among them lifts `max_bytes`, but a proved crate can't depend on one that isn't, so every crate above it, up to the program, needs `proved = False` too. A `select()` for `proved` doesn't lift it.

## What the crate holds

- `files() -> kera_embed::Files`, built anew at each call from constants, so call it once and keep the value; it costs a `Vec` of one entry a file, not a copy of the bytes.
- `Files::find(path) -> Option<&Embedded>` looks the path up as it is, case and all; `iter()`, `len()` and `is_empty()` go over them in the order of their paths.
- `Embedded::path()` is the path, `bytes()` is `&'static [u8]`, and `sha256()` is the SHA-256 of the bytes in 64 lowercase hex digits, computed by the build, which makes an HTTP `ETag` or a cache key.
- Each file is a constant byte string in the generated source, with printable ASCII kept as it is, and one of over 65,536 bytes is a static of pieces of that length, which `bytes()` still gives as one slice with no copy; the source is under `bazel-bin/PACKAGE/NAME/lib.rs`.
- `Embedded::gzip() -> Option<&kera_embed::Gzipped>` is the build's gzip copy, if `gzip = True` and the copy came out shorter; `Gzipped::bytes()` is one gzip member, the same bytes as `kera_gzip::gzip` of the file, and `Gzipped::sha256()` is the SHA-256 of those bytes, not of the file.
- Changing a file means rebuilding. Nothing is read from the disk at run time, and nothing is compressed: a web application serves the files, and their copies, with `keratine-static`, which the keratine-web skill covers.
