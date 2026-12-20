use std::fmt;

/// Headers that every export request carries, such as a collector's `Authorization`.
///
/// Each name and value is checked when it is added, so that what is written into a request's head is one header
/// line each: a name is an RFC 9110 token, and a value holds no control character, CR and LF among them.
/// The headers that the sink writes itself, `Host`, `Content-Type`, `Content-Length`, `Connection` and
/// `Transfer-Encoding`, are refused.
///
/// A value may be a secret, so `Debug` prints the names alone, and no error message quotes a value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(String, String)>,
}

const RESERVED: [&str; 5] = ["host", "content-type", "content-length", "connection", "transfer-encoding"];

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

impl Headers {
    pub fn new() -> Headers {
        Headers { entries: Vec::new() }
    }

    /// Adds `name: value`, in place of a header of the same name, whatever its case.
    pub fn add(mut self, name: &str, value: &str) -> Result<Headers, String> {
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(format!("not a header name: {:?}", name));
        }
        let lower = name.to_ascii_lowercase();
        if RESERVED.contains(&lower.as_str()) {
            return Err(format!("{} is a header that the exporter writes itself", name));
        }
        if value.bytes().any(|b: u8| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(format!("the value of {} has a control character", name));
        }
        self.entries.retain(|(existing, _): &(String, String)| !existing.eq_ignore_ascii_case(name));
        self.entries.push((name.to_string(), value.to_string()));
        Ok(self)
    }

    /// Adds `Authorization: Basic …` for `user` and `password`, as RFC 7617 says, so a collector that asks for
    /// a user and a password takes the batches.
    pub fn basic_auth(self, user: &str, password: &str) -> Result<Headers, String> {
        if user.contains(':') {
            return Err("a user for Basic authentication has no colon".to_string());
        }
        let credentials = format!("{}:{}", user, password);
        self.add("Authorization", &format!("Basic {}", base64(credentials.as_bytes())))
    }

    /// The headers that `OTEL_EXPORTER_OTLP_HEADERS` lists: `name=value` pairs separated by commas, each value
    /// percent-decoded, as in `Authorization=Basic%20a2VyYTprZXJhcHc=,X-Tenant=shop`.
    pub fn parse(text: &str) -> Result<Headers, String> {
        let mut headers = Headers::new();
        for pair in text.split(',') {
            if pair.trim().is_empty() {
                continue;
            }
            let (name, value) = match pair.split_once('=') {
                Some(parts) => parts,
                // The pair may hold a secret, so the message doesn't quote it.
                None => return Err("each header is name=value, and one of them has no =".to_string()),
            };
            let name = percent_decode(name.trim()).ok_or_else(|| format!("a bad %-escape in the header name {:?}", name.trim()))?;
            let value = percent_decode(value.trim()).ok_or_else(|| format!("a bad %-escape in the value of {}", name))?;
            headers = headers.add(&name, &value)?;
        }
        Ok(headers)
    }

    /// These headers, with those of `over` in place of any of the same name, as a signal's own
    /// `OTEL_EXPORTER_OTLP_TRACES_HEADERS` goes over `OTEL_EXPORTER_OTLP_HEADERS`.
    pub fn with(&self, over: &Headers) -> Headers {
        let mut merged = self.clone();
        for (name, value) in &over.entries {
            merged.entries.retain(|(existing, _): &(String, String)| !existing.eq_ignore_ascii_case(name));
            merged.entries.push((name.clone(), value.clone()));
        }
        merged
    }

    /// The value of `name`, whatever its case.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries.iter().find(|(existing, _): &&(String, String)| existing.eq_ignore_ascii_case(name)).map(|(_, value): &(String, String)| value.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The lines of a request's head, each ending in CRLF.
    pub(crate) fn lines(&self) -> String {
        let mut lines = String::new();
        for (name, value) in &self.entries {
            lines.push_str(name);
            lines.push_str(": ");
            lines.push_str(value);
            lines.push_str("\r\n");
        }
        lines
    }
}

impl fmt::Debug for Headers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.entries.iter().map(|(name, _): &(String, String)| name.as_str()).collect();
        write!(f, "Headers({})", names.join(", "))
    }
}

/// RFC 9110's `tchar`.
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `%XX` escapes decoded, or `None` for a broken escape or bytes that aren't UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let high = hex_digit(*bytes.get(i + 1)?)?;
            let low = hex_digit(*bytes.get(i + 2)?)?;
            out.push(high * 16 + low);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Standard base64 with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64[((triple >> 18) & 63) as usize] as char);
        out.push(BASE64[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { BASE64[((triple >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { BASE64[(triple & 63) as usize] as char } else { '=' });
    }
    out
}
