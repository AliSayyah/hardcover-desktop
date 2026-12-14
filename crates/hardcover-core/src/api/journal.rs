//! The reader's reading journal (`reading_journals`, `read:journal`): what
//! Hardcover logged as they read, newest first.
//!
//! Hardcover returns other users' journal rows to a plain read, so every
//! document filters `user_id: {_eq: $me}` (a test checks each one), and a
//! row of anyone else's that came back all the same is dropped and counted.
//!
//! Rows are read leniently: the events and their `metadata` aren't
//! documented, so an unknown event keeps its raw name, a metadata field of
//! another shape reads as missing, and a row without an id or a time is
//! skipped and counted, never failing its page.

use serde::Deserialize;
use serde_json::{Value, json};

use super::model::{BookId, Date, EditionId, ReadingStatus, Timestamp, UserId};
use super::wire::{as_f64, as_i64, parse_date, parse_timestamp};
use super::{Client, QUERY_TIMEOUT, queries};
use crate::Result;

/// Rows per request: Hardcover returns at most 100.
pub const JOURNAL_PAGE_SIZE: usize = 100;

/// Requests one [`Client::reading_journal`] call sends at most.
pub const JOURNAL_PAGES_PER_CALL: usize = 5;

/// The earliest and latest times a range without a bound reaches: every
/// document takes both, since Hasura's handling of a null bound isn't
/// something to rely on.
const EARLIEST: &str = "1970-01-01T00:00:00Z";
// A day before the last one, which a `jiff::Timestamp` can't reach.
const LATEST: &str = "9999-12-30T00:00:00Z";
/// The id a first page reads below: above any row's, and exact as a JSON
/// number (2^53 - 1).
const ABOVE_EVERY_ID: i64 = 9_007_199_254_740_991;

/// What a journal row records, as the assistants' tools name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JournalKind {
    Progress,
    /// A read started.
    Started,
    /// A read finished.
    Finished,
    /// The book moved to a shelf.
    Status,
    Rated,
    Notes,
    Quotes,
    /// The book was put on a list.
    Lists,
}

impl JournalKind {
    pub const ALL: [Self; 8] = [
        Self::Progress,
        Self::Started,
        Self::Finished,
        Self::Status,
        Self::Rated,
        Self::Notes,
        Self::Quotes,
        Self::Lists,
    ];

    /// The kind's name in the assistants' protocol.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Progress => "progress",
            Self::Started => "started",
            Self::Finished => "finished",
            Self::Status => "status",
            Self::Rated => "rated",
            Self::Notes => "notes",
            Self::Quotes => "quotes",
            Self::Lists => "lists",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Hardcover's event names for the kind. The status events past Want to
    /// Read and the note and quote events weren't seen live.
    #[must_use]
    pub const fn events(self) -> &'static [&'static str] {
        match self {
            Self::Progress => &["progress_updated"],
            Self::Started => &["user_book_read_started"],
            Self::Finished => &["user_book_read_finished"],
            Self::Status => &[
                "status_want_to_read",
                "status_currently_reading",
                "status_read",
                "status_paused",
                "status_did_not_finish",
                "status_ignored",
            ],
            Self::Rated => &["rated"],
            Self::Notes => &["note"],
            Self::Quotes => &["quote"],
            Self::Lists => &["list_book"],
        }
    }

    /// The kind of Hardcover's event `event`, if it is a known one.
    #[must_use]
    pub fn of_event(event: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.events().contains(&event))
    }
}

/// The shelf a `status_*` event moved the book to.
fn status_of_event(event: &str) -> Option<ReadingStatus> {
    Some(match event {
        "status_want_to_read" => ReadingStatus::WantToRead,
        "status_currently_reading" => ReadingStatus::CurrentlyReading,
        "status_read" => ReadingStatus::Read,
        "status_paused" => ReadingStatus::Paused,
        "status_did_not_finish" => ReadingStatus::DidNotFinish,
        "status_ignored" => ReadingStatus::Ignored,
        _ => return None,
    })
}

/// Which rows a journal read asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalFilter {
    pub book: Option<BookId>,
    /// From this time on (inclusive).
    pub since: Option<Timestamp>,
    /// Before this time (exclusive).
    pub until: Option<Timestamp>,
    /// Only these kinds; empty for every row, unknown events included.
    pub kinds: Vec<JournalKind>,
}

/// A progress event's facts (`metadata`): where the read stood before and
/// after, in pages or seconds, and the change.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct JournalProgress {
    pub pages: Option<i64>,
    pub pages_was: Option<i64>,
    pub pages_delta: Option<i64>,
    pub seconds: Option<i64>,
    pub seconds_was: Option<i64>,
    pub seconds_delta: Option<i64>,
    pub percent: Option<f64>,
    pub percent_was: Option<f64>,
    pub percent_delta: Option<f64>,
    /// The read the progress was written to.
    pub read_id: Option<i64>,
}

impl JournalProgress {
    fn from_metadata(m: &Value) -> Self {
        let int = |name: &str| m.get(name).and_then(as_i64);
        let float = |name: &str| m.get(name).and_then(as_f64);
        Self {
            pages: int("progress_pages"),
            pages_was: int("progress_pages_was"),
            pages_delta: int("pages_delta"),
            seconds: int("progress_seconds"),
            seconds_was: int("progress_seconds_was"),
            seconds_delta: int("seconds_delta"),
            percent: float("progress"),
            percent_was: float("progress_was"),
            percent_delta: float("percent_delta"),
            read_id: int("user_book_read_id"),
        }
    }

    /// Pages read by this update (negative when it went back): the change
    /// Hardcover recorded, else worked out from before and after.
    #[must_use]
    pub fn pages_read(&self) -> Option<i64> {
        self.pages_delta
            .or_else(|| Some(self.pages? - self.pages_was.unwrap_or(0)))
    }

    /// Seconds listened by this update, as [`Self::pages_read`].
    #[must_use]
    pub fn seconds_listened(&self) -> Option<i64> {
        self.seconds_delta
            .filter(|_| self.seconds.is_some() || self.seconds_was.is_some())
            .or_else(|| Some(self.seconds? - self.seconds_was.unwrap_or(0)))
    }

    /// True if the update counted time (an audiobook) rather than pages.
    #[must_use]
    pub fn is_time(&self) -> bool {
        self.seconds.is_some() && self.pages.is_none()
    }
}

/// The list a `list_book` event put the book on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct JournalList {
    pub id: Option<i64>,
    pub name: Option<String>,
}

/// One row of the reading journal.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct JournalEntry {
    pub id: i64,
    /// When it happened (`action_at`, UTC).
    pub at: Timestamp,
    /// The day it is dated, when Hardcover dates it apart from `at`.
    pub journal_date: Option<Date>,
    /// Hardcover's event name, as sent ("" when it sent none).
    pub event: String,
    /// The event's kind, if it is a known one.
    pub kind: Option<JournalKind>,
    pub book: Option<BookId>,
    pub title: Option<String>,
    pub edition: Option<EditionId>,
    /// A note's or quote's text (`entry`): the reader's own words.
    pub text: Option<String>,
    pub progress: Option<JournalProgress>,
    /// A `rated` event's rating, 0.5 to 5.
    pub rating: Option<f64>,
    pub list: Option<JournalList>,
    /// The shelf a status event moved the book to.
    pub status: Option<ReadingStatus>,
}

impl JournalEntry {
    /// A `reading_journals` row as Hardcover sends it, or `None` if it has
    /// no id or time. Whose row it is isn't checked here.
    #[must_use]
    pub fn from_row(row: &Value) -> Option<Self> {
        let id = row.get("id").and_then(as_i64)?;
        let at = row
            .get("action_at")
            .and_then(Value::as_str)
            .and_then(parse_timestamp)?;
        let text_of = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let event = text_of(row.get("event")).unwrap_or_default();
        let kind = JournalKind::of_event(&event);
        let metadata = row.get("metadata").filter(|m| m.is_object());
        let progress = match (kind, metadata) {
            (Some(JournalKind::Progress), Some(m)) => Some(JournalProgress::from_metadata(m)),
            _ => None,
        };
        let rating = match (kind, metadata) {
            (Some(JournalKind::Rated), Some(m)) => m
                .get("rating")
                .and_then(as_f64)
                .filter(|r| (0.25..=5.0).contains(r)),
            _ => None,
        };
        let list = match (kind, metadata) {
            (Some(JournalKind::Lists), Some(m)) => Some(JournalList {
                id: m.get("list_id").and_then(as_i64),
                name: text_of(m.get("list_name")),
            }),
            _ => None,
        };
        Some(Self {
            id,
            at,
            journal_date: row
                .get("journal_date")
                .and_then(Value::as_str)
                .and_then(parse_date),
            status: status_of_event(&event),
            kind,
            event,
            book: row
                .get("book_id")
                .and_then(as_i64)
                .filter(|id| *id > 0)
                .map(BookId::new),
            title: text_of(row.get("book").and_then(|b| b.get("title"))),
            edition: row
                .get("edition_id")
                .and_then(as_i64)
                .filter(|id| *id > 0)
                .map(EditionId::new),
            text: text_of(row.get("entry")),
            progress,
            rating,
            list,
        })
    }

    /// The kind's name, or the raw event's for an unknown one.
    #[must_use]
    pub fn kind_name(&self) -> &str {
        match self.kind {
            Some(kind) => kind.name(),
            None => &self.event,
        }
    }
}

/// What one [`Client::reading_journal`] call read.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct JournalRead {
    /// Newest first.
    pub entries: Vec<JournalEntry>,
    /// Where the next call goes on from (the id to read below), when there
    /// may be more.
    pub next: Option<i64>,
    /// Rows that couldn't be read.
    pub skipped: usize,
    /// Rows of another user's that came back despite the filter, dropped.
    pub others: usize,
}

/// The document for `filter`, and its variables besides the paging ones.
fn document(filter: &JournalFilter) -> (&'static str, &'static str, Value) {
    let events: Vec<&str> = filter
        .kinds
        .iter()
        .flat_map(|k| k.events().iter().copied())
        .collect();
    match (filter.book, events.is_empty()) {
        (None, true) => ("ReadingJournal", queries::READING_JOURNAL, json!({})),
        (Some(book), true) => (
            "ReadingJournalForBook",
            queries::READING_JOURNAL_FOR_BOOK,
            json!({ "book": book.get() }),
        ),
        (None, false) => (
            "ReadingJournalOfKinds",
            queries::READING_JOURNAL_OF_KINDS,
            json!({ "events": events }),
        ),
        (Some(book), false) => (
            "ReadingJournalForBookOfKinds",
            queries::READING_JOURNAL_FOR_BOOK_OF_KINDS,
            json!({ "book": book.get(), "events": events }),
        ),
    }
}

impl Client {
    /// Up to `want` of user `me`'s journal rows that `filter` asks for,
    /// newest first, reading below row `before` (a previous call's
    /// [`JournalRead::next`]; `None` from the newest). Keyset-paged by id,
    /// [`JOURNAL_PAGE_SIZE`] rows a request at most, one row more than is
    /// still wanted so a full answer shows whether there is more; stops on
    /// an empty page (the end), after [`JOURNAL_PAGES_PER_CALL`] requests,
    /// or when `go_on` says to stop (the call was cancelled). Needs
    /// `read:journal`.
    ///
    /// # Errors
    ///
    /// Returns an error if a page cannot be fetched or its envelope decoded.
    pub fn reading_journal(
        &self,
        me: UserId,
        filter: &JournalFilter,
        before: Option<i64>,
        want: usize,
        go_on: impl Fn() -> bool,
    ) -> Result<JournalRead> {
        #[derive(Deserialize)]
        struct Data {
            reading_journals: Vec<Value>,
        }
        let (op, doc, extra) = document(filter);
        let ts =
            |t: Option<Timestamp>, or: &str| t.map_or_else(|| or.to_owned(), |t| t.to_string());
        let mut read = JournalRead::default();
        let mut below = before.unwrap_or(ABOVE_EVERY_ID);
        let want = want.max(1);
        for _ in 0..JOURNAL_PAGES_PER_CALL {
            if !go_on() {
                read.next = Some(below);
                return Ok(read);
            }
            let ask = (want - read.entries.len() + 1).min(JOURNAL_PAGE_SIZE);
            let mut vars = json!({
                "me": me.get(),
                "before": below,
                "since": ts(filter.since, EARLIEST),
                "until": ts(filter.until, LATEST),
                "limit": ask,
            });
            if let (Some(vars), Value::Object(extra)) = (vars.as_object_mut(), &extra) {
                vars.extend(extra.clone());
            }
            let data: Data = self.query(op, doc, vars, QUERY_TIMEOUT)?;
            if data.reading_journals.is_empty() {
                return Ok(read);
            }
            let lowest = data
                .reading_journals
                .iter()
                .filter_map(|r| r.get("id").and_then(as_i64))
                .min();
            for row in &data.reading_journals {
                // A row that doesn't say whose it is can't be shown either.
                match row.get("user_id").and_then(as_i64) {
                    Some(user) if user == me.get() => {}
                    Some(_) => {
                        read.others += 1;
                        continue;
                    }
                    None => {
                        read.skipped += 1;
                        continue;
                    }
                }
                match JournalEntry::from_row(row) {
                    Some(entry) => read.entries.push(entry),
                    None => read.skipped += 1,
                }
            }
            if read.entries.len() > want {
                read.entries.truncate(want);
                read.next = read.entries.last().map(|e| e.id);
                return Ok(read);
            }
            match lowest {
                // No progress: the same rows would come back forever.
                Some(lowest) if lowest < below => below = lowest,
                _ => {
                    read.next = None;
                    return Ok(read);
                }
            }
        }
        read.next = Some(below);
        Ok(read)
    }
}
