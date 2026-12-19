//! Dates in UTC, since Rattle's std has no calendar or time zone.

pub(crate) const DAY_MILLIS: u64 = 86_400_000;

/// A moment split into the fields of the proleptic Gregorian calendar, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Civil {
    pub year: u64,
    pub month: u64,
    pub day: u64,
    pub hour: u64,
    pub minute: u64,
    pub second: u64,
    pub millis: u64,
}

/// Milliseconds since 1970 as calendar fields. The calendar arithmetic is Howard Hinnant's `civil_from_days`.
pub(crate) fn civil(millis: u64) -> Civil {
    let days = millis / DAY_MILLIS;
    let in_day = millis % DAY_MILLIS;

    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };

    Civil {
        year,
        month,
        day,
        hour: in_day / 3_600_000,
        minute: in_day % 3_600_000 / 60_000,
        second: in_day % 60_000 / 1000,
        millis: in_day % 1000,
    }
}

/// The day that holds `millis`, counted from 1 January 1970.
pub(crate) fn day_of(millis: u64) -> u64 {
    millis / DAY_MILLIS
}

/// A day number as `2026-12-20`.
pub(crate) fn iso_day(day: u64) -> String {
    let fields = civil(day.saturating_mul(DAY_MILLIS));
    format!("{:04}-{:02}-{:02}", fields.year, fields.month, fields.day)
}
