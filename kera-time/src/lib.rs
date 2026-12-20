//! Instants, the proleptic Gregorian calendar, zones as fixed offsets, and RFC 3339, since Rattle's std has none.
//!
//! ```ignore
//! use kera_time::{Fraction, Instant, Zone};
//!
//! let created = Instant::parse_rfc3339("2026-08-22T03:34:57.168873093Z")?;     // any offset, any fraction
//! let stored = created.to_rfc3339(Fraction::Fixed(9));                       // 2026-08-22T03:34:57.168873093Z
//! let seoul = Zone::parse("+09:00")?;
//! let local = created.date_time(seoul)?;                                     // 2026-08-22 12:34:57
//! println!("{} {:02}:{:02}", local.date(), local.hour(), local.minute());
//! ```
//!
//! Every value lies between 0000-01-01T00:00:00Z and 9999-12-31T23:59:59.999999999Z, the years that RFC 3339 can
//! write, and in which the calendar's arithmetic is exact and cannot overflow.
//! What reads text or numbers from outside returns a `Result`, so no input makes it panic.
//!
//! A zone is UTC or a fixed offset: there is no zone database, so a name such as `Asia/Seoul` is refused.
//! `notes/decisions/time.md` in Keratine's repository says why.

#![targets("x86_64-linux")]

mod civil;
mod instant;
mod zone;

#[cfg(test)]
mod tests;

use std::fmt;

pub use civil::{is_leap_year, Date, DateTime, Weekday};
pub use instant::{Fraction, Instant};
pub use zone::Zone;

/// Why a time could not be read or made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeError {
    /// The text departs from the grammar at this byte: a digit, a separator or the end is missing, or something follows.
    Malformed { at: usize },
    /// An RFC 3339 date-time has no offset, and an instant can't be read without one.
    NoOffset,
    /// A field is outside what the calendar or the clock allows: month 13, 30 February, hour 24, second 60.
    InvalidField(&'static str),
    /// The time is before 0000-01-01T00:00:00Z or after 9999-12-31T23:59:59.999999999Z.
    OutOfRange,
    /// A zone that is neither UTC nor an offset such as `+09:00`.
    UnknownZone,
}

impl fmt::Display for TimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimeError::Malformed { at } => write!(f, "not an RFC 3339 time at byte {}", at),
            TimeError::NoOffset => write!(f, "the time has no offset, such as Z or +09:00"),
            TimeError::InvalidField(field) => write!(f, "the {} is out of range", field),
            TimeError::OutOfRange => write!(f, "the time is outside the years 0000 to 9999"),
            TimeError::UnknownZone => write!(f, "the zone is neither UTC nor an offset such as +09:00"),
        }
    }
}

impl std::error::Error for TimeError {}
