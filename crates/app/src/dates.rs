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

use chrono::{DateTime, Local, TimeZone, Utc};
use hardcover_core::{Date, Timestamp};

/// Today on this computer.
pub fn today() -> Date {
    Local::now().date_naive()
}

/// Now on this computer, for times of day and relative times.
pub fn now() -> DateTime<Local> {
    Local::now()
}

/// The day `at` falls on in this computer's time zone.
pub fn local_day(at: Timestamp) -> Date {
    day_in(at, &Local)
}

/// When `day` starts in `zone`, in UTC. A midnight a clock change skips
/// counts from the first time that day has.
pub fn start_of_day<Tz: TimeZone>(day: Date, zone: &Tz) -> Timestamp {
    let midnight = day.and_hms_opt(0, 0, 0).expect("midnight exists");
    zone.from_local_datetime(&midnight)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(midnight + chrono::Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| midnight.and_utc(), |t| t.to_utc())
}

/// The day `at` falls on in `zone`.
pub fn day_in<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> Date {
    at.with_timezone(zone).date_naive()
}

/// A day as the kit's date pickers hold it.
pub fn picker_date(day: Option<Date>) -> gpui_kit::component::calendar::Date {
    gpui_kit::component::calendar::Date::Single(day.and_then(|day| {
        use chrono::Datelike as _;
        let year = i16::try_from(day.year()).ok()?;
        // Months and days are 1-based and in range for any chrono date.
        jiff::civil::Date::new(year, day.month() as i8, day.day() as i8).ok()
    }))
}

/// The day a date picker holds, or its range starts on.
pub fn picked(date: gpui_kit::component::calendar::Date) -> Option<Date> {
    let day = date.start()?;
    Date::from_ymd_opt(
        i32::from(day.year()),
        u32::try_from(day.month()).ok()?,
        u32::try_from(day.day()).ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn a_timestamp_falls_on_the_day_of_its_time_zone() {
        let tehran = FixedOffset::east_opt(3 * 3600 + 1800).unwrap();
        // 22:00 UTC on Jun 1 is 01:30 on Jun 2 in Tehran.
        let late: Timestamp = "2024-06-01T22:00:00Z".parse().unwrap();
        assert_eq!(day_in(late, &tehran), "2024-06-02".parse::<Date>().unwrap());
        assert_eq!(day_in(late, &Utc), "2024-06-01".parse::<Date>().unwrap());
        // And west of UTC, the day before.
        let early: Timestamp = "2024-06-02T02:00:00Z".parse().unwrap();
        let new_york = FixedOffset::west_opt(4 * 3600).unwrap();
        assert_eq!(
            day_in(early, &new_york),
            "2024-06-01".parse::<Date>().unwrap()
        );
    }
}
