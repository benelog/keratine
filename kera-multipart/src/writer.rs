//! A form written as it is sent, for one with a file that doesn't fit in memory: this gives the bytes around the files'
//! contents, and the caller passes on the contents.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};

use crate::form::{content_type_of, file_head, push_closing, push_opening, text_head, CONTENT_END, PREFIX};

const RANDOM: &str = "/dev/urandom";
const RANDOM_BYTES: usize = 16;
const HEX: &[u8] = b"0123456789abcdef";

/// What a form has in it but for its files' contents, to send as `multipart/form-data` without holding them.
///
/// It says the `Content-Type`, and the `Content-Length` if every file's size is known, and then becomes the `FormWriter`
/// that makes the body.
///
/// ```ignore
/// let mut photo = File::open("cat.png")?;
/// let form = FormOutline::new()?
///     .with_text("title", "a cat")
///     .with_file("photo", "cat.png", "image/png", Some(photo.metadata()?.len()));
/// let (content_type, length) = (form.content_type(), form.length());
/// // Once those are sent, the body:
/// let mut writer = form.into_writer();
/// let mut buffer = [0; 65536];
/// while let Some(step) = writer.next()? {
///     match step {
///         FormStep::Bytes(bytes) => out.write_all(bytes)?,
///         // The form's only file. With more, the number says which.
///         FormStep::File(_) => match photo.read(&mut buffer)? {
///             0 => writer.end_file()?,
///             count => {
///                 writer.content(count)?;
///                 out.write_all(&buffer[..count])?;
///             }
///         },
///     }
/// }
/// ```
///
/// The boundary is random, 128 bits of it, since the contents aren't there to be searched for one that is in none of them.
/// So it is unknown to whoever made the files, as long as it is used for one form only: a clone, which has the same, is
/// for sending the same form again.
///
/// Names are written as a `Form` writes them, so one with a NUL gives a body that a reader may refuse.
#[derive(Clone, Debug)]
pub struct FormOutline {
    boundary: String,
    files: Vec<Slot>,
    /// What follows the last file's content, or all there is if there is no file.
    rest: Vec<u8>,
}

/// A place for a file's content.
#[derive(Clone, Debug)]
struct Slot {
    /// Everything between the content before and this one: the texts there, and this file's head.
    before: Vec<u8>,
    size: Option<u64>,
}

impl FormOutline {
    /// A form with nothing in it. The error is that of reading `/dev/urandom`, for a boundary that could be guessed would
    /// let a file end its part and add others.
    pub fn new() -> Result<FormOutline, io::Error> {
        Ok(FormOutline::with_boundary(random_boundary(RANDOM)?))
    }

    pub(crate) fn with_boundary(boundary: String) -> FormOutline {
        FormOutline { boundary, files: Vec::new(), rest: Vec::new() }
    }

    /// Adds a text field, which is held until it is sent. A name can be added more than once.
    pub fn with_text(mut self, name: &str, value: &str) -> FormOutline {
        push_opening(&mut self.rest, &self.boundary, &text_head(name));
        self.rest.extend_from_slice(value.as_bytes());
        self.rest.extend_from_slice(CONTENT_END);
        self
    }

    /// Adds a file, with the size of its content if that is known. The writer holds the content to that size. A content type
    /// with a control character, which would end its line, is left out.
    pub fn with_file(mut self, name: &str, filename: &str, content_type: &str, size: Option<u64>) -> FormOutline {
        push_opening(&mut self.rest, &self.boundary, &file_head(name, filename, content_type));
        let before = std::mem::replace(&mut self.rest, CONTENT_END.to_vec());
        self.files.push(Slot { before, size });
        self
    }

    /// The `Content-Type`, which has the boundary.
    pub fn content_type(&self) -> String {
        content_type_of(&self.boundary)
    }

    /// The length of the whole body, for `Content-Length`, or `None` if a file's size isn't known, or the sum is past a
    /// `u64`. The writer gives a body of this length or an error.
    pub fn length(&self) -> Option<u64> {
        let mut closing = Vec::new();
        push_closing(&mut closing, &self.boundary);
        let mut length = (self.rest.len() as u64).checked_add(closing.len() as u64)?;
        for file in &self.files {
            length = length.checked_add(file.before.len() as u64)?.checked_add(file.size?)?;
        }
        Some(length)
    }

    /// The writer of the body, from its start.
    pub fn into_writer(self) -> FormWriter {
        let FormOutline { boundary, files, mut rest } = self;
        push_closing(&mut rest, &boundary);
        FormWriter { files, rest, at: 0, place: Place::Around, came: 0, refused: None }
    }
}

/// What comes next in a form's body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormStep<'a> {
    /// Bytes to send as they are, at least one.
    Bytes(&'a [u8]),
    /// The content of a file goes here, the one that `with_file` added at this place, counted from 0. The caller tells
    /// `FormWriter::content` of each run of it and sends that, and `FormWriter::end_file` of its end.
    File(usize),
}

/// Makes the body of a `FormOutline`, which has an example. It does no I/O and never sees a file's content, so it serves a
/// caller that blocks and one that awaits.
///
/// A caller that can't read a file to its end stops there, and must not send the body as a whole one: it has no line that
/// ends the form, so its reader refuses it.
#[derive(Clone, Debug)]
pub struct FormWriter {
    files: Vec<Slot>,
    rest: Vec<u8>,
    /// The file that is next, or whose content is being sent.
    at: usize,
    place: Place,
    /// How much of that content has come.
    came: u64,
    refused: Option<FormWriteError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Around,
    Content,
    Done,
}

impl FormWriter {
    /// What to send next, or `None` once the body is whole. It says `FormStep::File` until `end_file`. An error is final:
    /// every later call of any method gives it again, so a body that went wrong never gets the line that ends a form.
    pub fn next(&mut self) -> Result<Option<FormStep<'_>>, FormWriteError> {
        if let Some(error) = self.refused {
            return Err(error);
        }
        match self.place {
            Place::Around => match self.files.get(self.at) {
                Some(file) => {
                    self.place = Place::Content;
                    Ok(Some(FormStep::Bytes(&file.before)))
                }
                None => {
                    self.place = Place::Done;
                    Ok(Some(FormStep::Bytes(&self.rest)))
                }
            },
            Place::Content => Ok(Some(FormStep::File(self.at))),
            Place::Done => Ok(None),
        }
    }

    /// Counts the next `count` bytes of the file's content, before the caller sends them: if they are more than the size
    /// that was said, the error comes before a byte too many has gone. A file that may have grown is read with
    /// `Read::take` at its size.
    pub fn content(&mut self, count: usize) -> Result<(), FormWriteError> {
        let size = self.size_here()?;
        self.came = self.came.saturating_add(count as u64);
        match size {
            Some(size) if self.came > size => self.refuse(FormWriteError::Longer { file: self.at, size }),
            _ => Ok(()),
        }
    }

    /// Says that the file's content has all been sent. It is an error if that was less than the size that was said.
    pub fn end_file(&mut self) -> Result<(), FormWriteError> {
        let size = self.size_here()?;
        match size {
            Some(size) if self.came < size => self.refuse(FormWriteError::Shorter { file: self.at, size, came: self.came }),
            _ => {
                self.at += 1;
                self.came = 0;
                self.place = Place::Around;
                Ok(())
            }
        }
    }

    /// The size of the file whose content goes here.
    fn size_here(&mut self) -> Result<Option<u64>, FormWriteError> {
        if let Some(error) = self.refused {
            return Err(error);
        }
        match self.files.get(self.at) {
            Some(file) if self.place == Place::Content => Ok(file.size),
            _ => {
                self.refused = Some(FormWriteError::NoFile);
                Err(FormWriteError::NoFile)
            }
        }
    }

    fn refuse(&mut self, error: FormWriteError) -> Result<(), FormWriteError> {
        self.refused = Some(error);
        Err(error)
    }
}

/// Why a `FormWriter` can't go on. `file` is the number that `FormStep::File` gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormWriteError {
    /// A file's content is longer than the size that was said.
    Longer { file: usize, size: u64 },
    /// A file's content ended before the size that was said.
    Shorter { file: usize, size: u64, came: u64 },
    /// The caller told of a content, or of its end, when `next` hadn't last given `FormStep::File`.
    NoFile,
}

impl fmt::Display for FormWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormWriteError::Longer { file, size } => {
                write!(f, "the content of file {} (from 0) is longer than the {} bytes that were said", file, size)
            }
            FormWriteError::Shorter { file, size, came } => {
                write!(f, "the content of file {} (from 0) ended after {} of the {} bytes that were said", file, came, size)
            }
            FormWriteError::NoFile => f.write_str("no file's content goes here in the form"),
        }
    }
}

impl std::error::Error for FormWriteError {}

/// A boundary of 128 random bits.
pub(crate) fn random_boundary(source: &str) -> Result<String, io::Error> {
    let mut random = [0u8; RANDOM_BYTES];
    let read = match File::open(source) {
        Ok(mut device) => device.read_exact(&mut random),
        Err(error) => Err(error),
    };
    if let Err(error) = read {
        return Err(io::Error::new(error.kind(), format!("no random boundary from {}: {}", source, error)));
    }
    Ok(boundary_with(&random))
}

/// The boundary that has these bytes in hexadecimal: 47 characters, of the 70 that RFC 2046 (5.1.1) allows, and all of
/// them ones that a `Content-Type` needs no quotes for.
pub(crate) fn boundary_with(random: &[u8; RANDOM_BYTES]) -> String {
    let mut boundary = String::with_capacity(PREFIX.len() + 2 * RANDOM_BYTES);
    boundary.push_str(PREFIX);
    for byte in random {
        boundary.push(HEX[(byte >> 4) as usize] as char);
        boundary.push(HEX[(byte & 15) as usize] as char);
    }
    boundary
}
