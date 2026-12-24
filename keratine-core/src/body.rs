//! What a response's body is: bytes that the response owns, bytes of the program itself, which it only points to, or a
//! source that makes them as they are sent (`stream.rs`).
//!
//! How a body is held is private: a handler gives one through `From` or a source, and a filter asks `Response::body`,
//! which has an answer for a body that isn't in memory. `notes/decisions/responses.md` ("A response's body (#159)") says
//! why.

use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, Mutex};

use crate::stream::{BodySource, Spent};

/// A response's body, made by `From` out of a `Vec<u8>` or a `&'static [u8]`, such as a file that `kera-embed` built in,
/// or by `from_source` out of what makes it as it is sent.
/// Bytes of the program itself are copied into no response, however many are sent at once.
#[derive(Clone)]
pub struct Body {
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Bytes(Cow<'static, [u8]>),
    /// Shared by the clones of a response, of which the first to be sent takes it.
    Source(Arc<Mutex<Option<Box<dyn BodySource>>>>),
}

impl Default for Body {
    fn default() -> Body {
        Body::from(Vec::new())
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Bytes(bytes) => f.debug_tuple("Body").field(&bytes.as_ref()).finish(),
            Kind::Source(_) => f.write_str("Body(made as it is sent)"),
        }
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Body {
        Body { kind: Kind::Bytes(Cow::Owned(bytes)) }
    }
}

impl From<&'static [u8]> for Body {
    fn from(bytes: &'static [u8]) -> Body {
        Body { kind: Kind::Bytes(Cow::Borrowed(bytes)) }
    }
}

impl Body {
    /// A body that `source` makes as it is sent, for `Response::with_body`; `Response::from_source` makes a response of
    /// one.
    pub fn from_source<S: BodySource + 'static>(source: S) -> Body {
        let source: Box<dyn BodySource> = Box::new(source);
        Body { kind: Kind::Source(Arc::new(Mutex::new(Some(source)))) }
    }

    /// The bytes, of a body that is in memory whole; `None` for one that is made as it is sent.
    pub(crate) fn whole(&self) -> Option<&[u8]> {
        match &self.kind {
            Kind::Bytes(bytes) => Some(bytes.as_ref()),
            Kind::Source(_) => None,
        }
    }

    /// Takes the source of a body that is made as it is sent, and leaves an empty body; `None` for one in memory.
    pub(crate) fn take_source(&mut self) -> Option<Box<dyn BodySource>> {
        let Kind::Source(shared) = &self.kind else { return None };
        let source = shared.lock().unwrap().take();
        *self = Body::default();
        Some(source.unwrap_or_else(|| Box::new(Spent)))
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        self.whole().unwrap_or_default()
    }

    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// The memory that is let go with it: none for the program's own bytes.
    pub(crate) fn held(&self) -> usize {
        match &self.kind {
            Kind::Bytes(Cow::Owned(bytes)) => bytes.len(),
            Kind::Bytes(Cow::Borrowed(_)) | Kind::Source(_) => 0,
        }
    }

    pub(crate) fn into_bytes(self) -> Cow<'static, [u8]> {
        match self.kind {
            Kind::Bytes(bytes) => bytes,
            Kind::Source(_) => Cow::default(),
        }
    }
}
