//! Times kera-x509 and rustls-webpki checking the same server chain, as kera-tls checks one in a handshake:
//! `bench CHAIN_PEM HOST [ROUNDS]`, where CHAIN_PEM is the server's certificates, its own first, as
//! `openssl s_client -showcerts` prints them, checked against the system's bundle at the time of the run.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kera_x509::{Certificate, TrustAnchors};
use pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use webpki::{EndEntityCert, KeyUsage};

fn with_webpki(chain: &[CertificateDer<'static>], roots: &[TrustAnchor<'static>], host: &str, now: UnixTime) -> Result<(), String> {
    let algorithms = kera_webpki_algs::all_verification_algs();
    let leaf = EndEntityCert::try_from(&chain[0]).map_err(|e| format!("{}", e))?;
    leaf.verify_for_usage(&algorithms, roots, &chain[1..], now, KeyUsage::server_auth(), None, None)
        .map_err(|e| format!("{}", e))?;
    let name = ServerName::try_from(host).map_err(|e| format!("{:?}", e))?;
    leaf.verify_is_valid_for_subject_name(&name).map_err(|e| format!("{}", e))
}

fn with_kera_x509(chain: &[CertificateDer<'static>], anchors: &TrustAnchors, host: &str, now: i64) -> Result<(), String> {
    let mut certificates = Vec::new();
    for der in chain {
        certificates.push(Certificate::from_der(der.as_ref()).map_err(|e| format!("{}", e))?);
    }
    kera_x509::verify_server(&certificates, anchors, Some(host), now).map_err(|e| format!("{}", e))
}

fn per_round(started: Instant, rounds: u32) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0 / rounds as f64
}

fn run(path: &str, host: &str, rounds: u32) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {}", path, e))?;
    let chain: Vec<CertificateDer<'static>> = Certificate::all_from_pem(&text)
        .map_err(|e| format!("{}", e))?
        .iter()
        .map(|certificate| CertificateDer::from(certificate.der().to_vec()))
        .collect();
    if chain.is_empty() {
        return Err("the file holds no certificate".to_string());
    }
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| format!("{}", e))?.as_secs();
    let now = UnixTime::since_unix_epoch(Duration::from_secs(seconds));

    let started = Instant::now();
    let anchors = Arc::new(TrustAnchors::system().map_err(|e| format!("{}", e))?);
    let read = started.elapsed().as_secs_f64() * 1000.0;
    let started = Instant::now();
    let mut roots = Vec::new();
    for certificate in anchors.certificates() {
        if let Ok(anchor) = webpki::anchor_from_trusted_cert(&CertificateDer::from(certificate.der())) {
            roots.push(anchor.to_owned());
        }
    }
    let converted = started.elapsed().as_secs_f64() * 1000.0;
    println!("the system's {} anchors: read by kera-x509 in {:.2} ms, taken by webpki in {:.2} ms more", anchors.len(), read, converted);

    with_webpki(&chain, &roots, host, now)?;
    with_kera_x509(&chain, &anchors, host, seconds as i64)?;
    for _ in 0..3 {
        let started = Instant::now();
        for _ in 0..rounds {
            with_kera_x509(&chain, &anchors, host, seconds as i64)?;
        }
        let x509 = per_round(started, rounds);
        let started = Instant::now();
        for _ in 0..rounds {
            with_webpki(&chain, &roots, host, now)?;
        }
        let webpki = per_round(started, rounds);
        println!("{} certificates for {}: kera-x509 {:.3} ms, webpki {:.3} ms a check", chain.len(), host, x509, webpki);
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
