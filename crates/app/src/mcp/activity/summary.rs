//! What each call did, in the reader's words, for the activity log: worked
//! out in one place from the tool, its arguments and its answer, so every
//! tool has one ([`phrase`] matches every tool's name; a test walks the
//! catalogue).
//!
//! A call that did what it was asked reads in the past ("Read your library
//! (25 books)", "Rated “Dune” 4 stars"); a write's own notification text
//! takes its place when there is one, since it says exactly what changed.
//! A call that didn't (it failed, was declined, is still waiting) reads as
//! what was asked ("Asked to remove “Dune” from your library").
//!
//! Names and queries come from the assistant or the catalogue, and go into
//! a page the reader trusts: each is one line, cut at [`QUOTED_MAX`].

use hardcover_core::ReadingStatus;
use hardcover_core::mcp::catalogue::{LibraryQuery, StatusArgs};
use serde_json::{Map, Value};

use crate::format::{count_text, status_label};

/// The most of an assistant's or the catalogue's text a summary quotes.
pub const QUOTED_MAX: usize = 60;

/// A call's summary, both ways.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phrase {
    /// What it did: "Rated “Dune” 4 stars".
    pub done: String,
    /// What was asked, after "Asked to ": "rate “Dune” 4 stars".
    pub asked: String,
}

impl Phrase {
    fn new(done: impl Into<String>, asked: impl Into<String>) -> Self {
        Self {
            done: done.into(),
            asked: asked.into(),
        }
    }

    /// "Asked to rate “Dune” 4 stars".
    pub fn asked_text(&self) -> String {
        format!("Asked to {}", self.asked)
    }
}

/// `text` as one line, cut at [`QUOTED_MAX`] characters with "…": control
/// characters as spaces, and no bidirectional embedding, override or
/// isolate (the marks and the zero-width non-joiner stay), as
/// `show_books` takes an assistant's text.
pub fn one_line(text: &str) -> String {
    let line = plain_line(text);
    if line.chars().count() > QUOTED_MAX {
        let cut: String = line.chars().take(QUOTED_MAX - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        line
    }
}

/// [`one_line`] without the cut: a write's notification text, which names
/// a title or list as the catalogue or the assistant wrote it, as a row's
/// one line (the row cuts it at its edge).
pub fn plain_line(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// “text”, one line.
fn quoted(text: &str) -> String {
    format!("“{}”", one_line(text))
}

/// The first letter upper case: a notification's "rated “Dune”…" as a row.
pub fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn int(args: &Map<String, Value>, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn text<'a>(map: Option<&'a Value>, key: &str) -> Option<&'a str> {
    map?.get(key)?.as_str().filter(|s| !s.trim().is_empty())
}

/// "“Dune”" when the title is known, else "book 312460".
fn book_named(args: &Map<String, Value>, title: Option<&str>) -> String {
    match (title, int(args, "book_id")) {
        (Some(title), _) => quoted(title),
        (None, Some(id)) => format!("book {id}"),
        (None, None) => "a book".to_owned(),
    }
}

/// A list's name from the answer, else its id.
fn list_named(args: &Map<String, Value>, output: Option<&Value>) -> String {
    let name = output
        .and_then(|o| o.get("list"))
        .and_then(|l| l.get("name"))
        .and_then(Value::as_str)
        .or_else(|| text(output, "name"))
        .or_else(|| args.get("name").and_then(Value::as_str));
    match (name, int(args, "list_id")) {
        (Some(name), _) => quoted(name),
        (None, Some(id)) => format!("list {id}"),
        (None, None) => "a list".to_owned(),
    }
}

/// A series' name from the answer, else its id.
fn series_named(args: &Map<String, Value>, output: Option<&Value>) -> String {
    match (text(output, "name"), int(args, "series_id")) {
        (Some(name), _) => quoted(name),
        (None, Some(id)) => format!("series {id}"),
        (None, None) => "a series".to_owned(),
    }
}

/// " (25 books)", from a count in the answer.
fn counted(output: Option<&Value>, key: &str, one: &str, many: &str) -> String {
    let n = output.and_then(|o| match o.get(key) {
        Some(Value::Array(items)) => Some(items.len() as u64),
        Some(v) => v.as_u64(),
        None => None,
    });
    match n {
        Some(1) => format!(" (1 {one})"),
        Some(n) => format!(" ({} {many})", count_text(n)),
        None => String::new(),
    }
}

fn status_word(args: &Map<String, Value>) -> String {
    StatusArgs::parse(args)
        .map(|a| status_label(a.status).to_owned())
        .unwrap_or_else(|_| "another status".to_owned())
}

/// The call's summary: what `tool`, called with `args`, did or was asked
/// to do; `output` is its answer, when it answered; `title` the title of
/// the book it names, when known.
#[expect(clippy::too_many_lines, reason = "one arm per tool, in one place")]
pub fn phrase(
    tool: &str,
    args: &Map<String, Value>,
    output: Option<&Value>,
    title: Option<&str>,
) -> Phrase {
    let book = book_named(args, title);
    let both = |done: &str, asked: &str, rest: &str| {
        Phrase::new(format!("{done} {rest}"), format!("{asked} {rest}"))
    };
    match tool {
        "library" => {
            let query = LibraryQuery::parse(args).ok();
            let what = match query.as_ref().and_then(|q| q.status) {
                Some(ReadingStatus::Ignored) => "your Ignored books".to_owned(),
                Some(s) => format!("your {} shelf", status_label(s)),
                None => "your library".to_owned(),
            };
            let what = match query.and_then(|q| q.query) {
                Some(q) if !q.trim().is_empty() => format!("{what} for {}", quoted(&q)),
                _ => what,
            };
            Phrase::new(
                format!("Read {what}{}", counted(output, "total", "book", "books")),
                format!("read {what}"),
            )
        }
        "library_entry" => both("Read", "read", &format!("your entry for {book}")),
        "search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            both(
                "Searched",
                "search",
                &format!("Hardcover for {}", quoted(query)),
            )
        }
        "book" => both("Looked up", "look up", &book),
        "open_in_app" => {
            let what = match (text(output, "title"), output.and_then(|o| o.get("opened"))) {
                (Some(t), _) => quoted(t),
                (None, Some(Value::String(kind))) => format!("a {kind}"),
                _ if args.contains_key("book_id") => book.clone(),
                _ => "a page".to_owned(),
            };
            both("Opened", "open", &format!("{what} in the window"))
        }
        "show_books" => {
            let title = args.get("title").and_then(Value::as_str).unwrap_or("");
            let n = output
                .and_then(|o| o.get("shown"))
                .and_then(Value::as_array)
                .map(Vec::len)
                .or_else(|| args.get("books").and_then(Value::as_array).map(Vec::len))
                .unwrap_or(0);
            let books = if n == 1 {
                "1 book".to_owned()
            } else {
                format!("{} books", count_text(n))
            };
            both("Showed", "show", &format!("{books}: {}", quoted(title)))
        }
        "reading_digest" => both("Read", "read", "what you're reading"),
        "goals" => both("Read", "read", "your reading goals"),
        "stats" => {
            let period = match args.get("period") {
                Some(Value::String(p)) if p != "all" => format!(" for {p}"),
                Some(Value::Number(n)) => format!(" for {n}"),
                _ => String::new(),
            };
            both("Read", "read", &format!("your reading stats{period}"))
        }
        "followed_series" => both("Read", "read", "the series you follow"),
        "coming_soon" => both("Read", "read", "what's coming soon in your series"),
        "lists" => both("Read", "read", "your lists"),
        "list_books" => both(
            "Read",
            "read",
            &format!("the books on {}", list_named(args, output)),
        ),
        "series" => both("Looked up", "look up", &series_named(args, output)),
        "author" => {
            let who = match (text(output, "name"), int(args, "author_id")) {
                (Some(name), _) => quoted(name),
                (None, Some(id)) => format!("author {id}"),
                (None, None) => "an author".to_owned(),
            };
            both("Looked up", "look up", &who)
        }
        "book_reviews" => both("Read", "read", &format!("readers' reviews of {book}")),
        "editions" => both("Read", "read", &format!("the editions of {book}")),
        "recommendations" => both("Read", "read", "your recommendations"),
        "vibe_books" => {
            let vibe = output
                .and_then(|o| o.get("vibe"))
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str);
            let what = vibe.map_or_else(
                || "a vibe's books".to_owned(),
                |v| format!("the books of {}", quoted(v)),
            );
            both("Read", "read", &what)
        }
        "trending" => both("Read", "read", "what's trending on Hardcover"),
        "books_by_tag" => {
            let tag = args.get("tag").and_then(Value::as_str).unwrap_or("a tag");
            both("Read", "read", &format!("books tagged {}", quoted(tag)))
        }
        "reading_log" => {
            let of = if args.contains_key("book_id") {
                format!(" for {book}")
            } else {
                String::new()
            };
            both("Read", "read", &format!("your reading log{of}"))
        }
        "search_notes" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            both(
                "Searched",
                "search",
                &format!("your notes and reviews for {}", quoted(query)),
            )
        }
        "match_books" => {
            let n = args
                .get("items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let books = if n == 1 {
                "1 book".to_owned()
            } else {
                format!("{} books", count_text(n))
            };
            both("Matched", "match", &format!("{books} to Hardcover's"))
        }
        "proposal_status" => both("Checked", "check", "on its proposed changes"),
        "propose_changes" => {
            let n = args
                .get("changes")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let changes = if n == 1 {
                "1 change".to_owned()
            } else {
                format!("{} changes", count_text(n))
            };
            both("Proposed", "propose", &changes)
        }
        "set_status" => both(
            "Marked",
            "mark",
            &format!("{book} as {}", status_word(args)),
        ),
        "update_progress" => both("Updated", "update", &format!("your progress in {book}")),
        "set_rating" => match args.get("rating").and_then(Value::as_f64) {
            Some(r) if (r - 1.0).abs() < f64::EPSILON => {
                both("Rated", "rate", &format!("{book} 1 star"))
            }
            Some(r) => both("Rated", "rate", &format!("{book} {r} stars")),
            None => both("Cleared", "clear", &format!("your rating of {book}")),
        },
        "set_review" => both("Wrote", "write", &format!("your review of {book}")),
        "set_notes" => both("Changed", "change", &format!("your notes on {book}")),
        "set_read_dates" => both(
            "Changed",
            "change",
            &format!("the dates of a read of {book}"),
        ),
        "add_past_read" => both("Added", "add", &format!("a past read of {book}")),
        "set_edition" => both("Changed", "change", &format!("the edition of {book}")),
        "remove_from_library" => both("Removed", "remove", &format!("{book} from your library")),
        "delete_review" => both("Deleted", "delete", &format!("your review of {book}")),
        "delete_read" => both("Deleted", "delete", &format!("a read of {book}")),
        "follow_series" => both("Followed", "follow", &series_named(args, output)),
        "unfollow_series" => both("Unfollowed", "unfollow", &series_named(args, output)),
        "add_to_list" => both(
            "Added",
            "add",
            &format!("{book} to {}", list_named(args, output)),
        ),
        "remove_from_list" => both(
            "Took",
            "take",
            &format!("{book} off {}", list_named(args, output)),
        ),
        "create_list" => both(
            "Created",
            "create",
            &format!("the list {}", list_named(args, output)),
        ),
        "update_list" => both(
            "Changed",
            "change",
            &format!("the list {}", list_named(args, output)),
        ),
        "delete_list" => both(
            "Deleted",
            "delete",
            &format!("the list {}", list_named(args, output)),
        ),
        "set_owned" => {
            if args.get("owned").and_then(Value::as_bool) == Some(false) {
                both("Took", "take", &format!("{book} off your Owned list"))
            } else {
                both("Added", "add", &format!("{book} to your Owned list"))
            }
        }
        "create_goal" => both("Created", "create", "a reading goal"),
        "update_goal" => both("Changed", "change", "a reading goal"),
        "delete_goal" => both("Deleted", "delete", "a reading goal"),
        "never_recommend" => both(
            "Asked Hardcover never to recommend",
            "ask Hardcover never to recommend",
            &book,
        ),
        // A tool this table doesn't know yet: its name says what it is.
        other => both("Called", "call", other),
    }
}

/// Whether `tool`'s answer held the reader's private text: their notes,
/// their own reviews, or notes and quotes from their reading log. A write's
/// answer carries the whole entry, notes included, so it counts too.
pub fn touched_private(tool: &str, output: &Value) -> bool {
    if tool == "search_notes" {
        return true;
    }
    holds_private(output, tool == "reading_log")
}

fn holds_private(value: &Value, journal: bool) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, v)| {
            let filled = match v {
                Value::Null => false,
                Value::String(s) => !s.trim().is_empty(),
                _ => true,
            };
            (filled && (key == "notes" || key == "review" || (journal && key == "text")))
                || holds_private(v, journal)
        }),
        Value::Array(items) => items.iter().any(|v| holds_private(v, journal)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use hardcover_core::mcp::catalogue;
    use serde_json::json;

    use super::*;

    fn args(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    /// Every tool in the catalogue has a summary of its own, not the
    /// fallback that names the tool.
    #[test]
    fn every_tool_has_a_summary() {
        for tool in catalogue::tools() {
            let phrase = phrase(tool.name, &Map::new(), None, None);
            assert!(
                !phrase.done.starts_with("Called "),
                "{} has no summary",
                tool.name
            );
            assert!(!phrase.done.contains('_'), "{}: {}", tool.name, phrase.done);
            assert!(!phrase.asked.is_empty());
        }
    }

    #[test]
    fn summaries_read_as_the_reader_would_say_them() {
        let dune = Some("Dune");
        let library = phrase("library", &Map::new(), Some(&json!({"total": 25})), None);
        assert_eq!(library.done, "Read your library (25 books)");
        assert_eq!(library.asked_text(), "Asked to read your library");
        let shelf = phrase(
            "library",
            &args(json!({"status": "currently_reading"})),
            Some(&json!({"total": 4})),
            None,
        );
        assert_eq!(shelf.done, "Read your Currently reading shelf (4 books)");
        let notes = phrase("library_entry", &args(json!({"book_id": 1})), None, dune);
        assert_eq!(notes.done, "Read your entry for “Dune”");
        let rated = phrase(
            "set_rating",
            &args(json!({"book_id": 1, "rating": 4})),
            None,
            dune,
        );
        assert_eq!(rated.done, "Rated “Dune” 4 stars");
        let removed = phrase(
            "remove_from_library",
            &args(json!({"book_id": 7})),
            None,
            None,
        );
        assert_eq!(
            removed.asked_text(),
            "Asked to remove book 7 from your library"
        );
        let proposed = phrase(
            "propose_changes",
            &args(json!({"changes": vec![json!({}); 42]})),
            None,
            None,
        );
        assert_eq!(proposed.done, "Proposed 42 changes");
        let shown = phrase(
            "show_books",
            &args(json!({"title": "Cosy\nmysteries", "books": []})),
            Some(&json!({"shown": vec![1; 8]})),
            None,
        );
        assert_eq!(shown.done, "Showed 8 books: “Cosy mysteries”");
        let status = phrase(
            "set_status",
            &args(json!({"book_id": 1, "status": "read"})),
            None,
            dune,
        );
        assert_eq!(status.done, "Marked “Dune” as Read");
    }

    #[test]
    fn an_assistants_text_is_one_short_line() {
        let long = "word ".repeat(40);
        let searched = phrase("search", &args(json!({"query": long})), None, None);
        assert!(searched.done.chars().count() < 100, "{}", searched.done);
        assert!(searched.done.ends_with("…”"));
        assert_eq!(one_line("a\u{202e}b\nc"), "ab c");
        let long = format!("created the list “{}\n\u{2067}x”", "w".repeat(80));
        let line = plain_line(&long);
        assert!(!line.contains('\n') && !line.contains('\u{2067}'), "{line}");
        assert!(line.ends_with("x”"), "a notification's text isn't cut");
    }

    #[test]
    fn private_text_is_found_wherever_the_answer_carries_it() {
        assert!(touched_private("library_entry", &json!({"notes": "Mine."})));
        assert!(!touched_private(
            "library_entry",
            &json!({"has_notes": false})
        ));
        assert!(touched_private(
            "set_status",
            &json!({"entry": {"review": {"text": "Loved it"}}})
        ));
        assert!(!touched_private(
            "set_status",
            &json!({"entry": {"notes": ""}})
        ));
        assert!(touched_private(
            "reading_log",
            &json!({"entries": [{"kind": "note", "text": "Rocky!"}]})
        ));
        assert!(!touched_private(
            "reading_log",
            &json!({"entries": [{"kind": "progress"}]})
        ));
        assert!(!touched_private(
            "book",
            &json!({"third_party_text": {"text": "x"}})
        ));
        assert!(touched_private("search_notes", &json!({"matches": []})));
    }
}
