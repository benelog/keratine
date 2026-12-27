use std::io::ErrorKind;

use crate::fixtures::{CAT, NOTES};
use crate::tests::{in_pieces, whole, Told};
use crate::writer::{boundary_with, random_boundary};
use crate::{Form, FormOutline, FormPiece, FormReader, FormStep, FormWriteError, FormWriter, Limits, Reason};

/// A part to write: its name, its content, and a file's name and content type.
struct Put {
    name: &'static str,
    file: Option<(&'static str, &'static str)>,
    content: Vec<u8>,
}

fn text(name: &'static str, value: &str) -> Put {
    Put { name, file: None, content: value.as_bytes().to_vec() }
}

fn file(name: &'static str, filename: &'static str, content_type: &'static str, content: &[u8]) -> Put {
    Put { name, file: Some((filename, content_type)), content: content.to_vec() }
}

/// Forms of no parts, of texts and of files alone, with empty contents, names that have to be escaped, and contents that
/// hold line ends, dashes and boundaries.
fn forms() -> Vec<Vec<Put>> {
    let boundaries = "\r\n--kera-multipart-0000000000--\r\n--kera-multipart-";
    vec![
        vec![],
        vec![text("title", "a cat")],
        vec![text("", ""), text("a \"b\"\r\nc", boundaries), text("title", "고양이")],
        vec![file("doc", "", "", b"")],
        vec![file("doc", "x \"y\"\r\nz.bin", "image/png", CAT)],
        vec![file("a", "a", "a/b\r\nX: y", b"\r\n"), file("a", "b", "text/plain", b""), file("a", "c", "", boundaries.as_bytes())],
        vec![
            text("first", "1"),
            file("doc", "cat \"1\" 고양이.bin", "application/octet-stream", CAT),
            text("a \"quoted\"\r\nname", "\r\n"),
            text("empty", ""),
            file("\"\r\n", "notes.txt", "text/plain", NOTES.as_bytes()),
            text("last", "--"),
        ],
    ]
}

fn told(parts: &[Put]) -> Vec<Told> {
    let mut told = Vec::new();
    for part in parts {
        let (filename, content_type) = match part.file {
            Some((filename, "" | "a/b\r\nX: y")) => (Some(String::from(filename)), None),
            Some((filename, content_type)) => (Some(String::from(filename)), Some(String::from(content_type))),
            None => (None, None),
        };
        told.push((String::from(part.name), filename, content_type, part.content.clone()));
    }
    told
}

fn outline(mut outline: FormOutline, parts: &[Put], is_sized: bool) -> FormOutline {
    for part in parts {
        outline = match part.file {
            Some((filename, content_type)) => {
                let size = if is_sized { Some(part.content.len() as u64) } else { None };
                outline.with_file(part.name, filename, content_type, size)
            }
            None => outline.with_text(part.name, std::str::from_utf8(&part.content).unwrap()),
        };
    }
    outline
}

/// The body, with each content passed on in runs of `size`.
fn written(mut writer: FormWriter, contents: &[&[u8]], size: usize) -> Result<Vec<u8>, FormWriteError> {
    let mut body = Vec::new();
    let mut sent = 0;
    while let Some(step) = writer.next()? {
        match step {
            FormStep::Bytes(bytes) => {
                assert!(!bytes.is_empty());
                body.extend_from_slice(bytes);
            }
            FormStep::File(at) => {
                let left = &contents[at][sent..];
                if left.is_empty() {
                    writer.end_file()?;
                    sent = 0;
                } else {
                    let run = &left[..left.len().min(size)];
                    writer.content(run.len())?;
                    body.extend_from_slice(run);
                    sent += run.len();
                }
            }
        }
    }
    assert_eq!(writer.next(), Ok(None));
    Ok(body)
}

fn contents(parts: &[Put]) -> Vec<&[u8]> {
    parts.iter().filter(|part| part.file.is_some()).map(|part| part.content.as_slice()).collect()
}

#[test]
fn what_is_written_is_read_back_whole_and_in_pieces() {
    for parts in &forms() {
        for is_sized in [true, false] {
            let form = outline(FormOutline::new().unwrap(), parts, is_sized);
            let (content_type, length) = (form.content_type(), form.length());
            for size in [1, 2, 3, 7, 1000] {
                let body = written(form.clone().into_writer(), &contents(parts), size).unwrap();
                assert_eq!(whole(&content_type, &body), Ok(told(parts)));
                for cut in [1, 5, 64, body.len()] {
                    assert_eq!(in_pieces(&content_type, &Limits::default(), body.chunks(cut)), Ok(told(parts)));
                }
                if is_sized || contents(parts).is_empty() {
                    assert_eq!(length, Some(body.len() as u64));
                } else {
                    assert_eq!(length, None);
                }
            }
        }
    }
}

#[test]
fn what_is_written_is_what_a_form_encodes() {
    for parts in &forms() {
        let mut form = Form::new();
        for part in parts {
            form = match part.file {
                Some((filename, content_type)) => form.with_file(part.name, filename, content_type, part.content.clone()),
                None => form.with_text(part.name, std::str::from_utf8(&part.content).unwrap()),
            };
        }
        let (content_type, body) = form.encode();
        let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
        let form = outline(FormOutline::with_boundary(String::from(boundary)), parts, true);
        assert_eq!(form.content_type(), content_type);
        assert_eq!(form.length(), Some(body.len() as u64));
        for size in [1, 10, 1000] {
            assert_eq!(written(form.clone().into_writer(), &contents(parts), size).as_ref(), Ok(&body));
        }
    }
}

/// HTML has a browser write a NUL as it is ("multipart/form-data encoding"), and a header field may not have one.
#[test]
fn a_nul_in_a_name_is_written_as_it_is_and_refused_by_the_readers() {
    for part in [text("a\0b", "c"), file("a\0b", "c", "", b"d"), file("a", "b\0.txt", "", b"d")] {
        let written_as = if part.name == "a" { "filename=\"b\0.txt\"" } else { "name=\"a\0b\"" };
        let parts = [part];
        let form = match parts[0].file {
            Some((filename, content_type)) => Form::new().with_file(parts[0].name, filename, content_type, parts[0].content.clone()),
            None => Form::new().with_text(parts[0].name, "c"),
        };
        let outline = outline(FormOutline::new().unwrap(), &parts, true);
        let outlined = (outline.content_type(), written(outline.into_writer(), &contents(&parts), 1).unwrap());
        for (content_type, body) in [form.encode(), outlined] {
            assert!(body.windows(written_as.len()).any(|bytes| bytes == written_as.as_bytes()));
            let refused = whole(&content_type, &body).unwrap_err();
            assert_eq!((refused.reason(), refused.part()), (Reason::BadField, Some(1)));
            assert_eq!(in_pieces(&content_type, &Limits::default(), body.chunks(3)), Err(refused));
        }
    }
}

/// 64 MiB, of which the writer, the reader and this test hold no more than a few pieces of 64 KiB.
#[test]
fn a_file_far_larger_than_a_piece_goes_through() {
    const PIECE: usize = 65536;
    const SIZE: usize = 1024 * PIECE + 12345;
    // The file is one run of this period over and over, so that a piece out of its place shows.
    const PERIOD: usize = 251;
    let mut pattern: Vec<u8> = Vec::with_capacity(2 * PIECE + PERIOD);
    while pattern.len() < 2 * PIECE + PERIOD {
        pattern.push((pattern.len() % PERIOD) as u8);
    }
    let form = FormOutline::new().unwrap().with_text("title", "a cat").with_file("doc", "large.bin", "", Some(SIZE as u64));
    let form = form.with_text("after", "it");
    let length = form.length().unwrap();
    let mut reader = FormReader::new(&form.content_type()).unwrap();
    let mut writer = form.into_writer();
    let (mut sent, mut told, mut total, mut texts, mut ends) = (0, 0, 0, 0, 0);
    while let Some(step) = writer.next().unwrap() {
        let piece = match step {
            FormStep::Bytes(bytes) => {
                assert!(bytes.len() < 300, "{}", bytes.len());
                bytes
            }
            FormStep::File(at) => {
                assert_eq!(at, 0);
                if sent == SIZE {
                    writer.end_file().unwrap();
                    continue;
                }
                let run = &pattern[sent % PERIOD..][..PIECE.min(SIZE - sent)];
                writer.content(run.len()).unwrap();
                sent += run.len();
                run
            }
        };
        total += piece.len() as u64;
        reader.push(piece);
        while let Some(found) = reader.next().unwrap() {
            match found {
                FormPiece::Content(bytes) => {
                    assert!(bytes == &pattern[told % PERIOD..][..bytes.len()], "after {}", told);
                    told += bytes.len();
                }
                FormPiece::Text(_) => texts += 1,
                FormPiece::File(head) => assert_eq!(head.filename(), "large.bin"),
                FormPiece::End => ends += 1,
            }
        }
    }
    assert_eq!(reader.finish(), Ok(()));
    assert_eq!((told, total, texts, ends), (SIZE, length, 2, 1));
}

#[test]
fn a_content_of_another_length_than_was_said_is_refused() {
    let form = FormOutline::new().unwrap().with_file("a", "a", "", Some(0)).with_file("b", "b", "", Some(5));
    assert!(written(form.clone().into_writer(), &[b"", b"12345"], 2).is_ok());
    for size in [1, 2, 5, 6] {
        let error = written(form.clone().into_writer(), &[b"", b"123456"], size);
        assert_eq!(error, Err(FormWriteError::Longer { file: 1, size: 5 }));
        let error = written(form.clone().into_writer(), &[b"1", b"12345"], size);
        assert_eq!(error, Err(FormWriteError::Longer { file: 0, size: 0 }));
        let error = written(form.clone().into_writer(), &[b"", b"1234"], size);
        assert_eq!(error, Err(FormWriteError::Shorter { file: 1, size: 5, came: 4 }));
    }

    // It stays refused, so the form never gets its end.
    let mut writer = FormOutline::new().unwrap().with_file("a", "a", "", Some(5)).into_writer();
    assert!(matches!(writer.next(), Ok(Some(FormStep::Bytes(_)))));
    writer.content(4).unwrap();
    let error = writer.end_file().unwrap_err();
    assert_eq!(error.to_string(), "the content of file 0 (from 0) ended after 4 of the 5 bytes that were said");
    assert_eq!(writer.content(1), Err(error));
    assert_eq!(writer.end_file(), Err(error));
    assert_eq!(writer.next(), Err(error));
    let error = FormWriteError::Longer { file: 1, size: 5 };
    assert_eq!(error.to_string(), "the content of file 1 (from 0) is longer than the 5 bytes that were said");
}

#[test]
fn a_content_where_none_goes_is_refused() {
    let form = FormOutline::new().unwrap().with_file("a", "a", "", None);
    // Before the head of the file, and after the form's end.
    for steps in [0, 4] {
        for is_end in [true, false] {
            let mut writer = form.clone().into_writer();
            for step in 0..steps {
                let next = writer.next().unwrap();
                match (step, next) {
                    (0 | 2, Some(FormStep::Bytes(_))) | (3, None) => {}
                    (1, Some(FormStep::File(0))) => writer.end_file().unwrap(),
                    (_, next) => panic!("{:?} at {}", next, step),
                }
            }
            let error = if is_end { writer.end_file() } else { writer.content(1) };
            assert_eq!(error, Err(FormWriteError::NoFile));
            assert_eq!(writer.next(), Err(FormWriteError::NoFile));
        }
    }
}

/// Nothing overflows, whatever sizes are said.
#[test]
fn a_length_can_be_past_what_memory_has() {
    let form = |sizes: &[Option<u64>]| {
        let mut form = FormOutline::new().unwrap();
        for size in sizes {
            form = form.with_file("a", "a", "", *size);
        }
        form
    };
    let empty = form(&[Some(0), Some(0)]).length().unwrap();
    assert_eq!(form(&[Some(1 << 40), Some(5)]).length(), Some((1 << 40) + 5 + empty));
    assert_eq!(form(&[Some(1 << 40), None]).length(), None);
    assert_eq!(form(&[Some(u64::MAX - empty), Some(0)]).length(), Some(u64::MAX));
    assert_eq!(form(&[Some(u64::MAX - empty), Some(1)]).length(), None);
    assert_eq!(form(&[Some(u64::MAX), Some(u64::MAX)]).length(), None);
    let mut writer = form(&[None]).into_writer();
    assert!(writer.next().is_ok());
    writer.content(usize::MAX).unwrap();
    writer.content(usize::MAX).unwrap();
    writer.end_file().unwrap();
}

#[test]
fn a_boundary_is_random_and_of_one_length() {
    let bytes = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10];
    assert_eq!(boundary_with(&bytes), "kera-multipart-0123456789abcdeffedcba9876543210");
    assert_ne!(FormOutline::new().unwrap().content_type(), FormOutline::new().unwrap().content_type());

    assert_eq!(random_boundary("/dev/zero").unwrap(), "kera-multipart-00000000000000000000000000000000");
    let error = random_boundary("/dev/null").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    assert!(error.to_string().starts_with("no random boundary from /dev/null: "), "{}", error);
    assert_eq!(random_boundary("/dev/no-such-device").unwrap_err().kind(), ErrorKind::NotFound);
}
