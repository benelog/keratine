//! Files built into a program, in place of `include_bytes!`, which Rattle doesn't have.
//!
//! `embedded_files` in `kera-embed/embed.bzl` writes a crate whose `files()` returns a `Files` over the bytes of a
//! package's files, each with its SHA-256, which the build computed:
//!
//! ```ignore
//! // BUILD.bazel: embedded_files(name = "app_static", srcs = glob(["static/**"]), strip_prefix = "static/")
//! let files = app_static::files();
//! let style = files.find("style.css");
//! ```
//!
//! A file is found by the path the build gave it, and by no other: nothing is read from the disk at run time, and a
//! path with `..` names no file.
//!
//! With `gzip = True`, the build also compresses each file with `kera-gzip` and keeps the copy where it is smaller,
//! with its own SHA-256, so that a server sends it to a client that takes gzip without compressing at run time.

#![targets("x86_64-linux")]

/// One file: its path under the package's `strip_prefix`, its bytes, their SHA-256 in lowercase hex, and a gzip copy
/// if the build made one.
#[derive(Clone, Copy, Debug)]
pub struct Embedded {
    path: &'static str,
    bytes: &'static [u8],
    sha256: &'static str,
    gzip: Option<Gzipped>,
}

/// A file's bytes as one gzip member, which the build wrote with `kera_gzip::gzip`, and their own SHA-256.
#[derive(Clone, Copy, Debug)]
pub struct Gzipped {
    bytes: &'static [u8],
    sha256: &'static str,
}

impl Gzipped {
    /// The gzip member, which is shorter than the file.
    pub fn bytes(&self) -> &'static [u8] {
        self.bytes
    }

    /// The SHA-256 of the gzip member, not of the file, in 64 lowercase hex digits.
    pub fn sha256(&self) -> &'static str {
        self.sha256
    }
}

impl Embedded {
    /// A file as the generated crate makes it. The digest is taken as given: the build computed it from the bytes.
    pub fn new(path: &'static str, bytes: &'static [u8], sha256: &'static str) -> Embedded {
        Embedded { path, bytes, sha256, gzip: None }
    }

    /// The file with a gzip copy of its bytes, as the generated crate adds one. The copy and its digest are taken as
    /// given: the build made both from the bytes.
    pub fn with_gzip(self, bytes: &'static [u8], sha256: &'static str) -> Embedded {
        Embedded { gzip: Some(Gzipped { bytes, sha256 }), ..self }
    }

    /// The path, such as `css/site.css`, with no leading `/`.
    pub fn path(&self) -> &'static str {
        self.path
    }

    pub fn bytes(&self) -> &'static [u8] {
        self.bytes
    }

    /// The SHA-256 of the bytes, 64 lowercase hex digits, which changes whenever the bytes do.
    pub fn sha256(&self) -> &'static str {
        self.sha256
    }

    /// The gzip copy, if `embedded_files` was given `gzip = True` and the copy came out shorter than the file.
    pub fn gzip(&self) -> Option<&Gzipped> {
        self.gzip.as_ref()
    }
}

/// The files of one `embedded_files` crate, found by their paths.
#[derive(Clone, Debug)]
pub struct Files {
    /// Sorted by path, with no path twice.
    files: Vec<Embedded>,
}

impl Files {
    /// The table over `files`. Two files with one path are a bug in the build, found when the program starts.
    pub fn new(files: Vec<Embedded>) -> Files {
        let mut files = files;
        files.sort_by(|left, right| left.path.cmp(right.path));
        for pair in files.windows(2) {
            assert!(pair[0].path != pair[1].path, "two embedded files have the path {}", pair[0].path);
        }
        Files { files }
    }

    /// The file at `path`, which has no leading `/`; `None` if there is none.
    pub fn find(&self, path: &str) -> Option<&Embedded> {
        match self.files.binary_search_by(|file| file.path.cmp(path)) {
            Ok(at) => self.files.get(at),
            Err(_) => None,
        }
    }

    /// The files, sorted by path.
    pub fn iter(&self) -> std::slice::Iter<'_, Embedded> {
        self.files.iter()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

#[cfg(test)]
mod tests;
