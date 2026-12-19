use std::fmt;

/// Why a key could not be read or a message could not be encrypted.
#[derive(Debug, Clone)]
pub struct RsaError {
    message: String,
}

impl RsaError {
    pub fn new(message: &str) -> RsaError {
        RsaError { message: message.to_string() }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for RsaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RsaError {}
