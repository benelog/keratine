//! Times rustls-webpki checking a server chain with these algorithms, as kera-tls checks one in a handshake:
//! `bench CHAIN_PEM HOST [ROUNDS]`, where CHAIN_PEM is the server's certificates, its own first, as
//! `openssl s_client -showcerts` prints them, checked against the system's bundle at the time of the run.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pki_types::pem::PemObject;
use pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use webpki::{EndEntityCert, ExtendedKeyUsage, PathBuilder};

const SYSTEM_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";

fn with_webpki(chain: &[CertificateDer<'static>], roots: &[TrustAnchor<'static>], host: &str, now: UnixTime) -> Result<(), String> {
    let algorithms = kera_webpki_algs::all_verification_algs();
    let leaf = EndEntityCert::try_from(&chain[0]).map_err(|e| format!("{}", e))?;
    let sources = [&chain[1..]];
    PathBuilder::new(&sources, None, &ExtendedKeyUsage::server_auth(), &algorithms, roots)
        .build(&leaf, now)
        .map_err(|e| format!("{}", e))?;
    let name = ServerName::try_from(host).map_err(|e| format!("{:?}", e))?;
    leaf.verify_is_valid_for_subject_name(&name).map_err(|e| format!("{}", e))
}

fn read_pem(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let text = std::fs::read(path).map_err(|e| format!("cannot read {}: {}", path, e))?;
    let mut certificates = Vec::new();
    for block in CertificateDer::pem_slice_iter(&text) {
        certificates.push(block.map_err(|e| format!("{}: {}", path, e))?);
    }
    Ok(certificates)
}

fn per_round(started: Instant, rounds: u32) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0 / rounds as f64
}

fn run(path: &str, host: &str, rounds: u32) -> Result<(), String> {
    let chain = read_pem(path)?;
    if chain.is_empty() {
        return Err("the file holds no certificate".to_string());
    }
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| format!("{}", e))?.as_secs();
    let now = UnixTime::since_unix_epoch(Duration::from_secs(seconds));

    let started = Instant::now();
    let bundle = read_pem(SYSTEM_BUNDLE)?;
    let mut roots = Vec::new();
    for certificate in &bundle {
        if let Ok(anchor) = webpki::anchor_from_trusted_cert(certificate) {
            roots.push(anchor.to_owned());
        }
    }
    let read = started.elapsed().as_secs_f64() * 1000.0;
    println!("the system's {} anchors: read by pki-types and webpki in {:.2} ms", roots.len(), read);

    with_webpki(&chain, &roots, host, now)?;
    for _ in 0..3 {
        let started = Instant::now();
        for _ in 0..rounds {
            with_webpki(&chain, &roots, host, now)?;
        }
        println!("{} certificates for {}: webpki {:.3} ms a check", chain.len(), host, per_round(started, rounds));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        println!("usage: bench CHAIN_PEM HOST [ROUNDS]");
        std::process::exit(1);
    }
    let rounds = match args.get(3) {
        Some(text) => text.parse::<u32>().unwrap_or(50),
        None => 50,
    };
    if let Err(error) = run(&args[1], &args[2], rounds) {
        println!("bench failed: {}", error);
        std::process::exit(1);
    }
}
