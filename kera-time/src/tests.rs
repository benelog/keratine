use std::time::{Duration, UNIX_EPOCH};

use crate::{is_leap_year, Date, DateTime, Fraction, Instant, TimeError, Weekday, Zone};

fn at(text: &str) -> Instant {
    Instant::parse_rfc3339(text).unwrap()
}

fn unix(seconds: i64, nanos: u32) -> Instant {
    Instant::from_unix(seconds, nanos).unwrap()
}

fn refused(text: &str) -> TimeError {
    match Instant::parse_rfc3339(text) {
        Ok(instant) => panic!("{} was read as {:?}", text, instant),
        Err(error) => error,
    }
}

// The examples of RFC 3339, section 5.8, with their Unix times from Python's `datetime`.
#[test]
fn rfc3339_examples() {
    assert_eq!(at("1985-04-12T23:20:50.52Z"), unix(482_196_050, 520_000_000));
    assert_eq!(at("1996-12-19T16:39:57-08:00"), unix(851_042_397, 0));
    assert_eq!(at("1937-01-01T12:00:27.87+00:20"), unix(-1_041_337_173, 870_000_000));
    // The leap second of the section's third and fourth examples has no Unix time.
    assert_eq!(refused("1990-12-31T23:59:60Z"), TimeError::InvalidField("second"));
    assert_eq!(refused("1990-12-31T15:59:60-08:00"), TimeError::InvalidField("second"));
}

#[test]
fn go_rfc3339_nano_round_trips() {
    // As Go's `time.RFC3339Nano` wrote it into til's table.
    let text = "2026-08-22T03:34:57.168873093Z";
    let created = at(text);
    assert_eq!(created, unix(1_787_369_697, 168_873_093));
    assert_eq!(created.to_rfc3339(Fraction::Trimmed), text);
    assert_eq!(created.to_rfc3339(Fraction::Fixed(9)), text);
    assert_eq!(at("2026-08-22T03:34:57.1688Z").to_rfc3339(Fraction::Trimmed), "2026-08-22T03:34:57.1688Z");
    assert_eq!(at("2026-08-22T03:34:57Z").to_rfc3339(Fraction::Trimmed), "2026-08-22T03:34:57Z");
}

#[test]
fn fractions_are_written_as_asked() {
    let instant = unix(0, 120_000_000);
    assert_eq!(instant.to_rfc3339(Fraction::Fixed(0)), "1970-01-01T00:00:00Z");
    assert_eq!(instant.to_rfc3339(Fraction::Fixed(1)), "1970-01-01T00:00:00.1Z");
    assert_eq!(instant.to_rfc3339(Fraction::Fixed(3)), "1970-01-01T00:00:00.120Z");
    assert_eq!(instant.to_rfc3339(Fraction::Fixed(9)), "1970-01-01T00:00:00.120000000Z");
    assert_eq!(instant.to_rfc3339(Fraction::Fixed(200)), "1970-01-01T00:00:00.120000000Z");
    assert_eq!(instant.to_rfc3339(Fraction::Trimmed), "1970-01-01T00:00:00.12Z");
    // Dropped, not rounded, so that the second never changes.
    assert_eq!(unix(59, 999_999_999).to_rfc3339(Fraction::Fixed(3)), "1970-01-01T00:00:59.999Z");
    assert_eq!(unix(0, 0).to_rfc3339(Fraction::Fixed(3)), "1970-01-01T00:00:00.000Z");
}

#[test]
fn fractions_of_any_length_are_read() {
    assert_eq!(at("2026-12-20T13:04:05.1Z"), unix(1_797_771_845, 100_000_000));
    assert_eq!(at("2026-12-20T13:04:05.000000001Z"), unix(1_797_771_845, 1));
    // Past nine digits they are dropped, not rounded.
    assert_eq!(at("2026-12-20T13:04:05.1234567899999999999999Z"), unix(1_797_771_845, 123_456_789));
}

#[test]
fn fixed_digits_sort_as_text_and_trimmed_do_not() {
    let earlier = unix(1_787_369_697, 0);
    let later = unix(1_787_369_697, 100_000_000);
    assert!(earlier.to_rfc3339(Fraction::Fixed(9)) < later.to_rfc3339(Fraction::Fixed(9)));
    assert!(earlier.to_rfc3339(Fraction::Trimmed) > later.to_rfc3339(Fraction::Trimmed));
}

#[test]
fn the_range_ends_round_trip() {
    assert_eq!(Instant::MIN, unix(-62_167_219_200, 0));
    assert_eq!(Instant::MAX, unix(253_402_300_799, 999_999_999));
    assert_eq!(Instant::MIN.to_rfc3339(Fraction::Fixed(9)), "0000-01-01T00:00:00.000000000Z");
    assert_eq!(Instant::MAX.to_rfc3339(Fraction::Fixed(9)), "9999-12-31T23:59:59.999999999Z");
    assert_eq!(at("0000-01-01T00:00:00Z"), Instant::MIN);
    assert_eq!(at("9999-12-31T23:59:59.999999999Z"), Instant::MAX);
    assert_eq!(at("0000-01-01T00:00:00-00:01"), unix(-62_167_219_140, 0));
    assert_eq!(at("9999-12-31T23:59:59.999999999+23:59"), unix(253_402_214_459, 999_999_999));
    assert_eq!(Instant::MIN.utc().date(), Date::MIN);
    assert_eq!(Instant::MAX.utc().date(), Date::MAX);
    assert_eq!(Date::MIN.days(), -719_528);
    assert_eq!(Date::MAX.days(), 2_932_896);
}

#[test]
fn past_the_range_ends_is_refused() {
    assert_eq!(refused("0000-01-01T00:00:00+00:01"), TimeError::OutOfRange);
    assert_eq!(refused("9999-12-31T23:59:59-00:01"), TimeError::OutOfRange);
    assert_eq!(Instant::from_unix(-62_167_219_201, 0), Err(TimeError::OutOfRange));
    assert_eq!(Instant::from_unix(253_402_300_800, 0), Err(TimeError::OutOfRange));
    assert_eq!(Instant::from_unix(i64::MIN, 0), Err(TimeError::OutOfRange));
    assert_eq!(Instant::from_unix(i64::MAX, 0), Err(TimeError::OutOfRange));
    assert_eq!(Instant::from_unix_millis(i64::MIN), Err(TimeError::OutOfRange));
    assert_eq!(Instant::from_unix_millis(i64::MAX), Err(TimeError::OutOfRange));
    assert_eq!(Date::from_days(-719_529), Err(TimeError::OutOfRange));
    assert_eq!(Date::from_days(2_932_897), Err(TimeError::OutOfRange));
    assert_eq!(Date::from_days(i64::MIN), Err(TimeError::OutOfRange));
    assert_eq!(Date::new(10_000, 1, 1), Err(TimeError::OutOfRange));
    let east = Zone::from_offset_minutes(1).unwrap();
    let west = Zone::from_offset_minutes(-1).unwrap();
    assert_eq!(Instant::MAX.date_time(east), Err(TimeError::OutOfRange));
    assert_eq!(Instant::MIN.date_time(west), Err(TimeError::OutOfRange));
    assert_eq!(DateTime::new(Date::MIN, 0, 0, 0, 0).unwrap().instant(east), Err(TimeError::OutOfRange));
    assert_eq!(DateTime::new(Date::MAX, 23, 59, 59, 0).unwrap().instant(west), Err(TimeError::OutOfRange));
}

#[test]
fn every_day_of_the_range_round_trips() {
    let mut previous = Date::from_days(-719_528).unwrap();
    assert_eq!(previous, Date::MIN);
    assert_eq!(previous.weekday(), Weekday::Saturday);
    let mut days = -719_527;
    while days <= 2_932_896 {
        let date = Date::from_days(days).unwrap();
        assert_eq!(date.days(), days);
        assert_eq!(Date::new(date.year(), date.month(), date.day()), Ok(date));
        let next_day = date.year() == previous.year() && date.month() == previous.month() && date.day() == previous.day() + 1;
        let next_month = date.year() == previous.year() && date.month() == previous.month() + 1 && date.day() == 1;
        let next_year = date.year() == previous.year() + 1 && date.month() == 1 && date.day() == 1 && previous.month() == 12;
        assert!(next_day || next_month || next_year, "{} follows {}", date, previous);
        assert!(next_day || Date::new(previous.year(), previous.month(), previous.day() + 1).is_err());
        assert_eq!(date.weekday().days_from_sunday(), (previous.weekday().days_from_sunday() + 1) % 7);
        previous = date;
        days += 1;
    }
    assert_eq!(previous, Date::MAX);
    assert_eq!(previous.weekday(), Weekday::Friday);
}

#[test]
fn instants_across_the_range_round_trip() {
    let mut seconds = -62_167_219_200;
    let mut nanos = 0u32;
    let mut last_text = String::new();
    while seconds <= 253_402_300_799 {
        let instant = unix(seconds, nanos);
        let fixed = instant.to_rfc3339(Fraction::Fixed(9));
        assert_eq!(at(&fixed), instant);
        assert_eq!(at(&instant.to_rfc3339(Fraction::Trimmed)), instant);
        let utc = instant.utc();
        assert_eq!(utc.instant(Zone::UTC), Ok(instant));
        assert!(fixed > last_text, "{} sorts before {}", fixed, last_text);
        last_text = fixed;
        seconds += 9_999_991;
        nanos = (nanos + 123_456_789) % 1_000_000_000;
    }
}

#[test]
fn leap_years() {
    for year in [0, 4, 400, 1996, 2000, 2024, 2400, 9996] {
        assert!(is_leap_year(year), "{}", year);
        assert!(Date::new(year, 2, 29).is_ok(), "{}", year);
    }
    for year in [1, 100, 1900, 2023, 2100, 9999] {
        assert!(!is_leap_year(year), "{}", year);
        assert_eq!(Date::new(year, 2, 29), Err(TimeError::InvalidField("day")), "{}", year);
    }
    assert_eq!(at("2024-02-29T12:00:00Z"), unix(1_709_208_000, 0));
    assert_eq!(at("2000-02-29T00:00:00Z"), unix(951_782_400, 0));
    assert_eq!(refused("2023-02-29T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(refused("1900-02-29T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(Date::new(2024, 2, 28).unwrap().days() + 1, Date::new(2024, 2, 29).unwrap().days());
    assert_eq!(Date::new(2024, 2, 29).unwrap().days() + 1, Date::new(2024, 3, 1).unwrap().days());
    assert_eq!(Date::new(2023, 2, 28).unwrap().days() + 1, Date::new(2023, 3, 1).unwrap().days());
}

#[test]
fn each_field_out_of_range_is_refused() {
    assert_eq!(refused("2026-13-01T00:00:00Z"), TimeError::InvalidField("month"));
    assert_eq!(refused("2026-00-01T00:00:00Z"), TimeError::InvalidField("month"));
    assert_eq!(refused("2026-01-00T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(refused("2026-01-32T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(refused("2026-02-30T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(refused("2026-04-31T00:00:00Z"), TimeError::InvalidField("day"));
    assert_eq!(refused("2026-12-20T24:00:00Z"), TimeError::InvalidField("hour"));
    assert_eq!(refused("2026-12-20T13:60:00Z"), TimeError::InvalidField("minute"));
    assert_eq!(refused("2026-12-20T13:04:60Z"), TimeError::InvalidField("second"));
    assert_eq!(refused("2026-12-20T13:04:05+24:00"), TimeError::InvalidField("offset"));
    assert_eq!(refused("2026-12-20T13:04:05-09:60"), TimeError::InvalidField("offset"));
    assert_eq!(Instant::from_unix(0, 1_000_000_000), Err(TimeError::InvalidField("nanosecond")));
    assert_eq!(DateTime::new(Date::MIN, 0, 0, 0, 1_000_000_000), Err(TimeError::InvalidField("nanosecond")));
}

#[test]
fn what_is_not_rfc_3339_is_refused() {
    assert_eq!(refused("2026-12-20T13:04:05"), TimeError::NoOffset);
    assert_eq!(refused("2026-12-20T13:04:05.5"), TimeError::NoOffset);
    assert_eq!(refused(""), TimeError::Malformed { at: 0 });
    assert_eq!(refused(" 2026-12-20T13:04:05Z"), TimeError::Malformed { at: 0 });
    assert_eq!(refused("2026-12-20T13:04:05Z "), TimeError::Malformed { at: 20 });
    assert_eq!(refused("2026-12-20T13:04:05ZZ"), TimeError::Malformed { at: 20 });
    assert_eq!(refused("226-12-20T13:04:05Z"), TimeError::Malformed { at: 3 });
    assert_eq!(refused("+2026-12-20T13:04:05Z"), TimeError::Malformed { at: 0 });
    assert_eq!(refused("2026-1-20T13:04:05Z"), TimeError::Malformed { at: 6 });
    assert_eq!(refused("2026/12/20T13:04:05Z"), TimeError::Malformed { at: 4 });
    assert_eq!(refused("2026-12-20"), TimeError::Malformed { at: 10 });
    assert_eq!(refused("2026-12-20X13:04:05Z"), TimeError::Malformed { at: 10 });
    assert_eq!(refused("2026-12-20T13:04Z"), TimeError::Malformed { at: 16 });
    assert_eq!(refused("2026-12-20T13:04:05.Z"), TimeError::Malformed { at: 20 });
    assert_eq!(refused("2026-12-20T13:04:05,5Z"), TimeError::Malformed { at: 19 });
    assert_eq!(refused("2026-12-20T13:04:05+0900"), TimeError::Malformed { at: 22 });
    assert_eq!(refused("2026-12-20T13:04:05+09"), TimeError::Malformed { at: 22 });
    assert_eq!(refused("2026-12-20T13:04:05+09:00:00"), TimeError::Malformed { at: 25 });
    assert_eq!(refused("2026-12-20T13:04:05 KST"), TimeError::Malformed { at: 19 });
    // Digits of other scripts are not digits here: `٢` is U+0662.
    assert_eq!(refused("٢026-12-20T13:04:05Z"), TimeError::Malformed { at: 0 });
}

#[test]
fn lower_case_and_a_space_are_taken() {
    let expected = unix(1_797_771_845, 0);
    assert_eq!(at("2026-12-20t13:04:05z"), expected);
    assert_eq!(at("2026-12-20 13:04:05Z"), expected);
}

#[test]
fn offsets_on_both_sides_of_utc() {
    let midnight = at("2026-12-20T00:00:00Z");
    assert_eq!(at("2026-12-20T09:00:00+09:00"), midnight);
    assert_eq!(at("2026-12-19T19:00:00-05:00"), midnight);
    assert_eq!(at("2026-12-20T05:30:00+05:30"), midnight);
    assert_eq!(at("2026-12-19T20:30:00-03:30"), midnight);
    assert_eq!(at("2026-12-20T00:00:00-00:00"), midnight);
    assert_eq!(at("2026-12-20T23:59:00+23:59"), midnight);
    assert_eq!(at("2026-12-19T00:01:00-23:59"), midnight);

    let seoul = Zone::parse("+09:00").unwrap();
    let newfoundland = Zone::parse("-03:30").unwrap();
    // Across the end of a year, east and west.
    let new_year = at("2026-12-31T20:00:00Z").date_time(seoul).unwrap();
    assert_eq!(new_year, DateTime::new(Date::new(2027, 1, 1).unwrap(), 5, 0, 0, 0).unwrap());
    let old_year = at("2026-01-01T02:00:00.25Z").date_time(newfoundland).unwrap();
    assert_eq!(old_year, DateTime::new(Date::new(2025, 12, 31).unwrap(), 22, 30, 0, 250_000_000).unwrap());
    assert_eq!(old_year.instant(newfoundland), Ok(at("2026-01-01T02:00:00.25Z")));
    assert_eq!(new_year.instant(seoul), Ok(at("2026-12-31T20:00:00Z")));
    assert_eq!(at("2026-12-31T20:00:00Z").date_time(Zone::UTC), Ok(at("2026-12-31T20:00:00Z").utc()));
}

#[test]
fn zones() {
    assert_eq!(Zone::parse("+09:00").unwrap().offset_minutes(), 540);
    assert_eq!(Zone::parse("-05:30").unwrap().offset_seconds(), -19_800);
    assert_eq!(Zone::parse("Z"), Ok(Zone::UTC));
    assert_eq!(Zone::parse("UTC"), Ok(Zone::UTC));
    assert_eq!(Zone::parse("Etc/UTC"), Ok(Zone::UTC));
    assert_eq!(Zone::parse("-00:00"), Ok(Zone::UTC));
    assert_eq!(Zone::parse("Asia/Seoul"), Err(TimeError::UnknownZone));
    assert_eq!(Zone::parse("+9:00"), Err(TimeError::UnknownZone));
    assert_eq!(Zone::parse("+0900"), Err(TimeError::UnknownZone));
    assert_eq!(Zone::parse(" +09:00"), Err(TimeError::UnknownZone));
    assert_eq!(Zone::parse(""), Err(TimeError::UnknownZone));
    assert_eq!(Zone::parse("+24:00"), Err(TimeError::InvalidField("offset")));
    assert_eq!(Zone::from_offset_minutes(1440), Err(TimeError::InvalidField("offset")));
    assert_eq!(Zone::from_offset_minutes(-1440), Err(TimeError::InvalidField("offset")));
    assert_eq!(Zone::from_offset_minutes(i32::MIN), Err(TimeError::InvalidField("offset")));
    assert_eq!(Zone::UTC.to_string(), "Z");
    assert_eq!(Zone::parse("+09:00").unwrap().to_string(), "+09:00");
    assert_eq!(Zone::parse("-03:30").unwrap().to_string(), "-03:30");
    assert_eq!(Zone::from_offset_minutes(-1439).unwrap().to_string(), "-23:59");
}

#[test]
fn dates_and_times_without_a_zone() {
    let date = Date::parse("2026-12-20").unwrap();
    assert_eq!((date.year(), date.month(), date.day()), (2026, 12, 20));
    assert_eq!(date.to_string(), "2026-12-20");
    assert_eq!(date.weekday(), Weekday::Sunday);
    assert_eq!(Date::parse("2026-12-20T00:00:00Z"), Err(TimeError::Malformed { at: 10 }));
    assert_eq!(Date::parse("2026-02-30"), Err(TimeError::InvalidField("day")));
    assert_eq!(Date::MIN.to_string(), "0000-01-01");

    let local = DateTime::parse("2026-08-22 12:34:57.5").unwrap();
    assert_eq!((local.hour(), local.minute(), local.second(), local.nanosecond()), (12, 34, 57, 500_000_000));
    assert_eq!(local.date(), Date::new(2026, 8, 22).unwrap());
    assert_eq!(local.instant(Zone::parse("+09:00").unwrap()), Ok(at("2026-08-22T03:34:57.5Z")));
    assert_eq!(DateTime::parse("2026-08-22T12:34:57Z"), Err(TimeError::Malformed { at: 19 }));
    assert_eq!(DateTime::parse("2026-08-22T12:34"), Err(TimeError::Malformed { at: 16 }));
}

#[test]
fn weekdays() {
    assert_eq!(Date::from_days(0).unwrap().weekday(), Weekday::Thursday);
    // RFC 9110's example of an HTTP date, Sun, 06 Nov 1994 08:49:37 GMT.
    assert_eq!(at("1994-11-06T08:49:37Z").utc().date().weekday(), Weekday::Sunday);
    assert_eq!(Weekday::Sunday.days_from_sunday(), 0);
    assert_eq!(Weekday::Saturday.days_from_sunday(), 6);
    assert_eq!(Weekday::Monday.days_from_monday(), 0);
    assert_eq!(Weekday::Sunday.days_from_monday(), 6);
}

#[test]
fn milliseconds_and_system_times() {
    assert_eq!(Instant::from_unix_millis(-1), Ok(unix(-1, 999_000_000)));
    assert_eq!(unix(-1, 999_000_000).unix_millis(), -1);
    assert_eq!(Instant::from_unix_millis(1_797_771_845_067), Ok(unix(1_797_771_845, 67_000_000)));
    assert_eq!(unix(1_797_771_845, 67_999_999).unix_millis(), 1_797_771_845_067);
    assert_eq!(Instant::MIN.unix_millis(), -62_167_219_200_000);
    assert_eq!(Instant::MAX.unix_millis(), 253_402_300_799_999);

    let before = UNIX_EPOCH.checked_sub(Duration::new(1, 500_000_000)).unwrap();
    assert_eq!(Instant::from_system_time(before), Ok(unix(-2, 500_000_000)));
    let whole = UNIX_EPOCH.checked_sub(Duration::from_secs(86_400)).unwrap();
    assert_eq!(Instant::from_system_time(whole), Ok(unix(-86_400, 0)));
    let after = UNIX_EPOCH.checked_add(Duration::new(1_797_771_845, 67)).unwrap();
    assert_eq!(Instant::from_system_time(after), Ok(unix(1_797_771_845, 67)));
    let far = UNIX_EPOCH.checked_add(Duration::from_secs(253_402_300_800)).unwrap();
    assert_eq!(Instant::from_system_time(far), Err(TimeError::OutOfRange));

    let now = Instant::now();
    assert!(now > at("2026-01-01T00:00:00Z") && now < Instant::MAX);
}

// The examples of the keratine-foundation skill's references/time.md, as written there.
#[test]
fn the_skill_examples() -> Result<(), TimeError> {
    let created = Instant::parse_rfc3339("2026-08-22T03:34:57.168873093Z")?;
    assert_eq!(created.to_rfc3339(Fraction::Fixed(3)), "2026-08-22T03:34:57.168Z");
    assert_eq!(created.to_rfc3339(Fraction::Fixed(0)), "2026-08-22T03:34:57Z");
    let seoul = Zone::parse("+09:00")?;
    assert_eq!(seoul, Zone::from_offset_minutes(540)?);
    let local = created.date_time(seoul)?;
    assert_eq!(format!("{} {:02}:{:02}", local.date(), local.hour(), local.minute()), "2026-08-22 12:34");
    let stored = DateTime::parse("2026-12-20 13:04:05.067")?;
    assert_eq!(stored.instant(Zone::UTC)?, Instant::from_unix_millis(1_797_771_845_067)?);
    let day = Date::parse("2026-12-20")?;
    assert_eq!(day.days(), 20_807);
    assert_eq!(Date::from_days(20_807)?, day);
    assert!(is_leap_year(2024));
    Ok(())
}
