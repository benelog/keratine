use kera_embed_check_data::files;

#[test]
fn holds_each_file_by_its_path_under_the_prefix() {
    let paths: Vec<&str> = files().iter().map(|file| file.path()).collect();
    assert_eq!(paths, vec!["abc.txt", "sub/bytes.bin", "sub/lines.txt"]);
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

#[test]
fn holds_no_gzip_copy_unless_asked() {
    for file in files().iter() {
        assert!(file.gzip().is_none(), "{}", file.path());
    }
}

#[test]
fn holds_a_gzip_copy_of_each_file_that_shrinks() {
    let packed = kera_embed_check_gzip::files();
    // Three and sixteen bytes grow as gzip, by its 18 bytes of header and trailer at least.
    assert!(packed.find("abc.txt").unwrap().gzip().is_none());
    assert!(packed.find("sub/bytes.bin").unwrap().gzip().is_none());
    let lines = packed.find("sub/lines.txt").unwrap();
    // As `sha256sum` prints it; the file itself is the same as without gzip.
    assert_eq!(lines.sha256(), "b7c2f0e70293969d99871186ae5d82eb2c93c34cfca2c629bae7afff97c7f0b1");
    assert_eq!(lines.bytes(), files().find("sub/lines.txt").unwrap().bytes());
    let gzip = lines.gzip().unwrap();
    assert!(gzip.bytes().len() < lines.bytes().len());
    assert_eq!(gzip.bytes(), &kera_gzip::gzip(lines.bytes())[..]);
    assert_eq!(gzip.sha256(), kera_sha::to_hex(&kera_sha::sha256(gzip.bytes())));
}

#[test]
fn holds_a_file_of_the_longest_size_in_one_byte_string() {
    let files = kera_embed_check_longest::files();
    let longest = files.find("longest.txt").unwrap();
    assert_eq!(longest.bytes().len(), 65_536);
    // As `seq 20000 | head -c 65536 | sha256sum` prints it.
    assert_eq!(longest.sha256(), "0136344a2c720245d024fd969cb1051e9a577c5b64d91b881c4d9c658cf489b7");
    assert_eq!(longest.sha256(), kera_sha::to_hex(&kera_sha::sha256(longest.bytes())));
    assert_eq!(longest.gzip().unwrap().bytes(), &kera_gzip::gzip(longest.bytes())[..]);
}

#[test]
fn holds_a_longer_file_and_its_copy_in_pieces() {
    let files = kera_embed_check_pieces::files();
    let file = files.find("pieces.txt").unwrap();
    // Not a multiple of 65,536, so the last piece has zeros that aren't the file's.
    assert_eq!(file.bytes().len(), 140_000);
    // The generator's first numbers from 1: 16807, 282475249 and 1622650073.
    assert_eq!(&file.bytes()[..24], b"000041a710d63af160b7acd9");
    // As `sha256sum` prints it for bazel-bin/kera-embed/check/limit/pieces.txt.
    assert_eq!(file.sha256(), "10f566813941b600273fd6e3203ac39a887a1ac632ec5901758ee34675b6f5e7");
    assert_eq!(file.sha256(), kera_sha::to_hex(&kera_sha::sha256(file.bytes())));
    let gzip = file.gzip().unwrap();
    assert!(gzip.bytes().len() > 65_536);
    assert_eq!(gzip.bytes(), &kera_gzip::gzip(file.bytes())[..]);
    assert_eq!(gzip.sha256(), kera_sha::to_hex(&kera_sha::sha256(gzip.bytes())));
}
