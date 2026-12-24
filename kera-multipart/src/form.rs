use crate::split::find;

/// What a boundary starts with; ten digits follow, chosen so that no part has the whole.
const PREFIX: &str = "kera-multipart-";
const DIGITS: usize = 10;

/// A form to send as `multipart/form-data`: from a client, or a test.
///
/// ```ignore
/// let form = Form::new().with_text("title", "a cat").with_file("photo", "cat.png", "image/png", bytes);
/// let (content_type, body) = form.encode();
/// ```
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
    pub fn new() -> Form {
        Form { parts: Vec::new() }
    }

    /// Adds a text field. A name can be added more than once.
    pub fn with_text(mut self, name: &str, value: &str) -> Form {
        self.parts.push(Written { head: disposition(name), content: value.as_bytes().to_vec() });
        self
    }

    /// Adds a file. A content type with a control character, which would end its line, is left out.
    pub fn with_file<B: Into<Vec<u8>>>(mut self, name: &str, filename: &str, content_type: &str, content: B) -> Form {
        let mut head = disposition(name);
        head.push_str("; filename=\"");
        push_escaped(&mut head, filename);
        head.push('"');
        if !content_type.is_empty() && !content_type.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
            head.push_str("\r\nContent-Type: ");
            head.push_str(content_type);
        }
        self.parts.push(Written { head, content: content.into() });
        self
    }

    /// The `Content-Type`, which has the boundary, and the body.
    pub fn encode(&self) -> (String, Vec<u8>) {
        let boundary = self.boundary();
        let mut body: Vec<u8> = Vec::new();
        for part in &self.parts {
            body.extend_from_slice(b"--");
            body.extend_from_slice(boundary.as_bytes());
            body.extend_from_slice(b"\r\n");
            body.extend_from_slice(part.head.as_bytes());
            body.extend_from_slice(b"\r\n\r\n");
            body.extend_from_slice(&part.content);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"--\r\n");
        (format!("multipart/form-data; boundary={}", boundary), body)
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

fn disposition(name: &str) -> String {
    let mut head = String::from("Content-Disposition: form-data; name=\"");
    push_escaped(&mut head, name);
    head.push('"');
    head
}

/// Adds a name as HTML has a browser write it ("multipart/form-data encoding"): the three characters that would end the
/// quotes or the line as `%22`, `%0D` and `%0A`, and nothing else.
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
