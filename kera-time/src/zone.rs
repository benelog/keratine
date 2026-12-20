//! A zone as a fixed offset from UTC.

use std::fmt;

use crate::civil::{digits, expect};
use crate::TimeError;

/// The largest offset, 23:59, which RFC 3339's offsets can write.
const MAX_OFFSET_MINUTES: i32 = 23 * 60 + 59;

/// A zone whose clocks are always the same number of minutes ahead of UTC, or behind it.
///
/// There is no zone database here, so a zone with daylight saving time has no value of this type; `Asia/Seoul` is
/// `+09:00` today, and was not in the summers of 1987 and 1988.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Zone {
    offset_minutes: i32,
}

impl Zone {
    pub const UTC: Zone = Zone { offset_minutes: 0 };

    /// The zone `minutes` ahead of UTC, negative west of it, as -300 for `-05:00`; refused past 23:59 either way.
    pub fn from_offset_minutes(minutes: i32) -> Result<Zone, TimeError> {
        if minutes < -MAX_OFFSET_MINUTES || minutes > MAX_OFFSET_MINUTES {
            return Err(TimeError::InvalidField("offset"));
        }
        Ok(Zone { offset_minutes: minutes })
    }

    /// Reads `+09:00`, `-05:30`, `Z`, `UTC` or `Etc/UTC`.
    ///
    /// Any other name is `UnknownZone`, so a program that reads its zone from its configuration stops at startup
    /// rather than show times in the wrong one.
    pub fn parse(text: &str) -> Result<Zone, TimeError> {
        match text {
            "Z" | "UTC" | "Etc/UTC" => return Ok(Zone::UTC),
            _ => {}
        }
        let bytes = text.as_bytes();
        let negative = match bytes.first() {
            Some(b'+') => false,
            Some(b'-') => true,
            _ => return Err(TimeError::UnknownZone),
        };
        if bytes.len() != 6 {
            return Err(TimeError::UnknownZone);
        }
        let hours = digits(bytes, 1, 2).map_err(|_| TimeError::UnknownZone)?;
        expect(bytes, 3, b':').map_err(|_| TimeError::UnknownZone)?;
        let minutes = digits(bytes, 4, 2).map_err(|_| TimeError::UnknownZone)?;
        if hours > 23 || minutes > 59 {
            return Err(TimeError::InvalidField("offset"));
        }
        // At most 23 * 60 + 59.
        let offset = (hours * 60 + minutes) as i32;
        Zone::from_offset_minutes(if negative { -offset } else { offset })
    }

    /// The minutes ahead of UTC, negative west of it.
    pub fn offset_minutes(&self) -> i32 {
        self.offset_minutes
    }

    /// The seconds ahead of UTC, negative west of it.
    pub fn offset_seconds(&self) -> i64 {
        self.offset_minutes as i64 * 60
    }
}

/// RFC 3339's time-offset: `Z` for UTC, and `+09:00` or `-05:30` for the others.
impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.offset_minutes == 0 {
            return write!(f, "Z");
        }
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        let minutes = self.offset_minutes.unsigned_abs();
        write!(f, "{}{:02}:{:02}", sign, minutes / 60, minutes % 60)
    }
}
