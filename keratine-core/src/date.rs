//! HTTP's dates, over `kera-time`'s calendar.

use kera_time::Instant;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The current time in the form of an HTTP `Date` header, as `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn http_date_now() -> String {
    imf_fixdate(Instant::now())
}

/// Seconds since 1970 in the form of an HTTP date; a time past 9999 reads as its last second.
pub(crate) fn http_date(seconds: u64) -> String {
    let instant = i64::try_from(seconds).ok().and_then(|seconds| Instant::from_unix(seconds, 0).ok());
    imf_fixdate(instant.unwrap_or(Instant::MAX))
}

/// RFC 9110's IMF-fixdate, which is always in GMT.
fn imf_fixdate(instant: Instant) -> String {
    let time = instant.utc();
    let date = time.date();
    // A weekday is 0 to 6 and a month 1 to 12, so neither index is out of range.
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[date.weekday().days_from_sunday() as usize],
        date.day(),
        MONTHS[(date.month() - 1) as usize],
        date.year(),
        time.hour(),
        time.minute(),
        time.second()
    )
}
