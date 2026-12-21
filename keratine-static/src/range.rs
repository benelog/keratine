//! `Range` and `If-Range` as RFC 9110 (14 and 13.1.5) define them, for one representation whose bytes are all in hand.
//!
//! Every value here comes from a client, so nothing panics: a field that doesn't follow the grammar is ignored, and the
//! whole representation is sent, which RFC 9110 (14.2) allows a server to do with any `Range`.

/// What a `Range` field asks of a representation of a given length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ranged {
    /// The whole representation, in a 200: there was no `Range`, or one that is ignored.
    Whole,
    /// The bytes from `start` up to, not including, `end`, in a 206; `start < end`, and `end` is at most the length.
    Part { start: usize, end: usize },
    /// No range that it names has a byte of the representation, which is a 416.
    Unsatisfiable,
}

/// What the `Range` field `value` asks of a representation of `length` bytes (RFC 9110, 14.1.2).
///
/// One satisfiable range is a `Part`, and so is a valid list in which only one is satisfiable. Several satisfiable
/// ranges are the `Whole` representation, which the RFC allows in place of a multipart answer, and a list in which none
/// is satisfiable is `Unsatisfiable`. A unit other than `bytes`, which is matched without regard to case (14.1), and a
/// list that doesn't follow the grammar, or that has a range whose last position is before its first (14.1.1), are
/// ignored as `Whole`. Positions too large for a `u64` count as the largest one, which leaves each answer as it would be.
///
/// A suffix range of an empty representation is satisfiable but has no byte, which a 206's `Content-Range` can't
/// state, so it is `Whole` too.
pub fn byte_range(value: &str, length: usize) -> Ranged {
    let Some((unit, set)) = value.split_once('=') else { return Ranged::Whole };
    if !unit.eq_ignore_ascii_case("bytes") {
        return Ranged::Whole;
    }
    let length = length as u64;
    let mut specs = 0usize;
    let mut satisfiable = 0usize;
    let mut part = (0u64, 0u64);
    for spec in set.split(',') {
        // A list may have empty elements, which a recipient skips (RFC 9110, 5.6.1).
        let spec = spec.trim_matches(|c: char| c == ' ' || c == '\t');
        if spec.is_empty() {
            continue;
        }
        let Some((first, last)) = spec.split_once('-') else { return Ranged::Whole };
        let bytes = if first.is_empty() {
            // suffix-range: the last `suffix` bytes, or all of them if there are fewer.
            let Some(suffix) = decimal(last) else { return Ranged::Whole };
            if suffix == 0 {
                None
            } else {
                Some((length.saturating_sub(suffix), length))
            }
        } else {
            // int-range: from `first` through `last`, or through the end if `last` is absent or past it.
            let Some(first) = decimal(first) else { return Ranged::Whole };
            let last = if last.is_empty() {
                None
            } else {
                let Some(last) = decimal(last) else { return Ranged::Whole };
                if last < first {
                    return Ranged::Whole;
                }
                Some(last)
            };
            if first >= length {
                None
            } else {
                match last {
                    Some(last) if last < length => Some((first, last + 1)),
                    _ => Some((first, length)),
                }
            }
        };
        specs += 1;
        if let Some(bytes) = bytes {
            satisfiable += 1;
            part = bytes;
        }
    }
    if specs == 0 {
        // range-set is 1#range-spec, so `bytes=` and `bytes=,` name nothing.
        return Ranged::Whole;
    }
    if satisfiable == 0 {
        return Ranged::Unsatisfiable;
    }
    if satisfiable > 1 || part.0 == part.1 {
        return Ranged::Whole;
    }
    Ranged::Part { start: part.0 as usize, end: part.1 as usize }
}

/// Whether the `If-Range` fields `values` hold, for a representation whose strong tag has the opaque part `opaque`
/// (RFC 9110, 13.1.5): one field, which is that tag exactly.
///
/// The comparison is strong, so `W/"..."` never holds; a date never holds either, since no file here has a
/// `Last-Modified` for it to be compared with. Several fields, or one that is neither, don't hold, so the worst that a
/// malformed `If-Range` does is a whole 200.
pub fn if_range_holds(values: &[&str], opaque: &str) -> bool {
    if values.len() != 1 {
        return false;
    }
    let Some(value) = values.first() else { return false };
    let value = value.trim_matches(|c: char| c == ' ' || c == '\t');
    match value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        Some(tag) => tag == opaque,
        None => false,
    }
}

/// A run of ASCII digits as a number, the largest `u64` if it is larger, or `None` if it is empty or has another byte.
fn decimal(text: &str) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    for byte in text.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.saturating_mul(10).saturating_add(u64::from(byte - b'0'));
    }
    Some(value)
}
