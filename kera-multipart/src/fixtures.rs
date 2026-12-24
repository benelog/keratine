//! What two clients really sent, byte for byte, but for the line breaks of this file.
//!
//! Each sent a text and two files: `cat "1" 고양이.bin`, whose bytes try a reader with line ends, dashes, a quote, a NUL
//! and bytes that aren't UTF-8, and `notes.txt`.

/// `curl -F 'title=a cat' -F 'doc=@…' -F 'doc=@notes.txt;type=text/plain'`, curl 8.18.0.
pub const CURL_TYPE: &str = "multipart/form-data; boundary=------------------------2Q8Z6t5c2z9GGVdEQl937i";
pub const CURL_BODY: &[u8] = b"--------------------------2Q8Z6t5c2z9GGVdEQl937i\r\n\
    Content-Disposition: form-data; name=\"title\"\r\n\
    \r\n\
    a cat\r\n\
    --------------------------2Q8Z6t5c2z9GGVdEQl937i\r\n\
    Content-Disposition: form-data; name=\"doc\"; filename=\"cat %221%22 \xea\xb3\xa0\xec\x96\x91\xec\x9d\xb4.bin\"\r\n\
    Content-Type: application/octet-stream\r\n\
    \r\n\
    \x00\x01\xff\r\n\
    --\r\n\
    \r\n\
    \"%22\r\n\
    ------\n\x80end\r\n\
    \r\n\
    --------------------------2Q8Z6t5c2z9GGVdEQl937i\r\n\
    Content-Disposition: form-data; name=\"doc\"; filename=\"notes.txt\"\r\n\
    Content-Type: text/plain\r\n\
    \r\n\
    one\r\n\
    two\n\xea\xb3\xa0\xec\x96\x91\xec\x9d\xb4\n\r\n\
    --------------------------2Q8Z6t5c2z9GGVdEQl937i--\r\n";

/// A form of Chrome 159's with three texts, one of them empty, two files in one `<input type=file multiple>`, and an
/// `<input type=file>` that was left empty.
pub const CHROME_TYPE: &str = "multipart/form-data; boundary=----WebKitFormBoundaryj1UXuFdlAwTLcONN";
pub const CHROME_BODY: &[u8] = b"------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"title\"\r\n\
    \r\n\
    \xea\xb3\xa0\xec\x96\x91\xec\x9d\xb4 & \"cat\"\r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"note\"\r\n\
    \r\n\
    first\r\n\
    second\r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"a %22quoted%22 name\"\r\n\
    \r\n\
    \r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"doc\"; filename=\"cat %221%22 \xea\xb3\xa0\xec\x96\x91\xec\x9d\xb4.bin\"\r\n\
    Content-Type: application/octet-stream\r\n\
    \r\n\
    \x00\x01\xff\r\n\
    --\r\n\
    \r\n\
    \"%22\r\n\
    ------\n\x80end\r\n\
    \r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"doc\"; filename=\"notes.txt\"\r\n\
    Content-Type: text/plain\r\n\
    \r\n\
    one\r\n\
    two\n\xea\xb3\xa0\xec\x96\x91\xec\x9d\xb4\n\r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN\r\n\
    Content-Disposition: form-data; name=\"none\"; filename=\"\"\r\n\
    Content-Type: application/octet-stream\r\n\
    \r\n\
    \r\n\
    ------WebKitFormBoundaryj1UXuFdlAwTLcONN--\r\n";

/// The bytes of `cat "1" 고양이.bin`, and of `notes.txt`.
pub const CAT: &[u8] = b"\x00\x01\xff\r\n--\r\n\r\n\"%22\r\n------\n\x80end\r\n";
pub const NOTES: &str = "one\r\ntwo\n고양이\n";
