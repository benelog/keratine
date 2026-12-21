/// The table of `crc32`, computed once, when the crate is compiled.
static TABLE: [u32; 256] = table();

/// The CRC-32 of gzip, zip and PNG: polynomial 0xEDB88320 (reflected), initial value and final XOR of all ones.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        // The index is masked to 8 bits and the table has 256 entries.
        crc = TABLE[((crc ^ byte as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

/// For each byte, the CRC of that byte alone, before the initial value and the final XOR.
const fn table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0u32;
    while n < 256 {
        let mut c = n;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            bit += 1;
        }
        table[n as usize] = c;
        n += 1;
    }
    table
}
