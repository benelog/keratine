//! Matching a certificate to the host that a client asked for (RFC 6125, section 6, as the CA/Browser Forum's
//! rules narrow it).
//!
//! - A DNS name matches a dNSName exactly, ignoring ASCII case and one trailing dot.
//! - A wildcard is only a whole leftmost label, `*.example.com`, and stands for exactly one label, so it matches
//!   `www.example.com` but neither `example.com` nor `a.b.example.com`. A wildcard needs at least two labels after
//!   it, so `*.com` matches nothing. `w*.example.com` and the like match nothing.
//! - An IP address, IPv4 or IPv6, matches only an iPAddress, byte for byte, never a dNSName or a wildcard.
//! - The subject's common name is never used, as RFC 6125 allows and browsers do.

use std::net::IpAddr;

use crate::Certificate;

pub(crate) fn matches(certificate: &Certificate, host: &str) -> bool {
    let host = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(host);
    if let Ok(address) = host.parse::<IpAddr>() {
        let octets: Vec<u8> = match address {
            IpAddr::V4(v4) => v4.octets().to_vec(),
            IpAddr::V6(v6) => v6.octets().to_vec(),
        };
        return certificate.ip_addresses().iter().any(|candidate| *candidate == octets);
    }
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if host.is_empty() || host.contains('*') || !host.bytes().all(|byte| byte > 0x20 && byte < 0x7f) {
        return false;
    }
    certificate.dns_names().iter().any(|pattern| dns_name_matches(pattern, &host))
}

/// Whether `pattern`, a dNSName in lowercase, names `host`, which is lowercase with no trailing dot.
pub(crate) fn dns_name_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.strip_suffix('.').unwrap_or(pattern);
    if pattern.is_empty() {
        return false;
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        if suffix.contains('*') || !suffix.contains('.') || suffix.starts_with('.') || suffix.ends_with('.') {
            return false;
        }
        return match host.split_once('.') {
            Some((label, rest)) => !label.is_empty() && rest == suffix,
            None => false,
        };
    }
    !pattern.contains('*') && pattern == host
}
