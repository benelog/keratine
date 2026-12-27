//! A form as a browser sends it with a file: `multipart/form-data` (RFC 7578, over the syntax of RFC 2046, 5.1), read
//! and written.
//!
//! `parse` gives the parts as slices of the body, with no copy. It reads what a client sent, so it never panics, and
//! gives an error that says what was wrong. The body is in memory whole; `FormReader` takes one in pieces, as it comes, for
//! files that don't fit there.
//!
//! ```ignore
//! for part in kera_multipart::parse(content_type, body)? {
//!     match part.filename() {
//!         Some(filename) => println!("{}: {} bytes of {}", part.name(), part.content().len(), filename),
//!         None => println!("{} = {:?}", part.name(), part.text()),
//!     }
//! }
//! ```
//!
//! `Form` writes a form whole, and `FormOutline` one whose files the caller passes on as it reads them.
//!
//! `split.rt` finds the parts, `pieces.rt` finds them in pieces, and `head.rt` reads a part's head, with contracts that the
//! build proves.

#![targets("x86_64-linux")]

mod error;
mod form;
mod head;
mod part;
mod pieces;
mod reader;
mod reason;
mod split;
mod writer;

pub use error::MultipartError;
pub use form::Form;
pub use part::{is_form_data, parse, parse_within, Limits, Part};
pub use reader::{FileHead, FormPiece, FormReader};
pub use reason::Reason;
pub use writer::{FormOutline, FormStep, FormWriteError, FormWriter};

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod writer_tests;
