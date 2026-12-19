//! PEM (RFC 7468): the `CERTIFICATE` blocks of a text, such as a CA bundle.

use crate::X509Error;

/// The largest PEM text that is read, in bytes; the system's bundle is about 200 KB.
pub const MAX_PEM_LENGTH: usize = 16 * 1024 * 1024;

/// The DER of each `-----BEGIN CERTIFICATE-----` block, in order. Other blocks, and text between blocks, are skipped.
pub(crate) fn certificate_blocks(text: &str) -> Result<Vec<Vec<u8>>, X509Error> {
    if text.len() > MAX_PEM_LENGTH {
        return Err(X509Error::TooLarge);
    }
    let mut blocks = Vec::new();
    let mut body: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            if body.is_some() {
                return Err(X509Error::Malformed("a PEM block begins inside another"));
            }
            body = Some(String::new());
        } else if line == "-----END CERTIFICATE-----" {
            match body.take() {
                Some(base64) => match kera_rsa::decode_base64(&base64) {
                    Ok(der) => blocks.push(der),
                    Err(_) => return Err(X509Error::Malformed("a PEM block is not base64")),
                },
                None => return Err(X509Error::Malformed("a PEM block ends that didn't begin")),
            }
        } else if let Some(base64) = body.as_mut() {
            base64.push_str(line);
        }
    }
    if body.is_some() {
        return Err(X509Error::Malformed("a PEM block has no end"));
    }
    Ok(blocks)
}
