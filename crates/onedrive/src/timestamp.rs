//! Graph's `DateTimeOffset` values (`2026-12-15T10:20:30Z`, `2026-12-15T10:20:30.1234567Z`,
//! `2026-12-15T13:20:30+03:00`): RFC 3339 date-times, read into milliseconds since 1970.
//!
//! A hand-written reader rather than a date crate: this is the only date format the crate
//! reads, and its whole grammar fits in one function that the property tests and the
//! `drive_items` fuzz target check against an independent day count.

use std::fmt;

/// A point in time from Graph, in whole milliseconds since 1970-01-01 00:00:00 UTC (fractions
/// of a millisecond are dropped, toward the past).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    unix_millis: i64,
}

impl Timestamp {
    /// Reads an RFC 3339 date-time as Graph writes it: `YYYY-MM-DDTHH:MM:SS`, an optional
    /// fraction of any number of digits, then `Z` or an offset `±HH:MM`. `T` and `Z` may be
    /// lowercase (RFC 3339 §5.6); a leap second (`:60`) is read as the second after `:59`.
    /// `None` for anything else, including dates that do not exist (`2026-02-30`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        parse_rfc3339(text.as_bytes()).map(|unix_millis| Self { unix_millis })
    }

    /// The point in time `unix_millis` milliseconds after 1970-01-01 00:00:00 UTC; `None`
    /// outside the years 0 to 9999, which Graph's format cannot write.
    #[must_use]
    pub const fn from_unix_millis(unix_millis: i64) -> Option<Self> {
        if unix_millis < FIRST_MILLIS || unix_millis > LAST_MILLIS {
            None
        } else {
            Some(Self { unix_millis })
        }
    }

    /// The time as Graph reads it: `YYYY-MM-DDTHH:MM:SS.mmmZ`.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        let (year, month, day) = civil_from_days(self.unix_millis.div_euclid(DAY_MILLIS));
        let millis = self.unix_millis.rem_euclid(DAY_MILLIS);
        let seconds = millis / 1000;
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            millis % 1000
        )
    }

    /// Milliseconds since 1970-01-01 00:00:00 UTC; negative before it.
    #[must_use]
    pub const fn unix_millis(self) -> i64 {
        self.unix_millis
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({} ms)", self.unix_millis)
    }
}

/// Milliseconds in a day.
const DAY_MILLIS: i64 = 86_400_000;

/// 0000-01-01T00:00:00.000Z.
const FIRST_MILLIS: i64 = days_from_civil(0, 1, 1) * DAY_MILLIS;

/// 9999-12-31T23:59:59.999Z.
const LAST_MILLIS: i64 = days_from_civil(10_000, 1, 1) * DAY_MILLIS - 1;

/// `count` ASCII digits at `bytes[at..]`, as a number.
fn digits(bytes: &[u8], at: usize, count: usize) -> Option<i64> {
    let slice = bytes.get(at..at.checked_add(count)?)?;
    slice.iter().try_fold(0i64, |value, &byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + i64::from(byte - b'0'))
    })
}

fn expect(bytes: &[u8], at: usize, wanted: u8) -> Option<()> {
    (bytes.get(at) == Some(&wanted)).then_some(())
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to `year-month-day` of the proleptic Gregorian calendar (Howard
/// Hinnant's `days_from_civil`). Only called with a checked date of years 0 to 9999.
pub(crate) const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The year, month and day of `days` after 1970-01-01: the inverse of [`days_from_civil`]
/// (Howard Hinnant's `civil_from_days`).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn parse_rfc3339(bytes: &[u8]) -> Option<i64> {
    let year = digits(bytes, 0, 4)?;
    expect(bytes, 4, b'-')?;
    let month = digits(bytes, 5, 2)?;
    expect(bytes, 7, b'-')?;
    let day = digits(bytes, 8, 2)?;
    if !matches!(bytes.get(10), Some(b'T' | b't')) {
        return None;
    }
    let hour = digits(bytes, 11, 2)?;
    expect(bytes, 13, b':')?;
    let minute = digits(bytes, 14, 2)?;
    expect(bytes, 16, b':')?;
    let second = digits(bytes, 17, 2)?;
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut at = 19;
    let mut millis = 0;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == start {
            return None;
        }
        // The first three digits are the milliseconds; the rest are dropped (toward the past).
        let kept = (at - start).min(3);
        millis = digits(bytes, start, kept)? * [100, 10, 1][kept - 1];
    }

    let offset_minutes = match bytes.get(at) {
        Some(b'Z' | b'z') => {
            at += 1;
            0
        }
        Some(&sign @ (b'+' | b'-')) => {
            let hours = digits(bytes, at + 1, 2)?;
            expect(bytes, at + 3, b':')?;
            let minutes = digits(bytes, at + 4, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            at += 6;
            let offset = hours * 60 + minutes;
            if sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    if at != bytes.len() {
        return None;
    }

    let seconds_of_day = hour * 3600 + minute * 60 + second - offset_minutes * 60;
    Some(days_from_civil(year, month, day) * DAY_MILLIS + seconds_of_day * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fmt::Write as _;

    fn millis(text: &str) -> Option<i64> {
        Timestamp::parse(text).map(Timestamp::unix_millis)
    }

    #[test]
    fn graphs_forms_are_read() {
        assert_eq!(millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(millis("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(millis("2000-03-01T00:00:00Z"), Some(951_868_800_000));
        assert_eq!(millis("2017-07-27T02:41:36Z"), Some(1_501_123_296_000));
        assert_eq!(millis("2017-07-27T02:41:36.123Z"), Some(1_501_123_296_123));
        // Seven digits, as SharePoint writes them: the fraction past a millisecond is dropped.
        assert_eq!(
            millis("2017-07-27T02:41:36.1239999Z"),
            Some(1_501_123_296_123)
        );
        assert_eq!(millis("2017-07-27T05:41:36+03:00"), Some(1_501_123_296_000));
        assert_eq!(millis("2017-07-26T21:41:36-05:00"), Some(1_501_123_296_000));
        assert_eq!(millis("2017-07-27t02:41:36z"), Some(1_501_123_296_000));
        assert_eq!(millis("0001-01-01T00:00:00Z"), Some(-62_135_596_800_000));
        assert_eq!(
            millis("9999-12-31T23:59:59.999Z"),
            Some(253_402_300_799_999)
        );
        assert_eq!(millis("1969-12-31T23:59:59.999Z"), Some(-1));
        assert_eq!(
            millis("2016-12-31T23:59:60Z"),
            millis("2017-01-01T00:00:00Z")
        );
        assert_eq!(millis("2024-02-29T12:00:00Z"), Some(1_709_208_000_000));
    }

    #[test]
    fn anything_else_is_refused() {
        for text in [
            "",
            "2017-07-27",
            "2017-07-27T02:41:36",
            "2017-07-27 02:41:36Z",
            "2017-07-27T02:41Z",
            "2017-07-27T02:41:36.Z",
            "2017-07-27T02:41:36+0300",
            "2017-07-27T02:41:36+03",
            "2017-07-27T02:41:36+24:00",
            "2017-07-27T02:41:36Zjunk",
            "2017-13-01T00:00:00Z",
            "2017-00-01T00:00:00Z",
            "2017-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2017-04-31T00:00:00Z",
            "2017-07-27T24:00:00Z",
            "2017-07-27T23:60:00Z",
            "2017-07-27T23:59:61Z",
            "+2017-07-27T00:00:00Z",
            "２０17-07-27T00:00:00Z",
            "2017-07-27T02:41:36.١Z",
        ] {
            assert_eq!(Timestamp::parse(text), None, "{text:?}");
        }
    }

    /// Days since 1970 by counting whole years and months: independent of `days_from_civil`.
    fn counted_days(year: i64, month: i64, day: i64) -> i64 {
        let mut days = 0;
        if year >= 1970 {
            for y in 1970..year {
                days += if is_leap(y) { 366 } else { 365 };
            }
        } else {
            for y in year..1970 {
                days -= if is_leap(y) { 366 } else { 365 };
            }
        }
        for m in 1..month {
            days += days_in_month(year, m);
        }
        days + day - 1
    }

    #[test]
    fn times_are_written_as_graph_reads_them() {
        let text = |millis| Timestamp::from_unix_millis(millis).map(Timestamp::to_rfc3339);
        assert_eq!(text(0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(text(-1).as_deref(), Some("1969-12-31T23:59:59.999Z"));
        assert_eq!(
            text(951_782_400_000).as_deref(),
            Some("2000-02-29T00:00:00.000Z")
        );
        assert_eq!(
            text(FIRST_MILLIS).as_deref(),
            Some("0000-01-01T00:00:00.000Z")
        );
        assert_eq!(
            text(LAST_MILLIS).as_deref(),
            Some("9999-12-31T23:59:59.999Z")
        );
        for outside in [FIRST_MILLIS - 1, LAST_MILLIS + 1, i64::MIN, i64::MAX] {
            assert_eq!(text(outside), None);
        }
    }

    proptest! {
        #[test]
        fn written_times_read_back(millis in FIRST_MILLIS..=LAST_MILLIS) {
            let time = Timestamp::from_unix_millis(millis).unwrap();
            prop_assert_eq!(Timestamp::parse(&time.to_rfc3339()), Some(time));
        }

        #[test]
        fn every_valid_date_time_reads_as_counted(
            year in 0i64..=9999,
            month in 1i64..=12,
            day_seed in 0i64..31,
            hour in 0i64..24,
            minute in 0i64..60,
            second in 0i64..60,
            fraction in proptest::option::of("[0-9]{1,9}"),
            offset in proptest::option::of((any::<bool>(), 0i64..24, 0i64..60)),
        ) {
            let day = day_seed % days_in_month(year, month) + 1;
            let mut text = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
            let mut expected_millis = 0;
            if let Some(fraction) = &fraction {
                text.push('.');
                text.push_str(fraction);
                let first: String = fraction.chars().chain("00".chars()).take(3).collect();
                expected_millis = first.parse::<i64>().unwrap();
            }
            let offset_minutes = match offset {
                None => {
                    text.push('Z');
                    0
                }
                Some((negative, hours, minutes)) => {
                    write!(text, "{}{hours:02}:{minutes:02}", if negative { '-' } else { '+' }).unwrap();
                    let total = hours * 60 + minutes;
                    if negative { -total } else { total }
                }
            };
            let expected = counted_days(year, month, day) * DAY_MILLIS
                + (hour * 3600 + minute * 60 + second - offset_minutes * 60) * 1000
                + expected_millis;
            prop_assert_eq!(millis(&text), Some(expected), "{}", text);
        }

        #[test]
        fn parsing_never_panics(text in "\\PC{0,40}") {
            let _ = Timestamp::parse(&text);
        }

        #[test]
        fn parsing_never_panics_near_the_format(text in "[0-9:.TZtz+\\- ]{0,40}") {
            let _ = Timestamp::parse(&text);
        }
    }
}
