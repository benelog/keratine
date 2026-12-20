use crate::{check_path, generate, literal};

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
    let files = vec![("a.txt".to_string(), b"abc".to_vec()), ("b/c.bin".to_string(), vec![0, 255])];
    let source = generate(&files);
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
    let source = generate(&[]);
    assert!(source.contains("kera_embed::Files::new(vec![\n    ])"));
    assert!(!source.contains("const FILE_"));
}
