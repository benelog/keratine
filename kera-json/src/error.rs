use std::fmt;

/// Why text is not JSON, or why a JSON value is not what a reader asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonError {
    message: String,
    offset: Option<usize>,
}

impl JsonError {
    pub fn new(message: &str) -> JsonError {
        JsonError { message: String::from(message), offset: None }
    }

    pub(crate) fn at(message: &str, offset: usize) -> JsonError {
        JsonError { message: String::from(message), offset: Some(offset) }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// The byte offset in the parsed text, for a syntax error.
    pub fn offset(&self) -> Option<usize> {
        self.offset
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.offset {
            Some(offset) => write!(f, "{} at byte {}", self.message, offset),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for JsonError {}
