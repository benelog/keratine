use std::borrow::Cow;

use crate::fixtures::{CAT, CHROME_BODY, CHROME_TYPE, CURL_BODY, CURL_TYPE, NOTES};
use crate::{is_form_data, parse, parse_within, Form, FormPiece, FormReader, Limits, MultipartError, Part, Reason};

const TYPE: &str = "multipart/form-data; boundary=AaB03x";

fn reason(content_type: &str, body: &[u8]) -> Reason {
    match parse(content_type, body) {
        Ok(parts) => panic!("{:?} was read as {:?}", String::from_utf8_lossy(body), parts),
        Err(error) => error.reason(),
    }
}

/// A body of one part with this head.
fn with_head(head: &str) -> Vec<u8> {
    format!("--AaB03x\r\n{}\r\n\r\ncontent\r\n--AaB03x--\r\n", head).into_bytes()
}

fn assert_text(part: &Part, name: &str, text: &str) {
    assert_eq!(part.name(), name);
    assert_eq!(part.text(), Some(text));
    assert_eq!(part.filename(), None);
    assert_eq!(part.content_type(), None);
    assert!(!part.is_file());
}

fn assert_file(part: &Part, name: &str, filename: &str, content_type: &str, content: &[u8]) {
    assert_eq!(part.name(), name);
    assert_eq!(part.filename(), Some(Cow::Borrowed(filename)));
    assert_eq!(part.content_type(), Some(content_type));
    assert_eq!(part.content(), content);
    assert!(part.is_file());
}

#[test]
fn reads_what_curl_sent() {
    let parts = parse(CURL_TYPE, CURL_BODY).unwrap();
    assert_eq!(parts.len(), 3);
    assert_text(&parts[0], "title", "a cat");
    assert_file(&parts[1], "doc", "cat \"1\" 고양이.bin", "application/octet-stream", CAT);
    assert_file(&parts[2], "doc", "notes.txt", "text/plain", NOTES.as_bytes());
    assert_eq!(parts[1].text(), None);
}

#[test]
fn reads_what_chrome_sent() {
    let parts = parse(CHROME_TYPE, CHROME_BODY).unwrap();
    assert_eq!(parts.len(), 6);
    assert_text(&parts[0], "title", "고양이 & \"cat\"");
    assert_text(&parts[1], "note", "first\r\nsecond");
    assert_text(&parts[2], "a \"quoted\" name", "");
    assert_file(&parts[3], "doc", "cat \"1\" 고양이.bin", "application/octet-stream", CAT);
    assert_file(&parts[4], "doc", "notes.txt", "text/plain", NOTES.as_bytes());
    assert_file(&parts[5], "none", "", "application/octet-stream", b"");
}

/// Every cut of what the clients sent is refused, but for the one right after the last `--`, which ends the form whether
/// or not a CR LF follows it.
#[test]
fn refuses_a_body_cut_at_every_byte() {
    for (content_type, body) in [(CURL_TYPE, CURL_BODY), (CHROME_TYPE, CHROME_BODY)] {
        for end in (0..body.len()).filter(|end| *end != body.len() - 2) {
            let error = parse(content_type, &body[..end]).unwrap_err();
            assert!(
                matches!(error.reason(), Reason::NoStart | Reason::BadDelimiter | Reason::Unfinished),
                "cut at {}: {}", end, error
            );
        }
        assert_eq!(parse(content_type, &body[..body.len() - 2]), parse(content_type, body));
    }
}

/// Changing or dropping one byte anywhere gives parts or an error, and no panic.
#[test]
fn survives_a_change_at_every_byte() {
    let mut read = 0;
    for (content_type, body) in [(CURL_TYPE, CURL_BODY), (CHROME_TYPE, CHROME_BODY)] {
        for at in 0..body.len() {
            for byte in [0, b'\r', b'\n', b'-', b'"', b';', 0xff] {
                let mut changed = body.to_vec();
                changed[at] = byte;
                read += parse(content_type, &changed).is_ok() as usize;
            }
            let mut shorter = body.to_vec();
            shorter.remove(at);
            read += parse(content_type, &shorter).is_ok() as usize;
        }
    }
    // Most changes fall in a text or a file, and leave a form that reads.
    assert!(read > 1000, "{}", read);
}

/// RFC 2046, 5.1.1, gives this body, whose parts have no name; here each has one, and the last is added.
#[test]
fn ignores_what_is_before_and_after_and_reads_blanks_after_a_boundary() {
    let content_type = "multipart/form-data; boundary=\"simple boundary\"";
    let body = b"This is the preamble.  It is to be ignored, though it\r\n\
        is a handy place for composers to include an explanatory note.\r\n\
        --simple boundary\r\nContent-Disposition: form-data; name=a\r\n\r\n\
        This is implicitly typed plain ASCII text.\r\nIt does NOT end with a linebreak.\r\n\
        --simple boundary \t \r\nContent-Disposition: form-data; name=b\r\nContent-type: text/plain; charset=us-ascii\r\n\r\n\
        It DOES end with a linebreak.\r\n\r\n\
        --simple boundary\r\nContent-Disposition: form-data; name=c\r\n\r\n\r\n\
        --simple boundary-- \r\n\r\nThis is the epilogue.  It is also to be ignored.\r\n--simple boundary\r\n";
    let parts = parse(content_type, body).unwrap();
    assert_eq!(parts.len(), 3);
    assert_text(&parts[0], "a", "This is implicitly typed plain ASCII text.\r\nIt does NOT end with a linebreak.");
    assert_eq!(parts[1].content_type(), Some("text/plain; charset=us-ascii"));
    assert_eq!(parts[1].text(), Some("It DOES end with a linebreak.\r\n"));
    assert_text(&parts[2], "c", "");
}

#[test]
fn an_empty_form_has_no_parts() {
    assert_eq!(parse(TYPE, b"--AaB03x--\r\n").unwrap().len(), 0);
    assert_eq!(parse(TYPE, b"--AaB03x--").unwrap().len(), 0);
    let (content_type, body) = Form::new().encode();
    assert_eq!(parse(&content_type, &body).unwrap().len(), 0);
}

#[test]
fn refuses_a_content_type_without_one_good_boundary() {
    let body = with_head("Content-Disposition: form-data; name=\"a\"");
    for good in [
        "multipart/form-data; boundary=AaB03x",
        "Multipart/Form-Data;BOUNDARY=\"AaB03x\"",
        "multipart/form-data ; charset=utf-8 ;; boundary=AaB03x ;",
    ] {
        assert!(is_form_data(good), "{}", good);
        assert_eq!(parse(good, &body).unwrap().len(), 1, "{}", good);
    }
    let long = format!("multipart/form-data; boundary={}", "a".repeat(71));
    for (bad, expected) in [
        ("", Reason::NotFormData),
        ("application/x-www-form-urlencoded", Reason::NotFormData),
        ("multipart/mixed; boundary=AaB03x", Reason::NotFormData),
        ("multipart/form-datas; boundary=AaB03x", Reason::NotFormData),
        ("multipart/form-data; boundary", Reason::NotFormData),
        ("multipart/form-data; boundary=\"AaB03x", Reason::NotFormData),
        ("multipart/form-data boundary=AaB03x", Reason::NotFormData),
        ("multipart/form-data", Reason::NoBoundary),
        ("multipart/form-data; charset=utf-8", Reason::NoBoundary),
        ("multipart/form-data; boundary=", Reason::BadBoundary),
        ("multipart/form-data; boundary=\"AaB03x \"", Reason::BadBoundary),
        ("multipart/form-data; boundary=\"Aa\rB\"", Reason::BadBoundary),
        ("multipart/form-data; boundary=고", Reason::BadBoundary),
        ("multipart/form-data; boundary=AaB03x; boundary=AaB03x", Reason::BadBoundary),
        (long.as_str(), Reason::BadBoundary),
    ] {
        assert_eq!(reason(bad, &body), expected, "{}", bad);
    }
}

#[test]
fn refuses_lines_that_are_not_a_boundary() {
    for (body, expected) in [
        ("", Reason::NoStart),
        ("a=1&b=2", Reason::NoStart),
        ("--AaB03", Reason::NoStart),
        ("x--AaB03x--", Reason::NoStart),
        ("\n--AaB03x--", Reason::NoStart),
        ("--AaB03x", Reason::BadDelimiter),
        ("--AaB03x-", Reason::BadDelimiter),
        ("--AaB03xy\r\n", Reason::BadDelimiter),
        ("--AaB03x\n", Reason::BadDelimiter),
        ("--AaB03x--y", Reason::BadDelimiter),
        ("--AaB03x\r\n", Reason::Unfinished),
        ("--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\nx\r\n--AaB03xy\r\n--AaB03x--", Reason::BadDelimiter),
        ("--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\nx\n--AaB03x--", Reason::Unfinished),
        ("--AaB03x\r\nContent-Disposition: form-data; name=a\r\n--AaB03x--", Reason::NoHeadEnd),
        ("--AaB03x\r\n\r\nx\r\n--AaB03x--", Reason::NoHeadEnd),
    ] {
        assert_eq!(reason(TYPE, body.as_bytes()), expected, "{:?}", body);
    }
}

#[test]
fn refuses_a_head_that_could_be_read_two_ways() {
    for (head, expected) in [
        ("Content-Type: text/plain", Reason::NoDisposition),
        ("Content-Disposition: attachment; name=\"a\"", Reason::NoDisposition),
        ("Content-Disposition: form-data", Reason::NoName),
        ("Content-Disposition: form-data; filename=\"a.txt\"", Reason::NoName),
        ("Content-Disposition: form-data; name=\"a\"; name=\"b\"", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a\"; filename=\"b\"; FileName=\"c\"", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a\"b", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a\\\"b\"", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=a\"b", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a\" filename=\"b\"", Reason::BadDisposition),
        ("Content-Disposition: form-data; name", Reason::BadDisposition),
        ("Content-Disposition: form-data; name = a", Reason::BadDisposition),
        ("Content-Disposition: form-data; name=\"a\"; filename*=UTF-8''b.txt", Reason::ExtendedFilename),
        ("Content-Disposition: form-data; name=\"a\"\r\nContent-Disposition: form-data; name=\"b\"", Reason::BadField),
        ("Content-Disposition: form-data; name=\"a\"\r\nContent-Type: a/b\r\ncontent-type: c/d", Reason::BadField),
        ("Content-Disposition: form-data;\r\n name=\"a\"", Reason::BadField),
        ("Content-Disposition : form-data; name=\"a\"", Reason::BadField),
        ("Content-Disposition: form-data; name=\"a\nb\"", Reason::BadField),
        ("Content-Disposition: form-data; name=\"a\rb\"", Reason::BadField),
        ("Content-Disposition: form-data; name=\"a\0b\"", Reason::BadField),
        ("\r\nContent-Disposition: form-data; name=\"a\"", Reason::BadField),
        (": form-data; name=\"a\"", Reason::BadField),
        ("no field", Reason::BadField),
    ] {
        assert_eq!(reason(TYPE, &with_head(head)), expected, "{:?}", head);
    }
}

#[test]
fn reads_names_as_a_browser_writes_them() {
    for (head, name, filename) in [
        ("Content-Disposition: form-data; name=\"\"", "", None),
        ("content-disposition:FORM-DATA;NAME=a;FILENAME=b.txt", "a", Some("b.txt")),
        ("Content-Disposition: form-data; filename=\"b;name=c\"; name=\"a\"", "a", Some("b;name=c")),
        ("X-Other: 1\r\nContent-Disposition: form-data; name=\"a\"; size=3\r\nContent-Transfer-Encoding: binary", "a", None),
        ("Content-Disposition: form-data; name=\"a\"; filename=\"C:\\dir\\\"", "a", Some("C:\\dir\\")),
        ("Content-Disposition: form-data; name=\"%22%0d%0A%\"; filename=\"100%25%2.txt\"", "\"\r\n%", Some("100%25%2.txt")),
        ("Content-Disposition: form-data; name=\"a\"; filename=\"../../etc/passwd\"", "a", Some("../../etc/passwd")),
    ] {
        let body = with_head(head);
        let parts = parse(TYPE, &body).unwrap();
        assert_eq!(parts[0].name(), name, "{:?}", head);
        assert_eq!(parts[0].filename().as_deref(), filename, "{:?}", head);
        assert_eq!(parts[0].content(), b"content");
    }
    let mut body = with_head("Content-Disposition: form-data; name=\"a?\"");
    let at = body.iter().position(|byte| *byte == b'?').unwrap();
    body[at] = 0xff;
    assert_eq!(reason(TYPE, &body), Reason::NotUtf8);
}

#[test]
fn refuses_more_than_the_limits() {
    let mut form = Form::new();
    for _ in 0..1000 {
        form = form.with_text("", "");
    }
    let (content_type, body) = form.encode();
    assert_eq!(parse(&content_type, &body).unwrap().len(), 1000);
    let (content_type, body) = form.with_text("", "").encode();
    let error = parse(&content_type, &body).unwrap_err();
    assert_eq!((error.reason(), error.part()), (Reason::TooManyParts, Some(1001)));
    assert_eq!(error.to_string(), "part 1001: there are too many parts");
    let limits = Limits { parts: 1001, ..Limits::default() };
    assert_eq!(parse_within(&content_type, &body, &limits).unwrap().len(), 1001);

    let head = "Content-Disposition: form-data; name=\"a\"";
    let limits = Limits { parts: 1, head_bytes: head.len(), ..Limits::default() };
    assert_eq!(parse_within(TYPE, &with_head(head), &limits).unwrap().len(), 1);
    let limits = Limits { parts: 1, head_bytes: head.len() - 1, ..Limits::default() };
    assert_eq!(parse_within(TYPE, &with_head(head), &limits).unwrap_err().reason(), Reason::HeadTooLong);
    let limits = Limits { parts: 0, head_bytes: 100, ..Limits::default() };
    assert_eq!(parse_within(TYPE, &with_head(head), &limits).unwrap_err().reason(), Reason::TooManyParts);
}

#[test]
fn says_what_was_wrong() {
    assert_eq!(parse("text/plain", b"").unwrap_err().to_string(), "the content type is not multipart/form-data");
    let error = parse(TYPE, &with_head("Content-Disposition: form-data")).unwrap_err();
    assert_eq!(error.to_string(), "part 1: there is no name");
    assert_eq!(error.part(), Some(1));
}

#[test]
fn reads_back_what_a_form_writes() {
    let form = Form::new()
        .with_text("a \"b\"\r\nc", "한글\r\n--kera-multipart-0000000000--\r\n")
        .with_file("doc", "x\"y\".bin", "image/png", CAT)
        .with_file("doc", "", "", b"kera-multipart-0000000002 kera-multipart-0000000001".to_vec())
        .with_file("bad", "b", "a/b\r\nX: y", Vec::new());
    let (content_type, body) = form.encode();
    assert_eq!(content_type, "multipart/form-data; boundary=kera-multipart-0000000003");
    let parts = parse(&content_type, &body).unwrap();
    assert_eq!(parts.len(), 4);
    assert_text(&parts[0], "a \"b\"\r\nc", "한글\r\n--kera-multipart-0000000000--\r\n");
    assert_file(&parts[1], "doc", "x\"y\".bin", "image/png", CAT);
    assert_eq!((parts[2].filename().as_deref(), parts[2].content_type()), (Some(""), None));
    assert_eq!((parts[3].filename().as_deref(), parts[3].content_type()), (Some("b"), None));
}

/// A body made of beginnings of the boundary costs no more than its length, whatever it does to the search.
#[test]
fn a_body_of_half_boundaries_takes_linear_time() {
    let start = std::time::Instant::now();
    let content_type = format!("multipart/form-data; boundary={}", "-".repeat(70));
    let mut body = Vec::new();
    while body.len() < 4 << 20 {
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(&[b'-'; 71]);
        body.push(b'x');
    }
    assert_eq!(reason(&content_type, &body), Reason::NoStart);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

/// A part as it was told: its name, file name, content type and content.
pub(crate) type Told = (String, Option<String>, Option<String>, Vec<u8>);

fn told_of(part: &Part) -> Told {
    let filename = part.filename().map(|filename| filename.into_owned());
    (part.name().into_owned(), filename, part.content_type().map(|kind| String::from(kind)), part.content().to_vec())
}

pub(crate) fn whole(content_type: &str, body: &[u8]) -> Result<Vec<Told>, MultipartError> {
    let mut parts = Vec::new();
    for part in &parse(content_type, body)? {
        parts.push(told_of(part));
    }
    Ok(parts)
}

/// Reads `pieces` as they would come, with an `End` for each `File` and nothing out of place.
pub(crate) fn in_pieces<'a>(content_type: &str, limits: &Limits, pieces: impl Iterator<Item = &'a [u8]>) -> Result<Vec<Told>, MultipartError> {
    let mut form = FormReader::within(content_type, limits)?;
    let mut parts: Vec<Told> = Vec::new();
    let mut is_open = false;
    for piece in pieces {
        form.push(piece);
        while let Some(found) = form.next()? {
            match found {
                FormPiece::Text(text) => {
                    assert!(!is_open);
                    parts.push(told_of(&text));
                }
                FormPiece::File(file) => {
                    assert!(!is_open);
                    is_open = true;
                    let kind = file.content_type().map(|kind| String::from(kind));
                    parts.push((file.name().into_owned(), Some(file.filename().into_owned()), kind, Vec::new()));
                }
                FormPiece::Content(bytes) => {
                    assert!(is_open && !bytes.is_empty());
                    parts.last_mut().unwrap().3.extend_from_slice(bytes);
                }
                FormPiece::End => {
                    assert!(is_open);
                    is_open = false;
                }
            }
        }
    }
    form.finish()?;
    assert!(!is_open);
    Ok(parts)
}

#[test]
fn reads_what_clients_sent_cut_at_every_byte() {
    let limits = Limits::default();
    for (content_type, body) in [(CURL_TYPE, CURL_BODY), (CHROME_TYPE, CHROME_BODY)] {
        let parts = whole(content_type, body);
        assert!(parts.is_ok());
        for at in 0..=body.len() {
            let (front, back) = body.split_at(at);
            assert_eq!(in_pieces(content_type, &limits, [front, back].into_iter()), parts, "cut at {}", at);
        }
        for size in [1, 2, 3, 7, body.len()] {
            assert_eq!(in_pieces(content_type, &limits, body.chunks(size)), parts, "in pieces of {}", size);
        }
    }
}

/// A body that ends anywhere is refused as `parse` refuses it.
#[test]
fn refuses_what_parse_refuses_of_a_body_that_was_cut_off() {
    let limits = Limits::default();
    for (content_type, body) in [(CURL_TYPE, CURL_BODY), (CHROME_TYPE, CHROME_BODY)] {
        for end in 0..body.len() {
            let body = &body[..end];
            let parts = whole(content_type, body);
            for size in [1, 5, 1000] {
                assert_eq!(in_pieces(content_type, &limits, body.chunks(size)), parts, "{} bytes in pieces of {}", end, size);
            }
        }
    }
}

/// So is one with a byte changed or dropped anywhere. A change that leaves two errors gives the first of them.
#[test]
fn reads_a_changed_body_in_pieces_as_parse_reads_it() {
    let limits = Limits::default();
    let mut refused = 0;
    let mut others = Vec::new();
    for (content_type, body) in [(CURL_TYPE, CURL_BODY), (CHROME_TYPE, CHROME_BODY)] {
        for at in 0..body.len() {
            let mut bodies: Vec<Vec<u8>> = Vec::new();
            for byte in [0, b'\r', b'\n', b'-', b'"', b';', 0xff] {
                let mut changed = body.to_vec();
                changed[at] = byte;
                bodies.push(changed);
            }
            let mut shorter = body.to_vec();
            shorter.remove(at);
            bodies.push(shorter);
            for changed in &bodies {
                let parts = whole(content_type, changed);
                refused += parts.is_err() as usize;
                for size in [1, 64] {
                    let told = in_pieces(content_type, &limits, changed.chunks(size));
                    if told != parts {
                        others.push(format!("{} in {}s: {:?} and not {:?}", at, size, told, parts));
                    }
                }
            }
        }
    }
    assert!(refused > 1000, "{}", refused);
    assert!(others.is_empty(), "{} others, such as {:?}", others.len(), others.first());
}

/// The refusals of the tests above, and the preamble, blanks and epilogue of RFC 2046's example.
#[test]
fn reads_and_refuses_as_parse_does_whatever_the_pieces() {
    let limits = Limits::default();
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    for body in [
        "", "a=1&b=2", "--AaB03", "x--AaB03x--", "\n--AaB03x--", "--AaB03x", "--AaB03x-", "--AaB03xy\r\n", "--AaB03x\n", "--AaB03x--y",
        "--AaB03x\r\n", "--AaB03x--", "--AaB03x--\r", "--AaB03x-- \t", "--AaB03x-- \t\r\nepilogue\r\n--AaB03x\r\n", "--AaB03x- -", "--AaB03x --",
        "\r\n--AaB03x--", "--AaB03\r\n--AaB03x--", "--AaB0\r\r\n\r\n--AaB03x--\r\n", "\r\n\r\n--AaB03x \t\r\n\r\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\nx\r\n--AaB03xy\r\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\nx\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\n\r\n--AaB03x--",
        "--AaB03x\r\nContent-Disposition: form-data; name=a\r\n\r\n\r\n-\r\n--AaB03\r\n--AaB03x--",
        "--AaB03x\r\n\r\nx\r\n--AaB03x--", "--AaB03x\r\n\r\n\r\nx\r\n--AaB03x--",
        "preamble\r\n--AaB03x \t \r\nContent-Disposition: form-data; name=a; filename=b\r\n\r\nx\r\n--AaB03x-- \r\n\r\nepilogue",
    ] {
        bodies.push(body.as_bytes().to_vec());
    }
    for head in ["Content-Type: text/plain", "Content-Disposition: form-data", "no field", "Content-Disposition: form-data; name=\"\u{fffd}\""] {
        bodies.push(with_head(head));
    }
    for body in &bodies {
        let parts = whole(TYPE, body);
        for size in 1..=body.len().max(1) {
            assert_eq!(in_pieces(TYPE, &limits, body.chunks(size)), parts, "{:?} in {}s", String::from_utf8_lossy(body), size);
        }
    }
    for bad in ["", "text/plain", "multipart/form-data", "multipart/form-data; boundary="] {
        assert_eq!(FormReader::new(bad).err(), parse(bad, b"").err(), "{}", bad);
    }
}

#[test]
fn a_reader_refuses_more_than_the_limits() {
    let head = "Content-Disposition: form-data; name=\"a\"";
    let read = |limits: &Limits, body: &[u8], size: usize| in_pieces(TYPE, limits, body.chunks(size));
    let limits = Limits { parts: 1, head_bytes: head.len(), text_bytes: 7 };
    for size in [1, 10, 1000] {
        assert_eq!(read(&limits, &with_head(head), size).unwrap()[0].3, b"content");
        for (limits, reason, words) in [
            (Limits { parts: 0, ..limits }, Reason::TooManyParts, "part 1: there are too many parts"),
            (Limits { head_bytes: head.len() - 1, ..limits }, Reason::HeadTooLong, "part 1: the header fields are too long"),
            (Limits { text_bytes: 6, ..limits }, Reason::TextTooLong, "part 1: the text is too long"),
        ] {
            let error = read(&limits, &with_head(head), size).unwrap_err();
            assert_eq!((error.reason(), error.part()), (reason, Some(1)));
            assert_eq!(error.to_string(), words);
        }
    }
    // A head that never ends is refused once it is too long, and not at the end of the body, which `parse` says of it.
    let mut form = FormReader::new(TYPE).unwrap();
    form.push(b"--AaB03x\r\n");
    assert_eq!(form.next(), Ok(None));
    for _ in 0..8192 {
        form.push(b"x");
        assert_eq!(form.next(), Ok(None));
    }
    form.push(b"x");
    let error = form.next().unwrap_err();
    assert_eq!(error.reason(), Reason::HeadTooLong);
    // It stays refused.
    form.push(b"\r\n\r\n\r\n--AaB03x--");
    assert_eq!(form.next(), Err(error));
    assert_eq!(form.finish(), Err(error));
}

/// A file whose bytes are fronts of the boundary is told of as it comes, and no more of it is held than a boundary.
#[test]
fn a_file_of_half_boundaries_comes_as_it_is() {
    let half = b"\r\n--AaB03\r\n--AaB\r\r\n--".repeat(200);
    let mut body = b"--AaB03x\r\nContent-Disposition: form-data; name=a; filename=b\r\n\r\n".to_vec();
    body.extend_from_slice(&half);
    body.extend_from_slice(b"\r\n--AaB03x--");
    for size in [1, 2, 9, 10, 11, 4096] {
        let mut form = FormReader::new(TYPE).unwrap();
        let mut told = 0;
        let mut sent = 0;
        for piece in body.chunks(size) {
            form.push(piece);
            sent += piece.len();
            while let Some(found) = form.next().unwrap() {
                if let FormPiece::Content(bytes) = found {
                    assert_eq!(bytes, &half[told..told + bytes.len()]);
                    told += bytes.len();
                }
            }
            // The head and the delimiter are 67 and 12 bytes.
            assert!(sent <= 80 || told + 80 + 12 >= sent.min(half.len()), "{} of {}", told, sent);
        }
        assert_eq!(told, half.len());
        assert_eq!(form.finish(), Ok(()));
    }
}
