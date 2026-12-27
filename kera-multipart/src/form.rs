use crate::split::find;

/// What a boundary starts with. In a `Form`'s, ten digits follow, chosen so that no part has the whole.
pub(crate) const PREFIX: &str = "kera-multipart-";
const DIGITS: usize = 10;

/// A form to send as `multipart/form-data`: from a client, or a test. It holds its files, and `encode` copies them into the
/// body; `FormOutline` is for files that don't fit in memory.
///
/// ```ignore
/// let form = Form::new().with_text("title", "a cat").with_file("photo", "cat.png", "image/png", bytes);
/// let (content_type, body) = form.encode();
/// ```
///
/// A name is written as a browser writes it: a quote, a CR and an LF as `%22`, `%0D` and `%0A`, and all else as it is. So a
/// name with a NUL gives a body that `parse` refuses with `Reason::BadField`, as other readers may: no header field may
/// have one (RFC 9110, 5.5), and the format has no other way to write it.
#[derive(Clone, Debug, Default)]
pub struct Form {
    parts: Vec<Written>,
}

#[derive(Clone, Debug)]
struct Written {
    head: String,
    content: Vec<u8>,
}

impl Form {
    /// A form with nothing in it.
    pub fn new() -> Form {
        Form { parts: Vec::new() }
    }

    /// Adds a text field. A name can be added more than once.
    pub fn with_text(mut self, name: &str, value: &str) -> Form {
        self.parts.push(Written { head: text_head(name), content: value.as_bytes().to_vec() });
        self
    }

    /// Adds a file. A content type with a control character, which would end its line, is left out.
    pub fn with_file<B: Into<Vec<u8>>>(mut self, name: &str, filename: &str, content_type: &str, content: B) -> Form {
        self.parts.push(Written { head: file_head(name, filename, content_type), content: content.into() });
        self
    }

    /// The `Content-Type`, which has the boundary, and the body.
    pub fn encode(&self) -> (String, Vec<u8>) {
        let boundary = self.boundary();
        let mut body: Vec<u8> = Vec::new();
        for part in &self.parts {
            push_opening(&mut body, &boundary, &part.head);
            body.extend_from_slice(&part.content);
            body.extend_from_slice(CONTENT_END);
        }
        push_closing(&mut body, &boundary);
        (content_type_of(&boundary), body)
    }

    /// The first boundary that is nowhere in the parts. They are read once, whatever numbers they hold.
    fn boundary(&self) -> String {
        let mut taken: Vec<u64> = Vec::new();
        for part in &self.parts {
            find_numbers(part.head.as_bytes(), &mut taken);
            find_numbers(&part.content, &mut taken);
        }
        taken.sort();
        let mut free: u64 = 0;
        for number in taken {
            if number == free {
                free += 1;
            }
        }
        format!("{}{:010}", PREFIX, free)
    }
}

/// Adds the numbers of the boundaries in `bytes` to `taken`.
fn find_numbers(bytes: &[u8], taken: &mut Vec<u64>) {
    let mut rest = bytes;
    while let Some(at) = find(rest, PREFIX.as_bytes()) {
        rest = &rest[at + PREFIX.len()..];
        if rest.len() >= DIGITS && rest[..DIGITS].iter().all(|byte| byte.is_ascii_digit()) {
            taken.push(rest[..DIGITS].iter().fold(0, |number, byte| number * 10 + (byte - b'0') as u64));
        }
    }
}

/// What follows a part's content, whatever comes next.
pub(crate) const CONTENT_END: &[u8] = b"\r\n";

/// Adds what comes before a part's content: the boundary's line, the head and an empty line.
pub(crate) fn push_opening(out: &mut Vec<u8>, boundary: &str, head: &str) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(b"\r\n\r\n");
}

/// Adds the line that ends a form.
pub(crate) fn push_closing(out: &mut Vec<u8>, boundary: &str) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
}

/// The `Content-Type` of a form with this boundary, which needs no quotes.
pub(crate) fn content_type_of(boundary: &str) -> String {
    format!("multipart/form-data; boundary={}", boundary)
}

/// A text's header field.
pub(crate) fn text_head(name: &str) -> String {
    let mut head = String::from("Content-Disposition: form-data; name=\"");
    push_escaped(&mut head, name);
    head.push('"');
    head
}

/// A file's header fields, without a content type that has a control character, which would end its line.
pub(crate) fn file_head(name: &str, filename: &str, content_type: &str) -> String {
    let mut head = text_head(name);
    head.push_str("; filename=\"");
    push_escaped(&mut head, filename);
    head.push('"');
    if !content_type.is_empty() && !content_type.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        head.push_str("\r\nContent-Type: ");
        head.push_str(content_type);
    }
    head
}

/// Adds a name as HTML has a browser write it ("multipart/form-data encoding"): the three characters that would end the
/// quotes or the line as `%22`, `%0D` and `%0A`, and nothing else. A NUL stays, though no reader has to take it.
fn push_escaped(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            _ => out.push(character),
        }
    }
}
