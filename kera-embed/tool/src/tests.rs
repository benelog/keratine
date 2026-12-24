use crate::{check_path, check_sizes, declaration, generate, gzip_copy, literal, reading, run, Source};

fn source(path: &str, bytes: &[u8]) -> Source {
    Source { path: String::from(path), file: format!("static/{}", path), bytes: bytes.to_vec() }
}

/// The gzip copies of `files`, as `--gzip` has them.
fn copies(files: &[Source]) -> Vec<Option<Vec<u8>>> {
    files.iter().map(|source| gzip_copy(&source.bytes)).collect()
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
    let source = generate(&files, &[None, None]);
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
    let source = generate(&[], &[]);
    assert!(source.contains("kera_embed::Files::new(vec![\n    ])"));
    assert!(!source.contains("const FILE_"));
}

#[test]
fn writes_a_gzip_copy_of_a_file_that_shrinks() {
    let text = "body { color: black; }\n".repeat(40).into_bytes();
    let packed = kera_gzip::gzip(&text);
    assert!(packed.len() < text.len());
    let files = [source("a.txt", b"abc"), source("site.css", &text)];
    let source = generate(&files, &copies(&files));
    // "abc" grows to 23 bytes as gzip, so it has no copy.
    assert!(!source.contains("GZIP_0"));
    assert!(source.contains(&format!("const GZIP_1: &[u8] = b\"{}\";\n", literal(&packed))));
    let digest = kera_sha::to_hex(&kera_sha::sha256(&packed));
    assert!(source.contains(&format!(".with_gzip(GZIP_1, \"{}\"),\n", digest)));
    // Without --gzip, the same files get no copy.
    assert!(!generate(&files, &[None, None]).contains("GZIP_"));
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
fn writes_longer_bytes_in_pieces_with_zeros_after_their_end() {
    // 65,536 is the longest array of scalars that a proof takes: rattle/compiler/proving/proof-terms/README.md,
    // "Constants and statics".
    let longest = vec![b'a'; 65_536];
    assert_eq!(declaration("FILE_0", &longest), format!("const FILE_0: &[u8] = b\"{}\";\n\n", "a".repeat(65_536)));
    assert_eq!(reading("FILE_0", 65_536), "FILE_0");

    let mut longer = longest;
    longer.extend_from_slice(b"bc");
    let expected = format!(
        "static FILE_0: [[u8; 65536]; 2] = [\n    *b\"{}\",\n    *b\"bc{}\",\n];\n\n",
        "a".repeat(65_536),
        "\\x00".repeat(65_534)
    );
    assert!(declaration("FILE_0", &longer) == expected);
    assert_eq!(reading("FILE_0", 65_538), "&FILE_0.as_flattened()[..65538]");

    // Two whole pieces have no third.
    assert!(declaration("FILE_0", &[0; 131_072]).starts_with("static FILE_0: [[u8; 65536]; 2] = ["));
}

#[test]
fn writes_a_long_file_and_a_long_copy_each_in_pieces() {
    let files = [source("a.txt", b"abc"), source("app.js", &[b'a'; 65_537])];
    // No copy that gzip makes of so few bytes of one letter is long, so this one stands in for it.
    let written = generate(&files, &[None, Some(vec![b'b'; 65_536])]);
    assert!(written.contains("const FILE_0: &[u8] = "));
    assert!(written.contains("static FILE_1: [[u8; 65536]; 2] = ["));
    assert!(written.contains("const GZIP_1: &[u8] = "));
    assert!(written.contains("Embedded::new(\"app.js\", &FILE_1.as_flattened()[..65537], \""));
    assert!(written.contains(".with_gzip(GZIP_1, \""));
    let written = generate(&files, &[None, Some(vec![b'b'; 70_000])]);
    assert!(written.contains("static GZIP_1: [[u8; 65536]; 2] = ["));
    assert!(written.contains(".with_gzip(&GZIP_1.as_flattened()[..70000], \""));
}

#[test]
fn names_the_files_of_a_crate_with_too_many_bytes() {
    let files = [source("a.txt", b"abc"), source("b.js", &[b'a'; 600]), source("c.png", &[0; 400])];
    let copies = [None, Some(vec![0; 100]), None];
    assert!(check_sizes(&files, &copies, 1_103).is_ok());
    assert_eq!(
        check_sizes(&files, &copies, 1_102).unwrap_err(),
        "embedded_files takes 1102 bytes into a proved crate, gzip copies included, and these files have 1103, so serve \
         the largest from elsewhere or raise max_bytes, which takes a proof with more memory:\n  \
         static/b.js has 600 bytes, and 100 as gzip\n  static/c.png has 400 bytes\n  static/a.txt has 3 bytes"
    );
}

#[test]
fn names_ten_files_at_most() {
    let files: Vec<Source> = (1..=12).map(|size| source(&format!("{}.txt", size), &vec![b'a'; size])).collect();
    let error = check_sizes(&files, &vec![None; 12], 77).unwrap_err();
    assert_eq!(error.lines().count(), 12);
    assert!(error.contains("\n  static/12.txt has 12 bytes\n"));
    assert!(error.contains("\n  static/3.txt has 3 bytes\n"));
    assert!(error.ends_with("\n  and 2 smaller files"));
}

#[test]
fn holds_a_crate_to_max_bytes_only_if_it_is_given() {
    let dir = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| String::from("/tmp"));
    let (file, out) = (format!("{}/larger.bin", dir), format!("{}/lib.rs", dir));
    std::fs::write(&file, vec![b'a'; 65_537]).unwrap();
    let pair = format!("larger.bin={}", file);
    let run = |words: &[&str]| run(&words.iter().map(|word| String::from(*word)).collect::<Vec<String>>());
    let error = run(&["--max-bytes", "65536", &out, &pair]).unwrap_err();
    assert!(error.contains("larger.bin has 65537 bytes"), "{}", error);
    // The copy counts too.
    let error = run(&["--gzip", "--max-bytes", "65537", &out, &pair]).unwrap_err();
    assert!(error.contains("larger.bin has 65537 bytes, and "), "{}", error);
    assert!(run(&["--max-bytes", "many", &out, &pair]).is_err());
    assert!(run(&["--max-bytes"]).is_err());
    assert!(!std::path::Path::new(&out).exists());
    run(&["--max-bytes", "65537", &out, &pair]).unwrap();
    run(&["--gzip", &out, &pair]).unwrap();
    assert!(std::fs::read_to_string(&out).unwrap().contains("const GZIP_0: "));
}
