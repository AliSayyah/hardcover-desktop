//! `library` and `library_entry`: the reader's library, from the model.

use std::cmp::Ordering;

use gpui_kit::{App, Task};
use hardcover_core::auth::scopes::READ_LIBRARY;
use hardcover_core::mcp::catalogue::{LibraryQuery, LibrarySort, encode_cursor, entry_book_id};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{LibraryEntry, Privacy, ReadingStatus, Review, Timestamp};
use serde_json::{Map, Value, json};

use super::shape::{self, put};
use super::{CallContext, invalid, loaded_library, ready, session_for, tool};
use crate::format::status_label;
use crate::library::collection::{author_sort_key, matches_filter, sort_title};
use crate::library::model::SyncStatus;

/// `library`: a page of the library, filtered and sorted.
pub fn library(args: Map<String, Value>, _: CallContext, cx: &mut App) -> Task<CallReply> {
    ready((|| {
        let query = LibraryQuery::parse(&args).map_err(invalid)?;
        session_for(tool("library"), cx)?;
        let model = loaded_library(cx)?;
        let library = model.read(cx);
        Ok(library_page(
            library.entries(),
            &query,
            *library.sync_status() == SyncStatus::Syncing,
            library.last_synced_at(),
        ))
    })())
}

/// The page of `entries` that `query` asks for.
pub fn library_page(
    entries: &[LibraryEntry],
    query: &LibraryQuery,
    syncing: bool,
    synced_at: Option<Timestamp>,
) -> ToolOutput {
    let mut rows: Vec<&LibraryEntry> = entries
        .iter()
        .filter(|e| match query.status {
            Some(status) => e.status == status,
            // Ignored books are on no shelf.
            None => e.status != ReadingStatus::Ignored,
        })
        .filter(|e| query.query.as_deref().is_none_or(|q| matches_filter(e, q)))
        .collect();
    rows.sort_by(|a, b| compare(a, b, query.sort));
    let total = rows.len();
    let page: Vec<&LibraryEntry> = rows
        .into_iter()
        .skip(query.offset)
        .take(query.limit)
        .collect();
    let end = query.offset + page.len();
    let next = (end < total).then(|| encode_cursor(end));

    let mut structured = Map::new();
    structured.insert(
        "books".into(),
        Value::Array(
            page.iter()
                .map(|e| Value::Object(shape::entry_row(e)))
                .collect(),
        ),
    );
    structured.insert("total".into(), json!(total));
    put(&mut structured, "next_cursor", next.clone());
    put(
        &mut structured,
        "synced_at",
        synced_at.map(shape::timestamp),
    );
    structured.insert("syncing".into(), json!(syncing));

    let place = match query.status {
        Some(status) => format!("on {}", status_label(status)),
        None => "in the library".to_owned(),
    };
    let matching = query
        .query
        .as_deref()
        .map_or_default(|q| format!(" matching “{q}”"));
    let mut text = format!(
        "{total} {} {place}{matching}, by {}.",
        if total == 1 { "book" } else { "books" },
        query.sort.name().replace('_', " ")
    );
    if !page.is_empty() {
        text.push_str(&format!(" Showing {}–{end}:", query.offset + 1));
        for entry in &page {
            text.push('\n');
            text.push_str(&shape::entry_line(entry));
        }
    }
    if let Some(next) = next {
        text.push_str(&format!("\nMore: pass cursor \"{next}\"."));
    }
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

/// `query`'s order; ties by title, then entry, so pages never overlap.
fn compare(a: &LibraryEntry, b: &LibraryEntry, sort: LibrarySort) -> Ordering {
    let finished = |e: &LibraryEntry| e.reads.iter().filter_map(|r| r.finished_at).max();
    let primary = match sort {
        LibrarySort::RecentlyUpdated => newest_first(a.updated_at, b.updated_at)
            .then_with(|| newest_first(a.date_added, b.date_added)),
        LibrarySort::Title => Ordering::Equal,
        LibrarySort::Author => {
            let author = |e: &LibraryEntry| e.book.authors.first().map(|n| author_sort_key(n));
            match (author(a), author(b)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        LibrarySort::Rating => match (a.rating, b.rating) {
            (Some(x), Some(y)) => y.value().total_cmp(&x.value()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
        LibrarySort::DateAdded => newest_first(a.date_added, b.date_added),
        LibrarySort::DateFinished => newest_first(finished(a), finished(b)),
    };
    primary
        .then_with(|| sort_title(&a.book.title).cmp(&sort_title(&b.book.title)))
        .then_with(|| a.user_book_id.cmp(&b.user_book_id))
}

/// The later of two first; neither last.
fn newest_first<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// `library_entry`: one entry in full, with its notes and the reader's own
/// review.
pub fn library_entry(args: Map<String, Value>, _: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let book = entry_book_id(&args).map_err(invalid)?;
        let session = session_for(tool("library_entry"), cx)?;
        let model = loaded_library(cx)?;
        let entry = model
            .read(cx)
            .entry_for_book(book)
            .cloned()
            .ok_or_else(|| {
                CallError::failed(format!(
                    "Book {book} isn't in your library. `book` gives any book's details."
                ))
            })?;
        Ok((session, model, entry))
    })();
    let (session, model, entry) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let id = entry.user_book_id;
    // The model's copy when it is fresh: a read right after the app wrote
    // the review can return the old row.
    let known = {
        let library = model.read(cx);
        let reviews = library.reviews();
        reviews
            .value(&id)
            .filter(|_| !reviews.is_stale(&id, cx))
            .map(|r| (**r).clone())
    };
    let fetch = match (&known, entry.has_review) {
        (Some(_), _) | (None, Some(false)) => None,
        (None, _) => Some(session.background(move |client| client.review(id))),
    };
    cx.spawn(async move |cx| {
        let review = match fetch {
            None => Ok(known),
            Some(fetch) => match fetch.await {
                None => return Err(super::not_signed_in()),
                Some(Ok(review)) => Ok(Some(review)),
                Some(Err(e)) => {
                    Err(cx.update(|cx| session.error_message(&e, Some(READ_LIBRARY), cx)))
                }
            },
        };
        Ok(entry_output(&entry, review))
    })
}

/// What `library_entry` says of `entry`, with its review as fetched (or why
/// it couldn't be).
pub fn entry_output(entry: &LibraryEntry, review: Result<Option<Review>, String>) -> ToolOutput {
    let (mut structured, mut text) = entry_state(entry);
    match review {
        Ok(Some(review)) if review.exists() => {
            let mut map = Map::new();
            put(&mut map, "text", review.text().map(str::to_owned));
            map.insert("has_spoilers".into(), json!(review.has_spoilers));
            put(
                &mut map,
                "reviewed_at",
                review.reviewed_at.map(|d| d.to_string()),
            );
            map.insert("readable".into(), json!(review.text().is_some()));
            structured.insert("review".into(), Value::Object(map));
            structured.insert("has_review".into(), json!(true));
            match review.text() {
                Some(review_text) => {
                    text.push_str(&format!("\nTheir review:\n{review_text}"));
                }
                None => text
                    .push_str("\nThey reviewed it on hardcover.app, in a form the app can't read."),
            }
        }
        Ok(_) => {
            structured.insert("has_review".into(), json!(false));
        }
        Err(why) => {
            text.push_str(&format!("\nTheir review couldn't be read: {why}"));
            structured.insert("review_unavailable".into(), json!(why));
        }
    }
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

/// What `library_entry` says of `entry`, but its review: the fields, and
/// the text.
pub fn entry_state(entry: &LibraryEntry) -> (Map<String, Value>, String) {
    let mut structured = shape::entry_row(entry);
    let reads: Vec<Value> = entry
        .reads
        .iter()
        .map(|read| {
            let mut map = Map::new();
            map.insert("read_id".into(), json!(read.id.get()));
            put(&mut map, "started", read.started_at.map(|d| d.to_string()));
            put(
                &mut map,
                "finished",
                read.finished_at.map(|d| d.to_string()),
            );
            put(&mut map, "progress", shape::progress(entry, read));
            put(
                &mut map,
                "edition",
                read.edition.as_ref().map(shape::edition),
            );
            Value::Object(map)
        })
        .collect();
    structured.insert("reads".into(), Value::Array(reads));
    put(
        &mut structured,
        "edition",
        entry.edition.as_ref().map(shape::edition),
    );
    put(&mut structured, "notes", entry.private_notes.clone());
    put(
        &mut structured,
        "privacy",
        entry.privacy.map(|p| match p {
            Privacy::Public => "public",
            Privacy::FollowersOnly => "followers_only",
            Privacy::Private => "private",
        }),
    );

    let book = &entry.book;
    let mut text = format!(
        "{} (book {}, entry {}): {}.",
        shape::title_by(&book.title, &book.authors),
        book.id,
        entry.user_book_id,
        status_label(entry.status)
    );
    if let Some(rating) = entry.rating {
        text.push_str(&format!(" Rated {rating}."));
    }
    for (n, read) in entry.reads.iter().enumerate() {
        text.push_str(&format!("\nRead {}:", n + 1));
        match (read.started_at, read.finished_at) {
            (Some(s), Some(f)) => text.push_str(&format!(" {s} to {f}")),
            (Some(s), None) => text.push_str(&format!(" started {s}")),
            (None, Some(f)) => text.push_str(&format!(" finished {f}")),
            (None, None) => text.push_str(" undated"),
        }
        if let Some(progress) = shape::progress(entry, read) {
            text.push_str(&format!(", {}", shape::progress_text(&progress)));
        }
        if let Some(edition) = &read.edition {
            let name = edition.format.as_deref().or(edition.title.as_deref());
            if let Some(name) = name {
                text.push_str(&format!(", {name}"));
            }
        }
    }
    if let Some(notes) = &entry.private_notes {
        text.push_str(&format!("\nPrivate notes:\n{notes}"));
    }
    (structured, text)
}
