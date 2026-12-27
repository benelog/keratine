//! `CaFile`: which certificates a connection is checked against as their file changes.

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::tests::P384_ROOT;
use crate::tests_server::{CA_PEM, LEAF_KEY_PEM, LEAF_PEM};
use crate::*;

/// A file of this test's own, with `text`.
fn file(name: &str, text: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let path = format!("{}/kera-tls-{}-{}.pem", base, name, std::process::id());
    std::fs::write(&path, text).unwrap();
    path
}

/// Whether a connection that takes the certificates of `ca` now trusts a server whose own CA is `CA_PEM`.
fn trusts_the_server(ca: &CaFile) -> bool {
    let config = TlsConfig::new("localhost", ca.anchors().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let config = Arc::new(ServerConfig::from_pem(LEAF_PEM.as_bytes(), LEAF_KEY_PEM.as_bytes()).unwrap());
        accept(listener.accept().unwrap().0, &config).is_ok()
    });
    let trusted = connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), &config);
    if let Err(error) = &trusted {
        assert!(error.to_string().contains("UnknownIssuer"), "{}", error);
    }
    assert_eq!(served.join().unwrap(), trusted.is_ok());
    trusted.is_ok()
}

#[test]
fn a_ca_file_is_read_once_by_all_who_share_it() {
    let path = file("shared", CA_PEM);
    let ca = CaFile::named(&path);
    assert_eq!((ca.path(), ca.reads()), (Some(path.as_str()), 0));
    let threads: Vec<JoinHandle<Arc<TrustAnchors>>> = (0..8)
        .map(|_| {
            let ca = ca.clone();
            std::thread::spawn(move || ca.anchors().unwrap())
        })
        .collect();
    let first = ca.anchors().unwrap();
    for thread in threads {
        assert!(Arc::ptr_eq(&first, &thread.join().unwrap()));
    }
    assert_eq!((first.len(), ca.reads()), (1, 1));
    // One that names the same file has read nothing yet.
    assert_eq!(CaFile::named(&path).reads(), 0);
    assert_eq!(CaFile::system().path(), None);
}

#[test]
fn a_ca_file_is_read_again_once_it_has_changed() {
    let path = file("changing", P384_ROOT);
    let ca = CaFile::named(&path);
    assert!(!trusts_the_server(&ca) && !trusts_the_server(&ca));
    assert_eq!(ca.reads(), 1);
    // Another file in its place, as a careful program writes one.
    std::fs::rename(file("next", CA_PEM), &path).unwrap();
    assert!(trusts_the_server(&ca) && trusts_the_server(&ca));
    assert_eq!(ca.reads(), 2);
    // The same file, written to: with a CA more, and then with the first gone.
    std::fs::write(&path, format!("{}{}", CA_PEM, P384_ROOT)).unwrap();
    assert!(trusts_the_server(&ca) && trusts_the_server(&ca));
    assert_eq!((ca.anchors().unwrap().len(), ca.reads()), (2, 3));
    std::fs::write(&path, P384_ROOT).unwrap();
    assert!(!trusts_the_server(&ca) && !trusts_the_server(&ca));
    assert_eq!(ca.reads(), 4);
    // A link that comes to name another file, as Kubernetes changes a mounted secret.
    let link = format!("{}.link", path);
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let linked = CaFile::named(&link);
    assert!(!trusts_the_server(&linked));
    let next = format!("{}.next", link);
    let _ = std::fs::remove_file(&next);
    std::os::unix::fs::symlink(file("target", CA_PEM), &next).unwrap();
    std::fs::rename(&next, &link).unwrap();
    assert!(trusts_the_server(&linked) && trusts_the_server(&linked));
    assert_eq!(linked.reads(), 2);
}

#[test]
fn a_ca_file_with_its_old_size_and_time_is_still_told_apart() {
    let length = CA_PEM.len().max(P384_ROOT.len());
    let padded = |text: &str| format!("{}{}", text, "\n".repeat(length - text.len()));
    let path = file("disguised", &padded(P384_ROOT));
    let ca = CaFile::named(&path);
    assert!(!trusts_the_server(&ca));
    let before = std::fs::metadata(&path).unwrap();
    // Longer than a tick of the clock that Linux stamps files by.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&path, padded(CA_PEM)).unwrap();
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(before.modified().unwrap()).unwrap();
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()));
    assert!(trusts_the_server(&ca));
    assert_eq!(ca.reads(), 2);
}

#[test]
fn a_ca_file_that_cannot_be_used_is_an_error_until_it_can() {
    let path = file("broken", CA_PEM);
    let ca = CaFile::named(&path);
    assert!(trusts_the_server(&ca));
    // What was read before is no answer for a file that has gone or gone wrong.
    std::fs::remove_file(&path).unwrap();
    for _ in 0..2 {
        let missing = ca.anchors().unwrap_err();
        assert!(matches!(&missing, AnchorsError::Io(reason) if reason.starts_with(&format!("cannot read {}: ", path))), "{}", missing);
    }
    file("broken", "-----BEGIN CERTIFICATE-----\nno base64!\n");
    let malformed = ca.anchors().unwrap_err();
    assert!(matches!(malformed, AnchorsError::Pem(_)) && malformed.to_string().starts_with(&format!("not a PEM text: {}: ", path)), "{}", malformed);
    file("broken", "");
    assert_eq!(ca.anchors().unwrap_err(), AnchorsError::Empty(path.clone()));
    assert_eq!(ca.anchors().unwrap_err().to_string(), format!("no certificate in {}", path));
    file("broken", CA_PEM);
    assert!(trusts_the_server(&ca));
}
