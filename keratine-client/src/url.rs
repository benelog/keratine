//! Absolute `http` and `https` URLs (RFC 3986), as far as a request needs them.

use crate::ClientError;

/// The parts of a URL that a request uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// Whether the scheme is `https`.
    pub is_https: bool,
    /// The host as the URL has it: a name, an IPv4 address, or an IPv6 address in brackets.
    pub host: String,
    /// The port, or the scheme's own (80 or 443) if the URL has none.
    pub port: u16,
    /// The path and the query, which start with `/`; the fragment is left out.
    pub target: String,
}

impl Url {
    /// Reads an absolute URL. The scheme is `http` or `https` in any case; user information is refused, since a
    /// client that sends it in the URL leaks it; every byte must be visible ASCII, so a caller percent-encodes the rest.
    pub fn parse(text: &str) -> Result<Url, ClientError> {
        let bytes = text.as_bytes();
        if let Some(bad) = bytes.iter().find(|&&byte| byte <= b' ' || byte >= 0x7f) {
            return Err(ClientError::Url(format!("the byte {:#04x} must be percent-encoded", bad)));
        }
        let (is_https, rest) = if starts_with_lower(text, "http://") {
            (false, &text[7..])
        } else if starts_with_lower(text, "https://") {
            (true, &text[8..])
        } else {
            return Err(ClientError::Url("the scheme is not http or https".to_string()));
        };
        let authority_end = rest.bytes().position(|byte| byte == b'/' || byte == b'?' || byte == b'#').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let mut target = rest[authority_end..].to_string();
        if let Some(hash) = target.find('#') {
            target.truncate(hash);
        }
        if !target.starts_with('/') {
            target.insert(0, '/');
        }
        if authority.contains('@') {
            return Err(ClientError::Url("user information in a URL is not sent".to_string()));
        }
        let (host, port) = split_port(authority)?;
        if host.is_empty() {
            return Err(ClientError::Url("the URL has no host".to_string()));
        }
        let port = match port {
            Some(port) => port,
            None if is_https => 443,
            None => 80,
        };
        Ok(Url { is_https, host: host.to_string(), port, target })
    }

    /// The host without the brackets of an IPv6 address, to connect to and to name to TLS.
    pub fn host_name(&self) -> &str {
        if self.host.starts_with('[') && self.host.ends_with(']') && self.host.len() >= 2 {
            &self.host[1..self.host.len() - 1]
        } else {
            &self.host
        }
    }

    /// The value of the `Host` header: the host, and the port if it isn't the scheme's own.
    pub fn authority(&self) -> String {
        let default = if self.is_https { 443 } else { 80 };
        if self.port == default { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

fn starts_with_lower(text: &str, lower: &str) -> bool {
    text.len() >= lower.len() && text.as_bytes()[..lower.len()].eq_ignore_ascii_case(lower.as_bytes())
}

/// The host and the port of an authority, where an IPv6 address is in brackets.
fn split_port(authority: &str) -> Result<(&str, Option<u16>), ClientError> {
    let (host, port) = if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err(ClientError::Url("an IPv6 address has no closing bracket".to_string()));
        };
        let after = &authority[close + 1..];
        if after.is_empty() {
            (authority, None)
        } else if let Some(port) = after.strip_prefix(':') {
            (&authority[..close + 1], Some(port))
        } else {
            return Err(ClientError::Url("text follows an IPv6 address".to_string()));
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(digits) => {
            if digits.len() > 5 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ClientError::Url("the port is not a number".to_string()));
            }
            match digits.parse::<u16>() {
                Ok(0) | Err(_) => return Err(ClientError::Url("the port is out of range".to_string())),
                Ok(port) => Some(port),
            }
        }
    };
    Ok((host, port))
}
