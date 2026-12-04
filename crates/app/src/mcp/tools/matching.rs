//! `match_books`: many outside books (an export, a pasted list) to
//! Hardcover's, in one call.
//!
//! The matching is the core's (`Client::match_books`, `hardcover_core::
//! matching`), at background priority on a thread of its own (it may wait
//! on the rate limit for most of a minute); its searches go in the
//! background lane too, unlike every other search, so the reader's own
//! requests never queue behind an assistant's batch. Its budget ends
//! [`MATCH_REQUEST_ROOM`] before the call must answer, so the last request
//! it starts still lands in time, a 429's retry included; the items it
//! doesn't reach come back `not_tried`, with a cursor to go on from. Whether
//! each book is in the library is the library model's, as `search` says it.

use std::time::Instant;

use gpui_kit::{App, Task};
use hardcover_core::auth::scopes::READ_CATALOG;
use hardcover_core::matching::{
    BookMatch, Confidence, ItemMatch, MATCH_REQUEST_ROOM, MATCH_SEARCHES_PER_CALL, MatchBudget,
    MatchItem, MatchResults,
};
use hardcover_core::mcp::catalogue::{MatchQuery, encode_cursor, status_name};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{BookId, BookSummary, LibraryEntry};
use serde_json::{Map, Value, json};

use super::shape::{self, put};
use super::{CallContext, invalid, library_model, not_signed_in, ready, session_for, tool};

/// What a call says when the budget ran out before it matched anything.
const NO_TIME: &str = "Hardcover Desktop ran out of time before matching any book. Call again \
    with the same arguments.";

/// `match_books`: each item's book, from its cursor on.
pub fn match_books(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let query = MatchQuery::parse(&args).map_err(invalid)?;
        let session = session_for(tool("match_books"), cx)?;
        Ok((query, session))
    })();
    let (query, session) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let MatchQuery { items, start } = query;
    let items: Vec<MatchItem> = items.into_iter().skip(start).collect();
    let budget = MatchBudget {
        stop_by: context
            .deadline
            .checked_sub(MATCH_REQUEST_ROOM)
            .unwrap_or_else(Instant::now),
        max_searches: MATCH_SEARCHES_PER_CALL,
        cancelled: context.cancelled.clone(),
    };
    let asked = items.clone();
    // Most of a minute, much of it waiting on the rate limit: on a thread of
    // its own, so an assistant's parallel calls don't hold the I/O threads
    // syncs and other reads need.
    let fetch = session.background_on_own_thread("match-books", move |client| {
        client.match_books(&asked, &budget)
    });
    cx.spawn(async move |cx| {
        let results = match fetch.await {
            None => return Err(not_signed_in()),
            Some(Err(e)) => {
                return Err(CallError::failed(
                    cx.update(|cx| session.error_message(&e, Some(READ_CATALOG), cx)),
                ));
            }
            Some(Ok(results)) => results,
        };
        if results.items.iter().all(|m| *m == ItemMatch::NotTried) {
            return Err(CallError::failed(match &results.stopped {
                Some(e) => cx.update(|cx| session.error_message(e, Some(READ_CATALOG), cx)),
                None => NO_TIME.to_owned(),
            }));
        }
        let stopped = results
            .stopped
            .as_ref()
            .map(|e| cx.update(|cx| session.error_message(e, Some(READ_CATALOG), cx)));
        Ok(cx.update(|cx| {
            let model = library_model(cx).ok();
            let loaded = model.as_ref().is_some_and(|m| m.read(cx).is_loaded());
            let entry_for = |id: BookId| {
                model
                    .as_ref()
                    .and_then(|m| m.read(cx).entry_for_book(id).cloned())
            };
            output(&items, start, &results, stopped, loaded, entry_for)
        }))
    })
}

fn output(
    items: &[MatchItem],
    start: usize,
    results: &MatchResults,
    stopped: Option<String>,
    library_loaded: bool,
    entry_for: impl Fn(BookId) -> Option<LibraryEntry>,
) -> ToolOutput {
    let mut rows = Vec::with_capacity(items.len());
    let mut lines = Vec::with_capacity(items.len());
    let mut counts = [0_usize; 6];
    for (i, (item, result)) in items.iter().zip(&results.items).enumerate() {
        let index = start + i;
        let mut row = Map::new();
        row.insert("index".into(), json!(index));
        put(&mut row, "key", item.key.clone());
        let name = confidence_name(result);
        counts[count_slot(result)] += 1;
        let line = match result {
            ItemMatch::Found(m) => {
                let entry = entry_for(m.book.id);
                found_row(&mut row, m, entry.as_ref());
                found_line(m, entry.as_ref())
            }
            ItemMatch::NotFound {
                alternatives,
                search_failed,
            } => {
                put_alternatives(&mut row, alternatives);
                if *search_failed {
                    row.insert("search_failed".into(), json!(true));
                    "Hardcover's search failed for this one.".to_owned()
                } else if alternatives.is_empty() {
                    "no match.".to_owned()
                } else {
                    format!("no match; nearest: {}.", candidates_text(alternatives))
                }
            }
            ItemMatch::NotTried => "not tried yet.".to_owned(),
        };
        row.insert("confidence".into(), json!(name));
        rows.push(Value::Object(row));
        lines.push(format!("{index}. {}: {line}", label(item)));
    }

    let not_tried = counts[5];
    let mut structured = Map::new();
    structured.insert("results".into(), Value::Array(rows));
    structured.insert(
        "counts".into(),
        json!({
            "exact": counts[0],
            "high": counts[1],
            "medium": counts[2],
            "low": counts[3],
            "none": counts[4],
            "not_tried": not_tried,
        }),
    );
    structured.insert("remaining".into(), json!(not_tried));
    let next = results
        .items
        .iter()
        .position(|m| *m == ItemMatch::NotTried)
        .map(|i| start + i);
    put(&mut structured, "next_cursor", next.map(encode_cursor));
    put(&mut structured, "search_stopped", stopped.clone());
    if !library_loaded {
        structured.insert("library_unknown".into(), json!(true));
    }

    let tried = items.len() - not_tried;
    let mut text = format!(
        "Matched {tried} of {} books: {} exact, {} high, {} medium, {} low, {} with no match.",
        items.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        counts[4],
    );
    if !library_loaded {
        text.push_str(" Your library hasn't loaded yet, so books in it aren't marked.");
    }
    for line in lines {
        text.push('\n');
        text.push_str(&line);
    }
    match (stopped, next) {
        // Calling again now would stop at the same place: say so instead.
        (Some(why), Some(next)) => text.push_str(&format!(
            "\nSearching stopped: {why} {not_tried} not tried: tell the reader, and try them \
             later with the same items and cursor “{}”.",
            encode_cursor(next)
        )),
        (Some(why), None) => text.push_str(&format!("\nSearching stopped: {why}")),
        (None, Some(next)) => text.push_str(&format!(
            "\n{not_tried} not tried yet: call again with the same items and cursor “{}”.",
            encode_cursor(next)
        )),
        (None, None) => {}
    }
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

fn confidence_name(result: &ItemMatch) -> &'static str {
    result.confidence().map_or("not_tried", Confidence::name)
}

/// `counts`' slot: exact, high, medium, low, none, not tried.
fn count_slot(result: &ItemMatch) -> usize {
    match result.confidence() {
        Some(Confidence::Exact) => 0,
        Some(Confidence::High) => 1,
        Some(Confidence::Medium) => 2,
        Some(Confidence::Low) => 3,
        Some(Confidence::None) => 4,
        None => 5,
    }
}

fn found_row(row: &mut Map<String, Value>, m: &BookMatch, entry: Option<&LibraryEntry>) {
    row.insert("book_id".into(), json!(m.book.id.get()));
    put(row, "edition_id", m.edition.map(|e| e.get()));
    row.insert("title".into(), json!(m.book.title));
    row.insert("authors".into(), json!(m.book.authors));
    put(row, "release_year", m.book.release_year);
    row.insert("matched_by".into(), json!(m.matched_by.name()));
    put_alternatives(row, &m.alternatives);
    if let Some(entry) = entry {
        row.insert(
            "in_library".into(),
            json!({ "status": status_name(entry.status), "entry_id": entry.user_book_id.get() }),
        );
    }
}

fn put_alternatives(row: &mut Map<String, Value>, books: &[BookSummary]) {
    if books.is_empty() {
        return;
    }
    let books: Vec<Value> = books
        .iter()
        .map(|b| {
            let mut map = Map::new();
            map.insert("book_id".into(), json!(b.id.get()));
            map.insert("title".into(), json!(b.title));
            map.insert("authors".into(), json!(b.authors));
            put(&mut map, "release_year", b.release_year);
            Value::Object(map)
        })
        .collect();
    row.insert("alternatives".into(), Value::Array(books));
}

fn found_line(m: &BookMatch, entry: Option<&LibraryEntry>) -> String {
    let mut line = format!(
        "{} (book {}), {} by {}",
        shape::title_by(&m.book.title, &m.book.authors),
        m.book.id,
        m.confidence.name(),
        m.matched_by.name()
    );
    if let Some(entry) = entry {
        line.push_str(&format!(", in the library: {}", status_name(entry.status)));
    }
    if !m.alternatives.is_empty() {
        line.push_str(&format!("; or {}", candidates_text(&m.alternatives)));
    }
    line.push('.');
    line
}

fn candidates_text(books: &[BookSummary]) -> String {
    books
        .iter()
        .map(|b| format!("{} (book {})", shape::title_by(&b.title, &b.authors), b.id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How the reader would name an item: its key, title or first id.
fn label(item: &MatchItem) -> String {
    let what = item
        .title
        .as_deref()
        .map(|t| format!("“{t}”"))
        .or_else(|| item.isbn.as_deref().map(|i| format!("ISBN {i}")))
        .or_else(|| {
            item.goodreads_id
                .as_deref()
                .map(|i| format!("Goodreads {i}"))
        })
        .or_else(|| {
            item.storygraph_id
                .as_deref()
                .map(|i| format!("StoryGraph {i}"))
        })
        .or_else(|| {
            item.openlibrary_id
                .as_deref()
                .map(|i| format!("Open Library {i}"))
        })
        .unwrap_or_default();
    match &item.key {
        Some(key) => format!("[{key}] {what}"),
        None => what,
    }
}
