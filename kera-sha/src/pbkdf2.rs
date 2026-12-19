use crate::HmacSha256;

/// PBKDF2 (RFC 8018) with HMAC-SHA-256: `length` bytes derived from `password` and `salt` over `iterations` rounds,
/// as SCRAM-SHA-256 (RFC 7677) salts a password.
///
/// It takes `iterations` times `length` / 32 rounded up HMACs, so a caller that takes the count from the network
/// bounds it first. An `iterations` of 0 is read as 1, as RFC 8018 asks for a positive count.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length);
    let mut block: u32 = 1;
    while out.len() < length {
        let mut mac = HmacSha256::new(password);
        mac.update(salt);
        mac.update(&block.to_be_bytes());
        let mut u = mac.finish();
        let mut t = u;
        for _ in 1..iterations {
            u = crate::hmac_sha256(password, &u);
            for i in 0..32 {
                t[i] ^= u[i];
            }
        }
        let wanted = (length - out.len()).min(32);
        out.extend_from_slice(&t[..wanted]);
        block = block.wrapping_add(1);
    }
    out
}
