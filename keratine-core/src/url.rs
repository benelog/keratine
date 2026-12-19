use crate::percent::percent_decode;

/// Splits `a=1&b=2` into decoded pairs. A pair that doesn't decode is skipped; `a` alone has an empty value.
pub fn parse_query(query: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = match part.find('=') {
            Some(at) => (&part[..at], &part[at + 1..]),
            None => (part, ""),
        };
        if let (Some(key), Some(value)) = (percent_decode(raw_key, true), percent_decode(raw_value, true)) {
            pairs.push((key, value));
        }
    }
    pairs
}
