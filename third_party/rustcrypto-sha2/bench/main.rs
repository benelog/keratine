//! Hashes 64 MiB with sha2's portable backend and with kera-sha, and prints each one's speed.

use std::time::Instant;

fn main() {
    let data: Vec<u8> = (0..(64usize << 20)).map(|i| (i % 251) as u8).collect();
    for round in 0..2 {
        let start = Instant::now();
        let mut ours = kera_sha::Sha256::new();
        ours.update(&data);
        let a = ours.finish();
        let kera = start.elapsed();

        let start = Instant::now();
        let mut theirs = rustcrypto_sha2::Sha256::new();
        theirs.update(&data);
        let b = theirs.finish();
        let rust_crypto = start.elapsed();

        let start = Instant::now();
        let mut ours = kera_sha::Sha512::new();
        ours.update(&data);
        let c = ours.finish();
        let kera512 = start.elapsed();

        let start = Instant::now();
        let mut theirs = rustcrypto_sha2::Sha512::new();
        theirs.update(&data);
        let d = theirs.finish();
        let rust_crypto512 = start.elapsed();

        assert!(a == b && c.to_vec() == d.to_vec());
        let mib = |elapsed: std::time::Duration| 64.0 / elapsed.as_secs_f64();
        println!(
            "round {}: SHA-256 kera-sha {:.0} MiB/s, sha2 {:.0} MiB/s; SHA-512 kera-sha {:.0} MiB/s, sha2 {:.0} MiB/s",
            round,
            mib(kera),
            mib(rust_crypto),
            mib(kera512),
            mib(rust_crypto512)
        );
    }
}
