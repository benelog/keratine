use std::any::{type_name, Any};
use std::fmt;

use crate::{Headers, Status};

/// A failure that becomes an error response: a status and a message, with the header fields that the response needs and
/// the application's own code for the failure, if it has them.
///
/// Any `std::error::Error` converts into one with `?`, as a 500 whose message is logged and not shown to the client.
/// A 4xx's message is shown, so a handler says what was wrong with the request.
///
/// `?` keeps the name of the error's type, so it doesn't take one that borrows, as `lock()`'s does, whose guard holds a
/// reference, and a proved build refuses one whose type has a parameter, as `SendError<T>` has.
/// `.map_err(HttpError::internal)?` takes either.
#[derive(Debug, Clone)]
pub struct HttpError {
    status: Status,
    message: String,
    code: Option<String>,
    headers: Headers,
    cause_type: Option<&'static str>,
}

impl HttpError {
    pub fn new(status: Status, message: &str) -> HttpError {
        HttpError { status, message: String::from(message), code: None, headers: Headers::new(), cause_type: None }
    }

    pub fn bad_request(message: &str) -> HttpError {
        HttpError::new(Status::BAD_REQUEST, message)
    }

    /// A 401, which has to say how to authenticate (RFC 9110, 15.5.2):
    /// `HttpError::unauthorized("log in first").with_header("WWW-Authenticate", "Bearer")`.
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

    /// Sets a header field of the error's response, replacing any of the same name. It goes on the default page and on
    /// `App::on_error`'s, unless the page has a field of that name itself.
    pub fn with_header(mut self, name: &str, value: &str) -> HttpError {
        self.headers.set(name, value);
        self
    }

    /// Sets the application's code for this failure, such as `name_taken`, which a client can tell from others by. The
    /// default page shows it in its JSON, a 5xx's too.
    pub fn with_code(mut self, code: &str) -> HttpError {
        self.code = Some(String::from(code));
        self
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    /// The type of the error that `?` converted, such as `keratine_db::error::DbError`, as `std::any::type_name` spells
    /// it; `None` for an `HttpError` that a constructor made, `internal` too. It is for the log and for traces, and a
    /// page has no reason to show it.
    pub fn cause_type(&self) -> Option<&'static str> {
        self.cause_type
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

// HttpError itself is not a std::error::Error, so this blanket impl doesn't overlap `From<T> for T`.
// `type_name` asks for `Any`. `notes/decisions/responses.md` ("An error's headers, code and cause (#158)") says which
// errors that leaves out.
impl<E: std::error::Error + Any> From<E> for HttpError {
    fn from(cause: E) -> HttpError {
        let mut error = HttpError::internal(cause);
        error.cause_type = Some(type_name::<E>());
        error
    }
}
