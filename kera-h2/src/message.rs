//! The fields of HTTP/2 messages (RFC 9113, 8.1 to 8.3): what a response's field blocks may hold, and what a request
//! that this side sends may.
//!
//! A response that breaks these rules is malformed (8.1.1), and its stream is reset; the rules are those that keep a
//! response from being read two ways, as `keratine-client`'s HTTP/1.1 parser keeps them, in HTTP/2's terms: a field
//! name in lower case and a token, a value with no CR, LF or NUL and no space at either end, no field that only
//! HTTP/1.1's connections have, `:status` once and first, and every `content-length` the same number.

use kera_hpack::Field;

/// A response's head, as a stream's first field block, or the block after interim 1xx ones, gives it.
pub(crate) struct ResponseHead {
    pub status: u16,
    pub fields: Vec<Field>,
    pub content_length: Option<u64>,
}

/// What a field block on a stream turned out to be.
pub(crate) enum Block {
    /// An interim response with this status, 1xx but 101 (8.1), whose fields are skipped.
    Interim(u16),
    /// The final response's head.
    Final(ResponseHead),
}

/// Whether `byte` may be in a token (RFC 9110, 5.6.2).
fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// Whether `name` is a field name that HTTP/2 allows: a token in lower case (8.2.1).
pub(crate) fn is_lower_token(name: &[u8]) -> bool {
    !name.is_empty() && name.iter().all(|&byte| is_tchar(byte) && !byte.is_ascii_uppercase())
}

/// Whether `value` is a field value that HTTP/2 allows: no NUL, CR or LF, and no space or tab at either end (8.2.1).
pub(crate) fn is_clean_value(value: &[u8]) -> bool {
    if value.iter().any(|&byte| byte == 0 || byte == b'\r' || byte == b'\n') {
        return false;
    }
    match (value.first(), value.last()) {
        (Some(&first), Some(&last)) => first != b' ' && first != b'\t' && last != b' ' && last != b'\t',
        _ => true,
    }
}

/// Whether a field of this name (in lower case) belongs to HTTP/1.1's connections, and so has no place in HTTP/2
/// (8.2.2): `connection`, `keep-alive`, `proxy-connection`, `transfer-encoding` and `upgrade`. `te` is allowed only
/// as `trailers`, which the caller checks.
pub fn is_connection_specific(name: &[u8]) -> bool {
    matches!(name, b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding" | b"upgrade")
}

/// A field of a response's head or trailers that HTTP/2 allows, other than the pseudo-fields.
fn check_field(field: &Field) -> Result<(), &'static str> {
    if !is_lower_token(&field.name) {
        return Err("a field name is not a token in lower case");
    }
    if !is_clean_value(&field.value) {
        return Err("a field value has a CR, an LF or a NUL, or a space at an end");
    }
    if is_connection_specific(&field.name) {
        return Err("a field is specific to HTTP/1.1's connections");
    }
    if field.name == b"te" && field.value != b"trailers" {
        return Err("te is other than trailers");
    }
    Ok(())
}

/// A decimal length of at most 19 digits, so that it fits a `u64`.
fn decimal(value: &[u8]) -> Option<u64> {
    if value.is_empty() || value.len() > 19 || !value.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut number: u64 = 0;
    for &byte in value {
        number = number * 10 + (byte - b'0') as u64;
    }
    Some(number)
}

/// Reads a field block that starts a response, or follows an interim one: `:status` first and once, three digits
/// from 100 to 599 but 101, and no other pseudo-field; the fields that `check_field` allows; and `content-length`
/// fields that all give the same decimal length.
pub(crate) fn response_block(mut fields: Vec<Field>) -> Result<Block, &'static str> {
    if fields.is_empty() || fields[0].name != b":status" {
        return Err("the response doesn't start with :status");
    }
    let status_field = fields.remove(0);
    let digits = &status_field.value;
    if digits.len() != 3 || !digits.iter().all(|byte| byte.is_ascii_digit()) {
        return Err(":status is not three digits");
    }
    let status = (digits[0] - b'0') as u16 * 100 + (digits[1] - b'0') as u16 * 10 + (digits[2] - b'0') as u16;
    if !(100..=599).contains(&status) {
        return Err(":status is not from 100 to 599");
    }
    if status == 101 {
        return Err("101 has no place in HTTP/2");
    }
    let mut content_length: Option<u64> = None;
    for field in &fields {
        if field.name.first() == Some(&b':') {
            return Err("a response has a pseudo-field other than one :status");
        }
        check_field(field)?;
        if field.name == b"content-length" {
            let length = decimal(&field.value).ok_or("content-length is not a decimal length")?;
            if content_length.is_some() && content_length != Some(length) {
                return Err("two content-length fields differ");
            }
            content_length = Some(length);
        }
    }
    if status < 200 {
        return Ok(Block::Interim(status));
    }
    Ok(Block::Final(ResponseHead { status, fields, content_length }))
}

/// Reads a field block of trailers: no pseudo-field, and the fields that `check_field` allows (8.1).
pub(crate) fn trailers(fields: &[Field]) -> Result<(), &'static str> {
    for field in fields {
        if field.name.first() == Some(&b':') {
            return Err("trailers have a pseudo-field");
        }
        check_field(field)?;
    }
    Ok(())
}

/// Checks the fields of a request that this side sends: `:method`, `:scheme`, `:authority` and `:path`, each once and
/// before the others (`:authority` may be left out), then fields that HTTP/2 allows (8.3.1). Gives the method.
pub(crate) fn request_fields(fields: &[Field]) -> Result<Vec<u8>, &'static str> {
    let mut method: Option<Vec<u8>> = None;
    let mut scheme = false;
    let mut path = false;
    let mut authority = false;
    let mut regular = false;
    for field in fields {
        if field.name.first() == Some(&b':') {
            if regular {
                return Err("a pseudo-field comes after a field");
            }
            let seen = match field.name.as_slice() {
                b":method" => {
                    let had = method.is_some();
                    method = Some(field.value.clone());
                    had
                }
                b":scheme" => std::mem::replace(&mut scheme, true),
                b":path" => std::mem::replace(&mut path, true),
                b":authority" => std::mem::replace(&mut authority, true),
                _ => return Err("a pseudo-field that a request can't have"),
            };
            if seen {
                return Err("a pseudo-field comes twice");
            }
            if field.value.is_empty() || !is_clean_value(&field.value) {
                return Err("a pseudo-field's value is empty or not clean");
            }
            continue;
        }
        regular = true;
        check_field(field)?;
    }
    match method {
        Some(method) if scheme && path => Ok(method),
        _ => Err(":method, :scheme or :path is missing"),
    }
}
