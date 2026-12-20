/// The CRC-32 of gzip, zip and PNG: polynomial 0xEDB88320 (reflected), initial value and final XOR of all ones.
pub fn crc32(data: &[u8]) -> u32 {
    let table = table();
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        // The index is masked to 8 bits and the table has 256 entries.
        crc = table[((crc ^ byte as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

fn table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0u32;
    while n < 256 {
        let mut c = n;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        table[n as usize] = c;
        n += 1;
    }
    table
}
