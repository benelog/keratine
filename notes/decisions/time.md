# Decisions: dates and time

One part of the decisions; `notes/decisions.md` lists the others.

## Dates and time: `kera-time` (#54)

Rattle's std has `SystemTime` and no calendar, so each crate that needed a date wrote Howard Hinnant's `civil_from_days` again: `kera-log` for `%d` and daily rolling, `keratine-core` for the `Date` header, and [til](https://github.com/benelog/til/blob/64c580b/src/clock.rs) for the times of its entries, which Go had written as RFC 3339 text.
`kera-time` is the one copy, over std alone, so a program that is not a Keratine one can take it, and `kera-log` and `keratine-core` call it in place of their own.
It started from til's `clock.rs`, about 200 lines, and keeps its arithmetic; Rattle proves it memory safe with no module left out and no contract.

### What it has

- **`Instant`**, the seconds since 1970-01-01T00:00:00Z without leap seconds, as Unix time counts them, and the nanoseconds past that second.
  It is a time of the wall clock, not `std::time::Instant`, which is monotonic and has no date; the name is til's, and a program that needs both writes `kera_time::Instant`.
- **`Date`, `DateTime` and `Weekday`**, the proleptic Gregorian calendar and the time of day, with no zone.
  `Date::days` is Hinnant's `days_from_civil` and `Date::from_days` his `civil_from_days`, over `i64`; `weekday` is what the `Date` header needs.
  A `DateTime` is what a wall clock shows, and becomes an `Instant` only with a zone, by `DateTime::instant(zone)`.
- **`Zone`**, UTC or a fixed offset of whole minutes up to 23:59 either way, the offsets that RFC 3339 can write.
- **RFC 3339's date-time,** read by `Instant::parse_rfc3339` and written in UTC by `Instant::to_rfc3339(Fraction)`; `Date::parse` and `DateTime::parse` read the full-date, and the full-date with the partial-time and no offset.

### The range is the years 0000 to 9999

Every value lies between 0000-01-01T00:00:00Z and 9999-12-31T23:59:59.999999999Z.
These are the years that RFC 3339's four digits can write, and inside them no step of the calendar's arithmetic comes near an `i64`'s limits, so nothing in the crate can overflow, and a check that the dialect makes at run time never fails.
A time outside the range is refused with `OutOfRange`, not clamped, wherever it comes from: a number, a `SystemTime`, text whose offset moves it past either end (`0000-01-01T00:00:00+00:01`), or a conversion to a zone east of UTC at `Instant::MAX`.
Two places clamp, since they can't return an error: `Instant::now`, for a clock set outside the range, and the `u64` milliseconds and seconds that `kera-log` and `keratine-core` take, which past 9999 read as its last moment, where before they printed a year of nine digits.
Only a clock set by hand gives such a time.

### Reading RFC 3339

- **Any offset, and a fraction of any length.**
  Digits past the ninth are dropped, not rounded, since rounding could carry into the second, the minute and the date.
- **Each field is checked:** a month of 13, 30 February, 29 February outside a leap year, hour 24, minute 60, and an offset's hour past 23 or minute past 59 are each `InvalidField` with the field's name.
- **A leap second is refused.**
  RFC 3339 allows `23:59:60`, and Unix time, which an `Instant` counts, has no place for it; folding it into the second before or after would read two texts as one instant, and Go, which wrote til's rows, refuses it too.
- **An offset is required.**
  A date-time without one is `NoOffset`, since its instant is unknown; `DateTime::parse` reads such text, as SQLite's `datetime()` and MySQL's DATETIME write it, and the caller says which zone it was in.
- **`t`, `z` and a space in place of the `T` are taken,** as RFC 3339's section 5.6 allows; anything before the year or after the offset is `Malformed` with the byte where it starts, and so is a digit of another script.
- **`-00:00` reads as UTC.**
  RFC 3339 gives it the meaning that the local offset is unknown, and the instant is the same.

### Writing RFC 3339

`to_rfc3339` writes UTC with `Z`, and `Fraction` says how many digits of the second's fraction follow.
`Fraction::Fixed(n)` always writes `n`, up to 9, and drops the rest: with the same `n`, the text sorts as the instants do, so a column ordered by its text is ordered in time.
`Fraction::Trimmed` is Go's `RFC3339Nano`, which til's rows were written in: it drops the fraction's trailing zeros, and the fraction with them when it is zero.
That doesn't sort as text across a whole second, since `03:34:57.1Z` comes before `03:34:57Z` (`.` is before `Z`), so a table that orders by such text needs to go on writing what it has, and a new one should take `Fixed`.
Writing in another zone's offset was left out: a stored time is best in UTC, and a time shown to a person is the `DateTime` of its zone, in the format the page wants.

### What was rejected

- **Clamping what is out of range,** as til did: a reader that turns a bad year into another time hides the bad input.
- **Porting chrono or `time`.**
  They are large, with features (format strings, durations of months, locales) that nothing here needs, and the reader here is small enough for a contract later ("it accepts exactly RFC 3339's grammar"), which this issue didn't take.
- **Public fields on `Date` and `DateTime`.**
  A field set by hand could hold 30 February, and every function that takes one would have to check it again; their constructors check once, and getters read.

## Zones: fixed offsets now, the zone database later (#54)

A `Zone` is UTC or a fixed offset, and `Zone::parse` refuses a name such as `Asia/Seoul` with `UnknownZone`, so a program that reads its zone from its configuration stops at startup rather than show wrong times.
The zone database was left for an issue of its own, for these reasons.

- **Half of it is worse than none.**
  Reading the TZif files under `/usr/share/zoneinfo` (RFC 9636) gives every zone where the files are, which `distroless/static` has.
  It needs the version 2 data with 64-bit transition times, and, for times past the last transition, the POSIX TZ string in the footer, a rule such as `CET-1CEST,M3.5.0,M10.5.0/3`.
  The files that `zic -b slim` writes, its default since tzcode 2020b, list transitions only until the footer's rule takes over, which for a zone whose rule hasn't changed in decades is decades ago, so a reader without the rule is wrong for such a zone at most of the times a program shows.
- **A table of names is wrong in the past.**
  til takes `Asia/Seoul` as `+09:00`, from a table of two zones without daylight saving time, which is right for its entries; but Seoul kept daylight saving time in the summers of 1987 and 1988, so the same table in a library would be wrong for some of the times it is given.
  An application that knows its times are recent, as til does, maps its own names to `Zone::from_offset_minutes`.
- **A zone with daylight saving time changes the interface.**
  Its offset depends on the instant, and a local time can occur twice or not at all, so `DateTime::instant` would have to say which; that is likely a type of its own beside `Zone`, which stays a `Copy` value with one offset.

## The calendar elsewhere

`third_party/rustls-webpki`'s `time.rs` has its own calendar, for the times of X.509 certificates; it stays, since a ported crate changes only as `third_party/rustls-webpki/README.md` says.
`kera-tls` and `keratine-client` read `SystemTime` and have no calendar of their own.
