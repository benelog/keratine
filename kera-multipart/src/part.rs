use std::borrow::Cow;

use crate::error::MultipartError;
use crate::head::{boundary_of, read_head};
use crate::reason::Reason;
use crate::split::sections;

/// How much a body may ask of its reader, beside its own length: many empty parts are cheap to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most parts, 1,000 by default.
    pub parts: usize,
    /// The most bytes of header fields in a part, 8,192 by default.
    pub head_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { parts: 1000, head_bytes: 8192 }
    }
}

/// One field of a form: a text, or a file. Everything in it is a slice of the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part<'a> {
    name: &'a str,
    filename: Option<&'a str>,
    content_type: Option<&'a str>,
    content: &'a [u8],
}

impl<'a> Part<'a> {
    /// The field's name in the form.
    pub fn name(&self) -> Cow<'a, str> {
        unescape(self.name)
    }

    /// The file's name, for a part that is a file, and an empty one for a file input that was left empty.
    ///
    /// It is text that the client chose, so it can be `../../etc/passwd`, hold a line's end, or be the name of another
    /// upload: never use it as a path.
    pub fn filename(&self) -> Option<Cow<'a, str>> {
        match self.filename {
            Some(filename) => Some(unescape(filename)),
            None => None,
        }
    }

    /// Whether the part has a file name, which is what tells a file from a text.
    pub fn is_file(&self) -> bool {
        self.filename.is_some()
    }

    /// The content type that the client gave, which it took from the file's name or made up. A text has none.
    pub fn content_type(&self) -> Option<&'a str> {
        self.content_type
    }

    /// The bytes of the file, or of the text.
    pub fn content(&self) -> &'a [u8] {
        self.content
    }

    /// The content as text, or `None` if it isn't UTF-8.
    pub fn text(&self) -> Option<&'a str> {
        match std::str::from_utf8(self.content) {
            Ok(text) => Some(text),
            Err(_) => None,
        }
    }
}

/// The parts of `body` in the order they came, by the boundary that the request's `Content-Type` gives.
pub fn parse<'a>(content_type: &str, body: &'a [u8]) -> Result<Vec<Part<'a>>, MultipartError> {
    parse_within(content_type, body, &Limits::default())
}

/// `parse` with limits of the caller's.
pub fn parse_within<'a>(content_type: &str, body: &'a [u8], limits: &Limits) -> Result<Vec<Part<'a>>, MultipartError> {
    let boundary = match boundary_of(content_type.as_bytes()) {
        Ok(boundary) => boundary,
        Err(reason) => return Err(MultipartError::new(reason)),
    };
    let sections = match sections(body, boundary, limits.parts, limits.head_bytes) {
        Ok(sections) => sections,
        Err(refused) if refused.reason == Reason::NoStart => return Err(MultipartError::new(refused.reason)),
        Err(refused) => return Err(MultipartError::in_part(refused.reason, refused.parts)),
    };
    let mut parts = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        let head = match read_head(section.head) {
            Ok(head) => head,
            Err(reason) => return Err(MultipartError::in_part(reason, i)),
        };
        let not_utf8 = MultipartError::in_part(Reason::NotUtf8, i);
        parts.push(Part {
            name: text_of(head.name).ok_or(not_utf8)?,
            filename: optional_text(head.filename).ok_or(not_utf8)?,
            content_type: optional_text(head.content_type).ok_or(not_utf8)?,
            content: section.content,
        });
    }
    Ok(parts)
}

/// Whether a `Content-Type` is `multipart/form-data`, whatever its parameters are.
pub fn is_form_data(content_type: &str) -> bool {
    let end = content_type.find([';', ' ', '\t']).unwrap_or(content_type.len());
    content_type[..end].eq_ignore_ascii_case("multipart/form-data")
}

fn text_of(bytes: &[u8]) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(_) => None,
    }
}

/// `Some(None)` if there is nothing, and `None` if what there is isn't UTF-8.
fn optional_text(bytes: Option<&[u8]>) -> Option<Option<&str>> {
    match bytes {
        None => Some(None),
        Some(bytes) => match text_of(bytes) {
            Some(text) => Some(Some(text)),
            None => None,
        },
    }
}

/// A name without the three escapes that HTML has a browser write in it, `%22`, `%0D` and `%0A`. No other `%` is an
/// escape, and a browser doesn't escape one that was in the name, so `100%25.txt` stays as it is.
fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('%') {
        return Cow::Borrowed(text);
    }
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        plain.push_str(&rest[..at]);
        let escape = &rest[at..];
        let (character, taken) = if escape.starts_with("%22") {
            ('"', 3)
        } else if escape.starts_with("%0D") || escape.starts_with("%0d") {
            ('\r', 3)
        } else if escape.starts_with("%0A") || escape.starts_with("%0a") {
            ('\n', 3)
        } else {
            ('%', 1)
        };
        plain.push(character);
        rest = &escape[taken..];
    }
    plain.push_str(rest);
    Cow::Owned(plain)
}
