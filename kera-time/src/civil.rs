//! The proleptic Gregorian calendar, from 1 January of the year 0 to 31 December 9999, and the time of day.
//!
//! The conversions between a date and a day number are Howard Hinnant's `days_from_civil` and `civil_from_days`
//! (<https://howardhinnant.github.io/date_algorithms.html>), over `i64`, where no value in the range comes near
//! overflow.

use std::fmt;

use crate::{Instant, TimeError, Zone};

/// 0000-01-01 and 9999-12-31, as days since 1970-01-01.
pub(crate) const FIRST_DAY: i64 = -719_528;
pub(crate) const LAST_DAY: i64 = 2_932_896;
pub(crate) const SECONDS_A_DAY: i64 = 86_400;

/// Whether `year` has a 29 February: every fourth year, but not every hundredth, but every four hundredth, 0 included.
pub fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's `days_from_civil`: the days from 1970-01-01 to a date, which the caller has checked.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Howard Hinnant's `civil_from_days`: the date of a day counted from 1970-01-01, as (year, month, day), for a day
/// between `FIRST_DAY` and `LAST_DAY`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// A day of the week.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// 0 for Sunday to 6 for Saturday, as C's `tm_wday` and the order of HTTP's and the US calendar's weeks.
    pub fn days_from_sunday(&self) -> u8 {
        match self {
            Weekday::Sunday => 0,
            Weekday::Monday => 1,
            Weekday::Tuesday => 2,
            Weekday::Wednesday => 3,
            Weekday::Thursday => 4,
            Weekday::Friday => 5,
            Weekday::Saturday => 6,
        }
    }

    /// 0 for Monday to 6 for Sunday, as ISO 8601's week, which numbers them 1 to 7.
    pub fn days_from_monday(&self) -> u8 {
        (self.days_from_sunday() + 6) % 7
    }
}

/// A date of the proleptic Gregorian calendar, from 0000-01-01 to 9999-12-31, with no zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    pub const MIN: Date = Date { year: 0, month: 1, day: 1 };
    pub const MAX: Date = Date { year: 9999, month: 12, day: 31 };

    /// The date, if it is one: refuses a year past 9999, month 0 or 13, and a day its month doesn't have.
    pub fn new(year: u16, month: u8, day: u8) -> Result<Date, TimeError> {
        if year > 9999 {
            return Err(TimeError::OutOfRange);
        }
        if month < 1 || month > 12 {
            return Err(TimeError::InvalidField("month"));
        }
        if day < 1 || day > days_in_month(year, month) {
            return Err(TimeError::InvalidField("day"));
        }
        Ok(Date { year, month, day })
    }

    /// The date of a day counted from 1970-01-01, which is day 0: Hinnant's `civil_from_days`.
    pub fn from_days(days: i64) -> Result<Date, TimeError> {
        if days < FIRST_DAY || days > LAST_DAY {
            return Err(TimeError::OutOfRange);
        }
        Ok(Date::from_days_in_range(days))
    }

    /// `from_days` for a day that the caller knows is in the range.
    pub(crate) fn from_days_in_range(days: i64) -> Date {
        let (year, month, day) = civil_from_days(days);
        // The three are in range, a year from 0 to 9999, so no cast drops a bit.
        Date { year: year as u16, month: month as u8, day: day as u8 }
    }

    /// Reads `2026-12-20`: RFC 3339's full-date, and nothing before or after it.
    pub fn parse(text: &str) -> Result<Date, TimeError> {
        let bytes = text.as_bytes();
        let date = read_date(bytes)?;
        if bytes.len() != 10 {
            return Err(TimeError::Malformed { at: 10 });
        }
        Ok(date)
    }

    pub fn year(&self) -> u16 {
        self.year
    }

    /// 1 for January to 12 for December.
    pub fn month(&self) -> u8 {
        self.month
    }

    /// 1 to 31.
    pub fn day(&self) -> u8 {
        self.day
    }

    /// The days from 1970-01-01, negative before it: Hinnant's `days_from_civil`.
    pub fn days(&self) -> i64 {
        days_from_civil(self.year as i64, self.month as i64, self.day as i64)
    }

    pub fn weekday(&self) -> Weekday {
        // 1970-01-01 was a Thursday.
        match (self.days() + 4).rem_euclid(7) {
            0 => Weekday::Sunday,
            1 => Weekday::Monday,
            2 => Weekday::Tuesday,
            3 => Weekday::Wednesday,
            4 => Weekday::Thursday,
            5 => Weekday::Friday,
            _ => Weekday::Saturday,
        }
    }
}

/// `2026-12-20`, as RFC 3339 and ISO 8601 write a date.
impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A date and a time of day, with no zone: what a wall clock shows, or a column such as MySQL's DATETIME holds.
///
/// It becomes an instant only with a zone, by `instant`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime {
    date: Date,
    hour: u8,
    minute: u8,
    second: u8,
    nanosecond: u32,
}

impl DateTime {
    /// The time of day on `date`, if it is one: hour 0 to 23, minute and second 0 to 59, and fewer than 10^9
    /// nanoseconds. A leap second, 60, is refused, since Unix time has none.
    pub fn new(date: Date, hour: u8, minute: u8, second: u8, nanosecond: u32) -> Result<DateTime, TimeError> {
        if hour > 23 {
            return Err(TimeError::InvalidField("hour"));
        }
        if minute > 59 {
            return Err(TimeError::InvalidField("minute"));
        }
        if second > 59 {
            return Err(TimeError::InvalidField("second"));
        }
        if nanosecond > 999_999_999 {
            return Err(TimeError::InvalidField("nanosecond"));
        }
        Ok(DateTime { date, hour, minute, second, nanosecond })
    }

    /// Reads `2026-12-20T13:04:05`, with `t` or a space in place of the `T` and a fraction of any length, and no
    /// offset: RFC 3339's full-date and partial-time, as SQLite's `datetime()` and MySQL's DATETIME write them.
    /// Digits past the ninth of a fraction are dropped, not rounded.
    pub fn parse(text: &str) -> Result<DateTime, TimeError> {
        let bytes = text.as_bytes();
        let (time, end) = read_date_time(bytes)?;
        if end != bytes.len() {
            return Err(TimeError::Malformed { at: end });
        }
        Ok(time)
    }

    pub fn date(&self) -> Date {
        self.date
    }

    pub fn hour(&self) -> u8 {
        self.hour
    }

    pub fn minute(&self) -> u8 {
        self.minute
    }

    pub fn second(&self) -> u8 {
        self.second
    }

    pub fn nanosecond(&self) -> u32 {
        self.nanosecond
    }

    /// The seconds since midnight.
    pub(crate) fn second_of_day(&self) -> i64 {
        self.hour as i64 * 3600 + self.minute as i64 * 60 + self.second as i64
    }

    /// The instant at which a clock in `zone` shows this time; refused if it falls outside the years 0000 to 9999
    /// in UTC, as `0000-01-01T00:00:00` does east of UTC.
    pub fn instant(&self, zone: Zone) -> Result<Instant, TimeError> {
        let seconds = self.date.days() * SECONDS_A_DAY + self.second_of_day() - zone.offset_seconds();
        Instant::from_unix(seconds, self.nanosecond)
    }

    /// The time of day at a second in range, counted from 1970-01-01T00:00:00 on the same clock.
    pub(crate) fn from_seconds_in_range(seconds: i64, nanosecond: u32) -> DateTime {
        let date = Date::from_days_in_range(seconds.div_euclid(SECONDS_A_DAY));
        let second_of_day = seconds.rem_euclid(SECONDS_A_DAY);
        // Each is below 24, 60 or 60.
        DateTime {
            date,
            hour: (second_of_day / 3600) as u8,
            minute: (second_of_day / 60 % 60) as u8,
            second: (second_of_day % 60) as u8,
            nanosecond,
        }
    }
}

/// `count` ASCII digits at `at`, as a number.
pub(crate) fn digits(bytes: &[u8], at: usize, count: usize) -> Result<u32, TimeError> {
    let mut value: u32 = 0;
    for i in at..at + count {
        match bytes.get(i) {
            Some(digit) if digit.is_ascii_digit() => value = value * 10 + (digit - b'0') as u32,
            _ => return Err(TimeError::Malformed { at: i }),
        }
    }
    Ok(value)
}

/// The byte `expected` at `at`.
pub(crate) fn expect(bytes: &[u8], at: usize, expected: u8) -> Result<(), TimeError> {
    if bytes.get(at) == Some(&expected) { Ok(()) } else { Err(TimeError::Malformed { at }) }
}

/// RFC 3339's full-date at the start of `bytes`, which takes its first 10.
fn read_date(bytes: &[u8]) -> Result<Date, TimeError> {
    let year = digits(bytes, 0, 4)?;
    expect(bytes, 4, b'-')?;
    let month = digits(bytes, 5, 2)?;
    expect(bytes, 7, b'-')?;
    let day = digits(bytes, 8, 2)?;
    // Four digits are at most 9999 and two at most 99.
    Date::new(year as u16, month as u8, day as u8)
}

/// RFC 3339's full-date, `T` and partial-time at the start of `bytes`, and where they end.
pub(crate) fn read_date_time(bytes: &[u8]) -> Result<(DateTime, usize), TimeError> {
    let date = read_date(bytes)?;
    match bytes.get(10) {
        Some(b'T') | Some(b't') | Some(b' ') => {}
        _ => return Err(TimeError::Malformed { at: 10 }),
    }
    let hour = digits(bytes, 11, 2)?;
    expect(bytes, 13, b':')?;
    let minute = digits(bytes, 14, 2)?;
    expect(bytes, 16, b':')?;
    let second = digits(bytes, 17, 2)?;
    let mut at = 19;
    let mut nanosecond: u32 = 0;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let mut count = 0;
        while let Some(digit) = bytes.get(at) {
            if !digit.is_ascii_digit() {
                break;
            }
            if count < 9 {
                nanosecond = nanosecond * 10 + (digit - b'0') as u32;
            }
            count += 1;
            at += 1;
        }
        if count == 0 {
            return Err(TimeError::Malformed { at });
        }
        while count < 9 {
            nanosecond *= 10;
            count += 1;
        }
    }
    let time = DateTime::new(date, hour as u8, minute as u8, second as u8, nanosecond)?;
    Ok((time, at))
}
