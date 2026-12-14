//! Dates and times, on `jiff`: the few helpers both crates need often.
//!
//! [`Date`](crate::Date) is a calendar day and [`Timestamp`](crate::Timestamp)
//! a point in time (UTC). A timestamp becomes a day only in a time zone:
//! never take a day from a timestamp without saying which zone.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp, ZonedDateTime};

/// This computer's time zone.
#[must_use]
pub fn local_zone() -> TimeZone {
    TimeZone::system()
}

/// Today in this computer's time zone.
#[must_use]
pub fn today() -> Date {
    ZonedDateTime::now().date()
}

/// Now in this computer's time zone.
#[must_use]
pub fn now_local() -> ZonedDateTime {
    ZonedDateTime::now()
}

/// The day `at` falls on in `zone`.
#[must_use]
pub fn day_in(at: Timestamp, zone: &TimeZone) -> Date {
    at.to_zoned_datetime(zone.clone()).date()
}

/// Whole days from `from` to `to`: negative when `to` is earlier.
#[must_use]
pub fn days_between(from: Date, to: Date) -> i64 {
    // A span between two dates in days never fails: both are in range.
    i64::from(to.since(from).map_or(0, |span| span.get_days()))
}

/// `date` moved by `days` (back when negative), or `None` past the range
/// of dates.
#[must_use]
pub fn add_days(date: Date, days: i64) -> Option<Date> {
    let span = Span::new().try_days(days).ok()?;
    date.checked_add(span).ok()
}

/// The day before `date`, or `None` before the first date.
#[must_use]
pub fn day_before(date: Date) -> Option<Date> {
    date.yesterday().ok()
}

/// The day after `date`, or `None` after the last date.
#[must_use]
pub fn day_after(date: Date) -> Option<Date> {
    date.tomorrow().ok()
}

/// `at` moved by `by`, held at the ends of the range of timestamps.
#[must_use]
pub fn shift(at: Timestamp, by: SignedDuration) -> Timestamp {
    at.saturating_add(by).unwrap_or(at)
}

/// `date` from its parts, or `None` for a day that doesn't exist.
#[must_use]
pub fn date(year: i32, month: u32, day: u32) -> Option<Date> {
    Date::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_between_counts_both_ways() {
        let a = date(2026, 2, 27).unwrap();
        let b = date(2026, 3, 2).unwrap();
        assert_eq!(days_between(a, b), 3);
        assert_eq!(days_between(b, a), -3);
        assert_eq!(days_between(a, a), 0);
        assert_eq!(add_days(a, 3), Some(b));
        assert_eq!(add_days(b, -3), Some(a));
        assert_eq!(date(2026, 2, 29), None);
        assert_eq!(day_before(date(2026, 1, 1).unwrap()), date(2025, 12, 31));
    }

    /// Dates and times saved before the move to jiff, as chrono's serde
    /// wrote them (in the library cache and its companions, settings.json,
    /// the keyring entry and the activity log), still read, as what they said.
    #[test]
    fn what_chrono_wrote_still_reads() {
        let ts = |s: &str| serde_json::from_str::<Timestamp>(&format!("\"{s}\"")).unwrap();
        assert_eq!(
            ts("2026-12-14T10:00:00Z").to_string(),
            "2026-12-14T10:00:00Z"
        );
        assert_eq!(
            ts("2026-12-14T10:00:00.123Z").to_string(),
            "2026-12-14T10:00:00.123Z"
        );
        assert_eq!(
            ts("2026-12-14T10:00:00.123456789Z").to_string(),
            "2026-12-14T10:00:00.123456789Z"
        );
        assert_eq!(
            ts("2026-12-14T10:00:00.500+00:00"),
            ts("2026-12-14T10:00:00.5Z"),
            "`to_rfc3339`'s offset"
        );
        let day: Date = serde_json::from_str("\"2026-12-14\"").unwrap();
        assert_eq!(day, date(2026, 12, 14).unwrap());
        assert_eq!(serde_json::to_string(&day).unwrap(), "\"2026-12-14\"");
    }

    #[test]
    fn a_timestamp_falls_on_its_zones_day() {
        let at: Timestamp = "2026-11-30T22:30:00Z".parse().unwrap();
        let tehran = TimeZone::fixed(jiff::tz::Offset::from_seconds(3 * 3600 + 1800).unwrap());
        assert_eq!(day_in(at, &tehran), date(2026, 12, 1).unwrap());
        assert_eq!(day_in(at, &TimeZone::UTC), date(2026, 11, 30).unwrap());
    }
}
