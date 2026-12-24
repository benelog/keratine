//! Writes files into a Rattle crate's root, since Rattle has no `include_bytes!`.
//!
//! `kera_embed_tool [--gzip] [--max-bytes N] OUT PATH=FILE...` writes OUT, a crate root whose `files()` returns a
//! `kera_embed::Files` over each FILE's bytes, found by its PATH, with its SHA-256. With `--gzip`, each file is
//! compressed with `kera_gzip::gzip`, and the copy is written beside it, with its own SHA-256, where it is shorter than
//! the file. Bytes of over 65,536 are written in pieces, since Rattle has no proof of so long a byte string. With
//! `--max-bytes`, files that have more than N bytes together, their copies included, are refused, since the memory that
//! the crate's proof takes grows with them. `embedded_files` in `kera-embed/embed.bzl` runs it; the shape of the output
//! comes from til's `tools/embed` (benelog/til, commit 64c580b), with the digest and the copies added.

use std::io::Write;

/// The longest array of bytes that Rattle has a proof of: it stops at a longer one with `no proof can be generated yet
/// for so long a string, constant or static`. Bytes that are more go into a static of pieces of this length.
const PIECE_BYTES: usize = 65_536;

const USAGE: &str = "usage: kera_embed_tool [--gzip] [--max-bytes N] OUT PATH=FILE...";

/// How many files a refusal names, the largest first.
const MOST_NAMED: usize = 10;

/// The bytes that a path may have: those that a URL's path takes as they are (RFC 3986, 2.3), and `/`.
fn is_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
}

/// Refuses a path that a request couldn't name as it is, or whose segments would mean something to a file system.
fn check_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("a path is empty".to_string());
    }
    if let Some(byte) = path.bytes().find(|byte| !is_path_byte(*byte)) {
        return Err(format!("{} has {:?}, and a path has only letters, digits and - . _ ~ /", path, byte as char));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("{} has an empty, . or .. segment", path));
        }
    }
    Ok(())
}

/// A file to embed: the path that it is found by, where it was read from, and its bytes.
struct Source {
    path: String,
    file: String,
    bytes: Vec<u8>,
}

/// Refuses files that have more than `max_bytes` together, their copies included, and names the largest of them.
///
/// The sum is compared, not each file's size, since one theorem proves the whole crate, and it takes as much memory for
/// two files as for one of their size.
fn check_sizes(files: &[Source], copies: &[Option<Vec<u8>>], max_bytes: usize) -> Result<(), String> {
    let mut sizes: Vec<(&str, usize, usize)> = Vec::with_capacity(files.len());
    for (source, copy) in files.iter().zip(copies.iter()) {
        sizes.push((source.file.as_str(), source.bytes.len(), copy.as_ref().map_or(0, |packed| packed.len())));
    }
    let sum: usize = sizes.iter().map(|(_, bytes, packed)| bytes + packed).sum();
    if sum <= max_bytes {
        return Ok(());
    }
    sizes.sort_by(|left, right| (right.1 + right.2).cmp(&(left.1 + left.2)));
    let mut message = format!(
        "embedded_files takes {} bytes into a proved crate, gzip copies included, and these files have {}, so serve the \
         largest from elsewhere or raise max_bytes, which takes a proof with more memory:",
        max_bytes, sum
    );
    for (file, bytes, packed) in sizes.iter().take(MOST_NAMED) {
        message.push_str(&format!("\n  {} has {} bytes", file, bytes));
        if *packed > 0 {
            message.push_str(&format!(", and {} as gzip", packed));
        }
    }
    if sizes.len() > MOST_NAMED {
        message.push_str(&format!("\n  and {} smaller files", sizes.len() - MOST_NAMED));
    }
    Err(message)
}

/// `bytes` as the inside of a byte-string literal. Printable ASCII stays as it is, so text files stay readable.
fn literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 4);
    for byte in bytes {
        match *byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            0x20..=0x7e => out.push(*byte as char),
            other => out.push_str(&format!("\\x{:02x}", other)),
        }
    }
    out
}

/// The item that holds `bytes` under `name`: a constant byte string, or, since one of over `PIECE_BYTES` has no proof, a
/// static of pieces of that length, the last with zeros after the bytes' end.
fn declaration(name: &str, bytes: &[u8]) -> String {
    if bytes.len() <= PIECE_BYTES {
        return format!("const {}: &[u8] = b\"{}\";\n\n", name, literal(bytes));
    }
    let pieces = bytes.len().div_ceil(PIECE_BYTES);
    let mut out = format!("static {}: [[u8; {}]; {}] = [\n", name, PIECE_BYTES, pieces);
    for piece in bytes.chunks(PIECE_BYTES) {
        out.push_str(&format!("    *b\"{}{}\",\n", literal(piece), "\\x00".repeat(PIECE_BYTES - piece.len())));
    }
    out.push_str("];\n\n");
    out
}

/// The expression for the `&'static [u8]` of the `length` bytes that `declaration` put under `name`. Pieces lie one
/// after another in the program, so reading them as one slice copies nothing.
fn reading(name: &str, length: usize) -> String {
    if length <= PIECE_BYTES { String::from(name) } else { format!("&{}.as_flattened()[..{}]", name, length) }
}

/// The gzip copy of `bytes`, if it is shorter: a file that doesn't shrink is sent as it is, and costs no copy.
fn gzip_copy(bytes: &[u8]) -> Option<Vec<u8>> {
    let packed = kera_gzip::gzip(bytes);
    if packed.len() < bytes.len() { Some(packed) } else { None }
}

/// The crate's root for `files`, which are sorted by path and have no path twice, with the gzip copy of each file that
/// `copies` has one of, in the same order.
fn generate(files: &[Source], copies: &[Option<Vec<u8>>]) -> String {
    let mut source = String::from(
        "//! Written by //kera-embed/tool from the files that `embedded_files` names. Edit those, not this file.\n\n",
    );
    for (index, (Source { path, bytes, .. }, copy)) in files.iter().zip(copies.iter()).enumerate() {
        source.push_str(&format!("/// `{}`\n{}", path, declaration(&format!("FILE_{}", index), bytes)));
        if let Some(packed) = copy {
            source.push_str(&format!("/// `{}` as gzip\n{}", path, declaration(&format!("GZIP_{}", index), packed)));
        }
    }
    source.push_str("/// Every file, found by its path.\npub fn files() -> kera_embed::Files {\n    kera_embed::Files::new(vec![\n");
    for (index, (Source { path, bytes, .. }, copy)) in files.iter().zip(copies.iter()).enumerate() {
        let digest = kera_sha::to_hex(&kera_sha::sha256(bytes));
        let held = reading(&format!("FILE_{}", index), bytes.len());
        source.push_str(&format!("        kera_embed::Embedded::new(\"{}\", {}, \"{}\")", path, held, digest));
        if let Some(packed) = copy {
            let digest = kera_sha::to_hex(&kera_sha::sha256(packed));
            let held = reading(&format!("GZIP_{}", index), packed.len());
            source.push_str(&format!(".with_gzip({}, \"{}\")", held, digest));
        }
        source.push_str(",\n");
    }
    source.push_str("    ])\n}\n");
    source
}

/// The files of `PATH=FILE` arguments, checked and sorted by path.
fn read_files(pairs: &[String]) -> Result<Vec<Source>, String> {
    let mut files: Vec<Source> = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let Some((path, file)) = pair.split_once('=') else {
            return Err(format!("{} is not PATH=FILE", pair));
        };
        check_path(path)?;
        let bytes = std::fs::read(file).map_err(|error| format!("cannot read {}: {}", file, error))?;
        files.push(Source { path: String::from(path), file: String::from(file), bytes });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    for pair in files.windows(2) {
        if pair[0].path == pair[1].path {
            return Err(format!("two files have the path {}", pair[0].path));
        }
    }
    Ok(files)
}

fn run(args: &[String]) -> Result<(), String> {
    let (mut gzip, mut max_bytes, mut rest) = (false, None, args);
    while let Some((flag, after)) = rest.split_first() {
        match flag.as_str() {
            "--gzip" => gzip = true,
            "--max-bytes" => {
                let (number, others) = after.split_first().ok_or(USAGE)?;
                max_bytes = Some(number.parse::<usize>().map_err(|_| format!("--max-bytes {} is no number", number))?);
                rest = others;
                continue;
            }
            _ => break,
        }
        rest = after;
    }
    let (out, pairs) = rest.split_first().ok_or(USAGE)?;
    let files = read_files(pairs)?;
    let copies: Vec<Option<Vec<u8>>> =
        files.iter().map(|source| if gzip { gzip_copy(&source.bytes) } else { None }).collect();
    if let Some(max_bytes) = max_bytes {
        check_sizes(&files, &copies, max_bytes)?;
    }
    let source = generate(&files, &copies);
    let mut file = std::fs::File::create(out).map_err(|error| format!("cannot write {}: {}", out, error))?;
    file.write_all(source.as_bytes()).map_err(|error| format!("cannot write {}: {}", out, error))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = run(&args) {
        eprintln!("kera_embed_tool: {}", message);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
