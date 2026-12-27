use std::fmt;

use crate::reason::Reason;

/// Why a body was refused, and at which part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultipartError {
    reason: Reason,
    part: Option<usize>,
}

impl MultipartError {
    pub(crate) fn new(reason: Reason) -> MultipartError {
        MultipartError { reason, part: None }
    }

    /// An error in the part that `before` others came before.
    pub(crate) fn in_part(reason: Reason, before: usize) -> MultipartError {
        MultipartError { reason, part: Some(before.saturating_add(1)) }
    }

    /// What was wrong, to compare; `Display` has it in words.
    pub fn reason(&self) -> Reason {
        self.reason
    }

    /// The part that it is about, counted from 1, if it is about one.
    pub fn part(&self) -> Option<usize> {
        self.part
    }
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(part) = self.part {
            write!(f, "part {}: ", part)?;
        }
        f.write_str(match self.reason {
            Reason::NotFormData => "the content type is not multipart/form-data",
            Reason::NoBoundary => "the content type has no boundary",
            Reason::BadBoundary => "the content type's boundary is not one of 1 to 70 allowed characters",
            Reason::NoStart => "the body does not have its boundary",
            Reason::Unfinished => "the body ends before its closing boundary",
            Reason::BadDelimiter => "neither a line's end nor -- follows the boundary",
            Reason::TooManyParts => "there are too many parts",
            Reason::HeadTooLong => "the header fields are too long",
            Reason::TextTooLong => "the text is too long",
            Reason::NoHeadEnd => "no empty line ends the header fields",
            Reason::BadField => "a header field is malformed or repeated",
            Reason::NoDisposition => "there is no Content-Disposition of form-data",
            Reason::BadDisposition => "the Content-Disposition is malformed or repeats a parameter",
            Reason::NoName => "there is no name",
            Reason::ExtendedFilename => "a filename* is not allowed in form data",
            Reason::NotUtf8 => "the name, the file name or the content type is not UTF-8",
        })
    }
}

impl std::error::Error for MultipartError {}
