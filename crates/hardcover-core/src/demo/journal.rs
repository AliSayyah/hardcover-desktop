//! The demo reader's reading journal: progress over the last two weeks on
//! the books being read, the reads started and finished that the library
//! records, a few ratings, a note, a quote, the shelf moves and the lists a
//! book joined. Every row is a number of days from today, at midday in the
//! clock's time zone (so it falls on that local day wherever the demo
//! runs, even 13 hours east of UTC), numbered in
//! the order it happened, as Hardcover's rows are. The text of the note and
//! the quote is invented. The journal is seeded once: the demo's writes
//! don't add to it.
//!
//! `ReadingJournal*` answer as Hardcover does: the reader's rows only (one
//! row of another user's is in the table, as on Hardcover), below `$before`,
//! with `action_at` in `[$since, $until)`, for `$book` and `$events` when
//! the document asks, newest first, at most `$limit`.

use jiff::{SignedDuration, Timestamp, ToSpan as _, ZonedDateTime};
use serde_json::{Value, json};

use super::Catalogue;

/// A `reading_journals` row.
pub(super) struct Row {
    id: i64,
    user: i64,
    at: Timestamp,
    event: &'static str,
    book: i64,
    edition: Option<i64>,
    entry: Option<&'static str>,
    metadata: Value,
}

/// The ids the demo gives journal rows.
const FIRST_ROW_ID: i64 = 70_000;

/// What happened, before ids and times: a day from today and the minutes
/// past local midday, so rows on one day keep their order.
struct Seed {
    day: i64,
    minute: i64,
    event: &'static str,
    book: i64,
    edition: Option<i64>,
    entry: Option<&'static str>,
    metadata: Value,
}

const HAIL_MARY: i64 = 427_578;
const WAY_OF_KINGS: i64 = 386_446;
const ATOMIC_HABITS: i64 = 428_023;
const CRUEL_PRINCE: i64 = 98_065;
const THE_MARTIAN: i64 = 292_354;
const EDUCATED: i64 = 44_186;
const LESSONS_IN_CHEMISTRY: i64 = 490_300;
const DUNE_MESSIAH: i64 = 427_393;
const DUNE: i64 = 312_460;
const MISTBORN: i64 = 369_692;

/// A progress update in pages, from `was` to `now` of `of`.
fn pages(read: i64, was: i64, now: i64, of: i64) -> Value {
    let percent = |p: i64| (p * 100 + of / 2) / of;
    json!({
        "pages_delta": now - was,
        "percent_delta": percent(now) - percent(was),
        "progress": percent(now),
        "progress_pages": now,
        "progress_pages_was": was,
        "progress_seconds": null,
        "progress_seconds_was": null,
        "progress_was": percent(was),
        "seconds_delta": 0,
        "user_book_read_id": read,
    })
}

/// A progress update in seconds of an audiobook, from `was` to `now` of
/// `of`.
fn seconds(read: i64, was: i64, now: i64, of: i64) -> Value {
    let percent = |s: i64| (s * 100 + of / 2) / of;
    json!({
        "pages_delta": 0,
        "percent_delta": percent(now) - percent(was),
        "progress": percent(now),
        "progress_pages": null,
        "progress_pages_was": null,
        "progress_seconds": now,
        "progress_seconds_was": was,
        "progress_was": percent(was),
        "seconds_delta": now - was,
        "user_book_read_id": read,
    })
}

fn seed(day: i64, minute: i64, event: &'static str, book: i64, metadata: Value) -> Seed {
    Seed {
        day,
        minute,
        event,
        book,
        edition: None,
        entry: None,
        metadata,
    }
}

fn list(id: i64, name: &str, slug: &str) -> Value {
    json!({ "list_id": id, "list_name": name, "slug": slug, "username": "demo_reader" })
}

fn seeds(catalogue: &Catalogue) -> Vec<Seed> {
    let list_of = |id: i64| {
        catalogue
            .lists
            .iter()
            .find(|l| l.id == id)
            .map_or_else(|| list(id, "", ""), |l| list(l.id, &l.name, &l.slug))
    };
    let (owned, sci_fi, club) = (list_of(601), list_of(602), list_of(603));
    let note = |day, minute, book, text| Seed {
        entry: Some(text),
        ..seed(day, minute, "note", book, json!({}))
    };
    let quote = |day, minute, book, text| Seed {
        entry: Some(text),
        ..seed(day, minute, "quote", book, json!({}))
    };
    let mut all = vec![
        // Older moments the library records.
        seed(-119, 0, "user_book_read_finished", MISTBORN, json!({})),
        seed(-119, 1, "rated", MISTBORN, json!({ "rating": "4.5" })),
        seed(-62, 0, "user_book_read_started", DUNE, json!({})),
        seed(-40, 0, "user_book_read_finished", DUNE, json!({})),
        seed(-40, 1, "rated", DUNE, json!({ "rating": "5.0" })),
        seed(-30, 0, "list_book", WAY_OF_KINGS, owned),
        seed(-18, 0, "user_book_read_started", THE_MARTIAN, json!({})),
        seed(-18, 1, "status_currently_reading", THE_MARTIAN, json!({})),
        // The last two weeks.
        Seed {
            edition: Some(30_858_044),
            ..seed(
                -14,
                0,
                "progress_updated",
                ATOMIC_HABITS,
                seconds(803, 5400, 6600, 20_117),
            )
        },
        seed(
            -13,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 152, 180, 476),
        ),
        seed(
            -12,
            0,
            "progress_updated",
            WAY_OF_KINGS,
            pages(802, 380, 395, 1007),
        ),
        Seed {
            edition: Some(30_858_044),
            ..seed(
                -12,
                1,
                "progress_updated",
                ATOMIC_HABITS,
                seconds(803, 6600, 7800, 20_117),
            )
        },
        seed(
            -12,
            2,
            "progress_updated",
            THE_MARTIAN,
            pages(823, 120, 300, 385),
        ),
        seed(
            -11,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 180, 214, 476),
        ),
        seed(-11, 1, "user_book_read_started", EDUCATED, json!({})),
        seed(-11, 2, "status_currently_reading", EDUCATED, json!({})),
        seed(-10, 0, "list_book", LESSONS_IN_CHEMISTRY, club),
        seed(
            -9,
            0,
            "progress_updated",
            WAY_OF_KINGS,
            pages(802, 395, 402, 1007),
        ),
        quote(
            -9,
            1,
            WAY_OF_KINGS,
            "Every storm passes, but the stone remembers where the water ran.",
        ),
        seed(
            -9,
            2,
            "progress_updated",
            THE_MARTIAN,
            pages(823, 300, 385, 385),
        ),
        seed(-9, 3, "user_book_read_finished", THE_MARTIAN, json!({})),
        seed(-9, 4, "status_read", THE_MARTIAN, json!({})),
        seed(
            -8,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 214, 251, 476),
        ),
        note(
            -8,
            1,
            HAIL_MARY,
            "The science in the early chapters is denser than I expected; the flashbacks help.",
        ),
        seed(-8, 2, "list_book", THE_MARTIAN, sci_fi),
        seed(
            -7,
            0,
            "progress_updated",
            EDUCATED,
            pages(827, 120, 210, 352),
        ),
        seed(-6, 0, "status_want_to_read", DUNE_MESSIAH, json!({})),
        seed(-6, 1, "user_book_read_started", CRUEL_PRINCE, json!({})),
        seed(-6, 2, "status_currently_reading", CRUEL_PRINCE, json!({})),
        seed(
            -5,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 251, 270, 476),
        ),
        seed(
            -4,
            0,
            "progress_updated",
            WAY_OF_KINGS,
            pages(802, 402, 418, 1007),
        ),
        seed(
            -4,
            1,
            "progress_updated",
            CRUEL_PRINCE,
            pages(804, 0, 40, 370),
        ),
        seed(
            -3,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 270, 288, 476),
        ),
        seed(
            -3,
            1,
            "progress_updated",
            EDUCATED,
            pages(827, 210, 330, 352),
        ),
        seed(
            -2,
            0,
            "progress_updated",
            CRUEL_PRINCE,
            pages(804, 40, 71, 370),
        ),
        seed(
            -1,
            0,
            "progress_updated",
            HAIL_MARY,
            pages(801, 288, 312, 476),
        ),
        seed(
            0,
            0,
            "progress_updated",
            CRUEL_PRINCE,
            pages(804, 71, 96, 370),
        ),
        seed(
            0,
            1,
            "progress_updated",
            EDUCATED,
            pages(827, 330, 352, 352),
        ),
        seed(0, 2, "user_book_read_finished", EDUCATED, json!({})),
        seed(0, 3, "status_read", EDUCATED, json!({})),
    ];
    for s in &mut all {
        if s.edition.is_none() {
            s.edition = catalogue
                .library
                .iter()
                .find(|e| e.book == s.book)
                .and_then(|e| e.edition);
        }
    }
    all
}

/// The journal as of `now` (its day and time zone), with one row of
/// another reader's among it.
pub(super) fn seed_journal(catalogue: &Catalogue, now: &ZonedDateTime) -> Vec<Row> {
    let today = now.date();
    let zone = now.time_zone();
    let mut seeds = seeds(catalogue);
    seeds.sort_by_key(|s| (s.day, s.minute));
    let mut rows: Vec<Row> = seeds
        .into_iter()
        .map(|s| Row {
            id: 0,
            user: catalogue.user.id,
            at: (today + s.day.days())
                .at(12, 0, 0, 0)
                .to_zoned_datetime(zone.clone())
                .expect("midday at a fixed offset")
                .timestamp()
                + SignedDuration::from_mins(s.minute),
            event: s.event,
            book: s.book,
            edition: s.edition,
            entry: s.entry,
            metadata: s.metadata,
        })
        .collect();
    // Someone else's update, which only an unfiltered read would return.
    let theirs = rows.len() / 2;
    rows.insert(
        theirs,
        Row {
            id: 0,
            user: catalogue.user.id + 1,
            at: rows[theirs].at,
            event: "progress_updated",
            book: DUNE,
            edition: None,
            entry: None,
            metadata: pages(9_999, 10, 60, 528),
        },
    );
    for (n, row) in (FIRST_ROW_ID..).zip(rows.iter_mut()) {
        row.id = n;
    }
    rows
}

/// `ReadingJournal*`: the rows the variables ask for, newest first.
pub(super) fn page(rows: &[Row], catalogue: &Catalogue, vars: &Value) -> Value {
    let int = |name: &str| vars[name].as_i64();
    let time = |name: &str| {
        vars[name]
            .as_str()
            .and_then(|s| s.parse::<Timestamp>().ok())
    };
    let (Some(me), Some(before), Some(since), Some(until)) =
        (int("me"), int("before"), time("since"), time("until"))
    else {
        return json!({ "reading_journals": [] });
    };
    let book = int("book");
    let events: Option<Vec<&str>> = vars["events"]
        .as_array()
        .map(|e| e.iter().filter_map(Value::as_str).collect());
    let limit = int("limit")
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let mut matching: Vec<&Row> = rows
        .iter()
        .filter(|r| r.user == me && r.id < before && r.at >= since && r.at < until)
        .filter(|r| book.is_none_or(|b| r.book == b))
        .filter(|r| events.as_ref().is_none_or(|e| e.contains(&r.event)))
        .collect();
    matching.sort_by_key(|r| std::cmp::Reverse(r.id));
    let page: Vec<Value> = matching
        .into_iter()
        .take(limit)
        .map(|r| {
            json!({
                "id": r.id,
                "user_id": r.user,
                "action_at": r.at.display_with_offset(jiff::tz::Offset::UTC).to_string(),
                "journal_date": null,
                "event": r.event,
                "entry": r.entry,
                "book_id": r.book,
                "edition_id": r.edition,
                "metadata": r.metadata,
                "book": catalogue.book(r.book).map(|b| json!({ "title": b.title })),
            })
        })
        .collect();
    json!({ "reading_journals": page })
}
