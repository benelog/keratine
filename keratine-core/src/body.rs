//! What a response's body is: bytes that the response owns, or bytes of the program itself, which it only points to.
//!
//! How a body is held is private, so that one made as it is sent can be a third kind later without breaking what takes
//! or reads one: a handler gives bytes through `From`, and a filter asks `Response::body`, which has an answer for a body
//! that isn't in memory already. `notes/decisions/responses.md` ("A response's body (#159)") says how it would join.

use std::borrow::Cow;

/// A response's body, made by `From` out of a `Vec<u8>` or a `&'static [u8]`, such as a file that `kera-embed` built in.
/// The latter is copied into no response, however many are sent at once.
#[derive(Clone, Debug, Default)]
pub struct Body {
    bytes: Cow<'static, [u8]>,
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Body {
        Body { bytes: Cow::Owned(bytes) }
    }
}

impl From<&'static [u8]> for Body {
    fn from(bytes: &'static [u8]) -> Body {
        Body { bytes: Cow::Borrowed(bytes) }
    }
}

impl Body {
    /// The bytes, of a body that is in memory whole, as every one is now.
    pub(crate) fn whole(&self) -> Option<&[u8]> {
        Some(self.as_slice())
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        self.bytes.as_ref()
    }

    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// The memory that is let go with it: none for the program's own bytes.
    pub(crate) fn held(&self) -> usize {
        match &self.bytes {
            Cow::Borrowed(_) => 0,
            Cow::Owned(bytes) => bytes.len(),
        }
    }

    pub(crate) fn into_bytes(self) -> Cow<'static, [u8]> {
        self.bytes
    }
}
