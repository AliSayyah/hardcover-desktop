//! `reading_log` and `search_notes`: the reader's own record.
//!
//! `reading_log` reads Hardcover's reading journal per call, at background
//! priority (`Client::reading_journal`): the app has no journal view, so no
//! model keeps it, and a call wants the rows as they are now. The days are
//! this computer's ([`crate::dates`]): a range's bounds are local midnights,
//! and each row and `daily` count fall on the local day of their time.
//!
//! `search_notes` searches the library's notes and the reader's reviews on
//! this computer, with the matching library search uses ([`crate::text`]).
//! The reviews are the library model's (`LibraryModel::request_all_reviews`,
//! one request per 100 reviews), so the book view and `library_entry` reuse
//! them; a call answers at once from the copies held and waits only for
//! reviews never fetched.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::time::Instant;

use chrono::{Local, TimeZone};
use gpui_kit::{App, Task};
use hardcover_core::auth::scopes::READ_JOURNAL;
use hardcover_core::mcp::catalogue::{
    ReadingLogQuery, SearchNotesQuery, encode_cursor, encode_log_cursor, status_name,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{Date, JournalEntry, JournalFilter, JournalRead, LibraryEntry, Timestamp};
use serde_json::{Map, Value, json};

use super::reads::{fenced, more_line};
use super::shape::{put, title_by};
use super::wait::{Watch, slow};
use super::{
    CallContext, invalid, library_model, loaded_library, not_signed_in, ready, session_for, tool,
};
use crate::dates::day_in;
use crate::format::status_label;
use crate::library::model::SyncStatus;
use crate::resource::Demand;
use crate::session::SessionScope;
use crate::text::{indexed_words, search_words};

// ----- reading_log -----

/// `reading_log`: the reader's journal rows the call asks for.
pub fn reading_log(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let query = ReadingLogQuery::parse(&args).map_err(invalid)?;
        let session = session_for(tool("reading_log"), cx)?;
        // The account, once the sync verified it, else `me()` tells: the
        // journal must be read for the signed-in user only.
        let me = library_model(cx)
            .ok()
            .and_then(|m| m.read(cx).verified_user_id());
        Ok((query, session, me))
    })();
    let (query, session, me) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let filter = filter_for(&query, &Local);
    let (before, want) = (query.before, query.limit);
    let (cancelled, deadline) = (context.cancelled.clone(), context.deadline);
    let fetch = session.background(move |client| {
        let me = match me {
            Some(me) => me,
            None => client.me()?.id,
        };
        client.reading_journal(me, &filter, before, want, || {
            !cancelled.load(Ordering::Acquire) && Instant::now() < deadline
        })
    });
    cx.spawn(async move |cx| match fetch.await {
        None => Err(not_signed_in()),
        Some(Err(e)) => {
            Err(CallError::failed(cx.update(|cx| {
                session.error_message(&e, Some(READ_JOURNAL), cx)
            })))
        }
        Some(Ok(read)) => Ok(log_output(&query, &read, &Local)),
    })
}

/// The journal filter of `query`, its days as `zone`'s: from the start of
/// `since` to the start of the day after `until`.
pub fn filter_for<Tz: TimeZone>(query: &ReadingLogQuery, zone: &Tz) -> JournalFilter {
    JournalFilter {
        book: query.book,
        since: query.since.map(|d| start_of_day(d, zone)),
        until: query
            .until
            .and_then(|d| d.succ_opt())
            .map(|d| start_of_day(d, zone)),
        kinds: query.kinds.clone(),
    }
}

/// When `day` starts in `zone`, in UTC. A midnight a clock change skips
/// counts from the first time that day has.
fn start_of_day<Tz: TimeZone>(day: Date, zone: &Tz) -> Timestamp {
    let midnight = day.and_hms_opt(0, 0, 0).expect("midnight exists");
    zone.from_local_datetime(&midnight)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(midnight + chrono::Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| midnight.and_utc(), |t| t.to_utc())
}

/// Pages read and seconds listened on one day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayTotals {
    pub pages: i64,
    pub seconds: i64,
}

impl DayTotals {
    pub fn minutes(self) -> i64 {
        (self.seconds + 30).div_euclid(60)
    }
}

/// The progress rows of `entries` added up per day of `zone`, newest day
/// first: each update's change, a correction counting against its day, and
/// a day never below nothing.
pub fn daily<Tz: TimeZone>(entries: &[JournalEntry], zone: &Tz) -> Vec<(Date, DayTotals)> {
    let mut days: BTreeMap<Date, DayTotals> = BTreeMap::new();
    for entry in entries {
        let Some(progress) = &entry.progress else {
            continue;
        };
        let day = days.entry(day_in(entry.at, zone)).or_default();
        // Both, whatever the row's unit: an audiobook row may carry pages
        // of 0 rather than none, and a page row a seconds change of 0.
        day.pages += progress.pages_read().unwrap_or(0);
        day.seconds += progress.seconds_listened().unwrap_or(0);
    }
    days.into_iter()
        .rev()
        .map(|(date, t)| {
            (
                date,
                DayTotals {
                    pages: t.pages.max(0),
                    seconds: t.seconds.max(0),
                },
            )
        })
        .collect()
}

/// What `reading_log` says of `read`, its days as `zone`'s.
pub fn log_output<Tz: TimeZone>(
    query: &ReadingLogQuery,
    read: &JournalRead,
    zone: &Tz,
) -> ToolOutput {
    let mut structured = Map::new();
    structured.insert(
        "entries".into(),
        Value::Array(read.entries.iter().map(|e| log_row(e, zone)).collect()),
    );
    let next = read.next.map(encode_log_cursor);
    let days = daily(&read.entries, zone);
    // A row that couldn't be read may have been progress.
    let complete = query.before.is_none() && read.next.is_none() && read.skipped == 0;
    if read.entries.iter().any(|e| e.progress.is_some()) {
        let pages: i64 = days.iter().map(|(_, t)| t.pages).sum();
        let minutes: i64 = days.iter().map(|(_, t)| t.minutes()).sum();
        structured.insert(
            "daily".into(),
            json!({
                "days": days.iter().map(|(date, t)| json!({
                    "date": date.to_string(),
                    "pages": t.pages,
                    "minutes": t.minutes(),
                })).collect::<Vec<_>>(),
                "pages": pages,
                "minutes": minutes,
                "complete": complete,
            }),
        );
    }
    put(&mut structured, "next_cursor", next.clone());
    if read.skipped > 0 {
        structured.insert("skipped".into(), json!(read.skipped));
    }

    let count = read.entries.len();
    let mut text = format!(
        "{count} {} from your reading journal",
        if count == 1 { "row" } else { "rows" }
    );
    if let Some(book) = query.book {
        text.push_str(&format!(" for book {book}"));
    }
    match (query.since, query.until) {
        (Some(s), Some(u)) => text.push_str(&format!(" from {s} to {u}")),
        (Some(s), None) => text.push_str(&format!(" since {s}")),
        (None, Some(u)) => text.push_str(&format!(" up to {u}")),
        (None, None) => {}
    }
    if !query.kinds.is_empty() {
        let kinds: Vec<&str> = query.kinds.iter().map(|k| k.name()).collect();
        text.push_str(&format!(" ({})", kinds.join(", ")));
    }
    text.push_str(if count == 0 { "." } else { ", newest first:" });
    for entry in &read.entries {
        text.push('\n');
        text.push_str(&log_line(entry, zone));
    }
    if structured.contains_key("daily") {
        let pages: i64 = days.iter().map(|(_, t)| t.pages).sum();
        let minutes: i64 = days.iter().map(|(_, t)| t.minutes()).sum();
        text.push_str(&format!(
            "\nPer day{}:",
            if complete { "" } else { " (these rows only)" }
        ));
        for (date, t) in &days {
            text.push_str(&format!("\n- {date}: {}", amount(t.pages, t.minutes())));
        }
        text.push_str(&format!("\nIn all: {}.", amount(pages, minutes)));
    }
    if read.skipped > 0 {
        text.push_str(&format!(
            "\n{} more {} couldn't be read.",
            read.skipped,
            if read.skipped == 1 { "row" } else { "rows" }
        ));
    }
    text.push_str(&more_line(next.as_ref()));
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

/// "24 pages and 35 minutes listened".
fn amount(pages: i64, minutes: i64) -> String {
    let pages = format!("{pages} {}", if pages == 1 { "page" } else { "pages" });
    if minutes > 0 {
        format!("{pages} and {minutes} minutes listened")
    } else {
        pages
    }
}

fn log_row<Tz: TimeZone>(entry: &JournalEntry, zone: &Tz) -> Value {
    let mut map = Map::new();
    map.insert("journal_id".into(), json!(entry.id));
    map.insert("date".into(), json!(day_in(entry.at, zone).to_string()));
    map.insert("at".into(), json!(super::shape::timestamp(entry.at)));
    map.insert("kind".into(), json!(entry.kind_name()));
    put(&mut map, "book_id", entry.book.map(|b| b.get()));
    put(&mut map, "title", entry.title.clone());
    put(&mut map, "edition_id", entry.edition.map(|e| e.get()));
    put(&mut map, "status", entry.status.map(status_name));
    if let Some(p) = &entry.progress {
        let mut progress = Map::new();
        let (from, to, change) = if p.is_time() {
            progress.insert("unit".into(), json!("seconds"));
            (p.seconds_was, p.seconds, p.seconds_listened())
        } else {
            progress.insert("unit".into(), json!("pages"));
            (p.pages_was, p.pages, p.pages_read())
        };
        put(&mut progress, "from", from);
        put(&mut progress, "to", to);
        put(&mut progress, "change", change);
        put(&mut progress, "percent", p.percent.map(one_place));
        put(
            &mut progress,
            "percent_change",
            p.percent_delta.map(one_place),
        );
        map.insert("progress".into(), Value::Object(progress));
    }
    put(&mut map, "rating", entry.rating);
    if let Some(list) = &entry.list {
        let mut l = Map::new();
        put(&mut l, "list_id", list.id);
        put(&mut l, "name", list.name.clone());
        map.insert("list".into(), Value::Object(l));
    }
    put(&mut map, "text", entry.text.clone());
    Value::Object(map)
}

fn one_place(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// One row as a line: day, kind, the book and what happened.
fn log_line<Tz: TimeZone>(entry: &JournalEntry, zone: &Tz) -> String {
    let mut line = format!("- {} {}", day_in(entry.at, zone), entry.kind_name());
    match (&entry.title, entry.book) {
        (Some(title), Some(book)) => line.push_str(&format!(": {title} (book {book})")),
        (None, Some(book)) => line.push_str(&format!(": book {book}")),
        (Some(title), None) => line.push_str(&format!(": {title}")),
        (None, None) => {}
    }
    if let Some(p) = &entry.progress {
        let (unit, from, to, change) = if p.is_time() {
            ("seconds", p.seconds_was, p.seconds, p.seconds_listened())
        } else {
            ("page", p.pages_was, p.pages, p.pages_read())
        };
        match (from, to) {
            (Some(from), Some(to)) => line.push_str(&format!(", {unit} {from} → {to}")),
            (None, Some(to)) => line.push_str(&format!(", {unit} {to}")),
            _ => {}
        }
        if let Some(change) = change {
            line.push_str(&format!(" ({change:+})"));
        }
        if let Some(percent) = p.percent {
            line.push_str(&format!(", {}%", one_place(percent)));
        }
    }
    if let Some(status) = entry.status {
        line.push_str(&format!(", to {}", status_label(status)));
    }
    if let Some(rating) = entry.rating {
        line.push_str(&format!(", rated {rating}"));
    }
    if let Some(name) = entry.list.as_ref().and_then(|l| l.name.as_deref()) {
        line.push_str(&format!(", added to the list “{name}”"));
    }
    if let Some(text) = &entry.text {
        line.push_str(", in their own words:\n");
        line.push_str(&fenced(text));
    }
    line
}

// ----- search_notes -----

/// `search_notes`: the library's notes and the reader's reviews that match.
pub fn search_notes(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let query = SearchNotesQuery::parse(&args).map_err(invalid)?;
        let words = search_words(&query.query);
        if words.is_empty() {
            return Err(invalid(
                "`query` has no words to search for: give it letters or digits.".to_owned(),
            ));
        }
        session_for(tool("search_notes"), cx)?;
        let model = loaded_library(cx)?;
        Ok((query, words, model))
    })();
    let (query, words, model) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        let mut waited = Ok(());
        if query.scope.reviews() {
            let watch = cx.update(|cx| Watch::new().model(&model, cx));
            let mut asked = false;
            waited = watch
                .until(
                    context.deadline,
                    cx,
                    |cx| {
                        let library = model.read(cx);
                        // The first sync verifies the account: until then
                        // the entries may be another account's, so nothing
                        // is asked for while it runs. A sync the session's
                        // end dropped stays "syncing": not waited for.
                        let alive = SessionScope::current(cx).is_some_and(SessionScope::is_alive);
                        if alive
                            && library.verified_user_id().is_none()
                            && *library.sync_status() == SyncStatus::Syncing
                        {
                            return None;
                        }
                        if !asked {
                            asked = true;
                            model.update(cx, |m, cx| {
                                m.request_all_reviews(Demand::Shown, cx);
                            });
                        }
                        // Settled once no review without a copy is on its
                        // way: a copy held answers now, while a stale one is
                        // fetched for next time.
                        let library = model.read(cx);
                        let reviews = library.reviews();
                        let waiting = library
                            .reviewed_entries()
                            .iter()
                            .any(|id| reviews.value(id).is_none() && reviews.is_loading(id));
                        (!waiting).then_some(Ok(()))
                    },
                    &slow("your reviews"),
                )
                .await;
        }
        cx.update(|cx| {
            let library = model.read(cx);
            let reviews = library.reviews();
            let mut texts = Vec::new();
            let mut missing = 0_usize;
            // Never verified: the last sync failed, and said why.
            let mut failure = match (library.verified_user_id(), library.sync_status()) {
                (None, SyncStatus::Failed { message, .. }) => Some(message.to_string()),
                _ => None,
            };
            for entry in library.entries() {
                let review = if query.scope.reviews() {
                    match reviews.value(&entry.user_book_id) {
                        Some(review) => review.text().map(str::to_owned),
                        None if entry.has_review == Some(false) => None,
                        None => {
                            missing += 1;
                            failure = failure.or_else(|| {
                                reviews
                                    .failure(&entry.user_book_id)
                                    .map(ToString::to_string)
                            });
                            None
                        }
                    }
                } else {
                    None
                };
                let notes = query
                    .scope
                    .notes()
                    .then(|| entry.private_notes.clone())
                    .flatten();
                texts.push(EntryTexts {
                    entry,
                    notes,
                    review,
                });
            }
            let unavailable = match (&waited, missing) {
                (_, 0) => None,
                (Err(slow), _) => Some(slow.message.clone()),
                (Ok(()), n) => Some(failure.unwrap_or_else(|| {
                    format!(
                        "{n} {} couldn't be read just now.",
                        if n == 1 { "review" } else { "reviews" }
                    )
                })),
            };
            Ok(notes_output(&query, &words, texts, unavailable))
        })
    })
}

/// An entry and the texts a search looks through.
pub struct EntryTexts<'a> {
    pub entry: &'a LibraryEntry,
    pub notes: Option<String>,
    pub review: Option<String>,
}

/// Where in a text the query's words begin a word: which words did, and
/// the first word that did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Hits {
    pub found: Vec<bool>,
    pub first: Option<Range<usize>>,
}

impl Hits {
    fn any(&self) -> bool {
        self.found.iter().any(|f| *f)
    }
}

/// The query `words` ([`search_words`]) that begin a word of `text`, by its
/// words as library search indexes them ([`indexed_words`]).
pub fn hits(text: &str, words: &[String]) -> Hits {
    let mut out = Hits {
        found: vec![false; words.len()],
        first: None,
    };
    for span in word_spans(text) {
        let keys = indexed_words(&text[span.clone()]);
        let mut matched = false;
        for (found, word) in out.found.iter_mut().zip(words) {
            if keys.iter().any(|k| k.starts_with(word.as_str())) {
                *found = true;
                matched = true;
            }
        }
        if matched && out.first.is_none() {
            out.first = Some(span);
        }
    }
    out
}

/// The byte ranges of `text`'s words: runs of letters, digits, marks,
/// apostrophes and the zero-width (non-)joiner, as library search's words
/// are cut from the folded text.
fn word_spans(text: &str) -> Vec<Range<usize>> {
    let in_word = |c: char| {
        c.is_alphanumeric()
            || matches!(c, '\'' | '’' | '\u{200c}' | '\u{200d}')
            || unicode_normalization::char::is_combining_mark(c)
    };
    let mut spans = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (in_word(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                spans.push(s..i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        spans.push(s..text.len());
    }
    spans
}

/// Characters an excerpt keeps before and after its hit, at most.
const EXCERPT_BEFORE: usize = 60;
const EXCERPT_AFTER: usize = 120;

/// A short excerpt of `text` around `hit`, cut at spaces, its spacing made
/// one line, with "…" where it was cut.
pub fn excerpt(text: &str, hit: Range<usize>) -> String {
    let mut start = text[..hit.start]
        .char_indices()
        .rev()
        .nth(EXCERPT_BEFORE.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    if start > 0 {
        // Not mid-word: from the first space on.
        if let Some(space) = text[start..hit.start].find(char::is_whitespace) {
            start += space;
        }
    }
    let mut end = text[hit.end..]
        .char_indices()
        .nth(EXCERPT_AFTER)
        .map_or(text.len(), |(i, _)| hit.end + i);
    if end < text.len()
        && let Some(space) = text[hit.end..end].rfind(char::is_whitespace)
    {
        end = hit.end + space;
    }
    let body = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{}{body}{}",
        if start > 0 { "…" } else { "" },
        if end < text.len() { "…" } else { "" }
    )
}

/// One entry that matched.
struct Found<'a> {
    entry: &'a LibraryEntry,
    notes: Option<String>,
    review: Option<String>,
}

/// What `search_notes` says: the entries whose notes and review between
/// them hold every query word, most recently updated first.
pub fn notes_output(
    query: &SearchNotesQuery,
    words: &[String],
    mut texts: Vec<EntryTexts<'_>>,
    reviews_unavailable: Option<String>,
) -> ToolOutput {
    texts.sort_by(|a, b| {
        b.entry
            .updated_at
            .cmp(&a.entry.updated_at)
            .then_with(|| a.entry.user_book_id.cmp(&b.entry.user_book_id))
    });
    let searched_notes = texts.iter().filter(|t| t.notes.is_some()).count();
    let searched_reviews = texts.iter().filter(|t| t.review.is_some()).count();
    let found: Vec<Found<'_>> = texts
        .iter()
        .filter_map(|t| {
            let notes = t.notes.as_deref().map(|n| (n, hits(n, words)));
            let review = t.review.as_deref().map(|r| (r, hits(r, words)));
            let every = (0..words.len()).all(|i| {
                notes.as_ref().is_some_and(|(_, h)| h.found[i])
                    || review.as_ref().is_some_and(|(_, h)| h.found[i])
            });
            if !every {
                return None;
            }
            let cut = |field: Option<(&str, Hits)>| {
                field.and_then(|(text, h)| {
                    let first = h.first.clone().filter(|_| h.any())?;
                    Some(excerpt(text, first))
                })
            };
            Some(Found {
                entry: t.entry,
                notes: cut(notes),
                review: cut(review),
            })
        })
        .collect();
    let total = found.len();
    let page: Vec<&Found<'_>> = found.iter().skip(query.offset).take(query.limit).collect();
    let end = query.offset + page.len();
    let next = (end < total).then(|| encode_cursor(end));

    let mut structured = Map::new();
    structured.insert("query".into(), json!(query.query));
    structured.insert(
        "matches".into(),
        Value::Array(
            page.iter()
                .map(|f| {
                    let book = &f.entry.book;
                    let mut map = Map::new();
                    map.insert("book_id".into(), json!(book.id.get()));
                    map.insert("entry_id".into(), json!(f.entry.user_book_id.get()));
                    map.insert("title".into(), json!(book.title));
                    map.insert("authors".into(), json!(book.authors));
                    map.insert("status".into(), json!(status_name(f.entry.status)));
                    let mut matched = Vec::new();
                    if f.notes.is_some() {
                        matched.push("notes");
                    }
                    if f.review.is_some() {
                        matched.push("review");
                    }
                    map.insert("matched_in".into(), json!(matched));
                    put(&mut map, "notes_excerpt", f.notes.clone());
                    put(&mut map, "review_excerpt", f.review.clone());
                    Value::Object(map)
                })
                .collect(),
        ),
    );
    structured.insert("total".into(), json!(total));
    put(&mut structured, "next_cursor", next.clone());
    structured.insert(
        "searched".into(),
        json!({ "notes": searched_notes, "reviews": searched_reviews }),
    );
    put(
        &mut structured,
        "reviews_unavailable",
        reviews_unavailable.clone(),
    );

    let mut text = format!(
        "{total} {} “{}” (searched {searched_notes} {} and {searched_reviews} {}).",
        if total == 1 {
            "entry matches"
        } else {
            "entries match"
        },
        query.query,
        if searched_notes == 1 { "note" } else { "notes" },
        if searched_reviews == 1 {
            "review"
        } else {
            "reviews"
        },
    );
    if !page.is_empty() {
        text.push_str(&format!(
            " Showing {}–{end}; the excerpts are the reader's own words:",
            query.offset + 1
        ));
    }
    for f in &page {
        let book = &f.entry.book;
        text.push_str(&format!(
            "\n- {} (book {}, entry {}), {}",
            title_by(&book.title, &book.authors),
            book.id,
            f.entry.user_book_id,
            status_label(f.entry.status)
        ));
        if let Some(notes) = &f.notes {
            text.push_str(&format!("\n  In their notes:\n{}", fenced(notes)));
        }
        if let Some(review) = &f.review {
            text.push_str(&format!("\n  In their review:\n{}", fenced(review)));
        }
    }
    if let Some(why) = &reviews_unavailable {
        text.push_str(&format!("\nNot every review could be searched: {why}"));
    }
    text.push_str(&more_line(next.as_ref()));
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn words(q: &str) -> Vec<String> {
        search_words(q)
    }

    #[test]
    fn every_word_must_begin_a_word_ignoring_accents_and_case() {
        let text = "Zoë from the Café recommended it.";
        let h = hits(text, &words("zoe cafe"));
        assert_eq!(h.found, [true, true]);
        assert_eq!(&text[h.first.unwrap()], "Zoë");
        // A prefix counts; the inside of a word doesn't.
        assert_eq!(hits(text, &words("recomm")).found, [true]);
        assert_eq!(hits(text, &words("ommend")).found, [false]);
        assert_eq!(hits(text, &words("zoe tea")).found, [true, false]);
    }

    #[test]
    fn persian_matches_with_or_without_its_zero_width_non_joiner() {
        let text = "خواندنش با دوستان کتاب\u{200c}خوان خیلی لذت\u{200c}بخش بود.";
        for q in ["کتابخوان", "کتاب\u{200c}خوان", "کتاب خوان", "لذت"] {
            assert!(hits(text, &words(q)).found.iter().all(|f| *f), "{q}");
        }
        // Arabic letter forms find the Persian ones.
        assert!(hits("کتاب یک", &words("كتاب")).found[0]);
        // Harakat don't split a word.
        let marked = "كَتَبَ الولد";
        let h = hits(marked, &words("كتب"));
        assert_eq!(&marked[h.first.unwrap()], "كَتَبَ");
    }

    #[test]
    fn an_excerpt_is_cut_at_spaces_around_the_hit() {
        let text = format!("{} needle {}", "word ".repeat(40), "tail ".repeat(60));
        let h = hits(&text, &words("needle"));
        let e = excerpt(&text, h.first.unwrap());
        assert!(e.starts_with('…') && e.ends_with('…'), "{e}");
        assert!(e.contains("needle"));
        assert!(!e.contains("  ") && !e.contains("wor…") && !e.contains("…ord"));
        assert!(e.chars().count() <= EXCERPT_BEFORE + EXCERPT_AFTER + 10);
        // A short text is whole, its lines joined.
        let short = "One line.\n\nAnother, with a needle.";
        let h = hits(short, &words("needle"));
        assert_eq!(
            excerpt(short, h.first.unwrap()),
            "One line. Another, with a needle."
        );
    }

    fn progress_row(id: i64, at: &str, metadata: Value) -> JournalEntry {
        JournalEntry::from_row(&json!({
            "id": id,
            "user_id": 1,
            "action_at": at,
            "event": "progress_updated",
            "book_id": 7,
            "metadata": metadata,
        }))
        .unwrap()
    }

    #[test]
    fn days_are_local_and_corrections_count_against_their_day() {
        let tehran = FixedOffset::east_opt(3 * 3600 + 1800).unwrap();
        let pages = |was: i64, now: i64| json!({ "progress_pages": now, "progress_pages_was": was, "pages_delta": now - was });
        let entries = [
            // 22:00 UTC on Jun 1 is 01:30 on Jun 2 in Tehran.
            progress_row(4, "2024-06-01T22:00:00Z", pages(100, 130)),
            progress_row(3, "2024-06-01T19:00:00Z", pages(130, 100)),
            progress_row(2, "2024-06-01T10:00:00Z", pages(80, 130)),
            progress_row(
                1,
                "2024-06-01T09:00:00Z",
                json!({ "progress_seconds": 4000, "progress_seconds_was": 1000, "seconds_delta": 3000 }),
            ),
        ];
        let days = daily(&entries, &tehran);
        let jun = |d: &str| d.parse::<Date>().unwrap();
        assert_eq!(
            days,
            [
                (
                    jun("2024-06-02"),
                    DayTotals {
                        pages: 30,
                        seconds: 0
                    }
                ),
                // 50 read, then 30 taken back: 20.
                (
                    jun("2024-06-01"),
                    DayTotals {
                        pages: 20,
                        seconds: 3000
                    }
                ),
            ]
        );
        assert_eq!(days[1].1.minutes(), 50);
        // In UTC all four fall on Jun 1.
        let utc = daily(&entries, &chrono::Utc);
        assert_eq!(
            utc,
            [(
                jun("2024-06-01"),
                DayTotals {
                    pages: 50,
                    seconds: 3000
                }
            )]
        );
        // A day that went back overall counts as nothing, not less.
        let back = [progress_row(1, "2024-06-03T10:00:00Z", pages(200, 150))];
        assert_eq!(daily(&back, &tehran)[0].1, DayTotals::default());
    }

    /// The days cover the range only when every row of it was read: a row
    /// skipped may have been progress.
    #[test]
    fn daily_is_complete_only_without_skipped_rows() {
        let query = ReadingLogQuery::parse(&Map::new()).unwrap();
        let mut read = JournalRead::default();
        read.entries = vec![progress_row(
            1,
            "2024-06-01T10:00:00Z",
            json!({ "progress_pages": 30, "progress_pages_was": 10, "pages_delta": 20 }),
        )];
        let output = log_output(&query, &read, &chrono::Utc);
        assert_eq!(output.structured["daily"]["complete"], true);
        read.skipped = 1;
        let output = log_output(&query, &read, &chrono::Utc);
        assert_eq!(output.structured["daily"]["complete"], false);
        assert!(output.text.contains("Per day (these rows only):"));
    }

    #[test]
    fn a_range_runs_from_local_midnight_to_the_next_after_until() {
        let tehran = FixedOffset::east_opt(3 * 3600 + 1800).unwrap();
        let query = ReadingLogQuery {
            book: None,
            since: Some("2026-11-16".parse().unwrap()),
            until: Some("2026-11-22".parse().unwrap()),
            kinds: Vec::new(),
            limit: 10,
            before: None,
        };
        let filter = filter_for(&query, &tehran);
        assert_eq!(
            filter.since.unwrap().to_rfc3339(),
            "2026-11-15T20:30:00+00:00"
        );
        assert_eq!(
            filter.until.unwrap().to_rfc3339(),
            "2026-11-22T20:30:00+00:00"
        );
    }
}
