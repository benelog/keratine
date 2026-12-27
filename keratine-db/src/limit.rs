//! The limits that a wait for a database server is held to, and what to say when one runs out.

use std::time::Duration;

/// How long a wait for the server may last, by the setting that says so, which the error names when it runs out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The driver's `connect_timeout`, while a connection is made and logs in.
    ConnectTimeout(Duration),
    /// What was left of the pool's `acquire_timeout`, for `Connect::connect_within`.
    AcquireTimeout(Duration),
    /// The pool's limit for `Connection::is_alive`.
    LivenessCheck(Duration),
    /// The driver's `read_timeout`, while a statement runs.
    ReadTimeout(Duration),
}

impl Limit {
    pub fn length(&self) -> Duration {
        match self {
            Limit::ConnectTimeout(length) | Limit::AcquireTimeout(length) | Limit::LivenessCheck(length) | Limit::ReadTimeout(length) => *length,
        }
    }

    /// The setting that it came from, as messages name it.
    pub fn name(&self) -> &'static str {
        match self {
            Limit::ConnectTimeout(_) => "connect_timeout",
            Limit::AcquireTimeout(_) => "what was left of acquire_timeout",
            Limit::LivenessCheck(_) => "the check of a resting connection",
            Limit::ReadTimeout(_) => "read_timeout",
        }
    }

    /// What to say of a wait for `server` to send something that lasted longer than this.
    pub fn sent_nothing(&self, server: &str) -> String {
        let mut message = format!("the {} server sent nothing for {} ({})", server, written(self.length()), self.name());
        if let Limit::ReadTimeout(_) = self {
            message.push_str(", and may still finish the statement");
        }
        message
    }

    /// What to say of a wait for `server` to take more bytes that lasted longer than this.
    pub fn took_nothing(&self, server: &str) -> String {
        format!("the {} server took nothing more for {} ({})", server, written(self.length()), self.name())
    }
}

/// `30 s`, or `1500 ms` where it is no whole number of seconds.
fn written(length: Duration) -> String {
    if length.subsec_nanos() == 0 { format!("{} s", length.as_secs()) } else { format!("{} ms", length.as_millis().max(1)) }
}
