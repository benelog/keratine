//! Static files for a Keratine application, built into the program with `kera-embed` and served from memory.
//!
//! `embedded_files` in `kera-embed/embed.bzl` writes a package's files into a crate at build time, and a route serves
//! them:
//!
//! ```ignore
//! // BUILD.bazel: embedded_files(name = "app_static", srcs = glob(["static/**"]), strip_prefix = "static/")
//! let files = StaticFiles::new(app_static::files());
//! app.get("/static/*", move |req: &Request| files.serve(req));
//! ```
//!
//! A file is found in a table by its path, so a path with `..`, or any other that the build didn't write, finds
//! nothing and answers 404. Each response has a `Content-Type` from the file's extension and a strong `ETag` from the
//! SHA-256 that the build computed, and a request whose `If-None-Match` names that tag gets a 304 with no body.
//!
//! With `embedded_files(..., gzip = True)`, the build keeps a gzip copy of each file that shrinks, and a client whose
//! `Accept-Encoding` takes gzip gets the copy as it is, with `Content-Encoding: gzip` and the copy's own strong
//! `ETag`; nothing is compressed at run time, and every response for such a file says `Vary: Accept-Encoding`.
//!
//! A GET with one byte range gets it in a 206, of the copy when the copy is sent, and one whose ranges miss every byte
//! gets a 416; several ranges get the whole file, and an `If-Range` that isn't the tag of what is sent gets it too.

use kera_embed::{Embedded, Files};
use keratine::{HandlerResult, HttpError, Method, Request, Response, Status};

mod range;
pub use range::{byte_range, if_range_holds, Ranged};

const PARTIAL_CONTENT: Status = Status(206);
const RANGE_NOT_SATISFIABLE: Status = Status(416);

/// The type of a file whose extension isn't in the table.
pub const UNKNOWN_TYPE: &str = "application/octet-stream";

/// The types by extension, which `with_type` adds to and overrides.
const TYPES: [(&str, &str); 29] = [
    ("avif", "image/avif"),
    ("css", "text/css; charset=utf-8"),
    ("csv", "text/csv; charset=utf-8"),
    ("gif", "image/gif"),
    ("htm", "text/html; charset=utf-8"),
    ("html", "text/html; charset=utf-8"),
    ("ico", "image/x-icon"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("js", "text/javascript; charset=utf-8"),
    ("json", "application/json"),
    ("map", "application/json"),
    ("md", "text/markdown; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("otf", "font/otf"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("ttf", "font/ttf"),
    ("txt", "text/plain; charset=utf-8"),
    ("wasm", "application/wasm"),
    ("webm", "video/webm"),
    // A manifest sent as text/plain is not one, and Go's table, which til's first version took, has none.
    ("webmanifest", "application/manifest+json"),
    ("webp", "image/webp"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("xml", "application/xml"),
];

/// The files of an `embedded_files` crate, with the types to send them as.
#[derive(Clone, Debug)]
pub struct StaticFiles {
    files: Files,
    /// The application's own types, by lowercase extension, looked at before `TYPES`.
    types: Vec<(String, String)>,
}

impl StaticFiles {
    pub fn new(files: Files) -> StaticFiles {
        StaticFiles { files, types: Vec::new() }
    }

    /// Sends files whose name ends in `.extension` as `content_type`, in place of the table's type or
    /// `application/octet-stream`. The extension is matched without regard to case, with or without its dot.
    pub fn with_type(mut self, extension: &str, content_type: &str) -> StaticFiles {
        let extension = extension.strip_prefix('.').unwrap_or(extension).to_ascii_lowercase();
        self.types.retain(|(known, _)| *known != extension);
        self.types.push((extension, content_type.to_string()));
        self
    }

    /// The type that a file at `path` is sent as.
    pub fn content_type(&self, path: &str) -> &str {
        let name = match path.rsplit_once('/') {
            Some((_, name)) => name,
            None => path,
        };
        let Some((_, extension)) = name.rsplit_once('.') else { return UNKNOWN_TYPE };
        let extension = extension.to_ascii_lowercase();
        for (known, content_type) in &self.types {
            if *known == extension {
                return content_type;
            }
        }
        for (known, content_type) in TYPES.iter() {
            if *known == extension {
                return content_type;
            }
        }
        UNKNOWN_TYPE
    }

    pub fn files(&self) -> &Files {
        &self.files
    }

    /// The handler of a route that ends in `*`, such as `/static/*`: the file at the rest of the path, or a 404.
    pub fn serve(&self, req: &Request) -> HandlerResult {
        let path = req.path_param("*")?;
        self.serve_path(req, path)
    }

    /// The file at `path`, which has no leading `/`, as a response to `req`: a 200 with its bytes, a 304 if `req`'s
    /// `If-None-Match` names its tag, or a 404 if there is no such file.
    ///
    /// A file with a gzip copy goes as the copy to a request whose `Accept-Encoding` takes gzip, with
    /// `Content-Encoding: gzip` and the copy's tag (`gzip_etag`), and every response for it, 304s too, says
    /// `Vary: Accept-Encoding`, since the same URL is sent both ways.
    ///
    /// A GET's `Range` is read over the bytes that are sent, the copy's or the file's (RFC 9110, 14): one satisfiable
    /// byte range is a 206 with `Content-Range`, a range that has no byte of them is a 416 with
    /// `Content-Range: bytes */LENGTH`, and anything else, several ranges among it, is the whole 200, as `byte_range`
    /// says. An `If-Range` is compared strongly with the tag of the bytes that are sent, and the whole 200 goes if it
    /// isn't that tag; `If-None-Match` is read first, so a tag that it names is still a 304. A HEAD's `Range` is ignored,
    /// since the RFC defines ranges for GET alone, and 200s and 206s say `Accept-Ranges: bytes`.
    pub fn serve_path(&self, req: &Request, path: &str) -> HandlerResult {
        let Some(file) = self.files.find(path) else {
            return Err(HttpError::not_found(&format!("no file {}", path)));
        };
        let packed = match file.gzip() {
            Some(gzip) if keratine_gzip::accepts_gzip(req) => Some(gzip),
            _ => None,
        };
        let (bytes, digest) = match packed {
            Some(gzip) => (gzip.bytes(), gzip.sha256()),
            None => (file.bytes(), file.sha256()),
        };
        let tag = format!("\"{}\"", digest);
        let ranged = requested_range(req, digest, bytes.len());
        let response = if none_match(&req.headers().get_all("If-None-Match"), digest) {
            Response::empty(Status::NOT_MODIFIED)
        } else if ranged == Ranged::Unsatisfiable {
            // It has no body, so it has no `Content-Encoding`, as a 304 has none.
            Response::empty(RANGE_NOT_SATISFIABLE).with_header("Content-Range", &format!("bytes */{}", bytes.len()))
        } else {
            let whole = || Response::bytes(self.content_type(path), bytes.to_vec());
            let response = match ranged {
                // `byte_range` keeps `start < end <= bytes.len()`; were it wrong, the whole file would go.
                Ranged::Part { start, end } => match bytes.get(start..end) {
                    Some(part) if !part.is_empty() => Response::bytes(self.content_type(path), part.to_vec())
                        .with_status(PARTIAL_CONTENT)
                        .with_header("Content-Range", &format!("bytes {}-{}/{}", start, end - 1, bytes.len())),
                    _ => whole(),
                },
                _ => whole(),
            };
            let response = response.with_header("Accept-Ranges", "bytes");
            if packed.is_some() { response.with_header("Content-Encoding", "gzip") } else { response }
        };
        Ok(Self::finish(file, response, &tag))
    }

    /// Adds the fields that every response for `file` has: its `ETag`, and `Vary` if it has a gzip copy.
    fn finish(file: &Embedded, response: Response, tag: &str) -> Response {
        let response = response.with_header("ETag", tag);
        if file.gzip().is_some() {
            return response.add_header("Vary", "Accept-Encoding");
        }
        response
    }
}

/// What `req` asks of a representation of `length` bytes whose tag has the opaque part `opaque`: a GET with one `Range`
/// field, and no `If-Range` or one that holds, gets what `byte_range` reads in it, and every other request the whole.
fn requested_range(req: &Request, opaque: &str, length: usize) -> Ranged {
    if req.method() != Method::Get {
        return Ranged::Whole;
    }
    let ranges = req.headers().get_all("Range");
    // Range is no list, so two fields are no valid one.
    if ranges.len() != 1 {
        return Ranged::Whole;
    }
    let Some(range) = ranges.first() else { return Ranged::Whole };
    let conditions = req.headers().get_all("If-Range");
    if !conditions.is_empty() && !if_range_holds(&conditions, opaque) {
        return Ranged::Whole;
    }
    byte_range(range, length)
}

/// The strong entity tag of `file`: its SHA-256 in quotes, which changes whenever its bytes do.
pub fn etag(file: &Embedded) -> String {
    format!("\"{}\"", file.sha256())
}

/// The strong entity tag of `file`'s gzip copy, the SHA-256 of the copy's bytes in quotes, if it has one.
///
/// The copy is other bytes than the file, so it is another representation with a tag of its own (RFC 9110, 8.8.1),
/// and both tags are strong, since each names one sequence of bytes that never changes while the program runs.
pub fn gzip_etag(file: &Embedded) -> Option<String> {
    file.gzip().map(|gzip| format!("\"{}\"", gzip.sha256()))
}

/// Whether the `If-None-Match` fields `values` name the tag whose opaque part is `opaque`, or are `*`.
///
/// RFC 9110 (13.1.2) compares weakly, so `W/"x"` names `"x"`: a client that got the file as gzip through
/// `keratine-gzip`, which weakens the tag, still gets a 304. A field that stops following the grammar of a list of
/// entity tags (8.8.3) matches nothing from there on, so the worst that a malformed one does is a whole 200.
pub fn none_match(values: &[&str], opaque: &str) -> bool {
    for value in values {
        let mut rest: &str = value;
        loop {
            rest = rest.trim_start_matches(|c: char| c == ' ' || c == '\t' || c == ',');
            if rest.is_empty() {
                break;
            }
            if let Some(after) = rest.strip_prefix('*') {
                if after.trim().is_empty() {
                    return true;
                }
                break;
            }
            let unweak = match rest.strip_prefix("W/") {
                Some(tag) => tag,
                None => rest,
            };
            let Some(quoted) = unweak.strip_prefix('"') else { break };
            let Some((tag, after)) = quoted.split_once('"') else { break };
            if tag == opaque {
                return true;
            }
            rest = after;
        }
    }
    false
}

#[cfg(test)]
mod tests;
