use std::fmt;

use crate::Status;

/// A failure that becomes an error response: a status and a message.
///
/// Any `std::error::Error` converts into one with `?`, as a 500 whose message is logged and not shown to the client.
/// A 4xx's message is shown, so a handler says what was wrong with the request.
#[derive(Debug, Clone)]
pub struct HttpError {
    status: Status,
    message: String,
}

impl HttpError {
    pub fn new(status: Status, message: &str) -> HttpError {
        HttpError { status, message: String::from(message) }
    }

    pub fn bad_request(message: &str) -> HttpError {
        HttpError::new(Status::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: &str) -> HttpError {
        HttpError::new(Status::UNAUTHORIZED, message)
    }

    pub fn forbidden(message: &str) -> HttpError {
        HttpError::new(Status::FORBIDDEN, message)
    }

    pub fn not_found(message: &str) -> HttpError {
        HttpError::new(Status::NOT_FOUND, message)
    }

    pub fn conflict(message: &str) -> HttpError {
        HttpError::new(Status::CONFLICT, message)
    }

    /// A 500 that carries the cause for the log.
    pub fn internal<E: fmt::Display>(cause: E) -> HttpError {
        HttpError::new(Status::INTERNAL_SERVER_ERROR, &cause.to_string())
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

// HttpError itself is not a std::error::Error, so this blanket impl doesn't overlap `From<T> for T`.
impl<E: std::error::Error> From<E> for HttpError {
    fn from(cause: E) -> HttpError {
        HttpError::internal(cause)
    }
}
