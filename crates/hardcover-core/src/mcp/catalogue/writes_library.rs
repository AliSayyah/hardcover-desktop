//! The library's write tools: a book's status, progress, rating, review,
//! notes, reads and edition, and removing it. Each goes through the app's
//! own write path, so it shows in the window at once; the ones that destroy
//! something, and status changes that start or finish a read, ask the
//! reader in the app first.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::library::{STATUS_NAMES, entry_schema, status_from_name};
use super::parts::{boolean, integer};
use super::{Annotations, Tool, fields, input, object, required_id};
use crate::auth::scopes::{READ_CATALOG, READ_LIBRARY, WRITE_LIBRARY, WRITE_REVIEWS};
use crate::{BookId, Date, EditionId, Rating, ReadId, ReadingStatus};

/// How long a write may take.
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a call that may ask the reader in the app may take: the reader
/// has to see the question and answer it.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

/// A confirming tool's description: what it does, then that the reader is
/// asked in the app first.
macro_rules! asks {
    ($what:literal $(,)?) => {
        concat!(
            $what,
            " The reader is asked in Hardcover Desktop's window first (unless they turned \
             that off in its Settings); if they decline, nothing changes and the call fails \
             saying so."
        )
    };
}
pub(super) use asks;

// ----- arguments -----

/// An argument that may be left out, set to null, or given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field<T> {
    Absent,
    Null,
    Set(T),
}

/// A day, `YYYY-MM-DD`; null clears it.
pub(super) fn date_field(args: &Map<String, Value>, name: &str) -> Result<Field<Date>, String> {
    match args.get(name) {
        None => Ok(Field::Absent),
        Some(Value::Null) => Ok(Field::Null),
        Some(Value::String(s)) => s
            .trim()
            .parse::<Date>()
            .map(Field::Set)
            .map_err(|_| format!("`{name}` must be a day, YYYY-MM-DD, not `{s}`.")),
        Some(_) => Err(format!("`{name}` must be a day, YYYY-MM-DD.")),
    }
}

/// An optional true or false.
pub(super) fn flag(args: &Map<String, Value>, name: &str) -> Result<Option<bool>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("`{name}` must be true or false.")),
    }
}

/// A string as given, blank included; null counts as absent.
pub(super) fn raw_text(args: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{name}` must be a string.")),
    }
}

fn book(args: &Map<String, Value>) -> Result<BookId, String> {
    required_id(args, "book_id").map(BookId::new)
}

/// `set_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusArgs {
    pub book: BookId,
    pub status: ReadingStatus,
}

impl StatusArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "status"])?;
        let name = super::text(args, "status")?.ok_or("`status` is required.")?;
        let status = status_from_name(&name).ok_or_else(|| {
            format!(
                "`status` must be one of {}, not `{name}`.",
                STATUS_NAMES.join(", ")
            )
        })?;
        Ok(Self {
            book: book(args)?,
            status,
        })
    }
}

/// Where `update_progress` puts the reader, as given.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressInput {
    Page(u32),
    /// As the progress dialog takes it: "2:05", "5h 30m".
    Time(String),
    Percent(f64),
}

/// `update_progress`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressArgs {
    pub book: BookId,
    pub position: ProgressInput,
}

impl ProgressArgs {
    /// # Errors
    ///
    /// Returns a message for the model unless exactly one of `page`, `time`
    /// and `percent` is given, and right.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "page", "time", "percent"])?;
        let mut given = Vec::new();
        if let Some(page) = super::integer(args, "page")? {
            let page = u32::try_from(page)
                .map_err(|_| "`page` must be a page number, 0 or more.".to_owned())?;
            given.push(ProgressInput::Page(page));
        }
        if let Some(time) = super::text(args, "time")? {
            given.push(ProgressInput::Time(time));
        }
        match args.get("percent") {
            None | Some(Value::Null) => {}
            Some(value) => {
                let percent = match value {
                    Value::Number(n) => n.as_f64(),
                    Value::String(s) => s.trim().trim_end_matches('%').trim().parse().ok(),
                    _ => None,
                }
                .filter(|p: &f64| (0.0..=100.0).contains(p))
                .ok_or("`percent` must be a number from 0 to 100.")?;
                given.push(ProgressInput::Percent(percent));
            }
        }
        let book = book(args)?;
        match <[ProgressInput; 1]>::try_from(given) {
            Ok([position]) => Ok(Self { book, position }),
            Err(_) => Err("Give exactly one of `page`, `time` or `percent`.".into()),
        }
    }
}

/// `set_rating`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatingArgs {
    pub book: BookId,
    /// `None` clears it.
    pub rating: Option<Rating>,
}

impl RatingArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "rating"])?;
        let bad = "`rating` must be 0.5 to 5 in half stars, or null to clear it.";
        let rating = match args.get("rating") {
            None => return Err(format!("`rating` is required. {bad}")),
            Some(Value::Null) => None,
            Some(Value::Number(n)) => {
                // A half-star value is exact as f32.
                #[expect(clippy::cast_possible_truncation)]
                let value = n.as_f64().map(|v| v as f32);
                Some(value.and_then(Rating::new).ok_or(bad)?)
            }
            Some(_) => return Err(bad.into()),
        };
        Ok(Self {
            book: book(args)?,
            rating,
        })
    }
}

/// `set_review`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewArgs {
    pub book: BookId,
    pub markdown: String,
    /// `None` keeps the review's own flag (off for a new one).
    pub spoilers: Option<bool>,
}

impl ReviewArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "markdown", "spoilers"])?;
        let markdown = super::text(args, "markdown")?.ok_or(
            "`markdown` is required: the review's text. To delete a review, use delete_review.",
        )?;
        Ok(Self {
            book: book(args)?,
            markdown,
            spoilers: flag(args, "spoilers")?,
        })
    }
}

/// `set_notes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesArgs {
    pub book: BookId,
    /// Blank clears them.
    pub text: String,
}

impl NotesArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "text"])?;
        let text = raw_text(args, "text")?
            .ok_or("`text` is required: the notes in full. An empty string clears them.")?;
        Ok(Self {
            book: book(args)?,
            text,
        })
    }
}

/// `set_read_dates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadDatesArgs {
    pub book: BookId,
    pub read: ReadId,
    pub started: Field<Date>,
    pub finished: Field<Date>,
}

impl ReadDatesArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "read_id", "started", "finished"])?;
        let started = date_field(args, "started")?;
        let finished = date_field(args, "finished")?;
        if started == Field::Absent && finished == Field::Absent {
            return Err("Give `started`, `finished` or both.".into());
        }
        Ok(Self {
            book: book(args)?,
            read: ReadId::new(required_id(args, "read_id")?),
            started,
            finished,
        })
    }
}

/// `add_past_read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PastReadArgs {
    pub book: BookId,
    pub started: Option<Date>,
    pub finished: Date,
}

impl PastReadArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "started", "finished"])?;
        let finished = match date_field(args, "finished")? {
            Field::Set(day) => day,
            _ => return Err("`finished` is required: the day the read ended.".into()),
        };
        let started = match date_field(args, "started")? {
            Field::Set(day) => Some(day),
            _ => None,
        };
        if started.is_some_and(|s| s > finished) {
            return Err("`finished` can't be before `started`.".into());
        }
        Ok(Self {
            book: book(args)?,
            started,
            finished,
        })
    }
}

/// `set_edition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditionArgs {
    pub book: BookId,
    pub edition: EditionId,
}

impl EditionArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "edition_id"])?;
        Ok(Self {
            book: book(args)?,
            edition: EditionId::new(required_id(args, "edition_id")?),
        })
    }
}

/// `delete_read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadArgs {
    pub book: BookId,
    pub read: ReadId,
}

impl ReadArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["book_id", "read_id"])?;
        Ok(Self {
            book: book(args)?,
            read: ReadId::new(required_id(args, "read_id")?),
        })
    }
}

/// The `book_id` of a tool that takes only that.
///
/// # Errors
///
/// Returns a message for the model if it is missing or wrong.
pub fn book_only(args: &Map<String, Value>) -> Result<BookId, String> {
    book(fields(args, &["book_id"])?)
}

// ----- schemas -----

/// Annotations of a write.
pub(super) const fn write(destructive: bool, idempotent: bool) -> Annotations {
    Annotations {
        read_only: false,
        destructive,
        idempotent,
        open_world: false,
    }
}

fn id_schema() -> Value {
    json!({ "type": "integer", "minimum": 1 })
}

fn day_schema(description: &str) -> Value {
    json!({ "type": ["string", "null"], "description": description })
}

/// What a write on an entry answers: the entry as `library_entry` gives it,
/// after the write.
fn entry_output() -> Value {
    object(
        json!({
            "book_id": integer(),
            "changed": json!({
                "type": "boolean",
                "description": "False when the book already was as asked: nothing was sent.",
            }),
            "entry": entry_schema(),
            "warning": json!({
                "type": "string",
                "description": "Present when the change was made only in part: what didn't happen, and why.",
            }),
        }),
        &["book_id", "changed", "entry"],
    )
}

fn removed_output(what: &str) -> Value {
    object(
        json!({
            "book_id": integer(),
            what: boolean(),
        }),
        &["book_id", what],
    )
}

pub(super) fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "set_status",
            title: "Set a book's status",
            description: "Moves a book to a shelf: want_to_read, currently_reading, read, paused, \
                did_not_finish or ignored. A book not in the library is added with that status. \
                Moving to currently_reading starts a new read on Hardcover, and moving to read \
                finishes the open read today (or adds a read finished today): when that happens \
                to a book already in the library (except starting one from want_to_read), the \
                reader is asked in Hardcover Desktop's window first; if they decline, nothing \
                changes and the call fails saying so. Answers with the entry as library_entry \
                gives it.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "status": json!({ "type": "string", "enum": STATUS_NAMES }),
                }),
                &["book_id", "status"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| StatusArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "update_progress",
            title: "Update reading progress",
            description: "Sets where the reader is in a book in their library, on its current \
                read. Give exactly one of: `page`; `time` for an audiobook, as \"2:05\", \
                \"2:05:30\", \"5h 30m\", \"90m\" or \"5.5h\"; or `percent`, which is turned into \
                a page or a time with the edition's length (it fails when the length isn't \
                known). Books read on an audiobook edition count time, others pages: \
                library_entry's progress.unit says which. With no open read, this moves the book \
                to currently_reading and starts one, as the app's progress dialog does; on a \
                book that is read, paused or not finished, the reader is asked in Hardcover \
                Desktop's window first. A position at the end (the last page, the full time, \
                100%) finishes the read and moves the book to read, so the reader is asked \
                first then too, as set_status read asks. If they decline, nothing changes and \
                the call fails saying so.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "page": json!({ "type": "integer", "minimum": 0 }),
                    "time": json!({ "type": "string", "description": "An audiobook position: 2:05, 2:05:30, 5h 30m, 90m, 45s, 5.5h." }),
                    "percent": json!({ "type": "number", "minimum": 0, "maximum": 100 }),
                }),
                &["book_id"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| ProgressArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_rating",
            title: "Rate a book",
            description: "Sets the reader's own rating of a book in their library, 0.5 to 5 in \
                half stars, or clears it with null. The book's status stays as it is.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "rating": json!({
                        "type": ["number", "null"],
                        "minimum": 0.5,
                        "maximum": 5,
                        "multipleOf": 0.5,
                        "description": "Half stars from 0.5 to 5; null clears the rating.",
                    }),
                }),
                &["book_id", "rating"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: WRITE_TIMEOUT,
            validate: |a| RatingArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_review",
            title: "Write a review",
            description: "Writes or replaces the reader's own review of a book in their library, \
                in Markdown. An existing review keeps its date; a new one is dated today. \
                `spoilers` flags it as containing spoilers (left out: the review's own flag, off \
                for a new one). A review written on hardcover.app in its own editor's form can't \
                be replaced from here: the call fails, and the reader edits it on the website. \
                The book's status stays as it is.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "markdown": json!({ "type": "string", "description": "The whole review, in Markdown." }),
                    "spoilers": boolean(),
                }),
                &["book_id", "markdown"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY, WRITE_REVIEWS],
            timeout: WRITE_TIMEOUT,
            validate: |a| ReviewArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_notes",
            title: "Set private notes",
            description: "Replaces the reader's private notes on a book in their library with \
                `text`, whole; an empty string clears them. Read them first with library_entry \
                to add to them rather than replace them.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "text": json!({ "type": "string", "description": "The notes in full; empty clears them." }),
                }),
                &["book_id", "text"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: WRITE_TIMEOUT,
            validate: |a| NotesArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_read_dates",
            title: "Change a read's dates",
            description: "Changes when one read of a book (a `read_id` from library_entry) \
                started or finished. Leave a date out to keep it; null clears a start date. An \
                open read has no finish date to set: finishing it is set_status read.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "read_id": id_schema(),
                    "started": day_schema("A day, YYYY-MM-DD; null clears it."),
                    "finished": day_schema("A day, YYYY-MM-DD, for a finished read."),
                }),
                &["book_id", "read_id"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: WRITE_TIMEOUT,
            validate: |a| ReadDatesArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "add_past_read",
            title: "Add a past read",
            description: "Adds a finished read of a book in the reader's library, for a time \
                they read it before: `finished` is required, `started` optional. It goes on the \
                entry's edition. Its status stays as it is.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "started": day_schema("A day, YYYY-MM-DD."),
                    "finished": day_schema("A day, YYYY-MM-DD."),
                }),
                &["book_id", "finished"],
            ),
            output_schema: entry_output(),
            annotations: write(false, false),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: WRITE_TIMEOUT,
            validate: |a| PastReadArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "set_edition",
            title: "Change a book's edition",
            description: "Sets which edition of a book in the library the reader has (an \
                `edition_id` of that book, from book's editions). The open read moves to it at \
                the same percentage, so progress is counted in its unit: pages, or time for an \
                audiobook. If the read can't be moved, the edition still changes and the answer \
                has a `warning` saying so.",
            input_schema: input(
                json!({
                    "book_id": id_schema(),
                    "edition_id": id_schema(),
                }),
                &["book_id", "edition_id"],
            ),
            output_schema: entry_output(),
            annotations: write(false, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY, READ_CATALOG],
            timeout: WRITE_TIMEOUT,
            validate: |a| EditionArgs::parse(a).map(|_| ()),
        },
        Tool {
            name: "remove_from_library",
            title: "Remove a book from the library",
            description: asks!(
                "Removes a book from the reader's library: its status, rating, progress and \
                 reading dates are deleted from Hardcover.",
            ),
            input_schema: input(json!({ "book_id": id_schema() }), &["book_id"]),
            output_schema: removed_output("removed"),
            annotations: write(true, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| book_only(a).map(|_| ()),
        },
        Tool {
            name: "delete_review",
            title: "Delete a review",
            description: asks!(
                "Deletes the reader's own review of a book: its text, spoiler flag and date. \
                 The book stays in the library.",
            ),
            input_schema: input(json!({ "book_id": id_schema() }), &["book_id"]),
            output_schema: entry_output(),
            annotations: write(true, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY, WRITE_REVIEWS],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| book_only(a).map(|_| ()),
        },
        Tool {
            name: "delete_read",
            title: "Delete a read",
            description: asks!(
                "Deletes one read of a book (a `read_id` from library_entry): its dates and \
                 progress. The book stays in the library.",
            ),
            input_schema: input(
                json!({ "book_id": id_schema(), "read_id": id_schema() }),
                &["book_id", "read_id"],
            ),
            output_schema: entry_output(),
            annotations: write(true, true),
            scopes: &[READ_LIBRARY, WRITE_LIBRARY],
            timeout: CONFIRM_TIMEOUT,
            validate: |a| ReadArgs::parse(a).map(|_| ()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else {
            unreachable!()
        };
        map
    }

    #[test]
    fn a_rating_is_half_stars_or_null() {
        let rated = RatingArgs::parse(&args(json!({ "book_id": 1, "rating": 4.5 }))).unwrap();
        assert_eq!(rated.rating, Rating::new(4.5));
        let cleared = RatingArgs::parse(&args(json!({ "book_id": 1, "rating": null }))).unwrap();
        assert_eq!(cleared.rating, None);
        assert!(RatingArgs::parse(&args(json!({ "book_id": 1 }))).is_err());
        assert!(RatingArgs::parse(&args(json!({ "book_id": 1, "rating": 4.2 }))).is_err());
        assert!(RatingArgs::parse(&args(json!({ "book_id": 1, "rating": 0 }))).is_err());
    }

    #[test]
    fn empty_notes_clear_them_and_absent_ones_are_refused() {
        let notes = NotesArgs::parse(&args(json!({ "book_id": 1, "text": "" }))).unwrap();
        assert_eq!(notes.text, "");
        assert!(NotesArgs::parse(&args(json!({ "book_id": 1 }))).is_err());
        assert!(NotesArgs::parse(&args(json!({ "book_id": 1, "text": null }))).is_err());
    }

    #[test]
    fn progress_takes_exactly_one_place() {
        let page = ProgressArgs::parse(&args(json!({ "book_id": 1, "page": 12 }))).unwrap();
        assert_eq!(page.position, ProgressInput::Page(12));
        let time = ProgressArgs::parse(&args(json!({ "book_id": 1, "time": "2:05" }))).unwrap();
        assert_eq!(time.position, ProgressInput::Time("2:05".into()));
        let percent =
            ProgressArgs::parse(&args(json!({ "book_id": 1, "percent": "42%" }))).unwrap();
        assert_eq!(percent.position, ProgressInput::Percent(42.0));
        assert!(ProgressArgs::parse(&args(json!({ "book_id": 1 }))).is_err());
        assert!(
            ProgressArgs::parse(&args(json!({ "book_id": 1, "page": 1, "time": "1h" }))).is_err()
        );
        assert!(ProgressArgs::parse(&args(json!({ "book_id": 1, "percent": 120 }))).is_err());
    }

    #[test]
    fn read_dates_tell_absent_from_null() {
        let dates = ReadDatesArgs::parse(&args(
            json!({ "book_id": 1, "read_id": 2, "started": null, "finished": "2026-01-02" }),
        ))
        .unwrap();
        assert_eq!(dates.started, Field::Null);
        assert_eq!(dates.finished, Field::Set("2026-01-02".parse().unwrap()));
        assert!(ReadDatesArgs::parse(&args(json!({ "book_id": 1, "read_id": 2 }))).is_err());
        let past = PastReadArgs::parse(&args(
            json!({ "book_id": 1, "started": "2026-02-01", "finished": "2026-01-01" }),
        ));
        assert!(past.is_err(), "finished before started");
    }
}
