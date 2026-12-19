//! A reader of DER's tag-length-value items (X.690), strict about what DER allows: one-byte tags, definite lengths in
//! their shortest form, and nothing past the end.

use crate::X509Error;

pub(crate) const BOOLEAN: u8 = 0x01;
pub(crate) const INTEGER: u8 = 0x02;
pub(crate) const BIT_STRING: u8 = 0x03;
pub(crate) const OCTET_STRING: u8 = 0x04;
pub(crate) const NULL: u8 = 0x05;
pub(crate) const OBJECT_IDENTIFIER: u8 = 0x06;
pub(crate) const UTC_TIME: u8 = 0x17;
pub(crate) const GENERALIZED_TIME: u8 = 0x18;
pub(crate) const SEQUENCE: u8 = 0x30;

/// A context-specific constructed tag, `[n]` with EXPLICIT tagging.
pub(crate) const fn explicit(n: u8) -> u8 {
    0xa0 | n
}

/// A context-specific primitive tag, `[n]` with IMPLICIT tagging of a primitive type.
pub(crate) const fn implicit(n: u8) -> u8 {
    0x80 | n
}

/// Reads the items of one DER encoding, or of one constructed item's contents, in order.
pub(crate) struct Der<'a> {
    bytes: &'a [u8],
    at: usize,
}

/// One item: its tag, its contents, and its whole encoding with the tag and the length.
pub(crate) struct Item<'a> {
    pub(crate) tag: u8,
    pub(crate) contents: &'a [u8],
    pub(crate) whole: &'a [u8],
}

fn malformed(what: &'static str) -> X509Error {
    X509Error::Malformed(what)
}

impl<'a> Der<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Der<'a> {
        Der { bytes, at: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.at >= self.bytes.len()
    }

    /// The tag of the next item, if there is one.
    pub(crate) fn peek(&self) -> Option<u8> {
        if self.at < self.bytes.len() {
            Some(self.bytes[self.at])
        } else {
            None
        }
    }

    fn byte(&mut self) -> Result<u8, X509Error> {
        if self.at >= self.bytes.len() {
            return Err(malformed("the DER ends early"));
        }
        let byte = self.bytes[self.at];
        self.at += 1;
        Ok(byte)
    }

    pub(crate) fn next(&mut self) -> Result<Item<'a>, X509Error> {
        let start = self.at;
        let tag = self.byte()?;
        if tag & 0x1f == 0x1f {
            return Err(malformed("the DER has a multi-byte tag"));
        }
        let first = self.byte()?;
        let length = if first < 0x80 {
            first as usize
        } else {
            let count = (first & 0x7f) as usize;
            if count == 0 {
                return Err(malformed("the DER has an indefinite length"));
            }
            if count > 4 {
                return Err(malformed("the DER has a length longer than four bytes"));
            }
            let mut length = 0usize;
            for i in 0..count {
                let byte = self.byte()?;
                if i == 0 && byte == 0 {
                    return Err(malformed("the DER has a length with a leading zero"));
                }
                length = (length << 8) | byte as usize;
            }
            if length < 0x80 {
                return Err(malformed("the DER has a long length that fits in one byte"));
            }
            length
        };
        let remaining = self.bytes.len() - self.at;
        if length > remaining {
            return Err(malformed("the DER ends early"));
        }
        let contents = &self.bytes[self.at..self.at + length];
        self.at += length;
        Ok(Item { tag, contents, whole: &self.bytes[start..self.at] })
    }

    /// The next item, which must have `tag`.
    pub(crate) fn item(&mut self, tag: u8) -> Result<Item<'a>, X509Error> {
        let item = self.next()?;
        if item.tag != tag {
            return Err(malformed("the DER has an unexpected tag"));
        }
        Ok(item)
    }

    /// The contents of the next item, which must have `tag`.
    pub(crate) fn read(&mut self, tag: u8) -> Result<&'a [u8], X509Error> {
        Ok(self.item(tag)?.contents)
    }

    /// The contents of the next item if it has `tag`, or `None` and nothing read.
    pub(crate) fn optional(&mut self, tag: u8) -> Result<Option<&'a [u8]>, X509Error> {
        if self.peek() == Some(tag) {
            Ok(Some(self.read(tag)?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn finish(&self) -> Result<(), X509Error> {
        if self.at != self.bytes.len() {
            return Err(malformed("the DER has trailing bytes"));
        }
        Ok(())
    }
}

/// A non-negative INTEGER's contents as a `u32`, for a path length; refuses negative and non-minimal encodings.
pub(crate) fn small_unsigned(contents: &[u8]) -> Result<u32, X509Error> {
    if contents.is_empty() {
        return Err(malformed("an INTEGER is empty"));
    }
    if contents[0] & 0x80 != 0 {
        return Err(malformed("an INTEGER that must be positive is negative"));
    }
    if contents.len() > 1 && contents[0] == 0 && contents[1] & 0x80 == 0 {
        return Err(malformed("an INTEGER has a needless leading zero"));
    }
    let digits = if contents[0] == 0 && contents.len() > 1 { &contents[1..] } else { contents };
    if digits.len() > 4 {
        return Err(malformed("an INTEGER is too large"));
    }
    let mut value = 0u32;
    for &byte in digits {
        value = (value << 8) | byte as u32;
    }
    Ok(value)
}

/// A BOOLEAN's contents: DER allows only 0x00 and 0xff.
pub(crate) fn boolean(contents: &[u8]) -> Result<bool, X509Error> {
    if contents.len() == 1 && contents[0] == 0x00 {
        Ok(false)
    } else if contents.len() == 1 && contents[0] == 0xff {
        Ok(true)
    } else {
        Err(malformed("a BOOLEAN is not 0x00 or 0xff"))
    }
}
