//! A form read as its body comes, for one with a file that doesn't fit in memory: `pieces.rt` finds the parts, and this
//! reads their heads and keeps each text until it is whole.

use std::borrow::Cow;

use crate::error::MultipartError;
use crate::head::boundary_of;
use crate::part::{at_part, texts_of, unescape, Limits, Part};
use crate::pieces::{Found, Pieces};
use crate::reason::Reason;

/// What `FormReader::next` found: a text whole, or a file, its content as it comes, and its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormPiece<'a> {
    /// A text field, with all of its content, which `Limits::text_bytes` bounds.
    Text(Part<'a>),
    /// A file begins. What follows until its `End` is its own.
    File(FileHead<'a>),
    /// The next bytes of the file, at least one, cut wherever the network cut them.
    Content(&'a [u8]),
    /// The file is whole.
    End,
}

/// What a form says of a file before its content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileHead<'a> {
    name: &'a str,
    filename: &'a str,
    content_type: Option<&'a str>,
}

impl<'a> FileHead<'a> {
    /// The field's name in the form, its escapes undone as `Part::name` says.
    pub fn name(&self) -> Cow<'a, str> {
        unescape(self.name)
    }

    /// The file's name, an empty one for a file input that was left empty.
    ///
    /// It is text that the client chose, as `Part::filename` says: never use it as a path.
    pub fn filename(&self) -> Cow<'a, str> {
        unescape(self.filename)
    }

    /// The content type that the client gave, which it took from the file's name or made up.
    pub fn content_type(&self) -> Option<&'a str> {
        self.content_type
    }
}

/// Reads a form whose body comes in pieces, cut anywhere, and holds no more of it than a piece, a part's header fields, a
/// text and the length of a boundary, however long a file is.
///
/// ```ignore
/// let mut form = FormReader::new(content_type)?;
/// // For each piece, as it comes:
/// form.push(piece);
/// while let Some(found) = form.next()? {
///     match found {
///         FormPiece::Text(text) => println!("{} = {:?}", text.name(), text.text()),
///         FormPiece::File(file) => println!("{}: {}", file.name(), file.filename()),
///         FormPiece::Content(bytes) => hash.update(bytes),
///         FormPiece::End => {}
///     }
/// }
/// // Once the body has ended:
/// form.finish()?;
/// ```
///
/// It gives the parts that `parse` gives of the whole body, and refuses the bodies that `parse` refuses, with the same
/// error where one thing is wrong with a body. Where more are, it says the first that it comes to.
pub struct FormReader {
    pieces: Pieces,
    text_bytes: usize,
    /// The text that is coming, or was last told of.
    text: Text,
    is_text: bool,
    refused: Option<MultipartError>,
}

#[derive(Default)]
struct Text {
    name: String,
    content_type: Option<String>,
    content: Vec<u8>,
}

impl FormReader {
    /// A reader for a body whose `Content-Type` is this one.
    pub fn new(content_type: &str) -> Result<FormReader, MultipartError> {
        FormReader::within(content_type, &Limits::default())
    }

    /// `new` with limits of the caller's.
    pub fn within(content_type: &str, limits: &Limits) -> Result<FormReader, MultipartError> {
        match boundary_of(content_type.as_bytes()) {
            Ok(boundary) => Ok(FormReader {
                pieces: Pieces::new(boundary, limits.parts, limits.head_bytes),
                text_bytes: limits.text_bytes,
                text: Text::default(),
                is_text: false,
                refused: None,
            }),
            Err(reason) => Err(MultipartError::new(reason)),
        }
    }

    /// Takes the next piece of the body, of any length. Call `next` until it gives `None` before the next `push`: what
    /// it hasn't told of is held.
    pub fn push(&mut self, piece: &[u8]) {
        self.pieces.push(piece);
    }

    /// The next thing in the pieces that have come, or `None` until another comes. A file that the caller doesn't want is
    /// passed over by ignoring what is told of it. An error is final, and every later call gives it again.
    pub fn next(&mut self) -> Result<Option<FormPiece<'_>>, MultipartError> {
        if let Some(error) = self.refused {
            return Err(error);
        }
        loop {
            let before = self.pieces.parts();
            let found = match self.pieces.next() {
                Ok(Some(found)) => found,
                Ok(None) => return Ok(None),
                Err(refused) => {
                    let error = at_part(refused.reason, refused.parts);
                    self.refused = Some(error);
                    return Err(error);
                }
            };
            let refused = match found {
                Found::Head(head) => match texts_of(head) {
                    Ok((name, Some(filename), content_type)) => {
                        self.is_text = false;
                        return Ok(Some(FormPiece::File(FileHead { name, filename, content_type })));
                    }
                    Ok((name, None, content_type)) => {
                        self.is_text = true;
                        self.text.name = String::from(name);
                        self.text.content_type = content_type.map(|kind| String::from(kind));
                        self.text.content.clear();
                        continue;
                    }
                    Err(reason) => reason,
                },
                Found::Content(bytes) => {
                    if !self.is_text {
                        return Ok(Some(FormPiece::Content(bytes)));
                    }
                    if bytes.len() <= self.text_bytes.saturating_sub(self.text.content.len()) {
                        self.text.content.extend_from_slice(bytes);
                        continue;
                    }
                    Reason::TextTooLong
                }
                Found::End => {
                    if !self.is_text {
                        return Ok(Some(FormPiece::End));
                    }
                    let Text { name, content_type, content } = &self.text;
                    return Ok(Some(FormPiece::Text(Part::text_part(name, content_type.as_deref(), content))));
                }
            };
            let error = at_part(refused, before);
            self.refused = Some(error);
            return Err(error);
        }
    }

    /// Says whether the form was whole, once the body has ended and `next` has given `None`. What the parts so far are
    /// good for is known only then: a body that was cut off gives an error.
    pub fn finish(self) -> Result<(), MultipartError> {
        if let Some(error) = self.refused {
            return Err(error);
        }
        match self.pieces.finish() {
            Ok(()) => Ok(()),
            Err(refused) => Err(at_part(refused.reason, refused.parts)),
        }
    }
}
