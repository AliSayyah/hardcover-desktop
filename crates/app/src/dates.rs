//! Calendar days on this computer. Hardcover's timestamps are UTC; a reader
//! in Tehran who updates a book at 1 a.m. did it on that day, not the one
//! before, so every timestamp that becomes a day ("Paused since", "Last
//! updated 8 days ago", "Updated yesterday") goes through [`local_day`], and
//! every "today" is [`today`].
//!
//! Views read today as they render, and the ones that cache what they work
//! out from it (Home's digest, Stats, the series) key the cache on it. The
//! workspace's clock re-renders the window every 30 s, so a window left open
//! across midnight moves to the new day within the half minute.

use hardcover_core::{Date, Timestamp};
use jiff::ZonedDateTime;
use jiff::tz::TimeZone;

/// Today on this computer.
pub fn today() -> Date {
    hardcover_core::time::today()
}

/// Now on this computer, for times of day and relative times.
pub fn now() -> ZonedDateTime {
    ZonedDateTime::now()
}

/// This computer's time zone.
pub fn local_zone() -> TimeZone {
    hardcover_core::time::local_zone()
}

/// The day `at` falls on in this computer's time zone.
pub fn local_day(at: Timestamp) -> Date {
    day_in(at, &local_zone())
}

/// When `day` starts in `zone`, in UTC. A midnight a clock change skips
/// counts from the first time that day has.
pub fn start_of_day(day: Date, zone: &TimeZone) -> Timestamp {
    // Midnight, or the first time after a gap that skips it.
    day.to_zoned_datetime(zone.clone()).map_or_else(
        |_| {
            TimeZone::UTC
                .to_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
                .unwrap_or(Timestamp::UNIX_EPOCH)
        },
        |z| z.timestamp(),
    )
}

/// The day `at` falls on in `zone`.
pub fn day_in(at: Timestamp, zone: &TimeZone) -> Date {
    hardcover_core::time::day_in(at, zone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::Offset;

    /// Every format the app shows a date or time in gives the text chrono
    /// gave before the move to jiff.
    #[test]
    fn the_formats_read_as_before() {
        let day: Date = "2026-03-05".parse().unwrap();
        assert_eq!(day.strftime("%A").to_string(), "Thursday");
        assert_eq!(day.strftime("%B").to_string(), "March");
        assert_eq!(day.strftime("%B %Y").to_string(), "March 2026");
        assert_eq!(day.strftime("%b %-d").to_string(), "Mar 5");
        assert_eq!(day.strftime("%b %-d, %Y").to_string(), "Mar 5, 2026");
        assert_eq!(day.to_string(), "2026-03-05");
        let at = |s: &str| {
            s.parse::<Timestamp>()
                .unwrap()
                .to_zoned_datetime(TimeZone::UTC)
        };
        assert_eq!(
            at("2026-03-05T14:07:00Z").strftime("%-I:%M %p").to_string(),
            "2:07 PM"
        );
        assert_eq!(
            at("2026-03-05T00:07:00Z").strftime("%-I:%M %p").to_string(),
            "12:07 AM"
        );
        let precise: Timestamp = "2026-03-05T14:07:09.123456789Z".parse().unwrap();
        assert_eq!(
            precise.strftime("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
            "2026-03-05T14:07:09.123456"
        );
        assert_eq!(
            precise.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "2026-03-05T14:07:09Z"
        );
    }

    #[test]
    fn a_timestamp_falls_on_the_day_of_its_time_zone() {
        let tehran = TimeZone::fixed(Offset::from_seconds(3 * 3600 + 1800).unwrap());
        // 22:00 UTC on Jun 1 is 01:30 on Jun 2 in Tehran.
        let late: Timestamp = "2024-06-01T22:00:00Z".parse().unwrap();
        assert_eq!(day_in(late, &tehran), "2024-06-02".parse::<Date>().unwrap());
        assert_eq!(
            day_in(late, &TimeZone::UTC),
            "2024-06-01".parse::<Date>().unwrap()
        );
        // And west of UTC, the day before.
        let early: Timestamp = "2024-06-02T02:00:00Z".parse().unwrap();
        let new_york = TimeZone::fixed(Offset::from_seconds(-4 * 3600).unwrap());
        assert_eq!(
            day_in(early, &new_york),
            "2024-06-01".parse::<Date>().unwrap()
        );
    }

    /// A day whose midnight a clock change skips starts at its first time.
    #[test]
    fn a_skipped_midnight_starts_the_day_after_the_gap() {
        // Santiago moved its clocks from 00:00 to 01:00 on Sep 8, 2024. Its
        // rule as a POSIX string, so the test needs no zone database (CI's
        // container has none).
        let santiago = TimeZone::posix("<-04>4<-03>,M9.2.0/0,M4.1.0/0").unwrap();
        let day = "2024-09-08".parse::<Date>().unwrap();
        assert_eq!(
            start_of_day(day, &santiago).to_string(),
            "2024-09-08T04:00:00Z"
        );
        let tehran = TimeZone::fixed(Offset::from_seconds(3 * 3600 + 1800).unwrap());
        assert_eq!(
            start_of_day(day, &tehran).to_string(),
            "2024-09-07T20:30:00Z"
        );
    }
}
