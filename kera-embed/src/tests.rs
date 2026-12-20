use crate::{Embedded, Files};

// The digests are those of the bytes, as the build would write them; the table takes them as given.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn table() -> Files {
    Files::new(vec![
        Embedded::new("site.css", b"abc", ABC_SHA256),
        Embedded::new("a/empty.txt", b"", EMPTY_SHA256),
        Embedded::new("app.js", b"abc", ABC_SHA256),
    ])
}

#[test]
fn finds_each_file_by_its_path() {
    let files = table();
    assert_eq!(files.len(), 3);
    let css = files.find("site.css").unwrap();
    assert_eq!(css.path(), "site.css");
    assert_eq!(css.bytes(), b"abc");
    assert_eq!(css.sha256(), ABC_SHA256);
    assert_eq!(files.find("a/empty.txt").unwrap().bytes().len(), 0);
    assert_eq!(files.find("app.js").unwrap().path(), "app.js");
}

#[test]
fn finds_nothing_at_another_path() {
    let files = table();
    assert!(files.find("missing.css").is_none());
    assert!(files.find("").is_none());
    assert!(files.find("/site.css").is_none());
    assert!(files.find("a/../site.css").is_none());
    assert!(files.find("../site.css").is_none());
    assert!(files.find("a").is_none());
    assert!(files.find("SITE.CSS").is_none());
}

#[test]
fn lists_files_sorted_by_path() {
    let paths: Vec<&str> = table().iter().map(|file| file.path()).collect();
    assert_eq!(paths, vec!["a/empty.txt", "app.js", "site.css"]);
}

#[test]
fn an_empty_table_finds_nothing() {
    let files = Files::new(Vec::new());
    assert!(files.is_empty());
    assert!(files.find("x").is_none());
}

#[test]
fn a_file_has_a_gzip_copy_only_when_given_one() {
    let files = Files::new(vec![
        Embedded::new("plain.txt", b"abc", ABC_SHA256),
        // The bytes stand for a copy; the table takes them and their digest as given, as it does the file's.
        Embedded::new("packed.txt", b"abc", ABC_SHA256).with_gzip(b"", EMPTY_SHA256),
    ]);
    assert!(files.find("plain.txt").unwrap().gzip().is_none());
    let packed = files.find("packed.txt").unwrap();
    assert_eq!(packed.bytes(), b"abc");
    assert_eq!(packed.sha256(), ABC_SHA256);
    let gzip = packed.gzip().unwrap();
    assert_eq!(gzip.bytes(), b"");
    assert_eq!(gzip.sha256(), EMPTY_SHA256);
}
