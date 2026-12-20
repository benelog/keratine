//! The calendar of `%d` and of daily rolling, which `kera-time` has: days are UTC, since there is no zone database.

use kera_time::{Date, DateTime, Instant};

/// Milliseconds since 1970 as the date and time of day in UTC.
/// A time past 9999-12-31, which only a clock set by hand can give, reads as the last nanosecond of that day.
pub(crate) fn civil(millis: u64) -> DateTime {
    let instant = i64::try_from(millis).ok().and_then(|millis| Instant::from_unix_millis(millis).ok());
    instant.unwrap_or(Instant::MAX).utc()
}

/// The day that holds `millis`, counted from 1 January 1970.
pub(crate) fn day_of(millis: u64) -> u64 {
    u64::try_from(civil(millis).date().days()).unwrap_or(0)
}

/// A day number as `2026-12-20`.
pub(crate) fn iso_day(day: u64) -> String {
    let date = i64::try_from(day).ok().and_then(|day| Date::from_days(day).ok());
    date.unwrap_or(Date::MAX).to_string()
}
