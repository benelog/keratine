//! Measures how fast each AEAD seals: `bench [ROUNDS] [RECORD] [MEGABYTES]`.
//!
//! Each round seals MEGABYTES (default 16) of records of RECORD bytes (default 16384, TLS's largest) with
//! AES-128-GCM, ChaCha20-Poly1305 and AES-256-GCM, back to back, and prints each one's rate in MB (10^6 bytes) a
//! second of the process's CPU time, and in brackets of the wall clock. CPU time leaves out the time that other work
//! on a shared machine takes the processor away, though not what it does to the caches. The ciphers take turns within
//! each round, so they are slowed alike; run several rounds (default 5) and compare the rounds, not single numbers.

use std::time::Instant;

/// CLOCK_PROCESS_CPUTIME_ID: the CPU time that this process has used.
const PROCESS_CPU_TIME: u32 = 2;

/// The process's CPU time so far, in seconds.
fn cpu_seconds() -> f64 {
    let mut timespec = [0u8; 16];
    if std::os::linux::clock_gettime(PROCESS_CPU_TIME, &mut timespec) != 0 {
        eprintln!("clock_gettime failed");
        std::process::exit(1);
    }
    let mut seconds = [0u8; 8];
    let mut nanoseconds = [0u8; 8];
    seconds.copy_from_slice(&timespec[..8]);
    nanoseconds.copy_from_slice(&timespec[8..]);
    i64::from_le_bytes(seconds) as f64 + i64::from_le_bytes(nanoseconds) as f64 / 1e9
}

use kera_aead::{Aes128Gcm, Aes256Gcm, ChaCha20Poly1305};

fn argument(index: usize, default: usize) -> usize {
    match std::env::args().nth(index) {
        Some(text) => match text.parse() {
            Ok(value) => value,
            Err(_) => {
                eprintln!("usage: bench [ROUNDS] [RECORD] [MEGABYTES]");
                std::process::exit(2);
            }
        },
        None => default,
    }
}

/// The rates of one cipher in one round, in MB a second of CPU time and of the wall clock.
struct Rate {
    cpu: f64,
    wall: f64,
}

impl Rate {
    fn show(&self) -> String {
        format!("{:.1} ({:.1}) MB/s", self.cpu, self.wall)
    }
}

/// Seals `count` records of `record` with `seal`, and gives the rates and a byte of the output, which keeps the work
/// from being optimized away.
fn measure<F: Fn(&[u8; 12], &[u8]) -> Vec<u8>>(seal: F, record: &[u8], count: usize) -> (Rate, u8) {
    let mut nonce = [0u8; 12];
    let mut check = 0u8;
    let started = Instant::now();
    let cpu_started = cpu_seconds();
    for i in 0..count {
        nonce[4..].copy_from_slice(&(i as u64).to_be_bytes());
        let sealed = seal(&nonce, record);
        check ^= sealed[sealed.len() - 1];
    }
    let cpu = cpu_seconds() - cpu_started;
    let wall = started.elapsed().as_secs_f64();
    let megabytes = (record.len() * count) as f64 / 1e6;
    (Rate { cpu: megabytes / cpu, wall: megabytes / wall }, check)
}

fn main() {
    let rounds = argument(1, 5);
    let size = argument(2, 16384).max(1);
    let megabytes = argument(3, 16).max(1);
    let count = (megabytes * 1_000_000 / size).max(1);
    let record: Vec<u8> = (0..size).map(|i| (i * 31) as u8).collect();
    let aad = [23u8, 3, 3, 0x40, 0x11];

    let aes128 = Aes128Gcm::new(&[0x42; 16]);
    let aes256 = Aes256Gcm::new(&[0x42; 32]);
    let chacha = ChaCha20Poly1305::new(&[0x42; 32]);
    println!("{} rounds of {} records of {} bytes per cipher", rounds, count, size);
    let mut check = 0u8;
    for round in 1..=rounds {
        let (aes128_rate, a) = measure(|nonce, data| aes128.seal(nonce, &aad, data).unwrap(), &record, count);
        let (chacha_rate, b) = measure(|nonce, data| chacha.seal(nonce, &aad, data).unwrap(), &record, count);
        let (aes256_rate, c) = measure(|nonce, data| aes256.seal(nonce, &aad, data).unwrap(), &record, count);
        check ^= a ^ b ^ c;
        println!(
            "round {}: AES-128-GCM {}, ChaCha20-Poly1305 {}, AES-256-GCM {}",
            round,
            aes128_rate.show(),
            chacha_rate.show(),
            aes256_rate.show()
        );
    }
    println!("check byte {:02x}", check);
}
