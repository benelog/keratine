use crate::RsaError;

fn value_of(symbol: u8) -> Option<u32> {
    match symbol {
        b'A'..=b'Z' => Some((symbol - b'A') as u32),
        b'a'..=b'z' => Some((symbol - b'a') as u32 + 26),
        b'0'..=b'9' => Some((symbol - b'0') as u32 + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard base64 (RFC 4648), skipping whitespace, as PEM wraps it.
pub fn decode(text: &str) -> Result<Vec<u8>, RsaError> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    let mut padding = 0;
    for &symbol in text.as_bytes() {
        if symbol == b' ' || symbol == b'\n' || symbol == b'\r' || symbol == b'\t' {
            continue;
        }
        if symbol == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err(RsaError::new("base64 has data after its padding"));
        }
        let value = match value_of(symbol) {
            Some(value) => value,
            None => return Err(RsaError::new("base64 has a character outside its alphabet")),
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    if padding > 2 {
        return Err(RsaError::new("base64 has too much padding"));
    }
    Ok(out)
}
