//! Writes files into a Rattle crate's root, since Rattle has no `include_bytes!`.
//!
//! `kera_embed_tool [--gzip] OUT PATH=FILE...` writes OUT, a crate root whose `files()` returns a `kera_embed::Files`
//! over each FILE's bytes, found by its PATH, with its SHA-256. With `--gzip`, each file is compressed with
//! `kera_gzip::gzip`, and the copy is written beside it, with its own SHA-256, where it is shorter than the file.
//! `embedded_files` in `kera-embed/embed.bzl` runs it; the shape of the output comes from til's `tools/embed`
//! (benelog/til, commit 64c580b), with the digest and the copies added.

use std::io::Write;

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

/// The crate's root for `files`, pairs of a path and its bytes, which are sorted by path and have no path twice, with
/// a gzip copy of each file that shrinks if `gzip`.
fn generate(files: &[(String, Vec<u8>)], gzip: bool) -> String {
    let mut source = String::from(
        "//! Written by //kera-embed/tool from the files that `embedded_files` names. Edit those, not this file.\n\n",
    );
    let mut copies: Vec<Option<Vec<u8>>> = Vec::with_capacity(files.len());
    for (index, (path, bytes)) in files.iter().enumerate() {
        source.push_str(&format!("/// `{}`\nconst FILE_{}: &[u8] = b\"{}\";\n\n", path, index, literal(bytes)));
        let copy = if gzip { gzip_copy(bytes) } else { None };
        if let Some(packed) = &copy {
            source.push_str(&format!("/// `{}` as gzip\nconst GZIP_{}: &[u8] = b\"{}\";\n\n", path, index, literal(packed)));
        }
        copies.push(copy);
    }
    source.push_str("/// Every file, found by its path.\npub fn files() -> kera_embed::Files {\n    kera_embed::Files::new(vec![\n");
    for (index, ((path, bytes), copy)) in files.iter().zip(copies.iter()).enumerate() {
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

/// The pairs of `PATH=FILE` arguments, checked and sorted by path.
fn read_files(pairs: &[String]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let Some((path, file)) = pair.split_once('=') else {
            return Err(format!("{} is not PATH=FILE", pair));
        };
        check_path(path)?;
        let bytes = std::fs::read(file).map_err(|error| format!("cannot read {}: {}", file, error))?;
        files.push((path.to_string(), bytes));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    for pair in files.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(format!("two files have the path {}", pair[0].0));
        }
    }
    Ok(files)
}

fn run(args: &[String]) -> Result<(), String> {
    let gzip = args.first().is_some_and(|arg| arg == "--gzip");
    let args = if gzip { args.get(1..).unwrap_or(&[]) } else { args };
    let out = args.first().ok_or("usage: kera_embed_tool [--gzip] OUT PATH=FILE...")?;
    let files = read_files(args.get(1..).unwrap_or(&[]))?;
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
