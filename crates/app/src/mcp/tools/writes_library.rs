//! The library's write tools, through the same writes the views make
//! (`LibraryModel::write`, `library::writes`): each shows in the window at
//! once, waits for another write running on the same book, and is
//! applied whatever a sync does meanwhile. A failure is the tool's error,
//! not a notification; a success is a notification naming the assistant
//! (`announce`), with Undo where the change can be taken back exactly.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::{App, AsyncApp, Entity, Task};
use hardcover_core::auth::scopes::{READ_CATALOG, READ_LIBRARY, WRITE_LIBRARY};
use hardcover_core::mcp::catalogue::{
    EditionArgs, Field, NotesArgs, PastReadArgs, ProgressArgs, ProgressInput, RatingArgs, ReadArgs,
    ReadDatesArgs, ReviewArgs, StatusArgs, book_only,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{
    BookId, Date, EditionId, Error, Length, LibraryEntry, ProgressUpdate, Rating, ReadingStatus,
    Review, UserBookId,
};
use serde_json::{Value, json};

use super::announce::{Undo, assistant_name};
use super::confirm::{self, Question};
use super::library::{entry_output, entry_state};
use super::{
    CallContext, finishing, invalid, loaded_library, not_signed_in, ready, run_write,
    run_write_with, session_for, tool, write_now,
};
use crate::book::detail_view::{
    delete_read_question, delete_review_question, editable_here, remove_question,
};
use crate::book::progress_dialog::percent_unavailable;
use crate::book::progress_input::{self, InputUnit, position_words};
use crate::format::{duration_text, status_label};
use crate::library::model::{LibraryModel, LibraryWrite, Removed, WriteKind, WriteTarget};
use crate::library::writes::{
    StatusChange, add_write, edition_write, rating_write, status_change, status_write,
};
use crate::session::SessionScope;

// ----- shared -----

/// “Dune”.
pub(super) fn quoted(title: &str) -> String {
    format!("“{title}”")
}

/// The entry of `book`, or why there is none.
fn entry_of(
    model: &Entity<LibraryModel>,
    book: BookId,
    cx: &App,
) -> Result<LibraryEntry, CallError> {
    model
        .read(cx)
        .entry_for_book(book)
        .cloned()
        .ok_or_else(|| not_in_library(book))
}

fn not_in_library(book: BookId) -> CallError {
    CallError::failed(format!(
        "Book {book} isn't in your library. set_status adds it."
    ))
}

/// What a write on an entry answers: the entry after it, and what happened.
fn entry_answer(entry: &LibraryEntry, changed: bool, said: String) -> ToolOutput {
    let (state, text) = entry_state(entry);
    answer_with(entry, changed, Value::Object(state), said, text)
}

fn answer_with(
    entry: &LibraryEntry,
    changed: bool,
    state: Value,
    said: String,
    text: String,
) -> ToolOutput {
    ToolOutput {
        structured: json!({
            "book_id": entry.book.id.get(),
            "changed": changed,
            "entry": state,
        }),
        text: format!("{said}\n{text}"),
    }
}

/// The checks every library write starts with: the arguments, the session
/// and its scopes, and the library loaded.
fn start<A>(
    name: &str,
    parse: impl FnOnce() -> Result<A, String>,
    cx: &mut App,
) -> Result<(A, SessionScope, Entity<LibraryModel>), CallError> {
    let args = parse().map_err(invalid)?;
    let session = session_for(tool(name), cx)?;
    let model = loaded_library(cx)?;
    Ok((args, session, model))
}

/// Unwraps a handler's checks, or answers with what failed.
macro_rules! started {
    ($e:expr) => {
        match $e {
            Ok(started) => started,
            Err(e) => return ready(Err(e)),
        }
    };
}
pub(super) use started;

/// Undo for an entry write: runs `write` (with the app's own failure
/// notification) while the entry is still as the assistant left it.
fn undo_entry<T: crate::library::model::Written>(
    model: Entity<LibraryModel>,
    id: UserBookId,
    still: impl Fn(&LibraryEntry) -> bool + 'static,
    write: impl FnOnce(&LibraryEntry) -> LibraryWrite<T> + 'static,
) -> Undo {
    let still = Rc::new(still);
    let check = (model.clone(), still.clone());
    Undo::new(
        move |cx| check.0.read(cx).entry(id).is_some_and(|e| (check.1)(e)),
        move |window, cx| {
            let Some(entry) = model.read(cx).entry(id).cloned() else {
                return;
            };
            if still(&entry) {
                write_now(&model, write(&entry), window, cx);
            }
        },
    )
}

// ----- set_status -----

/// "marked “Dune” as Read".
fn status_said(title: &str, status: ReadingStatus) -> String {
    format!("marked {} as {}", quoted(title), status_label(status))
}

/// Whether moving between `a` and `b`, either way, starts or finishes no
/// read: only then is Undo the same change backwards.
pub(super) fn reversible(a: ReadingStatus, b: ReadingStatus) -> bool {
    let reads = |s| matches!(s, ReadingStatus::CurrentlyReading | ReadingStatus::Read);
    !reads(a) && !reads(b)
}

pub fn set_status(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("set_status", || StatusArgs::parse(&args), cx));
    let who = assistant_name(&context.client);
    let to = args.status;
    let Some(entry) = model.read(cx).entry_for_book(args.book).cloned() else {
        return add(args.book, to, model, context, cx);
    };
    let Some(change) = status_change(&entry, to) else {
        let said = format!(
            "{} is already {}.",
            quoted(&entry.book.title),
            status_label(to)
        );
        return ready(Ok(entry_answer(&entry, false, said)));
    };
    let id = entry.user_book_id;
    let from = entry.status;
    let asked: Rc<RefCell<Option<StatusChange>>> = Rc::default();
    let question = match &change {
        StatusChange::Now => None,
        StatusChange::Confirm { .. } => {
            let (model, asked) = (model.clone(), asked.clone());
            Some(confirm::ask(
                who.clone(),
                &context,
                move |cx| {
                    // As it is now, which may not be as it was when asked.
                    let entry = model.read(cx).entry(id).cloned().ok_or_else(|| {
                        CallError::failed("The book left your library meanwhile. Nothing changed.")
                    })?;
                    match status_change(&entry, to) {
                        Some(StatusChange::Confirm {
                            title,
                            description,
                            ok,
                        }) => {
                            *asked.borrow_mut() = Some(StatusChange::Confirm {
                                title: title.clone(),
                                description: description.clone(),
                                ok,
                            });
                            Ok(Question {
                                title,
                                description,
                                ok,
                                danger: false,
                            })
                        }
                        _ => Err(changed_meanwhile()),
                    }
                },
                cx,
            ))
        }
    };
    finishing(cx, async move |cx| {
        if let Some(question) = question {
            question.await?;
        }
        // Decided again as it is sent, after any question and any other
        // write on the book (progress sent just before may have started the
        // read this would start again): what happens must still be what was
        // decided, or what the reader agreed to.
        let decided = asked.borrow().clone().unwrap_or_else(|| change.clone());
        let from_then = Rc::new(Cell::new(from));
        let sent = run_write_with(&model, WriteTarget::Entry(id), &context, cx, |cx| {
            let entry = model.read(cx).entry(id).ok_or_else(changed_meanwhile)?;
            from_then.set(entry.status);
            match status_change(entry, to) {
                None => Ok(None),
                Some(now) if now == decided => Ok(Some(status_write(&model, id, to, cx))),
                Some(_) => Err(changed_meanwhile()),
            }
        })
        .await?;
        let Some(written) = sent else {
            let entry = cx
                .update(|cx| model.read(cx).entry(id).cloned())
                .ok_or_else(changed_meanwhile)?;
            let said = format!(
                "{} is already {}.",
                quoted(&entry.book.title),
                status_label(to)
            );
            return Ok(entry_answer(&entry, false, said));
        };
        let from = from_then.get();
        let undo = (change == StatusChange::Now && reversible(from, to)).then(|| {
            undo_entry(
                model.clone(),
                id,
                move |e| e.status == to,
                move |_| {
                    LibraryWrite::entry(
                        id,
                        WriteKind::Status,
                        "Couldn't undo the status",
                        move |c| c.set_status(id, from),
                    )
                },
            )
        });
        let said = status_said(&written.book.title, to);
        cx.update(|cx| context.announce(&said, undo, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

fn changed_meanwhile() -> CallError {
    CallError::failed(
        "The book changed before this change went out, so nothing was changed. Look at it again \
         with library_entry, then try again.",
    )
}

/// Adds `book` with `status`; Undo removes the entry while it is as added.
/// Hardcover answers an add of a book it already has (put in the library on
/// the website since the last sync) with that entry, its status
/// overwritten: that is a move, which Undo never takes back by removing it
/// ([`fresh_add`]), and the previous status isn't known to put back.
fn add(
    book: BookId,
    status: ReadingStatus,
    model: Entity<LibraryModel>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    finishing(cx, async move |cx| {
        let written = run_write(&model, add_write(book, status), &context, cx).await?;
        let title = quoted(&written.book.title);
        let (said, undo) = if fresh_add(&written, status, None, crate::dates::today()) {
            let added = written.clone();
            let id = written.user_book_id;
            let undo = undo_entry(
                model.clone(),
                id,
                move |e| as_left(&added, e),
                move |_| remove_write(id),
            );
            let said = format!("added {title} to your library as {}", status_label(status));
            (said, Some(undo))
        } else {
            let said = format!(
                "moved {title} to {} (it was already in your library on Hardcover)",
                status_label(status)
            );
            (said, None)
        };
        cx.update(|cx| context.announce(&said, undo, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

pub(super) fn remove_write(id: UserBookId) -> LibraryWrite<Removed> {
    LibraryWrite::entry(
        id,
        WriteKind::Remove,
        "Couldn't remove the book",
        move |c| c.remove_from_library(id).map(|()| Removed),
    )
}

/// Whether `entry`, what adding a book not in the library with `status`
/// returned, can only be the add's own: Hardcover answers an add of a book
/// it already has with that entry, its status overwritten (its rating,
/// review, notes and reads kept), and removing that would lose them.
///
/// It is the add's only with no rating, review, notes or read beyond the
/// one the add makes, and when it was added today (`today`, here) or the
/// day before (Hardcover dates `date_added` in the account's time zone,
/// which needn't be this computer's) or on `sent`, the day the add sent
/// for its read (unverified whether a new entry's `date_added` follows it).
/// An entry added on the website today with nothing on it still passes;
/// removing it loses only its being there.
pub(super) fn fresh_add(
    entry: &LibraryEntry,
    status: ReadingStatus,
    sent: Option<Date>,
    today: Date,
) -> bool {
    let reads = usize::from(matches!(
        status,
        ReadingStatus::CurrentlyReading | ReadingStatus::Read
    ));
    let recent = |day: Date| {
        hardcover_core::time::day_after(day).is_some_and(|next| next >= today) || Some(day) == sent
    };
    entry.rating.is_none()
        && entry.has_review != Some(true)
        && entry
            .private_notes
            .as_deref()
            .is_none_or(|n| n.trim().is_empty())
        && entry.reads.len() <= reads
        && entry.date_added.is_none_or(recent)
}

/// Whether `now` is still the entry the job left (`left`) in all the reader
/// or the website can change: a sync that only renews its times or the
/// book's catalogue facts leaves it so.
pub(super) fn as_left(left: &LibraryEntry, now: &LibraryEntry) -> bool {
    let reads = |e: &LibraryEntry| {
        e.reads
            .iter()
            .map(|r| {
                (
                    r.id,
                    r.started_at,
                    r.finished_at,
                    r.progress_pages,
                    r.progress_seconds,
                    r.edition_id,
                )
            })
            .collect::<Vec<_>>()
    };
    left.user_book_id == now.user_book_id
        && left.status == now.status
        && left.rating == now.rating
        && left.has_review.unwrap_or(false) == now.has_review.unwrap_or(false)
        && left.private_notes.as_deref().unwrap_or("") == now.private_notes.as_deref().unwrap_or("")
        && left.edition.as_ref().map(|e| e.id) == now.edition.as_ref().map(|e| e.id)
        && (left.privacy.is_none() || now.privacy.is_none() || left.privacy == now.privacy)
        && reads(left) == reads(now)
}

// ----- update_progress -----

/// The place `input` stands for in `entry`, as the progress dialog reads it.
pub(super) fn position(
    entry: &LibraryEntry,
    input: &ProgressInput,
) -> Result<ProgressUpdate, CallError> {
    let measure = entry.measure();
    let native = InputUnit::native(measure);
    let title = quoted(&entry.book.title);
    let (unit, text) = match input {
        ProgressInput::Page(_) if native == InputUnit::Time => {
            return Err(CallError::failed(format!(
                "{title} is read as an audiobook, so its progress is a time: give `time` (like \
                 2:05 or 5h 30m) or `percent`."
            )));
        }
        ProgressInput::Time(_) if native == InputUnit::Page => {
            return Err(CallError::failed(format!(
                "{title} is read in pages: give `page` or `percent`."
            )));
        }
        ProgressInput::Page(page) => (InputUnit::Page, page.to_string()),
        ProgressInput::Time(time) => (InputUnit::Time, time.clone()),
        ProgressInput::Percent(_) if measure.and_then(|m| m.length()).is_none() => {
            return Err(CallError::failed(percent_unavailable(native)));
        }
        ProgressInput::Percent(percent) => (InputUnit::Percent, percent.to_string()),
    };
    progress_input::parse(unit, measure, &text).map_err(CallError::failed)
}

/// "page 120 of 412", "3h 12m of 9h 40m", "page 120".
pub(super) fn position_said(position: ProgressUpdate, entry: &LibraryEntry) -> String {
    let words = match (position, entry.length()) {
        (_, Some(length)) => position_words(position, length),
        (ProgressUpdate::Pages(page), None) => format!("page {page}"),
        (ProgressUpdate::Seconds(s), None) => duration_text(s),
        (ProgressUpdate::Percent(p), None) => format!("{p}%"),
    };
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

/// Where the open read stands, as the progress dialog fills its field.
pub(super) fn current_position(entry: &LibraryEntry) -> Option<ProgressUpdate> {
    let progress = crate::format::progress_summary(entry);
    match (progress.page, progress.seconds) {
        (Some(page), _) => Some(ProgressUpdate::Pages(page)),
        (None, Some(seconds)) => Some(ProgressUpdate::Seconds(seconds)),
        (None, None) => None,
    }
}

/// Whether `update` reaches the end of `entry`'s length: Hardcover then
/// finishes the read and moves the book to Read.
fn reaches_end(entry: &LibraryEntry, update: ProgressUpdate) -> bool {
    match (update, entry.length()) {
        (ProgressUpdate::Pages(page), Some(Length::Pages(total))) => page >= total,
        (ProgressUpdate::Seconds(at), Some(Length::Seconds(total))) => at >= total,
        (ProgressUpdate::Percent(percent), _) => percent >= 100.0,
        _ => false,
    }
}

/// What the reader is asked before `update` is written to `entry`, in the
/// words of the status change it makes ([`status_change`]): finishing the
/// read at the end, as moving the book to Read asks; else starting one when
/// none is open, as moving it to Currently reading asks (at once from Want
/// to read). A book already Read with no open read is asked about the new
/// read, which the end then finishes.
pub(super) fn progress_question(
    entry: &LibraryEntry,
    update: ProgressUpdate,
) -> Option<StatusChange> {
    let asks = |to| status_change(entry, to).filter(|c| matches!(c, StatusChange::Confirm { .. }));
    if reaches_end(entry, update)
        && let Some(change) = asks(ReadingStatus::Read)
    {
        return Some(change);
    }
    if entry.open_read().is_none() {
        return asks(ReadingStatus::CurrentlyReading);
    }
    None
}

/// What a progress write sends, worked out as it goes out.
struct Sending {
    /// The open read it goes on, if any (none: it starts one).
    read: Option<hardcover_core::ReadId>,
    update: ProgressUpdate,
    /// Where that read was, for Undo.
    before: Option<ProgressUpdate>,
    /// The book's status before it.
    status: ReadingStatus,
}

pub(super) fn progress_write(
    id: UserBookId,
    read: Option<hardcover_core::ReadId>,
    update: ProgressUpdate,
    failure_title: &'static str,
) -> LibraryWrite<hardcover_core::ProgressChange> {
    LibraryWrite::entry(id, WriteKind::Progress, failure_title, move |client| {
        client.update_progress(id, read, update)
    })
}

pub fn update_progress(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, session, model) =
        started!(start("update_progress", || ProgressArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let update = started!(position(&entry, &args.position));
    let who = assistant_name(&context.client);
    let id = entry.user_book_id;
    let read = entry.open_read().map(|r| r.id);
    let before = read.and_then(|_| current_position(&entry));
    let shown: Rc<RefCell<Option<StatusChange>>> = Rc::default();
    if before == Some(update) {
        let said = format!(
            "{} is already at {}.",
            quoted(&entry.book.title),
            position_said(update, &entry)
        );
        return ready(Ok(entry_answer(&entry, false, said)));
    }
    // Starting a read or finishing one is asked about first, as moving
    // the book to Currently reading or to Read is.
    let question = progress_question(&entry, update).map(|_| {
        let (model, shown) = (model.clone(), shown.clone());
        confirm::ask(
            who.clone(),
            &context,
            move |cx| {
                // As it is now, which may not be as it was when asked.
                let entry = model
                    .read(cx)
                    .entry(id)
                    .cloned()
                    .ok_or_else(changed_meanwhile)?;
                match progress_question(&entry, update) {
                    Some(StatusChange::Confirm {
                        title,
                        description,
                        ok,
                    }) => {
                        *shown.borrow_mut() = Some(StatusChange::Confirm {
                            title: title.clone(),
                            description: description.clone(),
                            ok,
                        });
                        Ok(Question {
                            title,
                            description,
                            ok,
                            danger: false,
                        })
                    }
                    _ => Err(changed_meanwhile()),
                }
            },
            cx,
        )
    });
    let input = args.position;
    finishing(cx, async move |cx| {
        if let Some(question) = question {
            question.await?;
        }
        // Worked out again as it is sent, after any question and any other
        // write on the book: the place, the read it goes on, and what it
        // starts or finishes, which must be what the reader agreed to (or,
        // with no question, still nothing to ask about).
        let agreed = shown.borrow().clone();
        let sending: RefCell<Option<Sending>> = RefCell::default();
        let sent = run_write_with(&model, WriteTarget::Entry(id), &context, cx, |cx| {
            let entry = model.read(cx).entry(id).ok_or_else(changed_meanwhile)?;
            let update = position(entry, &input)?;
            let read = entry.open_read().map(|r| r.id);
            let before = read.and_then(|_| current_position(entry));
            if before == Some(update) {
                return Ok(None);
            }
            if progress_question(entry, update) != agreed {
                return Err(changed_meanwhile());
            }
            *sending.borrow_mut() = Some(Sending {
                read,
                update,
                before,
                status: entry.status,
            });
            Ok(Some(progress_write(
                id,
                read,
                update,
                "Couldn't update progress",
            )))
        })
        .await?;
        let Some(change) = sent else {
            let entry = cx
                .update(|cx| model.read(cx).entry(id).cloned())
                .ok_or_else(changed_meanwhile)?;
            let at =
                current_position(&entry).map_or_else(String::new, |at| position_said(at, &entry));
            let said = format!("{} is already at {at}.", quoted(&entry.book.title));
            return Ok(entry_answer(&entry, false, said));
        };
        let Sending {
            read,
            update,
            before,
            status,
        } = sending.take().ok_or_else(changed_meanwhile)?;
        let written = change.entry;
        if let Some(error) = change.progress_left_out {
            // The read the move started stays: the reader sees it said, and
            // the assistant that the book moved.
            // The reader is told what became of the progress (the move is
            // announced above it); the assistant, what to do next.
            let title = quoted(&written.book.title);
            let (said, message) = match error {
                Error::OutcomeUnknown => (
                    "Hardcover didn't confirm the progress, so it may have been saved.".to_owned(),
                    format!(
                        "Moved {title} to Currently reading. Hardcover didn't confirm the \
                         progress, so it may have been saved. Check with library_entry before \
                         trying again."
                    ),
                ),
                error => {
                    let why =
                        cx.update(|cx| session.error_message(&error, Some(WRITE_LIBRARY), cx));
                    (
                        format!("The progress wasn't saved. {why}"),
                        format!(
                            "Moved {title} to Currently reading, but the progress wasn't \
                             saved. {why}"
                        ),
                    )
                }
            };
            cx.update(|cx| {
                context.announce(&format!("moved {title} to Currently reading"), None, cx);
                context.failed_late("Couldn't update progress", &said, cx);
            });
            return Err(CallError::failed(message));
        }
        // Back to where the same read was, while it is still open there.
        let still_open = written.open_read().map(|r| r.id) == read && read.is_some();
        let undo = before.filter(|_| still_open).map(|before| {
            undo_entry(
                model.clone(),
                id,
                move |e| e.open_read().map(|r| r.id) == read && current_position(e) == Some(update),
                move |_| progress_write(id, read, before, "Couldn't undo the progress"),
            )
        });
        let mut said = format!(
            "updated your progress in {} to {}",
            quoted(&written.book.title),
            position_said(update, &written)
        );
        if status != ReadingStatus::Read && written.status == ReadingStatus::Read {
            said.push_str(", and marked it as Read");
        }
        cx.update(|cx| context.announce(&said, undo, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

// ----- set_rating -----

/// "rated “Dune” 4.5 stars", "cleared your rating of “Dune”".
fn rating_said(title: &str, rating: Option<Rating>) -> String {
    match rating {
        Some(r) if r.value() == 1.0 => format!("rated {} 1 star", quoted(title)),
        Some(r) => format!("rated {} {r} stars", quoted(title)),
        None => format!("cleared your rating of {}", quoted(title)),
    }
}

pub fn set_rating(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("set_rating", || RatingArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let rating = args.rating;
    if entry.rating == rating {
        let said = match rating {
            Some(r) => format!("{} is already rated {r}.", quoted(&entry.book.title)),
            None => format!("{} has no rating.", quoted(&entry.book.title)),
        };
        return ready(Ok(entry_answer(&entry, false, said)));
    }
    let (id, before, book) = (entry.user_book_id, entry.rating, args.book);
    finishing(cx, async move |cx| {
        // The status resent is the one the book has when the rating goes
        // out: a progress update sent just before may have moved it.
        let written = run_write_with(&model, WriteTarget::Entry(id), &context, cx, |cx| {
            let keep = model
                .read(cx)
                .entry(id)
                .ok_or_else(|| not_in_library(book))?
                .status;
            Ok(Some(rating_write(
                id,
                rating,
                keep,
                "Couldn't save the rating",
            )))
        })
        .await?
        .ok_or_else(changed_meanwhile)?;
        // The status as it is then, so Undo keeps a status changed since.
        let undo = undo_entry(
            model.clone(),
            id,
            move |e| e.rating == rating,
            move |e| rating_write(id, before, e.status, "Couldn't undo the rating"),
        );
        let said = rating_said(&written.book.title, rating);
        cx.update(|cx| context.announce(&said, Some(undo), cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

// ----- set_notes -----

pub fn set_notes(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("set_notes", || NotesArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let text = if args.text.trim().is_empty() {
        String::new()
    } else {
        args.text
    };
    let before = entry.private_notes.clone().unwrap_or_default();
    if before.trim() == text.trim() {
        let said = format!(
            "The notes on {} are already that.",
            quoted(&entry.book.title)
        );
        return ready(Ok(entry_answer(&entry, false, said)));
    }
    let id = entry.user_book_id;
    let notes = move |text: String, title| {
        LibraryWrite::entry(id, WriteKind::Notes, title, move |client| {
            client.set_private_notes(id, &text)
        })
    };
    finishing(cx, async move |cx| {
        let written = run_write(
            &model,
            notes(text.clone(), "Couldn't save your notes"),
            &context,
            cx,
        )
        .await?;
        let after = written.private_notes.clone().unwrap_or_default();
        let undo = undo_entry(
            model.clone(),
            id,
            move |e| e.private_notes.clone().unwrap_or_default() == after,
            move |_| notes(before, "Couldn't undo the notes"),
        );
        let said = if text.is_empty() {
            format!("cleared your notes on {}", quoted(&written.book.title))
        } else {
            format!("changed your notes on {}", quoted(&written.book.title))
        };
        cx.update(|cx| context.announce(&said, Some(undo), cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

// ----- reviews -----

/// The entry's review as Hardcover has it: the model's fresh copy, else
/// fetched, as `library_entry` reads it.
async fn current_review(
    model: &Entity<LibraryModel>,
    session: &SessionScope,
    entry: &LibraryEntry,
    cx: &mut AsyncApp,
) -> Result<Option<Review>, CallError> {
    let id = entry.user_book_id;
    let known = cx.update(|cx| {
        let library = model.read(cx);
        let reviews = library.reviews();
        reviews
            .value(&id)
            .filter(|_| !reviews.is_stale(&id, cx))
            .map(|r| (**r).clone())
    });
    if let Some(review) = known {
        return Ok(Some(review));
    }
    if entry.has_review == Some(false) {
        return Ok(None);
    }
    match session.background(move |client| client.review(id)).await {
        None => Err(not_signed_in()),
        Some(Ok(review)) => Ok(Some(review)),
        Some(Err(e)) => {
            Err(cx
                .update(|cx| CallError::failed(session.error_message(&e, Some(READ_LIBRARY), cx))))
        }
    }
}

/// Why the app can't change a review written on the website.
fn website_review(title: &str) -> CallError {
    CallError::failed(format!(
        "Your review of {} was written on hardcover.app in a form this app can't edit. Change \
         it there.",
        quoted(title)
    ))
}

/// The entry after a review write, with the review.
fn reviewed_answer(
    model: &Entity<LibraryModel>,
    entry: Option<LibraryEntry>,
    fallback: &LibraryEntry,
    review: Review,
    said: String,
    cx: &App,
) -> ToolOutput {
    let entry = entry
        .or_else(|| model.read(cx).entry(fallback.user_book_id).cloned())
        .unwrap_or_else(|| fallback.clone());
    let output = entry_output(&entry, Ok(Some(review)));
    answer_with(&entry, true, output.structured, said, output.text)
}

pub fn set_review(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, session, model) = started!(start("set_review", || ReviewArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    finishing(cx, async move |cx| {
        let saved = current_review(&model, &session, &entry, cx).await?;
        let saved = saved.filter(Review::exists);
        if !editable_here(saved.as_ref()) {
            return Err(website_review(&entry.book.title));
        }
        let spoilers = args
            .spoilers
            .unwrap_or_else(|| saved.as_ref().is_some_and(|r| r.has_spoilers));
        if let Some(review) = &saved
            && review.markdown.as_deref().map(str::trim) == Some(args.markdown.trim())
            && review.has_spoilers == spoilers
        {
            let output = entry_output(&entry, Ok(Some(review.clone())));
            let said = format!(
                "Your review of {} already says that.",
                quoted(&entry.book.title)
            );
            return Ok(answer_with(
                &entry,
                false,
                output.structured,
                said,
                output.text,
            ));
        }
        // An existing review keeps its date; a new one is dated today.
        let date = match &saved {
            Some(review) => review.reviewed_at,
            None => Some(crate::dates::today()),
        };
        let (id, book, markdown) = (entry.user_book_id, entry.book.id, args.markdown);
        let written = run_write_with(&model, WriteTarget::Entry(id), &context, cx, |cx| {
            // The status as it is when the review goes out.
            let keep = model
                .read(cx)
                .entry(id)
                .ok_or_else(|| not_in_library(book))?
                .status;
            Ok(Some(
                LibraryWrite::entry(
                    id,
                    WriteKind::Review,
                    "Couldn't save your review",
                    move |c| c.set_review(id, &markdown, spoilers, date, keep),
                )
                .any_scope(),
            ))
        })
        .await?
        .ok_or_else(changed_meanwhile)?;
        if written.review.text().is_none() {
            return Err(CallError::failed(
                "Hardcover didn't keep the review. Try again.",
            ));
        }
        let said = if saved.is_some() {
            format!("changed your review of {}", quoted(&entry.book.title))
        } else {
            format!("wrote a review of {}", quoted(&entry.book.title))
        };
        Ok(cx.update(|cx| {
            context.announce(&said, None, cx);
            reviewed_answer(
                &model,
                written.entry,
                &entry,
                written.review,
                format!("Done: {said}."),
                cx,
            )
        }))
    })
}

pub fn delete_review(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (book, session, model) = started!(start("delete_review", || book_only(&args), cx));
    let entry = started!(entry_of(&model, book, cx));
    let who = assistant_name(&context.client);
    finishing(cx, async move |cx| {
        let saved = current_review(&model, &session, &entry, cx).await?;
        let Some(saved) = saved.filter(Review::exists) else {
            return Err(CallError::failed(format!(
                "{} has no review to delete.",
                quoted(&entry.book.title)
            )));
        };
        if !editable_here(Some(&saved)) {
            return Err(website_review(&entry.book.title));
        }
        let id = entry.user_book_id;
        let ask = {
            let model = model.clone();
            cx.update(|cx| {
                confirm::ask(
                    who.clone(),
                    &context,
                    move |cx| {
                        let entry = model
                            .read(cx)
                            .entry(id)
                            .cloned()
                            .ok_or_else(changed_meanwhile)?;
                        let (title, description) = delete_review_question(&entry.book.title);
                        Ok(Question {
                            title,
                            description: description.to_owned(),
                            ok: "Delete",
                            danger: true,
                        })
                    },
                    cx,
                )
            })
        };
        ask.await?;
        let written = run_write_with(&model, WriteTarget::Entry(id), &context, cx, |cx| {
            // The status as it is when the deletion goes out.
            let keep = model
                .read(cx)
                .entry(id)
                .ok_or_else(changed_meanwhile)?
                .status;
            Ok(Some(
                LibraryWrite::entry(
                    id,
                    WriteKind::Review,
                    "Couldn't delete your review",
                    move |c| c.delete_review(id, keep),
                )
                .any_scope(),
            ))
        })
        .await?
        .ok_or_else(changed_meanwhile)?;
        if written.review.markdown.is_some() {
            return Err(CallError::failed(
                "Hardcover still has the review. Try again, or delete it on the Hardcover website.",
            ));
        }
        let said = format!("deleted your review of {}", quoted(&entry.book.title));
        Ok(cx.update(|cx| {
            context.announce(&said, None, cx);
            reviewed_answer(
                &model,
                written.entry,
                &entry,
                written.review,
                format!("Done: {said}."),
                cx,
            )
        }))
    })
}

// ----- reads -----

pub fn set_read_dates(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("set_read_dates", || ReadDatesArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let title = quoted(&entry.book.title);
    let Some(read) = entry.read(args.read).cloned() else {
        return ready(Err(CallError::failed(format!(
            "Read {} isn't one of {title}'s reads: library_entry lists them.",
            args.read
        ))));
    };
    // As the read dialog: an open read has no finish date to change.
    let finished = match (args.finished, read.finished_at) {
        (Field::Absent, at) => at,
        (Field::Set(_), None) => {
            return ready(Err(CallError::failed(format!(
                "That read of {title} is still open. To finish it, use set_status read."
            ))));
        }
        (Field::Set(day), Some(_)) => Some(day),
        (Field::Null, Some(_)) => {
            return ready(Err(CallError::failed(
                "A finished read keeps a finish date.",
            )));
        }
        (Field::Null, None) => None,
    };
    let started = match args.started {
        Field::Absent => read.started_at,
        Field::Null => None,
        Field::Set(day) => Some(day),
    };
    if let (Some(s), Some(f)) = (started, finished)
        && f < s
    {
        return ready(Err(invalid(
            "The finish date can't be before the start date.".into(),
        )));
    }
    if (started, finished) == (read.started_at, read.finished_at) {
        return ready(Ok(entry_answer(
            &entry,
            false,
            "The read already has those dates.".into(),
        )));
    }
    let (id, read) = (entry.user_book_id, read.id);
    finishing(cx, async move |cx| {
        let write = LibraryWrite::entry(
            id,
            WriteKind::Dates,
            "Couldn't change the dates",
            move |c| c.set_read_dates(read, started, finished),
        );
        let written = run_write(&model, write, &context, cx).await?;
        let said = format!("changed the dates of a read of {title}");
        cx.update(|cx| context.announce(&said, None, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

pub fn add_past_read(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("add_past_read", || PastReadArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let id = entry.user_book_id;
    let edition = entry.edition.as_ref().map(|e| e.id);
    let (started, finished) = (args.started, args.finished);
    finishing(cx, async move |cx| {
        let write = LibraryWrite::entry(id, WriteKind::Reads, "Couldn't add the read", move |c| {
            c.add_read(id, started, finished, edition)
        });
        let written = run_write(&model, write, &context, cx).await?;
        let said = format!("added a past read of {}", quoted(&written.book.title));
        cx.update(|cx| context.announce(&said, None, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

pub fn delete_read(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, _, model) = started!(start("delete_read", || ReadArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    if entry.read(args.read).is_none() {
        return ready(Err(CallError::failed(format!(
            "Read {} isn't one of {}'s reads: library_entry lists them.",
            args.read,
            quoted(&entry.book.title)
        ))));
    }
    let who = assistant_name(&context.client);
    let (id, read) = (entry.user_book_id, args.read);
    let ask = {
        let model = model.clone();
        confirm::ask(
            who.clone(),
            &context,
            move |cx| {
                let entry = model
                    .read(cx)
                    .entry(id)
                    .cloned()
                    .ok_or_else(changed_meanwhile)?;
                let session = entry.read(read).ok_or_else(changed_meanwhile)?;
                let (title, description) = delete_read_question(&entry.book.title, session);
                Ok(Question {
                    title,
                    description,
                    ok: "Delete",
                    danger: true,
                })
            },
            cx,
        )
    };
    finishing(cx, async move |cx| {
        ask.await?;
        let write =
            LibraryWrite::entry(id, WriteKind::Reads, "Couldn't delete the read", move |c| {
                c.delete_read(id, read)
            });
        let written = run_write(&model, write, &context, cx).await?;
        let said = format!("deleted a read of {}", quoted(&written.book.title));
        cx.update(|cx| context.announce(&said, None, cx));
        Ok(entry_answer(&written, true, format!("Done: {said}.")))
    })
}

// ----- the edition -----

/// Whether `edition` is one of `book`'s, page by page through its editions.
pub(super) async fn edition_of(
    session: &SessionScope,
    book: BookId,
    edition: EditionId,
    cx: &mut AsyncApp,
) -> Result<bool, CallError> {
    let found = session
        .background(move |client| {
            let mut offset = 0;
            // At most 20 pages: a book with more editions is rare.
            for _ in 0..20 {
                let page = client.book_editions(book, offset)?;
                if page.items.iter().any(|e| e.id == edition) {
                    return Ok(true);
                }
                if !page.has_more {
                    return Ok(false);
                }
                offset = page.next_offset;
            }
            Ok(false)
        })
        .await;
    match found {
        None => Err(not_signed_in()),
        Some(Ok(found)) => Ok(found),
        Some(Err(e)) => {
            Err(cx
                .update(|cx| CallError::failed(session.error_message(&e, Some(READ_CATALOG), cx))))
        }
    }
}

pub fn set_edition(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, session, model) = started!(start("set_edition", || EditionArgs::parse(&args), cx));
    let entry = started!(entry_of(&model, args.book, cx));
    let title = quoted(&entry.book.title);
    if entry.edition.as_ref().map(|e| e.id) == Some(args.edition) {
        return ready(Ok(entry_answer(
            &entry,
            false,
            format!("{title} is already that edition."),
        )));
    }
    let id = entry.user_book_id;
    finishing(cx, async move |cx| {
        if !edition_of(&session, args.book, args.edition, cx).await? {
            return Err(CallError::failed(format!(
                "Edition {} isn't an edition of {title}: book lists its editions.",
                args.edition
            )));
        }
        let change = run_write(&model, edition_write(id, args.edition), &context, cx).await?;
        let written = change.entry;
        let format = written
            .edition
            .as_ref()
            .and_then(|e| e.format.clone().or_else(|| e.reading_format.clone()));
        let said = match format {
            Some(format) => format!("changed the edition of {title} to {format}"),
            None => format!("changed the edition of {title}"),
        };
        let why = change
            .read_left_behind
            .map(|error| cx.update(|cx| session.error_message(&error, Some(WRITE_LIBRARY), cx)));
        let (announced, output) = edition_answer(&written, &said, why);
        cx.update(|cx| context.announce(&announced, None, cx));
        Ok(output)
    })
}

/// The read left on the old edition, as the book page says it.
const READ_LEFT_BEHIND: &str = "Your current read still counts progress against the old edition.";

/// What `set_edition` announces and answers once the edition changed (`said`):
/// when the open read couldn't move with it (`left_behind`, why), the
/// announcement says so and the answer carries it as a `warning`.
fn edition_answer(
    written: &LibraryEntry,
    said: &str,
    left_behind: Option<String>,
) -> (String, ToolOutput) {
    let Some(why) = left_behind else {
        let output = entry_answer(written, true, format!("Done: {said}."));
        return (said.to_owned(), output);
    };
    let warning = format!("{READ_LEFT_BEHIND} {why}");
    let mut output = entry_answer(written, true, format!("Done in part: {said}. {warning}"));
    output.structured["warning"] = json!(warning);
    let announced = format!("{said}, but your current read stayed on the old edition");
    (announced, output)
}

// ----- remove_from_library -----

pub fn remove_from_library(args: Map, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (book, _, model) = started!(start("remove_from_library", || book_only(&args), cx));
    let entry = started!(entry_of(&model, book, cx));
    let who = assistant_name(&context.client);
    let id = entry.user_book_id;
    let ask = {
        let model = model.clone();
        confirm::ask(
            who.clone(),
            &context,
            move |cx| {
                let entry = model
                    .read(cx)
                    .entry(id)
                    .cloned()
                    .ok_or_else(changed_meanwhile)?;
                let (title, description) = remove_question(&entry.book.title);
                Ok(Question {
                    title,
                    description: description.to_owned(),
                    ok: "Remove",
                    danger: true,
                })
            },
            cx,
        )
    };
    finishing(cx, async move |cx| {
        ask.await?;
        run_write(&model, remove_write(id), &context, cx).await?;
        let said = format!("removed {} from your library", quoted(&entry.book.title));
        cx.update(|cx| context.announce(&said, None, cx));
        Ok(ToolOutput {
            structured: json!({ "book_id": book.get(), "removed": true }),
            text: format!("Done: {said}."),
        })
    })
}

type Map = serde_json::Map<String, Value>;

#[cfg(test)]
mod tests {
    use super::*;
    use hardcover_core::{BookSummary, UserId};

    /// The edition changed but the read didn't follow: announced as done in
    /// part, and answered with the warning rather than as a failure.
    #[test]
    fn an_edition_change_that_leaves_the_read_behind_is_done_in_part() {
        let book = BookSummary::new(BookId::new(1), "Dune");
        let entry = LibraryEntry::new(
            UserBookId::new(1),
            UserId::new(1),
            book,
            ReadingStatus::CurrentlyReading,
        );
        let said = "changed the edition of “Dune” to Audiobook";
        let (announced, output) = edition_answer(&entry, said, None);
        assert_eq!(announced, said);
        assert!(output.structured.get("warning").is_none());
        assert!(output.text.starts_with("Done: changed the edition"));

        let why = "Check your connection, then try again.".to_owned();
        let (announced, output) = edition_answer(&entry, said, Some(why));
        assert_eq!(
            announced,
            "changed the edition of “Dune” to Audiobook, but your current read stayed on the \
             old edition"
        );
        let warning = output.structured["warning"].as_str().unwrap();
        assert!(warning.starts_with(READ_LEFT_BEHIND), "{warning}");
        assert!(output.text.starts_with("Done in part:"), "{}", output.text);
        assert_eq!(output.structured["changed"], true);
        hardcover_core::mcp::catalogue::tool("set_edition")
            .unwrap()
            .check_answer(&output.structured)
            .unwrap();
    }

    #[test]
    fn undo_is_offered_only_when_no_read_starts_or_ends() {
        use ReadingStatus::*;
        assert!(reversible(WantToRead, Paused));
        assert!(reversible(DidNotFinish, Ignored));
        assert!(!reversible(CurrentlyReading, Paused));
        assert!(!reversible(Read, WantToRead));
    }

    #[test]
    fn ratings_read_as_stars() {
        assert_eq!(
            rating_said("Dune", Rating::new(4.5)),
            "rated “Dune” 4.5 stars"
        );
        assert_eq!(rating_said("Dune", Rating::new(1.0)), "rated “Dune” 1 star");
        assert_eq!(rating_said("Dune", None), "cleared your rating of “Dune”");
    }
}
