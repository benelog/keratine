//! A point in time, and RFC 3339's date-time, which names one.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::civil::{digits, expect, read_date_time, DateTime};
use crate::{TimeError, Zone};

/// 0000-01-01T00:00:00Z and the last second of 9999-12-31, as seconds since 1970-01-01T00:00:00Z.
const FIRST_SECOND: i64 = -62_167_219_200;
const LAST_SECOND: i64 = 253_402_300_799;
const NANOS_A_SECOND: u32 = 1_000_000_000;

/// A point in time: the seconds since 1970-01-01T00:00:00Z, leap seconds not counted, as Unix time counts them, and
/// the nanoseconds past that second.
///
/// It lies between `Instant::MIN`, 0000-01-01T00:00:00Z, and `Instant::MAX`, 9999-12-31T23:59:59.999999999Z.
/// It is not `std::time::Instant`, which is monotonic and has no date; this one is a time of the wall clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant {
    seconds: i64,
    nanos: u32,
}

/// How many digits of a second's fraction `Instant::to_rfc3339` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fraction {
    /// Always this many digits, 0 to 9, more taken as 9; with 0 there is no fraction and no `.`.
    /// Digits past the last are dropped, not rounded.
    ///
    /// With the same count, the text sorts as the instants do, from 0000 to 9999, so a column ordered by its text is
    /// ordered in time.
    Fixed(u8),
    /// The nine digits without their trailing zeros, and none at all with no fraction, as Go's `time.RFC3339Nano`
    /// writes them: `2026-08-22T03:34:57.1688Z`, `2026-08-22T03:34:57Z`.
    ///
    /// This doesn't sort as text: `03:34:57.1Z` sorts before `03:34:57Z`, since `.` comes before `Z`.
    Trimmed,
}

impl Instant {
    pub const MIN: Instant = Instant { seconds: FIRST_SECOND, nanos: 0 };
    pub const MAX: Instant = Instant { seconds: LAST_SECOND, nanos: 999_999_999 };
    pub const UNIX_EPOCH: Instant = Instant { seconds: 0, nanos: 0 };

    /// The system's clock, which is `MIN` or `MAX` if it is set outside the years 0000 to 9999.
    pub fn now() -> Instant {
        match Instant::from_system_time(SystemTime::now()) {
            Ok(now) => now,
            Err(_) => match SystemTime::now().duration_since(UNIX_EPOCH) {
                Ok(_) => Instant::MAX,
                Err(_) => Instant::MIN,
            },
        }
    }

    /// The instant of a `SystemTime`, before 1970 too; refused outside the years 0000 to 9999.
    pub fn from_system_time(time: SystemTime) -> Result<Instant, TimeError> {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => {
                let seconds = i64::try_from(after.as_secs()).map_err(|_| TimeError::OutOfRange)?;
                Instant::from_unix(seconds, after.subsec_nanos())
            }
            Err(before) => {
                let before = before.duration();
                let seconds = i64::try_from(before.as_secs()).map_err(|_| TimeError::OutOfRange)?;
                match before.subsec_nanos() {
                    0 => Instant::from_unix(-seconds, 0),
                    nanos => Instant::from_unix(-seconds - 1, NANOS_A_SECOND - nanos),
                }
            }
        }
    }

    /// The instant `seconds` after 1970-01-01T00:00:00Z, negative before it, and `nanos` more; refused outside the
    /// years 0000 to 9999, or with a billion nanoseconds or more.
    pub fn from_unix(seconds: i64, nanos: u32) -> Result<Instant, TimeError> {
        if nanos >= NANOS_A_SECOND {
            return Err(TimeError::InvalidField("nanosecond"));
        }
        if seconds < FIRST_SECOND || seconds > LAST_SECOND {
            return Err(TimeError::OutOfRange);
        }
        Ok(Instant { seconds, nanos })
    }

    /// The instant `millis` milliseconds after 1970-01-01T00:00:00Z, as JavaScript's `Date` counts them.
    pub fn from_unix_millis(millis: i64) -> Result<Instant, TimeError> {
        // The remainder is below 1000, so the product is below 10^9.
        Instant::from_unix(millis.div_euclid(1000), millis.rem_euclid(1000) as u32 * 1_000_000)
    }

    /// The whole seconds since 1970-01-01T00:00:00Z, rounded down, so negative before it.
    pub fn unix_seconds(&self) -> i64 {
        self.seconds
    }

    /// The nanoseconds past `unix_seconds`, 0 to 999,999,999.
    pub fn subsec_nanos(&self) -> u32 {
        self.nanos
    }

    /// The whole milliseconds since 1970-01-01T00:00:00Z, rounded down.
    pub fn unix_millis(&self) -> i64 {
        self.seconds * 1000 + (self.nanos / 1_000_000) as i64
    }

    /// The date and time of day in UTC.
    pub fn utc(&self) -> DateTime {
        DateTime::from_seconds_in_range(self.seconds, self.nanos)
    }

    /// The date and time of day that a clock in `zone` shows; refused if that falls outside the years 0000 to 9999,
    /// as `Instant::MAX` does east of UTC.
    pub fn date_time(&self, zone: Zone) -> Result<DateTime, TimeError> {
        let seconds = self.seconds + zone.offset_seconds();
        if seconds < FIRST_SECOND || seconds > LAST_SECOND {
            return Err(TimeError::OutOfRange);
        }
        Ok(DateTime::from_seconds_in_range(seconds, self.nanos))
    }

    /// Reads RFC 3339's date-time, as `1996-12-19T16:39:57-08:00` or `2026-08-22T03:34:57.168873093Z`, with any
    /// offset and a fraction of any length; `t`, `z` and a space in place of the `T` are taken too.
    ///
    /// It refuses what isn't one: a month of 13, 30 February, hour 24, a missing offset (`NoOffset`, for which
    /// `DateTime::parse` and `DateTime::instant` are the way), anything before or after, and a time outside the years
    /// 0000 to 9999 in UTC.
    /// A leap second, `23:59:60`, is refused, since Unix time has no place for it.
    /// Digits past the ninth of a fraction are dropped, not rounded.
    pub fn parse_rfc3339(text: &str) -> Result<Instant, TimeError> {
        let bytes = text.as_bytes();
        let (time, at) = read_date_time(bytes)?;
        let (zone, end) = match bytes.get(at) {
            None => return Err(TimeError::NoOffset),
            Some(b'Z') | Some(b'z') => (Zone::UTC, at + 1),
            Some(sign) if *sign == b'+' || *sign == b'-' => {
                let hours = digits(bytes, at + 1, 2)?;
                expect(bytes, at + 3, b':')?;
                let minutes = digits(bytes, at + 4, 2)?;
                if hours > 23 || minutes > 59 {
                    return Err(TimeError::InvalidField("offset"));
                }
                // At most 23 * 60 + 59, so it fits an i32.
                let offset = (hours * 60 + minutes) as i32;
                let zone = Zone::from_offset_minutes(if *sign == b'+' { offset } else { -offset })?;
                (zone, at + 6)
            }
            Some(_) => return Err(TimeError::Malformed { at }),
        };
        if end != bytes.len() {
            return Err(TimeError::Malformed { at: end });
        }
        time.instant(zone)
    }

    /// RFC 3339's date-time in UTC, as `2026-08-22T03:34:57.168873093Z`, with as many digits of the fraction as
    /// `fraction` says; `Fraction::Fixed` sorts as text and `Fraction::Trimmed` is Go's `RFC3339Nano`.
    pub fn to_rfc3339(&self, fraction: Fraction) -> String {
        let time = self.utc();
        let date = time.date();
        let mut text = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            date.year(),
            date.month(),
            date.day(),
            time.hour(),
            time.minute(),
            time.second()
        );
        let nine = format!("{:09}", self.nanos);
        let kept = match fraction {
            Fraction::Fixed(count) => nine.get(..(count as usize).min(9)).unwrap_or(""),
            Fraction::Trimmed => nine.trim_end_matches('0'),
        };
        if !kept.is_empty() {
            text.push('.');
            text.push_str(kept);
        }
        text.push('Z');
        text
    }
}

