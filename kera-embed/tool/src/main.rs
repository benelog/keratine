//! Writes files into a Rattle crate's root, since Rattle has no `include_bytes!`.
//!
//! `kera_embed_tool [--gzip] [--unproved] OUT PATH=FILE...` writes OUT, a crate root whose `files()` returns a
//! `kera_embed::Files` over each FILE's bytes, found by its PATH, with its SHA-256. With `--gzip`, each file is
//! compressed with `kera_gzip::gzip`, and the copy is written beside it, with its own SHA-256, where it is shorter than
//! the file. A file of over 65,536 bytes is refused, since Rattle has no proof of so long a byte string, unless
//! `--unproved` says that the crate isn't proved. `embedded_files` in `kera-embed/embed.bzl` runs it; the shape of the
//! output comes from til's `tools/embed` (benelog/til, commit 64c580b), with the digest and the copies added.

use std::io::Write;

/// The longest byte string that Rattle has a proof of, in a crate that a file goes into as one: it stops at a longer
/// one with `no proof can be generated yet for so long a string, constant or static`, which names no file.
const MAX_PROVED_BYTES: usize = 65_536;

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

/// Refuses files that are too long for a proved crate, naming each of them, so that one build shows them all.
///
/// The files alone are looked at, since a gzip copy, a byte string of its own, is kept only where it is shorter.
fn check_sizes(files: &[Source]) -> Result<(), String> {
    let mut refused = String::new();
    for source in files {
        if source.bytes.len() > MAX_PROVED_BYTES {
            refused.push_str(&format!("\n  {} has {} bytes", source.file, source.bytes.len()));
        }
    }
    if refused.is_empty() {
        return Ok(());
    }
    Err(format!(
        "embedded_files can't put a file of over {} bytes into a proved program, so serve it from elsewhere or make it \
         smaller:{}",
        MAX_PROVED_BYTES, refused
    ))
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

/// The gzip copy of `bytes`, if it is shorter: a file that doesn't shrink is sent as it is, and costs no copy.
fn gzip_copy(bytes: &[u8]) -> Option<Vec<u8>> {
    let packed = kera_gzip::gzip(bytes);
    if packed.len() < bytes.len() { Some(packed) } else { None }
}

/// The crate's root for `files`, which are sorted by path and have no path twice, with a gzip copy of each file that
/// shrinks if `gzip`.
fn generate(files: &[Source], gzip: bool) -> String {
    let mut source = String::from(
        "//! Written by //kera-embed/tool from the files that `embedded_files` names. Edit those, not this file.\n\n",
    );
    let mut copies: Vec<Option<Vec<u8>>> = Vec::with_capacity(files.len());
    for (index, Source { path, bytes, .. }) in files.iter().enumerate() {
        source.push_str(&format!("/// `{}`\nconst FILE_{}: &[u8] = b\"{}\";\n\n", path, index, literal(bytes)));
        let copy = if gzip { gzip_copy(bytes) } else { None };
        if let Some(packed) = &copy {
            source.push_str(&format!("/// `{}` as gzip\nconst GZIP_{}: &[u8] = b\"{}\";\n\n", path, index, literal(packed)));
        }
        copies.push(copy);
    }
    source.push_str("/// Every file, found by its path.\npub fn files() -> kera_embed::Files {\n    kera_embed::Files::new(vec![\n");
    for (index, (Source { path, bytes, .. }, copy)) in files.iter().zip(copies.iter()).enumerate() {
        let digest = kera_sha::to_hex(&kera_sha::sha256(bytes));
        source.push_str(&format!("        kera_embed::Embedded::new(\"{}\", FILE_{}, \"{}\")", path, index, digest));
        if let Some(packed) = copy {
            let digest = kera_sha::to_hex(&kera_sha::sha256(packed));
            source.push_str(&format!(".with_gzip(GZIP_{}, \"{}\")", index, digest));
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
    let (mut gzip, mut proved, mut rest) = (false, true, args);
    while let Some((flag, after)) = rest.split_first() {
        match flag.as_str() {
            "--gzip" => gzip = true,
            "--unproved" => proved = false,
            _ => break,
        }
        rest = after;
    }
    let (out, pairs) = rest.split_first().ok_or("usage: kera_embed_tool [--gzip] [--unproved] OUT PATH=FILE...")?;
    let files = read_files(pairs)?;
    if proved {
        check_sizes(&files)?;
    }
    let source = generate(&files, gzip);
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
