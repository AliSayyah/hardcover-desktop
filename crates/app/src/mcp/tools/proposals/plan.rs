//! What each change of a proposal would do to the reader's account as it is
//! now: the before and after the review page shows ("Want to read → Read,
//! finished Mar 3, 2024", "Not rated → ★ 4"), that it is already so, or why
//! it can't be made. Pure: the caller gathers the facts from the models.
//!
//! A book's changes are planned in order, each against the book as the
//! approved changes before it would leave it ([`Projected`]), so a rating
//! after the add that puts the book in the library isn't "not in your
//! library". The words a change's question would have said (it starts or
//! finishes a read, it shows in the reader's activity) go in its `note`,
//! which is what the reader agrees to; the page asks nothing, so the row
//! says it, less what its before and after already say (`said`).

use hardcover_core::mcp::catalogue::{ChangeKind, Field, ProposedChange};
use hardcover_core::{Date, LibraryEntry, ListId, ProgressUpdate, Rating, ReadingStatus};

use super::super::writes_library::{current_position, position, position_said, progress_question};
use crate::format::{date_text, rating_text, read_dates_text, status_label};
use crate::library::writes::{StatusChange, status_change};

/// What a change would do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// It would change something: what it is now (when that says anything),
    /// what it would be, and what the question it replaces would have said.
    Change {
        before: Option<String>,
        after: String,
        note: Option<String>,
        /// What the row's caption says of the note (perhaps nothing), when
        /// the before and after already say part of it ("finished Mar 3,
        /// 2024"); `None`: the note.
        said: Option<Option<String>>,
        /// Worked out from what an earlier change of the proposal would
        /// leave, not from the library: decided again as it is sent.
        provisional: bool,
    },
    /// It is already so: nothing to send.
    Already(String),
    /// It can't be made: why.
    Cannot(String),
    /// Not known yet: the lists or the follows are still loading.
    Unknown,
}

impl Plan {
    fn change(before: Option<String>, after: String) -> Self {
        Self::Change {
            before,
            after,
            note: None,
            said: None,
            provisional: false,
        }
    }

    fn noted(mut self, noted: Option<String>) -> Self {
        if let Self::Change { note, .. } = &mut self {
            *note = noted;
        }
        self
    }

    /// The caption for the note, when not the note itself.
    fn said(mut self, caption: Option<String>) -> Self {
        if let Self::Change { said, .. } = &mut self {
            *said = Some(caption);
        }
        self
    }

    fn provisional(mut self, is: bool) -> Self {
        if let Self::Change { provisional, .. } = &mut self {
            *provisional = is;
        }
        self
    }

    /// What the row's caption says of the change, beyond its before and
    /// after.
    pub fn caption(&self) -> Option<&str> {
        match self {
            Self::Change {
                said: Some(said), ..
            } => said.as_deref(),
            Self::Change { note, .. } => note.as_deref(),
            _ => None,
        }
    }

    pub fn is_change(&self) -> bool {
        matches!(self, Self::Change { .. })
    }

    /// Whether a change planned so when the reader pressed Apply (`self`)
    /// may be sent now that it plans as `now`: the effect the reader agreed
    /// to (what its question would have said) must be the effect it has. A
    /// plan worked out from an earlier change of the proposal, or before the
    /// lists or follows were known, agreed to no question, so only a change
    /// that asks none may go.
    pub fn still_agreed(&self, now: &Plan) -> bool {
        match (self, now) {
            (Self::Unknown, Self::Change { note, .. }) => note.is_none(),
            (
                Self::Change {
                    note: agreed,
                    provisional,
                    ..
                },
                Self::Change { note, .. },
            ) => note == agreed || (*provisional && note.is_none()),
            _ => false,
        }
    }
}

/// A book as the approved changes before one would leave it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Projected {
    /// Whether the book is (or would be) in the library.
    pub in_library: bool,
    /// Whether that differs from the library: an earlier change would make
    /// it so.
    pub changed: bool,
    pub status: Option<ReadingStatus>,
    pub rating: Option<Rating>,
    /// Reads an earlier change adds: (started, finished).
    pub added_reads: Vec<(Option<Date>, Option<Date>)>,
}

impl Projected {
    /// The book as the library has it.
    pub fn of(entry: Option<&LibraryEntry>) -> Self {
        Self {
            in_library: entry.is_some(),
            changed: false,
            status: entry.map(|e| e.status),
            rating: entry.and_then(|e| e.rating),
            added_reads: Vec::new(),
        }
    }

    /// After `kind`, planned as a change.
    pub fn after(&mut self, kind: &ChangeKind) {
        match kind {
            ChangeKind::AddToLibrary { status, date, .. }
            | ChangeKind::SetStatus { status, date } => {
                if *status == ReadingStatus::Read && self.status != Some(ReadingStatus::Read) {
                    self.added_reads.push((None, *date));
                }
                self.in_library = true;
                self.status = Some(*status);
            }
            ChangeKind::SetRating(rating) => self.rating = *rating,
            ChangeKind::AddPastRead { started, finished } => {
                self.added_reads.push((*started, Some(*finished)));
            }
            _ => return,
        }
        self.changed = true;
    }
}

/// What a list change finds of its list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListFact {
    /// The lists, or the book's rows on them, aren't known yet.
    Unknown,
    /// Not one of the reader's lists.
    NotYours,
    /// The Owned list, which set_owned changes.
    Owned,
    Known {
        name: String,
        on: bool,
        /// Taking it off couldn't be undone as it was (several editions, or
        /// a ranked list's place not known).
        removal_final: bool,
    },
}

/// What the Owned list holds of the book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedFact {
    Unknown,
    Known {
        on: bool,
        /// Editions on it beyond the entry's own, which taking it off takes
        /// too.
        beyond_own: Option<usize>,
    },
}

/// What the models say about a change's subject, gathered by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// Hardcover has no book with the id.
    pub missing_book: bool,
    /// For a list change.
    pub list: ListFact,
    /// For set_owned.
    pub owned: OwnedFact,
    /// For follow_series: `None` until the follows are known.
    pub followed: Option<bool>,
    pub today: Date,
}

/// "Read, finished Mar 3, 2024", "Currently reading, started today", "Paused".
fn status_words(status: ReadingStatus, date: Option<Date>, today: Date) -> String {
    let day = || match date {
        Some(day) if day != today => date_text(day),
        _ => "today".to_owned(),
    };
    match status {
        ReadingStatus::Read => format!("Read, finished {}", day()),
        ReadingStatus::CurrentlyReading => format!("Currently reading, started {}", day()),
        other => status_label(other).to_owned(),
    }
}

/// "★ 4", "Not rated".
pub fn rating_words(rating: Option<Rating>) -> String {
    match rating {
        Some(r) => format!("★ {}", rating_text(r)),
        None => "Not rated".to_owned(),
    }
}

/// What moving `entry` to `to` would have asked, dated `date`.
fn status_note(
    entry: &LibraryEntry,
    to: ReadingStatus,
    date: Option<Date>,
    today: Date,
) -> Option<String> {
    match status_change(entry, to)? {
        StatusChange::Now => None,
        StatusChange::Confirm { description, .. } => Some(match date {
            Some(day) if day != today => description.replace("today", &date_text(day)),
            _ => description,
        }),
    }
}

/// What moving `entry` to `to` does that "Paused → Currently reading,
/// started today" doesn't say: the read it starts is a new one, and what
/// becomes of the one it had; the read moving to Read finishes. `None` when
/// the before and after say it all (Read with no read open: one finished
/// that day). Its question's words are the note.
fn status_caption(entry: &LibraryEntry, to: ReadingStatus) -> Option<String> {
    match (to, status_change(entry, to)?) {
        (_, StatusChange::Now) => None,
        (ReadingStatus::CurrentlyReading, StatusChange::Confirm { description, .. }) => {
            let kept = description
                .strip_prefix("This starts a new read, from today.")
                .unwrap_or_default();
            Some(format!("It starts a new read.{kept}"))
        }
        (ReadingStatus::Read, _) => entry
            .open_read()
            .map(|_| "It finishes the read you have open.".to_owned()),
        _ => None,
    }
}

fn not_in_library() -> Plan {
    Plan::Cannot("Not in your library: add it first.".into())
}

/// What `change` would do, `entry` being the book's library entry now and
/// `projected` the book as the approved changes before it would leave it.
pub fn plan(
    change: &ProposedChange,
    entry: Option<&LibraryEntry>,
    projected: &Projected,
    facts: &Facts,
) -> Plan {
    if facts.missing_book && change.book().is_some() {
        return Plan::Cannot("Hardcover has no book with this id.".into());
    }
    let today = facts.today;
    // The entry as the library has it, unless an earlier change would
    // leave it otherwise: then only what the projection knows counts.
    let real = entry.filter(|_| !projected.changed);
    let provisional = projected.changed;
    let plan = match &change.kind {
        // An add leaves a book already in the library as it is: moving it
        // is set_status's, which the reader sees as a move.
        ChangeKind::AddToLibrary {
            status,
            edition,
            date,
        } => {
            if projected.in_library {
                return Plan::Already(format!(
                    "Already in your library, as {}",
                    status_label(projected.status.unwrap_or(*status))
                ));
            }
            let after = status_words(*status, *date, today);
            let after = match edition {
                Some(edition) => format!("{after} · edition {edition}"),
                None => after,
            };
            Plan::change(Some("Not in your library".into()), after)
        }
        ChangeKind::SetStatus { status, date } => {
            status_plan(*status, *date, change.book(), entry, real, projected, today)
        }
        ChangeKind::SetRating(rating) => {
            if !projected.in_library {
                return not_in_library();
            }
            if projected.rating == *rating {
                Plan::Already(match rating {
                    Some(r) => format!("Already rated {}", rating_text(*r)),
                    None => "Has no rating".into(),
                })
            } else {
                Plan::change(Some(rating_words(projected.rating)), rating_words(*rating))
            }
        }
        ChangeKind::SetReadDates {
            read,
            started,
            finished,
        } => read_dates_plan(entry, *read, *started, *finished),
        ChangeKind::AddPastRead { started, finished } => {
            if !projected.in_library {
                return not_in_library();
            }
            let same = |s: Option<Date>, f: Option<Date>| {
                f == Some(*finished) && (s == *started || s.is_none() || started.is_none())
            };
            let known = entry
                .into_iter()
                .flat_map(|e| e.reads.iter().map(|r| (r.started_at, r.finished_at)))
                .chain(projected.added_reads.iter().copied());
            if known.into_iter().any(|(s, f)| same(s, f)) {
                Plan::Already(format!(
                    "Already has a read finished {}",
                    date_text(*finished)
                ))
            } else {
                Plan::change(
                    None,
                    format!(
                        "Add a past read, {}",
                        lowercase_first(&read_dates_text(*started, Some(*finished)))
                    ),
                )
            }
        }
        ChangeKind::UpdateProgress(input) => {
            if !projected.in_library {
                return not_in_library();
            }
            match real {
                Some(entry) => match position(entry, input) {
                    Err(e) => Plan::Cannot(e.message),
                    Ok(update) => progress_plan(entry, update),
                },
                // The book isn't in the library yet, or an earlier change
                // moves it: worked out again as it is sent.
                None => Plan::change(None, progress_input_words(input)),
            }
        }
        ChangeKind::AddToList(_) | ChangeKind::RemoveFromList(_) => {
            let add = matches!(change.kind, ChangeKind::AddToList(_));
            list_plan(add, list_id(&change.kind), &facts.list)
        }
        ChangeKind::SetOwned(owned) => {
            if !projected.in_library {
                return not_in_library();
            }
            owned_plan(*owned, entry, &facts.owned)
        }
        ChangeKind::FollowSeries => match facts.followed {
            None => Plan::Unknown,
            Some(true) => Plan::Already("Already followed".into()),
            Some(false) => Plan::change(None, "Follow the series".into()),
        },
    };
    plan.provisional(provisional)
}

fn list_id(kind: &ChangeKind) -> ListId {
    match kind {
        ChangeKind::AddToList(id) | ChangeKind::RemoveFromList(id) => *id,
        _ => unreachable!("a list change"),
    }
}

/// "started Jan 3, 2019" from "Started Jan 3, 2019"; a date stays as it is.
fn lowercase_first(text: &str) -> String {
    if !(text.starts_with("Started") || text.starts_with("Finished")) {
        return text.to_owned();
    }
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

fn status_plan(
    to: ReadingStatus,
    date: Option<Date>,
    book: Option<hardcover_core::BookId>,
    entry: Option<&LibraryEntry>,
    real: Option<&LibraryEntry>,
    projected: &Projected,
    today: Date,
) -> Plan {
    let after = status_words(to, date, today);
    if !projected.in_library {
        return Plan::change(Some("Not in your library".into()), after);
    }
    let from = projected.status.unwrap_or(to);
    if from == to {
        return Plan::Already(format!("Already {}", status_label(to)));
    }
    // The question it would ask of the book as the changes before it
    // leave it: the library's entry with their status, or a new one.
    let basis = match (real, entry, book) {
        (Some(real), _, _) => Some(real.clone()),
        (None, Some(entry), _) => {
            let mut entry = entry.clone();
            entry.status = from;
            Some(entry)
        }
        (None, None, Some(book)) => Some(LibraryEntry::new(
            hardcover_core::UserBookId::new(0),
            hardcover_core::UserId::new(0),
            hardcover_core::BookSummary::new(book, ""),
            from,
        )),
        (None, None, None) => None,
    };
    let note = basis.as_ref().and_then(|e| status_note(e, to, date, today));
    let said = basis.as_ref().and_then(|e| status_caption(e, to));
    Plan::change(Some(status_label(from).to_owned()), after)
        .noted(note)
        .said(said)
}

fn read_dates_plan(
    entry: Option<&LibraryEntry>,
    read: hardcover_core::ReadId,
    started: Field<Date>,
    finished: Field<Date>,
) -> Plan {
    let Some(entry) = entry else {
        return not_in_library();
    };
    let Some(read) = entry.read(read) else {
        return Plan::Cannot(format!("Read {read} isn't one of this book's reads."));
    };
    let finished = match (finished, read.finished_at) {
        (Field::Absent, at) => at,
        (Field::Set(_), None) => {
            return Plan::Cannot("That read is still open: finishing it is a move to Read.".into());
        }
        (Field::Set(day), Some(_)) => Some(day),
        (Field::Null, Some(_)) => {
            return Plan::Cannot("A finished read keeps a finish date.".into());
        }
        (Field::Null, None) => None,
    };
    let started = match started {
        Field::Absent => read.started_at,
        Field::Null => None,
        Field::Set(day) => Some(day),
    };
    if let (Some(s), Some(f)) = (started, finished)
        && f < s
    {
        return Plan::Cannot("The finish date would be before the start date.".into());
    }
    if (started, finished) == (read.started_at, read.finished_at) {
        return Plan::Already("The read already has those dates".into());
    }
    Plan::change(
        Some(read_dates_text(read.started_at, read.finished_at)),
        read_dates_text(started, finished),
    )
}

fn progress_plan(entry: &LibraryEntry, update: ProgressUpdate) -> Plan {
    let before = entry.open_read().and_then(|_| current_position(entry));
    if before == Some(update) {
        return Plan::Already(format!("Already at {}", position_said(update, entry)));
    }
    let note = match progress_question(entry, update) {
        Some(StatusChange::Confirm { description, .. }) => Some(description),
        _ => None,
    };
    let words = |at| {
        let said = position_said(at, entry);
        let mut chars = said.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect()
        })
    };
    Plan::change(
        Some(before.map_or_else(|| "No progress".to_owned(), words)),
        words(update),
    )
    .noted(note)
}

/// "Page 200", "2:05", "40%": a place in a book not in the library yet.
fn progress_input_words(input: &hardcover_core::mcp::catalogue::ProgressInput) -> String {
    use hardcover_core::mcp::catalogue::ProgressInput;
    match input {
        ProgressInput::Page(page) => format!("Page {page}"),
        ProgressInput::Time(time) => time.clone(),
        ProgressInput::Percent(p) => format!("{p}%"),
    }
}

fn list_plan(add: bool, id: ListId, fact: &ListFact) -> Plan {
    match fact {
        ListFact::Unknown => Plan::Unknown,
        ListFact::NotYours => Plan::Cannot(format!("List {id} isn't one of your lists.")),
        ListFact::Owned => Plan::Cannot("That's the Owned list: it changes with set_owned.".into()),
        ListFact::Known { name, on, .. } if *on == add => Plan::Already(if add {
            format!("Already on “{name}”")
        } else {
            format!("Not on “{name}”")
        }),
        ListFact::Known {
            name,
            removal_final,
            ..
        } => {
            if add {
                Plan::change(None, format!("Add to “{name}”"))
            } else {
                Plan::change(None, format!("Remove from “{name}”")).noted(removal_final.then(
                    || {
                        "Undo couldn't put it back as it was: several editions are on the list, \
                         or its place on the ranked list isn't known."
                            .to_owned()
                    },
                ))
            }
        }
    }
}

fn owned_plan(owned: bool, entry: Option<&LibraryEntry>, fact: &OwnedFact) -> Plan {
    let OwnedFact::Known { on, beyond_own } = fact else {
        return Plan::Unknown;
    };
    if *on == owned {
        return Plan::Already(if owned {
            "Already on your Owned list".into()
        } else {
            "Not on your Owned list".into()
        });
    }
    if owned {
        // An entry the proposal adds has its edition only once added.
        if let Some(entry) = entry
            && entry.edition.is_none()
        {
            return Plan::Cannot(
                "No edition is chosen, and Hardcover marks editions as owned, not books.".into(),
            );
        }
        Plan::change(None, "Add to your Owned list".into()).noted(Some(
            "It appears in your activity on Hardcover, which others may see even if this book \
             is private."
                .into(),
        ))
    } else {
        let note = beyond_own.map(|count| {
            if count == 1 {
                "The edition on the list isn't the one in your library.".to_owned()
            } else {
                format!("Every one of the {count} editions on the list comes off.")
            }
        });
        Plan::change(None, "Take off your Owned list".into()).noted(note)
    }
}

/// Every change's plan, each book's changes in order against what the
/// approved ones before them would leave (`approved`).
pub fn plan_all(
    changes: &[ProposedChange],
    approved: &[bool],
    entry: impl Fn(&ProposedChange) -> Option<LibraryEntry>,
    facts: impl Fn(&ProposedChange) -> Facts,
) -> Vec<Plan> {
    let mut projected: std::collections::HashMap<_, Projected> = std::collections::HashMap::new();
    changes
        .iter()
        .zip(approved)
        .map(|(change, approved)| {
            let entry = entry(change);
            let state = projected
                .entry(change.subject)
                .or_insert_with(|| Projected::of(entry.as_ref()));
            let plan = plan(change, entry.as_ref(), state, &facts(change));
            if *approved && plan.is_change() {
                state.after(&change.kind);
            }
            plan
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hardcover_core::mcp::catalogue::{ProposalArgs, Subject};
    use hardcover_core::{BookId, BookSummary, UserBookId, UserId};
    use serde_json::{Value, json};

    fn day(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn changes(list: Value) -> Vec<ProposedChange> {
        let Value::Object(args) = json!({ "title": "T", "changes": list }) else {
            unreachable!()
        };
        ProposalArgs::parse(&args).unwrap().changes
    }

    fn facts() -> Facts {
        Facts {
            missing_book: false,
            list: ListFact::Unknown,
            owned: OwnedFact::Unknown,
            followed: None,
            today: day("2026-12-04"),
        }
    }

    fn entry(book: i64, status: ReadingStatus) -> LibraryEntry {
        LibraryEntry::new(
            UserBookId::new(book),
            UserId::new(1),
            BookSummary::new(BookId::new(book), "Dune"),
            status,
        )
    }

    fn plans(list: Value, library: &[LibraryEntry]) -> Vec<Plan> {
        let changes = changes(list);
        let approved = vec![true; changes.len()];
        plan_all(
            &changes,
            &approved,
            |c| match c.subject {
                Subject::Book(b) => library.iter().find(|e| e.book.id == b).cloned(),
                Subject::Series(_) => None,
            },
            |_| facts(),
        )
    }

    #[test]
    fn an_import_reads_as_before_and_after() {
        let plans = plans(
            json!([
                { "change": "add_to_library", "book_id": 1, "status": "read", "date": "2024-03-03" },
                { "change": "set_rating", "book_id": 1, "rating": 4 },
                { "change": "add_past_read", "book_id": 1, "finished": "2024-03-03" },
                { "change": "add_past_read", "book_id": 1, "started": "2019-01-02", "finished": "2019-02-01" },
            ]),
            &[],
        );
        assert_eq!(
            plans[0],
            Plan::change(
                Some("Not in your library".into()),
                "Read, finished Mar 3, 2024".into()
            )
        );
        let Plan::Change {
            before,
            after,
            provisional,
            ..
        } = &plans[1]
        else {
            panic!("{:?}", plans[1]);
        };
        assert_eq!(
            (before.as_deref(), after.as_str()),
            (Some("Not rated"), "★ 4")
        );
        assert!(provisional, "after the add, decided again as it is sent");
        assert_eq!(
            plans[2],
            Plan::Already("Already has a read finished Mar 3, 2024".into()),
            "the add's own read"
        );
        assert_eq!(
            plans[3],
            Plan::change(None, "Add a past read, Jan 2, 2019 – Feb 1, 2019".into())
                .provisional(true)
        );
    }

    #[test]
    fn a_change_already_made_or_impossible_says_so() {
        let mut dune = entry(1, ReadingStatus::Read);
        dune.rating = Rating::new(4.0);
        let plans = plans(
            json!([
                { "change": "set_status", "book_id": 1, "status": "read" },
                { "change": "set_rating", "book_id": 1, "rating": 4 },
                { "change": "set_rating", "book_id": 2, "rating": 4 },
                { "change": "follow_series", "series_id": 3 },
                { "change": "add_to_library", "book_id": 1, "status": "read" },
            ]),
            &[dune],
        );
        assert_eq!(plans[0], Plan::Already("Already Read".into()));
        assert_eq!(plans[1], Plan::Already("Already rated 4".into()));
        assert!(matches!(plans[2], Plan::Cannot(_)), "not in the library");
        assert_eq!(plans[3], Plan::Unknown, "the follows aren't known");
        assert_eq!(
            plans[4],
            Plan::Already("Already in your library, as Read".into())
        );
    }

    #[test]
    fn an_add_leaves_a_book_already_in_the_library_as_it_is() {
        let ignored = entry(1, ReadingStatus::Ignored);
        let mut read = entry(2, ReadingStatus::Read);
        read.reads.push(hardcover_core::ReadSession::new(
            hardcover_core::ReadId::new(9),
        ));
        let plans = plans(
            json!([
                { "change": "add_to_library", "book_id": 1 },
                { "change": "add_to_library", "book_id": 2, "status": "want_to_read", "edition_id": 5 },
                { "change": "set_status", "book_id": 1, "status": "want_to_read" },
            ]),
            &[ignored, read],
        );
        assert_eq!(
            plans[0],
            Plan::Already("Already in your library, as Ignored".into()),
            "an Ignored book stays Ignored"
        );
        assert_eq!(
            plans[1],
            Plan::Already("Already in your library, as Read".into()),
            "a Read book isn't put back on Want to read"
        );
        assert!(
            matches!(&plans[2], Plan::Change { before: Some(b), .. } if b == "Ignored"),
            "set_status moves it: {:?}",
            plans[2]
        );
    }

    #[test]
    fn a_status_row_says_only_what_its_before_and_after_dont() {
        let mut paused = entry(1, ReadingStatus::Paused);
        let mut open = hardcover_core::ReadSession::new(hardcover_core::ReadId::new(9));
        open.progress_pages = Some(200);
        paused.reads.push(open);
        let plans = plans(
            json!([
                { "change": "set_status", "book_id": 1, "status": "currently_reading" },
                { "change": "set_status", "book_id": 2, "status": "read", "date": "2025-10-12" },
                { "change": "set_status", "book_id": 3, "status": "read" },
            ]),
            &[paused, entry(2, ReadingStatus::WantToRead), {
                let mut reading = entry(3, ReadingStatus::CurrentlyReading);
                reading.reads.push(hardcover_core::ReadSession::new(
                    hardcover_core::ReadId::new(4),
                ));
                reading
            }],
        );
        let caption = plans[0].caption().unwrap();
        assert!(caption.starts_with("It starts a new read."), "{caption}");
        assert!(caption.contains("paused read stays"), "{caption}");
        assert_eq!(
            plans[1].caption(),
            None,
            "“Want to read → Read, finished Oct 12, 2025” says it all"
        );
        assert!(
            matches!(&plans[1], Plan::Change { note: Some(_), .. }),
            "its question's words are still what the reader agrees to"
        );
        assert_eq!(
            plans[2].caption(),
            Some("It finishes the read you have open.")
        );
    }

    #[test]
    fn an_unchecked_add_leaves_its_books_other_changes_unable() {
        let changes = changes(json!([
            { "change": "add_to_library", "book_id": 1 },
            { "change": "set_rating", "book_id": 1, "rating": 3 },
        ]));
        let plans = plan_all(&changes, &[false, true], |_| None, |_| facts());
        assert!(matches!(plans[1], Plan::Cannot(_)), "{:?}", plans[1]);
    }

    #[test]
    fn finishing_a_read_says_what_its_question_said_dated() {
        let entry = entry(1, ReadingStatus::WantToRead);
        let plans = plans(
            json!([{ "change": "set_status", "book_id": 1, "status": "read", "date": "2024-03-03" }]),
            &[entry],
        );
        let Plan::Change { note, before, .. } = &plans[0] else {
            panic!();
        };
        assert_eq!(before.as_deref(), Some("Want to read"));
        assert_eq!(
            note.as_deref(),
            Some("It moves to your Read shelf, finished Mar 3, 2024.")
        );
    }

    #[test]
    fn a_change_sent_must_be_the_change_agreed_to() {
        let agreed = Plan::change(None, "Read".into()).noted(Some("ends today".into()));
        assert!(agreed.still_agreed(&agreed));
        assert!(!agreed.still_agreed(&Plan::change(None, "Read".into())));
        assert!(!agreed.still_agreed(&Plan::Already("Read".into())));
        let provisional = Plan::change(None, "★ 4".into()).provisional(true);
        assert!(provisional.still_agreed(&Plan::change(Some("Not rated".into()), "★ 4".into())));
        assert!(Plan::Unknown.still_agreed(&Plan::change(None, "Add".into())));
        assert!(
            !provisional
                .still_agreed(&Plan::change(None, "x".into()).noted(Some("starts a read".into())))
        );
    }

    #[test]
    fn list_and_owned_changes_follow_their_facts() {
        let known = ListFact::Known {
            name: "Book club".into(),
            on: false,
            removal_final: false,
        };
        assert_eq!(
            list_plan(true, ListId::new(1), &known),
            Plan::change(None, "Add to “Book club”".into())
        );
        assert_eq!(
            list_plan(false, ListId::new(1), &known),
            Plan::Already("Not on “Book club”".into())
        );
        assert!(matches!(
            list_plan(true, ListId::new(1), &ListFact::Owned),
            Plan::Cannot(_)
        ));
        let on = OwnedFact::Known {
            on: true,
            beyond_own: Some(2),
        };
        let Plan::Change { note, .. } = owned_plan(false, None, &on) else {
            panic!();
        };
        assert!(note.unwrap().contains("2 editions"));
        assert!(matches!(owned_plan(true, None, &on), Plan::Already(_)));
    }
}
