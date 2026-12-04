//! Proposals: a batch of changes the assistant proposes and the reader
//! reviews in Hardcover Desktop's window, approving all or some of them,
//! before the app applies them as one job (`propose_changes`), and where
//! that stands (`proposal_status`).
//!
//! Each change mirrors one of the write tools, its arguments parsed by that
//! tool's own parser; deleting anything is never proposed.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::library::{STATUS_NAMES, status_from_name};
use super::parts::{integer, string};
use super::writes_account::{ListBookArgs, OwnedArgs, series_only};
use super::writes_library::{
    Field, PastReadArgs, ProgressArgs, ProgressInput, RatingArgs, ReadDatesArgs, StatusArgs,
    date_field,
};
use super::{Annotations, Tool, fields, input, object, required_id};
use crate::auth::scopes::{
    READ_CATALOG, READ_LIBRARY, READ_LISTS, READ_SOCIAL, WRITE_LIBRARY, WRITE_LISTS, WRITE_SOCIAL,
};
use crate::{BookId, Date, EditionId, ListId, Rating, ReadId, ReadingStatus, SeriesId};

/// The most changes one proposal holds.
pub const MAX_CHANGES: usize = 500;

/// The longest `proposal_status` waits for something to change.
pub const MAX_WAIT_SECONDS: u64 = 50;

/// How many changes one `proposal_status` answer lists.
pub const STATUS_PAGE: usize = 100;

/// The longest a proposal's title is kept, in characters.
const TITLE_MAX: usize = 80;

/// The longest a summary or a reason is kept, in characters.
const SUMMARY_MAX: usize = 400;
const REASON_MAX: usize = 200;

/// What one change does.
#[derive(Debug, Clone, PartialEq)]
pub enum ChangeKind {
    /// Puts the book in the library with `status`, on `edition` when given;
    /// a book already in the library stays as it is (moving it is
    /// `SetStatus`). `date` dates the
    /// read Currently reading starts or Read finishes (else today).
    AddToLibrary {
        status: ReadingStatus,
        edition: Option<EditionId>,
        date: Option<Date>,
    },
    /// As `set_status`, `date` as for [`ChangeKind::AddToLibrary`].
    SetStatus {
        status: ReadingStatus,
        date: Option<Date>,
    },
    /// As `set_rating`: `None` clears it.
    SetRating(Option<Rating>),
    /// As `set_read_dates`.
    SetReadDates {
        read: ReadId,
        started: Field<Date>,
        finished: Field<Date>,
    },
    /// As `add_past_read`.
    AddPastRead {
        started: Option<Date>,
        finished: Date,
    },
    /// As `update_progress`.
    UpdateProgress(ProgressInput),
    AddToList(ListId),
    RemoveFromList(ListId),
    /// As `set_owned`.
    SetOwned(bool),
    /// As `follow_series`: the change's subject is the series.
    FollowSeries,
}

/// The kinds' names in this protocol, in the catalogue's order.
pub const CHANGE_NAMES: [&str; 10] = [
    "add_to_library",
    "set_status",
    "set_rating",
    "set_read_dates",
    "add_past_read",
    "update_progress",
    "add_to_list",
    "remove_from_list",
    "set_owned",
    "follow_series",
];

impl ChangeKind {
    /// Its name in this protocol.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::AddToLibrary { .. } => "add_to_library",
            Self::SetStatus { .. } => "set_status",
            Self::SetRating(_) => "set_rating",
            Self::SetReadDates { .. } => "set_read_dates",
            Self::AddPastRead { .. } => "add_past_read",
            Self::UpdateProgress(_) => "update_progress",
            Self::AddToList(_) => "add_to_list",
            Self::RemoveFromList(_) => "remove_from_list",
            Self::SetOwned(_) => "set_owned",
            Self::FollowSeries => "follow_series",
        }
    }

    /// The scopes applying it needs, as the write tool it mirrors needs
    /// them (`set_owned`: adding goes through the library, taking off
    /// through the list).
    #[must_use]
    pub fn scopes(&self) -> &'static [&'static str] {
        match self {
            Self::AddToLibrary {
                edition: Some(_), ..
            } => &[READ_LIBRARY, WRITE_LIBRARY, READ_CATALOG],
            Self::AddToLibrary { .. }
            | Self::SetStatus { .. }
            | Self::SetRating(_)
            | Self::SetReadDates { .. }
            | Self::AddPastRead { .. }
            | Self::UpdateProgress(_) => &[READ_LIBRARY, WRITE_LIBRARY],
            Self::AddToList(_) | Self::RemoveFromList(_) => {
                &[READ_LISTS, WRITE_LISTS, READ_CATALOG]
            }
            Self::SetOwned(true) => &[READ_LIBRARY, READ_LISTS, WRITE_LIBRARY],
            Self::SetOwned(false) => &[READ_LIBRARY, READ_LISTS, WRITE_LISTS],
            Self::FollowSeries => &[READ_SOCIAL, WRITE_SOCIAL],
        }
    }
}

/// What a change is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subject {
    Book(BookId),
    Series(SeriesId),
}

/// One change of a proposal.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedChange {
    pub subject: Subject,
    pub kind: ChangeKind,
    /// Why the assistant proposes it, in one line.
    pub reason: Option<String>,
}

impl ProposedChange {
    /// The book it is about, unless it is about a series.
    #[must_use]
    pub fn book(&self) -> Option<BookId> {
        match self.subject {
            Subject::Book(book) => Some(book),
            Subject::Series(_) => None,
        }
    }
}

/// `propose_changes`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposalArgs {
    pub title: String,
    pub summary: Option<String>,
    pub changes: Vec<ProposedChange>,
}

/// `text` cut to `max` characters, ending in "…" when cut, with control
/// characters as spaces: it is shown in the window as the assistant's
/// words, on one line.
fn one_line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() > max {
        let cut: String = cleaned.chars().take(max - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        cleaned
    }
}

/// An optional day for a status change: only with a status that starts or
/// finishes a read.
fn status_date(args: &Map<String, Value>, status: ReadingStatus) -> Result<Option<Date>, String> {
    let day = match date_field(args, "date")? {
        Field::Set(day) => day,
        Field::Absent | Field::Null => return Ok(None),
    };
    if matches!(
        status,
        ReadingStatus::CurrentlyReading | ReadingStatus::Read
    ) {
        Ok(Some(day))
    } else {
        Err(
            "`date` dates the read that currently_reading starts or read finishes; leave it out \
             for other statuses."
                .into(),
        )
    }
}

/// `args` without `names`.
fn without(args: &Map<String, Value>, names: &[&str]) -> Map<String, Value> {
    args.iter()
        .filter(|(k, _)| !names.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

impl ProposedChange {
    /// One change, as given: `change` names its kind, `reason` is optional,
    /// and the rest are the arguments of the write tool it mirrors.
    ///
    /// # Errors
    ///
    /// Returns a message for the model if it is malformed.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let Value::Object(args) = value else {
            return Err("must be an object.".into());
        };
        let name = super::text(args, "change")?
            .ok_or_else(|| format!("`change` is required: one of {}.", CHANGE_NAMES.join(", ")))?;
        let reason = super::text(args, "reason")?.map(|r| one_line(&r, REASON_MAX));
        let rest = without(args, &["change", "reason"]);
        let book = |args: &Map<String, Value>| required_id(args, "book_id").map(BookId::new);
        let (subject, kind) = match name.as_str() {
            "add_to_library" => {
                let rest = fields(&rest, &["book_id", "status", "edition_id", "date"])?;
                let status = match super::text(rest, "status")? {
                    None => ReadingStatus::WantToRead,
                    Some(name) => status_from_name(&name).ok_or_else(|| {
                        format!(
                            "`status` must be one of {}, not `{name}`.",
                            STATUS_NAMES.join(", ")
                        )
                    })?,
                };
                let edition = super::id(rest, "edition_id")?.map(EditionId::new);
                (
                    Subject::Book(book(rest)?),
                    ChangeKind::AddToLibrary {
                        status,
                        edition,
                        date: status_date(rest, status)?,
                    },
                )
            }
            "set_status" => {
                let args = StatusArgs::parse(&without(&rest, &["date"]))?;
                (
                    Subject::Book(args.book),
                    ChangeKind::SetStatus {
                        status: args.status,
                        date: status_date(&rest, args.status)?,
                    },
                )
            }
            "set_rating" => {
                let args = RatingArgs::parse(&rest)?;
                (Subject::Book(args.book), ChangeKind::SetRating(args.rating))
            }
            "set_read_dates" => {
                let args = ReadDatesArgs::parse(&rest)?;
                (
                    Subject::Book(args.book),
                    ChangeKind::SetReadDates {
                        read: args.read,
                        started: args.started,
                        finished: args.finished,
                    },
                )
            }
            "add_past_read" => {
                let args = PastReadArgs::parse(&rest)?;
                (
                    Subject::Book(args.book),
                    ChangeKind::AddPastRead {
                        started: args.started,
                        finished: args.finished,
                    },
                )
            }
            "update_progress" => {
                let args = ProgressArgs::parse(&rest)?;
                (
                    Subject::Book(args.book),
                    ChangeKind::UpdateProgress(args.position),
                )
            }
            "add_to_list" | "remove_from_list" => {
                let args = ListBookArgs::parse(&rest)?;
                let kind = if name == "add_to_list" {
                    ChangeKind::AddToList(args.list)
                } else {
                    ChangeKind::RemoveFromList(args.list)
                };
                (Subject::Book(args.book), kind)
            }
            "set_owned" => {
                let args = OwnedArgs::parse(&rest)?;
                (Subject::Book(args.book), ChangeKind::SetOwned(args.owned))
            }
            "follow_series" => (
                Subject::Series(series_only(&rest)?),
                ChangeKind::FollowSeries,
            ),
            other => {
                return Err(format!(
                    "`change` must be one of {}, not `{other}`. Deleting or removing anything \
                     but a book from a list can't be proposed.",
                    CHANGE_NAMES.join(", ")
                ));
            }
        };
        Ok(Self {
            subject,
            kind,
            reason,
        })
    }
}

impl ProposalArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument, or any change, is
    /// wrong: the whole proposal is refused, naming the change.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["title", "summary", "changes"])?;
        let title = super::text(args, "title")?
            .ok_or("`title` is required: a few words saying what the changes are for.")?;
        let summary = super::text(args, "summary")?.map(|s| one_line(&s, SUMMARY_MAX));
        let Some(Value::Array(given)) = args.get("changes") else {
            return Err("`changes` is required: a list of changes.".into());
        };
        if given.is_empty() {
            return Err("`changes` is empty: propose at least one change.".into());
        }
        if given.len() > MAX_CHANGES {
            return Err(format!(
                "`changes` holds {} changes; one proposal takes at most {MAX_CHANGES}. Split it.",
                given.len()
            ));
        }
        let changes = given
            .iter()
            .enumerate()
            .map(|(ix, change)| {
                ProposedChange::parse(change).map_err(|e| {
                    let named = change
                        .get("change")
                        .and_then(Value::as_str)
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default();
                    format!("changes[{ix}]{named}: {e}")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            title: one_line(&title, TITLE_MAX),
            summary,
            changes,
        })
    }
}

/// `proposal_status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalStatusArgs {
    pub proposal: String,
    /// How long to wait for the state or the progress to move.
    pub wait: Duration,
    /// The first change listed.
    pub offset: usize,
}

impl ProposalStatusArgs {
    /// # Errors
    ///
    /// Returns a message for the model if an argument is wrong.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        let args = fields(args, &["proposal_id", "wait_seconds", "cursor"])?;
        let proposal = super::text(args, "proposal_id")?
            .ok_or("`proposal_id` is required: the one propose_changes answered with.")?;
        let wait = match super::integer(args, "wait_seconds")? {
            None => 0,
            Some(n) => u64::try_from(n)
                .ok()
                .filter(|n| *n <= MAX_WAIT_SECONDS)
                .ok_or_else(|| format!("`wait_seconds` must be from 0 to {MAX_WAIT_SECONDS}."))?,
        };
        Ok(Self {
            proposal,
            wait: Duration::from_secs(wait),
            offset: super::cursor(args)?,
        })
    }
}

// ----- schemas -----

/// A proposal's states, in this protocol.
pub const STATE_NAMES: [&str; 5] = [
    "awaiting_review",
    "applying",
    "done",
    "discarded",
    "expired",
];

/// What became of one change, in this protocol.
pub const OUTCOME_NAMES: [&str; 5] = ["pending", "applied", "failed", "skipped", "already"];

fn counts_schema() -> Value {
    object(
        json!({
            "total": integer(),
            "approved": json!({ "type": "integer", "description": "Changes the reader left checked (all of them until they review)." }),
            "applied": integer(),
            "failed": integer(),
            "skipped_by_reader": integer(),
            "already_done": json!({ "type": "integer", "description": "Changes that were already so: nothing to send." }),
        }),
        &[
            "total",
            "approved",
            "applied",
            "failed",
            "skipped_by_reader",
            "already_done",
        ],
    )
}

fn change_schema() -> Value {
    let id = json!({ "type": "integer", "minimum": 1 });
    let day = |d: &str| json!({ "type": ["string", "null"], "description": d });
    json!({
        "type": "object",
        "properties": {
            "change": json!({ "type": "string", "enum": CHANGE_NAMES }),
            "reason": json!({ "type": "string", "description": "Why you propose it, in one line the reader sees beside it." }),
            "book_id": id,
            "series_id": id,
            "list_id": id,
            "read_id": id,
            "edition_id": id,
            "status": json!({ "type": "string", "enum": STATUS_NAMES }),
            "date": day("add_to_library and set_status: the day the read that currently_reading starts or read finishes is dated (YYYY-MM-DD; today when left out)."),
            "rating": json!({ "type": ["number", "null"], "minimum": 0.5, "maximum": 5, "multipleOf": 0.5 }),
            "started": day("A day, YYYY-MM-DD."),
            "finished": day("A day, YYYY-MM-DD."),
            "page": json!({ "type": "integer", "minimum": 0 }),
            "time": json!({ "type": "string" }),
            "percent": json!({ "type": "number", "minimum": 0, "maximum": 100 }),
            "owned": json!({ "type": "boolean" }),
        },
        "required": ["change"],
    })
}

fn validate_proposal(args: &Map<String, Value>) -> Result<(), String> {
    ProposalArgs::parse(args).map(|_| ())
}

fn validate_status(args: &Map<String, Value>) -> Result<(), String> {
    ProposalStatusArgs::parse(args).map(|_| ())
}

pub(super) fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "propose_changes",
            title: "Propose changes for review",
            description: "Proposes a batch of changes (up to 500) that the reader reviews in \
                Hardcover Desktop's window, approving all or some, and then applies there as one \
                job with one Undo: for imports and bulk work (\"mark these 40 as read with these \
                dates\", \"add this series to want_to_read in order\"), and whenever you'd \
                otherwise make many changes one call at a time. It answers at once with a \
                `proposal_id` while the reader reviews; follow it with proposal_status. Each \
                change is an object with `change`, an optional one-line `reason` the reader sees, \
                and the arguments of the write tool it mirrors: add_to_library (book_id, status: \
                default want_to_read, optional edition_id; a book already in the library, \
                ignored included, stays as it is), set_status (book_id, status: moves a book \
                already in the library, or adds it), set_rating, \
                set_read_dates, add_past_read, update_progress, add_to_list, remove_from_list, \
                set_owned, follow_series (series_id). add_to_library and set_status take an \
                optional `date` for the read that currently_reading starts or read finishes, so \
                an import makes one read finished on the right day. Changes apply in the order \
                given, so put a book's add_to_library before its rating. Nothing is deleted. A \
                malformed change refuses the whole proposal; a change that is already so, or \
                can't be made any more, shows as such to the reader and isn't an error.",
            input_schema: input(
                json!({
                    "title": json!({ "type": "string", "description": "A few words: \"Import from Goodreads\"." }),
                    "summary": json!({ "type": "string", "description": "One or two sentences for the reader." }),
                    "changes": json!({
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_CHANGES,
                        "items": change_schema(),
                    }),
                }),
                &["title", "changes"],
            ),
            output_schema: object(
                json!({
                    "proposal_id": string(),
                    "state": json!({ "type": "string", "enum": STATE_NAMES }),
                    "counts": counts_schema(),
                }),
                &["proposal_id", "state", "counts"],
            ),
            annotations: Annotations {
                read_only: false,
                destructive: false,
                idempotent: false,
                open_world: false,
            },
            scopes: &[READ_LIBRARY],
            timeout: Duration::from_secs(60),
            validate: validate_proposal,
        },
        Tool {
            name: "proposal_status",
            title: "Where a proposal stands",
            description: "Where a proposal from propose_changes stands: awaiting_review, \
                applying, done, discarded (the reader turned it down) or expired (nobody \
                reviewed it in 24 hours), with counts and each change's outcome (pending, \
                applied, failed with its error, skipped by the reader, or already so). `approved` \
                counts the changes checked on the review page: every one until the reader \
                unticks some, and nothing is applied before they press Apply. \
                `wait_seconds` (up to 50) waits until the state or the progress moves, so poll \
                with it rather than quickly. Proposals last until the app quits or the reader \
                signs out. Lists 100 changes at a time: pass `next_cursor` for the next.",
            input_schema: input(
                json!({
                    "proposal_id": string(),
                    "wait_seconds": json!({ "type": "integer", "minimum": 0, "maximum": MAX_WAIT_SECONDS }),
                    "cursor": string(),
                }),
                &["proposal_id"],
            ),
            output_schema: object(
                json!({
                    "proposal_id": string(),
                    "title": string(),
                    "state": json!({ "type": "string", "enum": STATE_NAMES }),
                    "counts": counts_schema(),
                    "changes": json!({
                        "type": "array",
                        "items": object(
                            json!({
                                "index": integer(),
                                "change": json!({ "type": "string", "enum": CHANGE_NAMES }),
                                "book_id": integer(),
                                "series_id": integer(),
                                "outcome": json!({ "type": "string", "enum": OUTCOME_NAMES }),
                                "error": string(),
                            }),
                            &["index", "change", "outcome"],
                        ),
                    }),
                    "next_cursor": string(),
                }),
                &["proposal_id", "title", "state", "counts", "changes"],
            ),
            annotations: Annotations::read(false),
            scopes: &[],
            timeout: Duration::from_secs(60),
            validate: validate_status,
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
    fn a_proposal_parses_every_kind_with_its_tools_parser() {
        let parsed = ProposalArgs::parse(&args(json!({
            "title": "  Import\nfrom Goodreads ",
            "changes": [
                { "change": "add_to_library", "book_id": 1, "status": "read", "date": "2024-03-03", "reason": "On your Goodreads shelf" },
                { "change": "add_to_library", "book_id": 2 },
                { "change": "set_status", "book_id": 3, "status": "paused" },
                { "change": "set_rating", "book_id": 1, "rating": 4 },
                { "change": "set_read_dates", "book_id": 1, "read_id": 9, "started": null },
                { "change": "add_past_read", "book_id": 1, "finished": "2020-01-01" },
                { "change": "update_progress", "book_id": 3, "percent": 40 },
                { "change": "add_to_list", "book_id": 3, "list_id": 7 },
                { "change": "remove_from_list", "book_id": 3, "list_id": 7 },
                { "change": "set_owned", "book_id": 3, "owned": true },
                { "change": "follow_series", "series_id": 5 },
            ],
        })))
        .unwrap();
        assert_eq!(parsed.title, "Import from Goodreads");
        assert_eq!(parsed.changes.len(), 11);
        assert_eq!(
            parsed.changes[0].kind,
            ChangeKind::AddToLibrary {
                status: ReadingStatus::Read,
                edition: None,
                date: Some("2024-03-03".parse().unwrap()),
            }
        );
        assert_eq!(
            parsed.changes[0].reason.as_deref(),
            Some("On your Goodreads shelf")
        );
        assert_eq!(
            parsed.changes[1].kind,
            ChangeKind::AddToLibrary {
                status: ReadingStatus::WantToRead,
                edition: None,
                date: None,
            },
            "want to read by default"
        );
        assert_eq!(
            parsed.changes[10].subject,
            Subject::Series(SeriesId::new(5))
        );
        let names: Vec<_> = parsed.changes.iter().map(|c| c.kind.name()).collect();
        for name in CHANGE_NAMES {
            assert!(names.contains(&name), "{name}");
        }
    }

    #[test]
    fn one_bad_change_refuses_the_proposal_naming_it() {
        let bad = |change: Value| {
            ProposalArgs::parse(&args(json!({ "title": "T", "changes": [
                { "change": "set_rating", "book_id": 1, "rating": 4 },
                change,
            ]})))
            .unwrap_err()
        };
        let e = bad(json!({ "change": "set_rating", "book_id": 1, "rating": 4.2 }));
        assert!(e.starts_with("changes[1] (set_rating): `rating`"), "{e}");
        let e = bad(json!({ "change": "delete_read", "book_id": 1, "read_id": 2 }));
        assert!(e.contains("must be one of"), "{e}");
        let e = bad(json!({ "book_id": 1 }));
        assert!(e.contains("`change` is required"), "{e}");
        let e = bad(
            json!({ "change": "set_status", "book_id": 1, "status": "paused", "date": "2024-01-01" }),
        );
        assert!(e.contains("`date` dates the read"), "{e}");
        let e = bad(json!({ "change": "set_owned", "book_id": 1, "owned": true, "list_id": 3 }));
        assert!(e.contains("Unknown argument `list_id`"), "{e}");
        assert!(
            ProposalArgs::parse(&args(json!({ "title": "T", "changes": [] }))).is_err(),
            "empty"
        );
        let many: Vec<Value> = (0..=MAX_CHANGES)
            .map(|i| json!({ "change": "add_to_library", "book_id": i + 1 }))
            .collect();
        let e = ProposalArgs::parse(&args(json!({ "title": "T", "changes": many }))).unwrap_err();
        assert!(e.contains("at most 500"), "{e}");
        assert!(
            ProposalArgs::parse(&args(
                json!({ "changes": [{ "change": "follow_series", "series_id": 1 }] })
            ))
            .is_err(),
            "a title is required"
        );
    }

    #[test]
    fn a_status_call_waits_at_most_fifty_seconds() {
        let ok =
            ProposalStatusArgs::parse(&args(json!({ "proposal_id": "p1", "wait_seconds": 50 })))
                .unwrap();
        assert_eq!(ok.wait, Duration::from_secs(50));
        assert!(
            ProposalStatusArgs::parse(&args(json!({ "proposal_id": "p1", "wait_seconds": 51 })))
                .is_err()
        );
        assert!(ProposalStatusArgs::parse(&args(json!({}))).is_err());
    }

    #[test]
    fn owned_needs_the_scope_its_direction_writes_with() {
        assert!(ChangeKind::SetOwned(true).scopes().contains(&WRITE_LIBRARY));
        assert!(ChangeKind::SetOwned(false).scopes().contains(&WRITE_LISTS));
        assert!(ChangeKind::FollowSeries.scopes().contains(&WRITE_SOCIAL));
    }
}
