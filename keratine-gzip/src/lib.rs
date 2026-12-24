//! gzip for a Keratine application's responses, where no proxy in front compresses them.
//!
//! Behind nginx or Caddy the proxy compresses, and an application needs nothing here. Cloud Run's front end, and
//! others like it, terminate TLS and send on what the container answers as it is, so there the application
//! compresses or sends everything in full. One call turns it on, after the application's other `after` filters:
//!
//! ```ignore
//! let mut app = routes::build(repository);
//! app.after(keratine_gzip::filter);
//! ```
//!
//! A response goes out as gzip when the request's `Accept-Encoding` takes gzip, when it has no `Content-Encoding`
//! yet, when it is not a 206 and its status allows a body, when its body is at least `MIN_SIZE` bytes, when its type
//! shrinks (`compressible`), and when the gzip is smaller. Every response says `Vary: Accept-Encoding`, since one URL
//! is sent both ways. A proxy in front follows the same rule about `Content-Encoding`, so nothing is compressed twice,
//! and a body that a handler compressed ahead, such as a static file at startup, is sent as it is.

use keratine::{Request, Response, Status};

/// A smaller body gains nothing, or grows.
pub const MIN_SIZE: usize = 512;

/// A partial response is a range of a representation's bytes, and compressing the range would make another one.
const PARTIAL_CONTENT: Status = Status(206);

/// Whether a body of this type shrinks. Formats that are compressed already, such as PNG, are left out.
pub fn compressible(content_type: &str) -> bool {
    let media_type = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    media_type.starts_with("text/")
        || matches!(
            media_type.as_str(),
            "application/javascript"
                | "application/json"
                | "application/xml"
                | "application/manifest+json"
                | "application/xhtml+xml"
                | "image/svg+xml"
        )
}

/// Whether the request's `Accept-Encoding` takes gzip (RFC 9110, 12.5.3): it names `gzip` (or `x-gzip`) with a weight
/// that isn't 0, or names `*` with such a weight and not gzip. Every field of the name is read, as one list.
pub fn accepts_gzip(req: &Request) -> bool {
    let mut any = false;
    for value in req.headers().get_all("Accept-Encoding") {
        for coding in value.split(',') {
            let (name, params) = match coding.split_once(';') {
                Some((name, params)) => (name, params),
                None => (coding, ""),
            };
            let name = name.trim();
            if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                return !weighs_zero(params);
            }
            if name == "*" {
                any = !weighs_zero(params);
            }
        }
    }
    any
}

/// Whether a coding's parameters give it the weight 0, as `q=0`, `q=0.` or `q=0.000`, which refuses it.
fn weighs_zero(params: &str) -> bool {
    for param in params.split(';') {
        let Some((key, value)) = param.split_once('=') else { continue };
        if !key.trim().eq_ignore_ascii_case("q") {
            continue;
        }
        let Some(rest) = value.trim().strip_prefix('0') else { return false };
        if rest.is_empty() {
            return true;
        }
        return match rest.strip_prefix('.') {
            Some(digits) => digits.bytes().all(|digit| digit == b'0'),
            None => false,
        };
    }
    false
}

/// Whether `response` is one to compress: large enough, of a type that shrinks, with a whole body in memory, and not
/// encoded yet.
pub fn wants_gzip(response: &Response) -> bool {
    let status = response.status();
    !response.headers().contains("Content-Encoding")
        && !response.headers().contains("Content-Range")
        && !status.forbids_body()
        && status != PARTIAL_CONTENT
        && response.body().is_some_and(|body| body.len() >= MIN_SIZE)
        && compressible(response.header("Content-Type").unwrap_or(""))
}

/// The `after` filter: every response says that it varies by `Accept-Encoding`, and goes out compressed to a client
/// that takes gzip if `wants_gzip` and if the gzip is smaller.
///
/// A HEAD is answered by its GET route, whose body this compresses too, so its `Content-Length` and
/// `Content-Encoding` are those that the GET would have had, as RFC 9110, 9.3.2, asks. A strong `ETag` becomes weak,
/// since the gzip is another representation of the same content.
pub fn filter(req: &Request, response: Response) -> Response {
    let response = if varies_by_encoding(&response) { response } else { response.add_header("Vary", "Accept-Encoding") };
    if !accepts_gzip(req) || !wants_gzip(&response) {
        return response;
    }
    let Some(body) = response.body() else { return response };
    let packed = kera_gzip::gzip(body);
    if packed.len() >= body.len() {
        return response;
    }
    weaken_etag(response).with_body(packed).with_header("Content-Encoding", "gzip")
}

/// Whether a `Vary` field already names `Accept-Encoding`, or `*`, which covers it.
fn varies_by_encoding(response: &Response) -> bool {
    for value in response.headers().get_all("Vary") {
        for name in value.split(',') {
            let name = name.trim();
            if name == "*" || name.eq_ignore_ascii_case("Accept-Encoding") {
                return true;
            }
        }
    }
    false
}

/// `W/"x"` for a strong `"x"`, as nginx does: a strong validator names one representation's bytes, and the gzip is
/// other bytes (RFC 9110, 8.8.1), while a weak one still matches in `If-None-Match`, which compares weakly.
fn weaken_etag(response: Response) -> Response {
    let weak = match response.header("ETag") {
        Some(tag) if !tag.starts_with("W/") => format!("W/{}", tag),
        _ => return response,
    };
    response.with_header("ETag", &weak)
}

#[cfg(test)]
mod tests;
