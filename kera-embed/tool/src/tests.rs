use crate::{check_path, check_sizes, generate, gzip_copy, literal, run, Source};

fn source(path: &str, bytes: &[u8]) -> Source {
    Source { path: String::from(path), file: format!("static/{}", path), bytes: bytes.to_vec() }
}

#[test]
fn keeps_printable_ascii_and_escapes_the_rest() {
    assert_eq!(literal(b"a{b} c;"), "a{b} c;");
    assert_eq!(literal(b"\"\\\n"), "\\\"\\\\\\n");
    assert_eq!(literal(&[0x00, 0x09, 0x0d, 0x7f, 0x80, 0xff]), "\\x00\\x09\\x0d\\x7f\\x80\\xff");
    assert_eq!(literal(b""), "");
}

#[test]
fn takes_paths_that_a_request_can_name() {
    assert!(check_path("style.css").is_ok());
    assert!(check_path("css/site-1.min.css").is_ok());
    assert!(check_path(".well-known/security.txt").is_ok());
    assert!(check_path("a~b_c").is_ok());
}

#[test]
fn refuses_other_paths() {
    for path in ["", "/style.css", "css/", "a//b", "../secret", "a/./b", "a/..", "two words.txt", "a=b", "x\"y", "caf\u{e9}.css"] {
        assert!(check_path(path).is_err(), "{} was taken", path);
    }
}

#[test]
fn writes_a_constant_and_an_entry_a_file() {
    let files = [source("a.txt", b"abc"), source("b/c.bin", &[0, 255])];
    let source = generate(&files, false);
    assert!(source.contains("const FILE_0: &[u8] = b\"abc\";\n"));
    assert!(source.contains("const FILE_1: &[u8] = b\"\\x00\\xff\";\n"));
    // SHA-256 of "abc", from FIPS 180-2, Appendix B.1.
    assert!(source.contains(
        "kera_embed::Embedded::new(\"a.txt\", FILE_0, \"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"),"
    ));
    assert!(source.contains("kera_embed::Embedded::new(\"b/c.bin\", FILE_1, \""));
    assert!(source.contains("pub fn files() -> kera_embed::Files {"));
}

#[test]
fn writes_an_empty_table_for_no_files() {
    let source = generate(&[], false);
    assert!(source.contains("kera_embed::Files::new(vec![\n    ])"));
    assert!(!source.contains("const FILE_"));
}

#[test]
fn writes_a_gzip_copy_of_a_file_that_shrinks() {
    let text = "body { color: black; }\n".repeat(40).into_bytes();
    let packed = kera_gzip::gzip(&text);
    assert!(packed.len() < text.len());
    let files = [source("a.txt", b"abc"), source("site.css", &text)];
    let source = generate(&files, true);
    // "abc" grows to 23 bytes as gzip, so it has no copy.
    assert!(!source.contains("GZIP_0"));
    assert!(source.contains(&format!("const GZIP_1: &[u8] = b\"{}\";\n", literal(&packed))));
    let digest = kera_sha::to_hex(&kera_sha::sha256(&packed));
    assert!(source.contains(&format!(".with_gzip(GZIP_1, \"{}\"),\n", digest)));
    // Without --gzip, the same files get no copy.
    assert!(!generate(&files, false).contains("GZIP_"));
}

#[test]
fn keeps_a_copy_only_if_it_is_shorter() {
    assert!(gzip_copy(b"").is_none());
    assert!(gzip_copy(b"abc").is_none());
    let copy = gzip_copy(&[b'a'; 1000]).unwrap();
    assert!(copy.len() < 1000);
    assert_eq!(copy, kera_gzip::gzip(&[b'a'; 1000]));
}

#[test]
fn names_each_file_that_is_too_large_to_prove() {
    // 65,536 is the limit of rattle/compiler/proving/proof-terms/README.md, "Constants and statics".
    let (largest, larger) = (vec![b'a'; 65_536], vec![b'a'; 65_537]);
    assert!(check_sizes(&[source("a.txt", b""), source("b.bin", &largest)]).is_ok());
    let error = check_sizes(&[source("b.bin", &largest), source("c.js", &larger), source("d.png", &[0; 100_000])]).unwrap_err();
    assert_eq!(
        error,
        "embedded_files can't put a file of over 65536 bytes into a proved program, so serve it from elsewhere or make \
         it smaller:\n  \
         static/c.js has 65537 bytes\n  static/d.png has 100000 bytes"
    );
}

#[test]
fn takes_a_larger_file_into_an_unproved_crate() {
    let dir = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| String::from("/tmp"));
    let (file, out) = (format!("{}/larger.bin", dir), format!("{}/lib.rs", dir));
    std::fs::write(&file, vec![b'a'; 65_537]).unwrap();
    let pair = format!("larger.bin={}", file);
    let args = |words: &[&str]| -> Vec<String> { words.iter().map(|word| String::from(*word)).collect() };
    for flags in [&[][..], &["--gzip"][..]] {
        let mut words = flags.to_vec();
        words.extend_from_slice(&[&out, &pair]);
        assert!(run(&args(&words)).unwrap_err().contains("larger.bin has 65537 bytes"));
        assert!(!std::path::Path::new(&out).exists());
    }
    run(&args(&["--gzip", "--unproved", &out, &pair])).unwrap();
    assert!(std::fs::read_to_string(&out).unwrap().contains("const GZIP_0: "));
}
