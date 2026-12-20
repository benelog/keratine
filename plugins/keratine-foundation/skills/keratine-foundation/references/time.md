# Dates and time: `kera-time`

`kera-time` has instants, the proleptic Gregorian calendar, zones as fixed offsets, and RFC 3339, over Rattle's std alone, which has `SystemTime` and no calendar.

```starlark
deps = [
    "@keratine//kera-time:kera_time",
    "@rattle//library/std",
]
```

Every value lies between 0000-01-01T00:00:00Z and 9999-12-31T23:59:59.999999999Z, the years that RFC 3339 writes.
What reads text or numbers returns `Result<_, TimeError>`, and nothing in the crate panics.

## The types

| Type | What it is |
|---|---|
| `Instant` | Seconds since 1970-01-01T00:00:00Z without leap seconds, and nanoseconds. A time of the wall clock: not `std::time::Instant`, which is monotonic |
| `Date` | Year 0 to 9999, month 1 to 12, day; no zone |
| `DateTime` | A `Date` and a time of day to the nanosecond; no zone, as a wall clock or a DATETIME column shows it |
| `Weekday` | `Monday` to `Sunday` |
| `Zone` | UTC or a fixed offset of whole minutes, up to 23:59 either way |
| `Fraction` | How many digits of a second `to_rfc3339` writes: `Fixed(n)` or `Trimmed` |
| `TimeError` | `Malformed { at }`, `NoOffset`, `InvalidField(name)`, `OutOfRange`, `UnknownZone`; it is a `std::error::Error` |

Fields are read by methods (`date.year()`, `time.hour()`, `time.nanosecond()`), and values are made by constructors that check them: `Date::new(2026, 2, 30)` is `Err(InvalidField("day"))`.

## Instants

```rust
use kera_time::{Fraction, Instant, TimeError, Zone};

let now = Instant::now();                                      // MIN or MAX if the clock is set outside the range
let at = Instant::from_system_time(system_time)?;              // before 1970 too
let at = Instant::from_unix(1_797_771_845, 67_000_000)?;       // seconds and nanoseconds
let at = Instant::from_unix_millis(1_797_771_845_067)?;        // as JavaScript's Date counts
let seconds: i64 = at.unix_seconds();                          // rounded down, negative before 1970
let nanos: u32 = at.subsec_nanos();
let millis: i64 = at.unix_millis();
```

`Instant` is `Copy`, `Ord` and `Hash`, and compares as time does.
There is no arithmetic on it beyond `unix_seconds` and `from_unix`, and no `Duration` of months.

## RFC 3339

```rust
let created = Instant::parse_rfc3339("1996-12-19T16:39:57-08:00")?;
let created = Instant::parse_rfc3339("2026-08-22T03:34:57.168873093Z")?;

created.to_rfc3339(Fraction::Fixed(3));      // "2026-08-22T03:34:57.168Z"
created.to_rfc3339(Fraction::Fixed(9));      // "2026-08-22T03:34:57.168873093Z"
created.to_rfc3339(Fraction::Fixed(0));      // "2026-08-22T03:34:57Z"
created.to_rfc3339(Fraction::Trimmed);       // Go's RFC3339Nano: trailing zeros dropped
```

- Reading takes any offset, `Z` or `+09:00`, a fraction of any length (digits past the ninth are dropped), and `t`, `z` or a space in place of the `T`.
- It refuses month 13, 30 February, hour 24, minute 60, second 60 (a leap second, which Unix time has no place for), an offset past 23:59, a missing offset (`NoOffset`), anything before or after, and a time that its offset moves outside the years 0000 to 9999.
- Writing is always in UTC, with `Z`.
- `Fraction::Fixed(n)` writes `n` digits, up to 9, dropping the rest: text with the same `n` sorts as the instants do, so a column ordered by its text is ordered in time.
- `Fraction::Trimmed` is what Go's `time.RFC3339Nano` writes, for a table that already holds it; it does not sort as text across a whole second, since `57.1Z` comes before `57Z`.

## Dates and zones

```rust
let seoul = Zone::parse("+09:00")?;                            // or Zone::from_offset_minutes(540)?
let local = created.date_time(seoul)?;                         // a DateTime: 2026-08-22 12:34:57.168873093
let shown = format!("{} {:02}:{:02}", local.date(), local.hour(), local.minute());   // "2026-08-22 12:34"
let utc = created.utc();                                       // a DateTime in UTC, which never fails

let stored = kera_time::DateTime::parse("2026-12-20 13:04:05.067")?;   // no offset: SQLite's datetime(), MySQL's DATETIME
let instant = stored.instant(Zone::UTC)?;                      // the zone the text was written in

let day = kera_time::Date::parse("2026-12-20")?;
day.weekday();                                                 // Weekday::Sunday
day.days();                                                    // days since 1970-01-01: 20807
kera_time::Date::from_days(20_807)?;                           // and back
kera_time::is_leap_year(2024);                                 // true
```

- `Date` prints as `2026-12-20`, and `Zone` as `Z`, `+09:00` or `-03:30`.
- `Weekday::days_from_sunday()` is 0 to 6 from Sunday and `days_from_monday()` 0 to 6 from Monday.
- `date_time(zone)` fails only when the zone moves `Instant::MAX` past 9999 or `Instant::MIN` before 0000.

## What it leaves out

- **The zone database.**
  `Zone::parse` takes `Z`, `UTC`, `Etc/UTC` and offsets such as `+09:00`, and refuses a name such as `Asia/Seoul` with `UnknownZone`, so a configured zone fails at startup rather than show wrong times.
  A zone with daylight saving time has no value; an application whose times are recent maps its own names to `Zone::from_offset_minutes`, knowing that such a table is wrong where the zone once changed its offset.
- **Writing in another offset.**
  Write UTC to store, and format a `DateTime` of the zone to show.
- **Format strings, locales, and arithmetic on months or years.**
- **Times outside the years 0000 to 9999,** which are `OutOfRange`.

`notes/decisions/time.md` in Keratine's repository says why.
