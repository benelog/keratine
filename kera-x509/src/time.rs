//! UTCTime and GeneralizedTime as X.509 uses them (RFC 5280, 4.1.2.5): always in UTC, to the second, ending in `Z`.

use crate::der::{GENERALIZED_TIME, UTC_TIME};
use crate::X509Error;

fn bad() -> X509Error {
    X509Error::Malformed("a certificate's time is not YYMMDDHHMMSSZ or YYYYMMDDHHMMSSZ")
}

fn digits(text: &[u8], at: usize, count: usize) -> Result<i64, X509Error> {
    let mut value = 0i64;
    for i in at..at + count {
        let digit = text[i];
        if !digit.is_ascii_digit() {
            return Err(bad());
        }
        value = value * 10 + (digit - b'0') as i64;
    }
    Ok(value)
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar (Howard Hinnant's `days_from_civil`).
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A time's encoding as seconds since the Unix epoch.
pub(crate) fn parse_time(tag: u8, text: &[u8]) -> Result<i64, X509Error> {
    let (year, rest) = if tag == UTC_TIME && text.len() == 13 {
        let short = digits(text, 0, 2)?;
        (if short >= 50 { 1900 + short } else { 2000 + short }, 2)
    } else if tag == GENERALIZED_TIME && text.len() == 15 {
        (digits(text, 0, 4)?, 4)
    } else {
        return Err(bad());
    };
    if text[text.len() - 1] != b'Z' {
        return Err(bad());
    }
    let month = digits(text, rest, 2)?;
    let day = digits(text, rest + 2, 2)?;
    let hour = digits(text, rest + 4, 2)?;
    let minute = digits(text, rest + 6, 2)?;
    let second = digits(text, rest + 8, 2)?;
    if month < 1 || month > 12 || day < 1 || day > days_in_month(year, month) || hour > 23 || minute > 59 || second > 59 {
        return Err(bad());
    }
    Ok(days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second)
}
