//! The shapes several tools answer with, as JSON and as text: a library
//! entry's row, a series, progress. Pure, so the tests check them against
//! the catalogue's schemas.

use hardcover_core::mcp::catalogue::status_name;
use hardcover_core::{
    EditionSummary, LibraryEntry, ProgressUnit, ReadSession, SeriesRef, Timestamp,
};
use serde_json::{Map, Value, json};

use crate::format::status_label;

/// `value` to `places` decimals, for figures kept as `f32`: 4.23, not
/// 4.230000019073486.
pub fn rounded(value: f32, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (f64::from(value) * scale).round() / scale
}

/// A timestamp as RFC 3339, in UTC.
pub fn timestamp(at: Timestamp) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Inserts `value` under `key` when there is one: absent fields are left
/// out, never null, as the output schemas say.
pub fn put(map: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value.into());
    }
}

/// A series a book is in.
pub fn series(series: &SeriesRef) -> Value {
    let mut map = Map::new();
    put(&mut map, "series_id", series.id.map(|id| id.get()));
    map.insert("name".into(), json!(series.name));
    put(&mut map, "position", series.position.map(|p| rounded(p, 2)));
    Value::Object(map)
}

/// A read's progress in its own edition's unit (`LibraryEntry::read_measure`),
/// when it has any.
pub fn progress(entry: &LibraryEntry, read: &ReadSession) -> Option<Value> {
    let measure = entry.read_measure(read);
    let unit = measure.map_or(ProgressUnit::Pages, |m| m.unit);
    let value = match unit {
        ProgressUnit::Pages => read.progress_pages,
        ProgressUnit::Time => read.progress_seconds,
    };
    let total = measure.and_then(|m| m.total).filter(|t| *t > 0);
    let percent = read.progress_percent.map(|p| rounded(p, 1)).or_else(|| {
        let (value, total) = (value?, total?);
        Some((f64::from(value) * 1000.0 / f64::from(total)).round() / 10.0)
    });
    if value.is_none() && percent.is_none() {
        return None;
    }
    let mut map = Map::new();
    map.insert(
        "unit".into(),
        json!(match unit {
            ProgressUnit::Pages => "pages",
            ProgressUnit::Time => "seconds",
        }),
    );
    put(&mut map, "value", value);
    put(&mut map, "total", total);
    put(&mut map, "percent", percent);
    Some(Value::Object(map))
}

/// An edition, as `library_entry` gives it.
pub fn edition(edition: &EditionSummary) -> Value {
    let mut map = Map::new();
    map.insert("edition_id".into(), json!(edition.id.get()));
    put(&mut map, "title", edition.title.clone());
    put(&mut map, "format", edition.format.clone());
    put(&mut map, "pages", edition.pages);
    put(&mut map, "audio_seconds", edition.audio_seconds);
    map.insert("audiobook".into(), json!(edition.is_audiobook()));
    Value::Object(map)
}

/// What `library` says of an entry.
pub fn entry_row(entry: &LibraryEntry) -> Map<String, Value> {
    let book = &entry.book;
    let mut map = Map::new();
    map.insert("book_id".into(), json!(book.id.get()));
    map.insert("entry_id".into(), json!(entry.user_book_id.get()));
    map.insert("title".into(), json!(book.title));
    put(&mut map, "subtitle", book.subtitle.clone());
    map.insert("authors".into(), json!(book.authors));
    if !entry.series.is_empty() {
        map.insert(
            "series".into(),
            Value::Array(entry.series.iter().map(series).collect()),
        );
    }
    map.insert("status".into(), json!(status_name(entry.status)));
    put(
        &mut map,
        "rating",
        entry.rating.map(|r| f64::from(r.value())),
    );
    if let Some(read) = entry.current_read() {
        put(&mut map, "progress", progress(entry, read));
        put(&mut map, "started", read.started_at.map(|d| d.to_string()));
        put(
            &mut map,
            "finished",
            read.finished_at.map(|d| d.to_string()),
        );
    }
    put(&mut map, "added", entry.date_added.map(|d| d.to_string()));
    put(&mut map, "updated_at", entry.updated_at.map(timestamp));
    put(&mut map, "has_review", entry.has_review);
    map.insert("has_notes".into(), json!(entry.private_notes.is_some()));
    map
}

/// An entry in one line of text, ids first so they chain.
pub fn entry_line(entry: &LibraryEntry) -> String {
    let book = &entry.book;
    let mut line = format!(
        "- {} (book {}, entry {})",
        title_by(&book.title, &book.authors),
        book.id,
        entry.user_book_id
    );
    line.push_str(": ");
    line.push_str(status_label(entry.status));
    if let Some(progress) = entry.current_read().and_then(|r| progress(entry, r)) {
        line.push_str(", ");
        line.push_str(&progress_text(&progress));
    }
    if let Some(rating) = entry.rating {
        line.push_str(&format!(", rated {rating}"));
    }
    if let Some(finished) = entry.current_read().and_then(|r| r.finished_at) {
        line.push_str(&format!(", finished {finished}"));
    }
    line
}

/// "Dune by Frank Herbert".
pub fn title_by(title: &str, authors: &[String]) -> String {
    if authors.is_empty() {
        format!("“{title}”")
    } else {
        format!("“{title}” by {}", authors.join(", "))
    }
}

/// "page 120 of 412 (29%)", "3h 05m of 12h 40m (24%)".
pub fn progress_text(progress: &Value) -> String {
    let seconds = progress["unit"] == "seconds";
    let amount = |n: u64| {
        if seconds {
            format!("{}h {:02}m", n / 3600, n % 3600 / 60)
        } else {
            n.to_string()
        }
    };
    let mut text = match (progress["value"].as_u64(), progress["total"].as_u64()) {
        (Some(value), Some(total)) if seconds => format!("{} of {}", amount(value), amount(total)),
        (Some(value), None) if seconds => format!("{} in", amount(value)),
        (Some(value), Some(total)) => format!("page {value} of {total}"),
        (Some(value), None) => format!("page {value}"),
        _ => String::new(),
    };
    if let Some(percent) = progress["percent"].as_f64() {
        if text.is_empty() {
            text = format!("{percent:.0}%");
        } else {
            text.push_str(&format!(" ({percent:.0}%)"));
        }
    }
    text
}
