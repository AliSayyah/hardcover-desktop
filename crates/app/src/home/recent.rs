//! The reader's progress updates of the last [`WINDOW_DAYS`] days, from the
//! reading journal, for the pace Home and the book page show: how many pages
//! a read moved in that window, and the last day it moved. Pure, so it can
//! be tested; [`super::recent_model`] fetches it.

use hardcover_core::{
    BookId, Date, EditionId, JournalEntry, JournalRead, LibraryEntry, ReadId, ReadSession,
    Timestamp,
};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

/// The days a pace looks back over, today included: long enough to smooth
/// a day off, short enough that a book set aside slows down within days.
pub const WINDOW_DAYS: u32 = 14;

/// The first day of the window ending `today`.
pub fn window_start(today: Date) -> Date {
    hardcover_core::time::add_days(today, -i64::from(WINDOW_DAYS - 1)).unwrap_or(today)
}

/// Progress updates from day `since` on, as fetched on day `fetched`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentProgress {
    /// The first day every update is known from.
    pub since: Date,
    /// The day they were fetched: a later update isn't among them.
    pub fetched: Date,
    /// Oldest first.
    pub updates: Vec<Update>,
}

/// One progress update of a read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Update {
    pub at: Timestamp,
    /// The day it was made, on this computer.
    pub day: Date,
    pub book: Option<BookId>,
    pub read: Option<ReadId>,
    pub edition: Option<EditionId>,
    /// Where the read stood before, in pages; `None` in time (an audiobook),
    /// or for a first update, which starts from nothing.
    pub pages_was: Option<i64>,
    /// Where it stood before, a percentage 0..=100.
    pub percent_was: Option<f64>,
    /// The update counted time, not pages.
    pub in_time: bool,
}

/// What [`RecentProgress::of_read`] found for one read in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadWindow<'a> {
    /// Its first update in the window: where the read stood before it is
    /// where it stood when the window began.
    pub first: &'a Update,
    /// The last day it was updated in the window.
    pub last_update: Date,
}

impl ReadWindow<'_> {
    /// The page `read` stood at when the window began, in an edition of
    /// `total` pages.
    pub fn start_page(&self, read: &ReadSession, total: u32) -> f64 {
        let first = self.first;
        let same_edition = match (first.edition, read.edition_id) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        if !first.in_time && same_edition {
            first.pages_was.unwrap_or(0) as f64
        } else {
            // The edition changed (or the read was in time): its place then
            // is only known as a share of the book.
            first.percent_was.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0 * f64::from(total)
        }
    }
}

impl RecentProgress {
    /// The progress rows of `read`, a journal read from the start of day
    /// `since` here (in `zone`) on `fetched`. A read that stopped short
    /// (more rows than a call reads) is known only from the day after its
    /// oldest row.
    pub fn from_journal(read: &JournalRead, since: Date, fetched: Date, zone: &TimeZone) -> Self {
        let mut updates: Vec<Update> = read
            .entries
            .iter()
            .filter_map(|e| Update::from_entry(e, zone))
            .collect();
        updates.sort_by_key(|u| u.at);
        let since = match (read.next, updates.first()) {
            (Some(_), Some(oldest)) => hardcover_core::time::day_after(oldest.day)
                .unwrap_or(oldest.day)
                .max(since),
            _ => since,
        };
        updates.retain(|u| u.day >= since);
        Self {
            since,
            fetched,
            updates,
        }
    }

    /// `entry`'s `read` in the window from `from`: its first update there
    /// and the last day it moved. `None` when that isn't known: the updates
    /// don't reach back to `from`, or none of the read's are here and later
    /// ones may have come since they were fetched. `Some(None)`: the read
    /// didn't move.
    pub fn of_read(
        &self,
        entry: &LibraryEntry,
        read: &ReadSession,
        from: Date,
        today: Date,
    ) -> Option<Option<ReadWindow<'_>>> {
        if from < self.since {
            return None;
        }
        let book = entry.book.id;
        let started = read.started_at;
        let ours = |u: &&Update| {
            u.day >= from
                && match u.read {
                    Some(id) => id == read.id,
                    // An update that doesn't name its read counts for the
                    // book's open read once it has started.
                    None => u.book == Some(book) && started.is_none_or(|s| u.day >= s),
                }
        };
        let mut rows = self.updates.iter().filter(ours);
        let Some(first) = rows.next() else {
            // Nothing since they were fetched; something may have come later.
            return (self.fetched >= today).then_some(None);
        };
        let last_update = rows.next_back().unwrap_or(first).day;
        Some(Some(ReadWindow { first, last_update }))
    }
}

impl Update {
    fn from_entry(entry: &JournalEntry, zone: &TimeZone) -> Option<Self> {
        let progress = entry.progress.as_ref()?;
        let in_time = progress.is_time();
        Some(Self {
            at: entry.at,
            day: crate::dates::day_in(entry.at, zone),
            book: entry.book,
            read: progress.read_id.map(ReadId::new),
            edition: entry.edition,
            pages_was: if in_time { None } else { progress.pages_was },
            percent_was: progress.percent_was,
            in_time,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: i64, at: &str, book: i64, metadata: serde_json::Value) -> JournalEntry {
        JournalEntry::from_row(&json!({
            "id": id,
            "action_at": at,
            "event": "progress_updated",
            "book_id": book,
            "edition_id": 7,
            "metadata": metadata,
        }))
        .unwrap()
    }

    fn day(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn updates_are_read_oldest_first_on_this_computers_days() {
        let mut read = JournalRead::default();
        read.entries = vec![
            // 22:00 UTC is the next day in Tehran.
            row(
                2,
                "2026-11-20T22:00:00Z",
                1,
                json!({"progress_pages": 90, "progress_pages_was": 40, "user_book_read_id": 5}),
            ),
            row(
                1,
                "2026-11-19T08:00:00Z",
                1,
                json!({"progress_seconds": 600, "progress_was": 12.5}),
            ),
        ];
        let tehran = TimeZone::fixed(jiff::tz::Offset::from_seconds(3 * 3600 + 1800).unwrap());
        let recent =
            RecentProgress::from_journal(&read, day("2026-11-17"), day("2026-11-30"), &tehran);
        assert_eq!(recent.since, day("2026-11-17"));
        let [audio, pages] = recent.updates.as_slice() else {
            panic!("{recent:?}");
        };
        assert!(audio.in_time);
        assert_eq!(audio.pages_was, None);
        assert_eq!(audio.percent_was, Some(12.5));
        assert_eq!(pages.day, day("2026-11-21"));
        assert_eq!(pages.read, Some(ReadId::new(5)));
        assert_eq!(pages.edition, Some(EditionId::new(7)));
        assert_eq!(pages.pages_was, Some(40));
    }

    #[test]
    fn a_journal_read_cut_short_is_known_only_after_its_oldest_day() {
        let mut read = JournalRead::default();
        read.entries = vec![
            row(3, "2026-11-25T08:00:00Z", 1, json!({"progress_pages": 90})),
            row(2, "2026-11-22T20:00:00Z", 1, json!({"progress_pages": 60})),
            row(1, "2026-11-22T08:00:00Z", 1, json!({"progress_pages": 30})),
        ];
        read.next = Some(1);
        let recent = RecentProgress::from_journal(
            &read,
            day("2026-11-17"),
            day("2026-11-30"),
            &TimeZone::UTC,
        );
        // Nov 22 may have had earlier rows than the ones read.
        assert_eq!(recent.since, day("2026-11-23"));
        assert_eq!(recent.updates.len(), 1);
    }
}
