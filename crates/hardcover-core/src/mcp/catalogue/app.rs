//! The app itself: `open_in_app` and `show_books`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::parts::{boolean, integer, string};
use super::{Annotations, Tool, fields, id, input, object};
use crate::auth::scopes::READ_CATALOG;
use crate::{AuthorId, BookId, ListId, SeriesId};

/// What `open_in_app` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTarget {
    Book(BookId),
    Series(SeriesId),
    Author(AuthorId),
    List(ListId),
}

impl OpenTarget {
    const FIELDS: [&'static str; 4] = ["book_id", "series_id", "author_id", "list_id"];

    /// # Errors
    ///
    /// Returns a message for the model unless exactly one id is given.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &Self::FIELDS)?;
        let mut given = Vec::new();
        for name in Self::FIELDS {
            if let Some(value) = id(args, name)? {
                given.push((name, value));
            }
        }
        match given.as_slice() {
            [("book_id", n)] => Ok(Self::Book(BookId::new(*n))),
            [("series_id", n)] => Ok(Self::Series(SeriesId::new(*n))),
            [("author_id", n)] => Ok(Self::Author(AuthorId::new(*n))),
            [("list_id", n)] => Ok(Self::List(ListId::new(*n))),
            _ => Err("Give exactly one of book_id, series_id, author_id or list_id.".into()),
        }
    }
}

fn validate(args: &Map<String, Value>) -> Result<(), String> {
    OpenTarget::parse(args).map(|_| ())
}

/// Books a `show_books` page holds at most.
pub const SHOW_BOOKS_MAX: usize = 50;
/// The longest `show_books` title, in characters.
pub const SHOW_BOOKS_TITLE_MAX: usize = 80;
/// The longest `show_books` intro, in characters: a sentence or two.
pub const SHOW_BOOKS_INTRO_MAX: usize = 300;
/// The longest reason for one book, in characters: a line.
pub const SHOW_BOOKS_REASON_MAX: usize = 160;

/// One book of a `show_books` page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub book: BookId,
    /// Why this book, in a line.
    pub reason: Option<String>,
}

/// A `show_books` call: a page of books the assistant picked. Its text is
/// the assistant's, shown as plain text: whitespace (line breaks included)
/// is collapsed and control characters dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowBooksArgs {
    pub title: String,
    pub intro: Option<String>,
    /// In the assistant's order, each book once (a repeat keeps its first
    /// place and reason).
    pub books: Vec<Pick>,
}

impl ShowBooksArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is missing, too long
    /// or of the wrong type, or there are no books or too many.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["title", "intro", "books"])?;
        let title = plain(args.get("title"), "title", SHOW_BOOKS_TITLE_MAX)?
            .ok_or("`title` is required.")?;
        let intro = plain(args.get("intro"), "intro", SHOW_BOOKS_INTRO_MAX)?;
        let entries = match args.get("books") {
            None | Some(Value::Null) => return Err("`books` is required.".into()),
            Some(Value::Array(entries)) => entries,
            Some(_) => return Err("`books` must be a list of { book_id, reason }.".into()),
        };
        if entries.is_empty() {
            return Err("`books` must hold at least one book.".into());
        }
        if entries.len() > SHOW_BOOKS_MAX {
            return Err(format!(
                "`books` holds {} books; a page shows at most {SHOW_BOOKS_MAX}.",
                entries.len()
            ));
        }
        let mut books: Vec<Pick> = Vec::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            let Value::Object(entry) = entry else {
                return Err(format!(
                    "`books[{i}]` must be an object: {{ book_id, reason }}."
                ));
            };
            let entry =
                fields(entry, &["book_id", "reason"]).map_err(|e| format!("`books[{i}]`: {e}"))?;
            let book = id(entry, "book_id")
                .map_err(|e| format!("`books[{i}]`: {e}"))?
                .ok_or_else(|| format!("`books[{i}]` needs a `book_id`."))?;
            let reason = plain(
                entry.get("reason"),
                &format!("books[{i}].reason"),
                SHOW_BOOKS_REASON_MAX,
            )?;
            let book = BookId::new(book);
            if !books.iter().any(|p| p.book == book) {
                books.push(Pick { book, reason });
            }
        }
        Ok(Self {
            title,
            intro,
            books,
        })
    }
}

/// An optional string as one line of plain text: control characters and
/// bidirectional embeddings, overrides and isolates go (they could reverse
/// what follows them on the page), runs of whitespace (line breaks too)
/// become one space, and blank counts as absent. At most `max` characters.
fn plain(value: Option<&Value>, name: &str, max: usize) -> Result<Option<String>, String> {
    let text = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s,
        Some(_) => return Err(format!("`{name}` must be a string.")),
    };
    let words: Vec<String> = text
        .split(char::is_whitespace)
        .map(|w| {
            w.chars()
                .filter(|c| !c.is_control() && !is_bidi_control(*c))
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let text = words.join(" ");
    if text.is_empty() {
        return Ok(None);
    }
    let length = text.chars().count();
    if length > max {
        return Err(format!(
            "`{name}` is {length} characters; keep it to {max}."
        ));
    }
    Ok(Some(text))
}

/// U+202A–U+202E (embeddings and overrides) and U+2066–U+2069 (isolates).
/// The marks (U+200E, U+200F) and the zero-width non-joiner Persian needs
/// stay.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn validate_show_books(args: &Map<String, Value>) -> Result<(), String> {
    ShowBooksArgs::parse(args).map(|_| ())
}

pub(super) fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "open_in_app",
            title: "Open in Hardcover Desktop",
            description: "Shows a book, series, author or one of the reader's lists in the \
            Hardcover Desktop window and brings the window forward, so the reader can see \
            what you mean. Give exactly one id. Changes nothing in the library.",
            input_schema: input(
                json!({
                    "book_id": json!({ "type": "integer", "minimum": 1 }),
                    "series_id": json!({ "type": "integer", "minimum": 1 }),
                    "author_id": json!({ "type": "integer", "minimum": 1 }),
                    "list_id": json!({ "type": "integer", "minimum": 1 }),
                }),
                &[],
            ),
            output_schema: object(
                json!({
                    "opened": json!({ "type": "string", "enum": ["book", "series", "author", "list"] }),
                    "id": integer(),
                    "title": string(),
                }),
                &["opened", "id"],
            ),
            annotations: Annotations {
                read_only: false,
                destructive: false,
                idempotent: true,
                open_world: false,
            },
            scopes: &[],
            timeout: Duration::from_secs(30),
            validate,
        },
        show_books(),
    ]
}

fn show_books() -> Tool {
    Tool {
        name: "show_books",
        title: "Show books in Hardcover Desktop",
        description: "Opens a page of books you picked in the Hardcover Desktop window and \
            brings the window forward: each book with its cover, its shelf if it is on one, \
            your reason under its title, and Want to read one click away. Use it when you \
            recommend books or present a set of books to the reader, instead of only \
            listing them. Give a short title (\"Short, cozy sci-fi\"), an optional intro of a \
            sentence or two, and 1 to 50 books by book_id, in the order to show them, each \
            with an optional reason of one short line. Changes nothing in the library. \
            Answers how many books the page shows and the ids Hardcover doesn't know.",
        input_schema: input(
            json!({
                "title": json!({ "type": "string", "maxLength": SHOW_BOOKS_TITLE_MAX }),
                "intro": json!({ "type": "string", "maxLength": SHOW_BOOKS_INTRO_MAX }),
                "books": json!({
                    "type": "array",
                    "minItems": 1,
                    "maxItems": SHOW_BOOKS_MAX,
                    "items": {
                        "type": "object",
                        "properties": {
                            "book_id": { "type": "integer", "minimum": 1 },
                            "reason": { "type": "string", "maxLength": SHOW_BOOKS_REASON_MAX },
                        },
                        "required": ["book_id"],
                        "additionalProperties": false,
                    },
                }),
            }),
            &["title", "books"],
        ),
        output_schema: object(
            json!({
                "opened": boolean(),
                "shown": json!({ "type": "integer", "description": "Books on the page." }),
                "unknown": json!({
                    "type": "array",
                    "items": integer(),
                    "description": "Book ids Hardcover doesn't know, left off the page.",
                }),
                "still_loading": json!({
                    "type": "boolean",
                    "description": "The books hadn't loaded when this answered; the page fills in as they do.",
                }),
                "warning": string(),
            }),
            &["opened", "shown", "unknown"],
        ),
        annotations: Annotations::read(true),
        scopes: &[READ_CATALOG],
        timeout: Duration::from_secs(30),
        validate: validate_show_books,
    }
}
