use std::fmt;

/// Why text is not JSON, or why a JSON value is not what a reader asked for.
///
/// Where the value sits in what was read is part of the message, as `[2].title` in
/// `field '[2].title' is not a string`. The readers that go into a value, `field_as` and `Vec<T>`'s `from_json`,
/// each add their step as the error passes, so nothing is kept for a value that reads well.
#[derive(Debug, Clone)]
pub struct JsonError {
    message: String,
    offset: Option<usize>,
    /// Where the path starts in `message`, always after text of this file's own. `None` if the message has no path yet.
    path_at: Option<usize>,
}

impl JsonError {
    pub fn new(message: &str) -> JsonError {
        JsonError { message: String::from(message), offset: None, path_at: None }
    }

    pub(crate) fn at(message: &str, offset: usize) -> JsonError {
        JsonError { message: String::from(message), offset: Some(offset), path_at: None }
    }

    /// The field `key` isn't there.
    pub(crate) fn missing(key: &str) -> JsonError {
        JsonError::about_field("missing field '", key, "'")
    }

    /// The field `key` is of another kind than `kind`, such as "a string".
    pub(crate) fn field_is_not(key: &str, kind: &str) -> JsonError {
        JsonError::about_field("field '", key, &format!("' is not {}", kind))
    }

    fn about_field(before: &str, key: &str, after: &str) -> JsonError {
        JsonError { message: format!("{}{}{}", before, key, after), offset: None, path_at: Some(before.len()) }
    }

    /// The same error, seen from the object whose field `key` it is in.
    pub(crate) fn in_field(self, key: &str) -> JsonError {
        self.inside(String::from(key))
    }

    /// The same error, seen from the array whose item `index` it is in.
    pub(crate) fn in_item(self, index: usize) -> JsonError {
        self.inside(format!("[{}]", index))
    }

    fn inside(mut self, mut step: String) -> JsonError {
        let at = match self.path_at {
            Some(at) => {
                if self.message.as_bytes().get(at) != Some(&b'[') {
                    step.push('.');
                }
                at
            }
            None => {
                step.push_str(": ");
                0
            }
        };
        // `at` is 0 or the length of a prefix that `about_field` wrote, so it is never inside a character.
        self.message.insert_str(at, &step);
        self.path_at = Some(at);
        self
    }

    /// What is wrong, with the path to it if it is in a field or an item of what was read.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The byte offset in the parsed text, for a syntax error.
    pub fn offset(&self) -> Option<usize> {
        self.offset
    }
}

/// Two errors are equal if they say the same, so one made with `new` equals a reader's of the same message.
impl PartialEq for JsonError {
    fn eq(&self, other: &JsonError) -> bool {
        self.message == other.message && self.offset == other.offset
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
