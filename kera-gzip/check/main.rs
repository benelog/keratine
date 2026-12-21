//! Compresses files with `kera_gzip::gzip`: `check OUT_DIR FILE...`.
//!
//! Each FILE is written to OUT_DIR under its own name with `.gz` added, and a line gives its size, the size of its
//! gzip, and the time of one call of `gzip` and of `crc32` on it, in microseconds of the process's CPU time, which
//! leaves out the time that other work on a shared machine takes the processor away. Each time is the fastest of five
//! runs, divided by the calls in a run, and a run has as many calls as take 20 ms, so a short file is timed over many.
//! `gunzip -c OUT_DIR/NAME.gz | cmp - FILE` then checks the output with another inflater than the one in the crate's
//! tests.

const RUNS: usize = 5;
/// A run has enough calls to take at least this much CPU time, in seconds.
const RUN_SECONDS: f64 = 0.02;

/// CLOCK_PROCESS_CPUTIME_ID: the CPU time that this process has used.
const PROCESS_CPU_TIME: u32 = 2;

/// The process's CPU time so far, in seconds.
fn cpu_seconds() -> Result<f64, String> {
    let mut timespec = [0u8; 16];
    if std::os::linux::clock_gettime(PROCESS_CPU_TIME, &mut timespec) != 0 {
        return Err("clock_gettime failed".to_string());
    }
    let mut seconds = [0u8; 8];
    let mut nanoseconds = [0u8; 8];
    seconds.copy_from_slice(&timespec[..8]);
    nanoseconds.copy_from_slice(&timespec[8..]);
    Ok(i64::from_le_bytes(seconds) as f64 + i64::from_le_bytes(nanoseconds) as f64 / 1e9)
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if arguments.len() < 3 {
        eprintln!("usage: check OUT_DIR FILE...");
        std::process::exit(2);
    }
    let out_dir = &arguments[1];
    let mut failed = false;
    for path in &arguments[2..] {
        if let Err(message) = check(out_dir, path) {
            eprintln!("{}: {}", path, message);
            failed = true;
        }
    }
    if failed {
        std::process::exit(1);
    }
}

fn check(out_dir: &str, path: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let packed = kera_gzip::gzip(&data);
    let gzip = per_call(|| {
        std::hint::black_box(kera_gzip::gzip(std::hint::black_box(&data)));
    })?;
    let crc = per_call(|| {
        std::hint::black_box(kera_gzip::crc32(std::hint::black_box(&data)));
    })?;
    let name = match path.rsplit_once('/') {
        Some((_, name)) => name,
        None => path,
    };
    let out = format!("{}/{}.gz", out_dir, name);
    std::fs::write(&out, &packed).map_err(|e| e.to_string())?;
    println!("{} {} -> {} bytes, gzip {:.1} us, crc32 {:.2} us", name, data.len(), packed.len(), gzip, crc);
    Ok(())
}

/// The CPU time of one call of `call`, in microseconds: the fastest of `RUNS` runs, each of as many calls as take
/// `RUN_SECONDS`, divided by those calls.
fn per_call<F: FnMut()>(mut call: F) -> Result<f64, String> {
    // Doubles the calls of a run until a run takes long enough to time.
    let mut calls = 1u64;
    loop {
        if run(&mut call, calls)? >= RUN_SECONDS || calls >= 1 << 30 {
            break;
        }
        calls *= 2;
    }
    let mut best = f64::MAX;
    for _ in 0..RUNS {
        let seconds = run(&mut call, calls)?;
        if seconds < best {
            best = seconds;
        }
    }
    Ok(best * 1e6 / calls as f64)
}

/// The CPU time that `calls` calls of `call` take, in seconds.
fn run<F: FnMut()>(call: &mut F, calls: u64) -> Result<f64, String> {
    let started = cpu_seconds()?;
    for _ in 0..calls {
        call();
    }
    Ok(cpu_seconds()? - started)
}
