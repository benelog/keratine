//! Compresses files with `kera_gzip::gzip`: `check OUT_DIR FILE...`.
//!
//! Each FILE is written to OUT_DIR under its own name with `.gz` added, and a line gives its size, the size of its
//! gzip and the fastest of five runs in milliseconds of the process's CPU time, which leaves out the time that other
//! work on a shared machine takes the processor away. `gunzip -c OUT_DIR/NAME.gz | cmp - FILE` then checks the output
//! with another inflater than the one in the crate's tests.

const RUNS: usize = 5;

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
    let mut best = f64::MAX;
    let mut packed = Vec::new();
    for _ in 0..RUNS {
        let started = cpu_seconds()?;
        packed = kera_gzip::gzip(&data);
        let milliseconds = (cpu_seconds()? - started) * 1000.0;
        if milliseconds < best {
            best = milliseconds;
        }
    }
    let name = match path.rsplit_once('/') {
        Some((_, name)) => name,
        None => path,
    };
    let out = format!("{}/{}.gz", out_dir, name);
    std::fs::write(&out, &packed).map_err(|e| e.to_string())?;
    println!("{} {} -> {} bytes, {:.2} ms", name, data.len(), packed.len(), best);
    Ok(())
}
