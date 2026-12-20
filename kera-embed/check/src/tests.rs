use kera_embed_check_data::files;

#[test]
fn holds_each_file_by_its_path_under_the_prefix() {
    let paths: Vec<&str> = files().iter().map(|file| file.path()).collect();
    assert_eq!(paths, vec!["abc.txt", "sub/bytes.bin"]);
    assert!(files().find("files/abc.txt").is_none());
    assert!(files().find("sub/../abc.txt").is_none());
}

#[test]
fn holds_the_bytes_and_their_sha256() {
    let files = files();
    let abc = files.find("abc.txt").unwrap();
    assert_eq!(abc.bytes(), b"abc");
    // FIPS 180-2, Appendix B.1: SHA-256 of "abc".
    assert_eq!(abc.sha256(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn holds_bytes_that_a_literal_escapes() {
    let files = files();
    let bytes = files.find("sub/bytes.bin").unwrap();
    // The file as `od -An -tx1` prints it: a quote, a backslash, a line feed, control bytes and bytes above 0x7f.
    let expected: [u8; 16] = [0x71, 0x22, 0x62, 0x5c, 0x6e, 0x0a, 0x00, 0x01, 0x7f, 0x80, 0xff, 0x0d, 0x09, 0x65, 0x6e, 0x64];
    assert_eq!(bytes.bytes(), &expected[..]);
    // As `sha256sum` prints it.
    assert_eq!(bytes.sha256(), "508f465eadec1c2af463d5013318008529a5916d05a27050a134470e008bc76f");
}
