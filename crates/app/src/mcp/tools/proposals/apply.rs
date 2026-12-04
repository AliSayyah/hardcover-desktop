//! Applying a proposal: its approved changes one at a time, in the order
//! given, each through the path the write tool it mirrors takes
//! (`LibraryModel::write` with `library::writes`, the lists' and the
//! follows' models), so each shows in the window at once and survives a
//! sync. The reader's review stands for the questions those tools ask, but
//! a change is sent only if what it does is still what the reader saw
//! ([`Plan::still_agreed`]); otherwise it fails saying what changed.
//!
//! Every write is at interactive priority (the client puts every mutation
//! there), but the job sends the next only once the last has landed, so a
//! write of the reader's own waits behind one of the job's at most.
//!
//! A change that fails is recorded with its error and the job goes on; the
//! session ending stops it. At the end one notification names the
//! assistant and what was applied, with Undo that takes back every change
//! that can be taken back exactly, the write tools' rules
//! ([`super::super::announce`]), and says which it couldn't.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{App, AppContext as _, AsyncApp, Entity, SharedString, Task, WeakEntity, Window};
use hardcover_core::mcp::catalogue::{ChangeKind, Field, ProposedChange, Subject};
use hardcover_core::mcp::link::{CallError, ClientInfo};
use hardcover_core::{
    BookId, Date, LibraryEntry, ProgressChange, ReadingStatus, SeriesId, UserBookId,
};

use super::super::announce::{Undo, announce, announce_failure, announce_kept};
use super::super::writes_account::{
    ThisRun, book_rows_pending, follows_known, follows_model, list_of, list_removal, lists_model,
    not_owned_list, owned_plan, owned_rows, rows_of, this_run,
};
use super::super::writes_library::{
    as_left, current_position, edition_of, fresh_add, position, progress_write, quoted,
    remove_write, reversible,
};
use super::super::{CallContext, loaded_library, run_write, run_write_with, when_free};
use super::model::{Outcome, ProposalsModel};
use super::plan::{Plan, Projected, plan};
use crate::format::{count_text, needs_permission, rating_text, status_label};
use crate::library::model::{LibraryModel, LibraryWrite, WriteKind, WriteOutcome, WriteTarget};
use crate::library::writes::{edition_write, rating_write};
use crate::mcp::activity::ActivityModel;

/// How long one change may take, waits for a busy book or a loading list
/// included.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(90);

/// How many changes the end notification names that Undo couldn't take back.
const NAMED_MAX: usize = 3;

/// Takes one applied change back, if it is still as the job left it: the
/// task of its write, or `None` when it isn't (then it isn't taken back).
type Run = Box<dyn FnOnce(&mut Window, &mut App) -> Option<Task<bool>>>;

/// One change Undo may take back.
struct Step {
    /// The entry it changed.
    entry: Option<UserBookId>,
    /// It added the entry: removing it takes back the entry's other steps.
    added: bool,
    /// What it did, for "couldn't take back".
    said: String,
    run: Run,
}

/// What the job did, for Undo.
#[derive(Default)]
struct Batch {
    steps: Vec<Step>,
    /// What can't be taken back: the entry each changed, and what it did.
    lasting: Vec<(Option<UserBookId>, String)>,
    /// The entry each write of the job left, so an added book is removed
    /// only while nobody else has changed it since.
    last_written: Rc<RefCell<HashMap<UserBookId, LibraryEntry>>>,
}

/// A progress write as it went out: the open read, the place, and where
/// the read was before.
type Sending = (
    Option<hardcover_core::ReadId>,
    hardcover_core::ProgressUpdate,
    Option<hardcover_core::ProgressUpdate>,
);

/// What applying one change did.
enum Applied {
    Done,
    Already,
}

/// Runs the job: `run` is each change's index with the plan the reader
/// agreed to; `unable` changes couldn't be made and count as failed.
pub(super) async fn run(
    model: WeakEntity<ProposalsModel>,
    id: SharedString,
    run: Vec<(usize, Plan)>,
    unable: usize,
    stop: Arc<AtomicBool>,
    cx: &mut AsyncApp,
) {
    let Ok(Some((assistant, changes))) = model.read_with(cx, |m, _| {
        m.get(&id).map(|p| {
            let changes: Vec<ProposedChange> = p.items.iter().map(|i| i.change.clone()).collect();
            (p.assistant.clone(), changes)
        })
    }) else {
        return;
    };
    let mut batch = Batch::default();
    let (mut applied, mut failed) = (0, unable);
    let total = run.len() + unable;
    for (ix, agreed) in run {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let alive = model
            .read_with(cx, |m, _| m.session().is_alive())
            .unwrap_or(false);
        if !alive {
            break;
        }
        let context = CallContext {
            client: ClientInfo {
                name: assistant.clone(),
                version: None,
            },
            cancelled: stop.clone(),
            deadline: Instant::now() + CHANGE_TIMEOUT,
            ask_by: Instant::now(),
            agreed: Rc::default(),
            // The proposal's own row stands for its changes.
            record: Rc::default(),
        };
        let outcome = match apply_one(&changes[ix], &agreed, &context, &mut batch, cx).await {
            Ok(Applied::Done) => {
                applied += 1;
                Outcome::Applied
            }
            Ok(Applied::Already) => Outcome::Already,
            Err(e) => {
                failed += 1;
                Outcome::Failed(e.message)
            }
        };
        if model
            .update(cx, |m, cx| m.record(&id, ix, outcome, cx))
            .is_err()
        {
            return;
        }
    }
    let ended = stop.load(Ordering::Acquire)
        || !model
            .read_with(cx, |m, _| m.session().is_alive())
            .unwrap_or(false);
    let _ = model.update(cx, |m, cx| m.finish(&id, cx));
    // Stopped (signed out, or another account's library): nobody is left
    // to undo it, and the models Undo needs are going.
    if !ended {
        cx.update(|cx| announce_batch(&assistant, applied, failed, total, batch, cx));
    }
}

fn left_meanwhile() -> CallError {
    CallError::failed("The book left your library meanwhile.")
}

/// "Applied 40 of 42 changes from Claude Code", with Undo.
fn announce_batch(
    assistant: &str,
    applied: usize,
    failed: usize,
    total: usize,
    batch: Batch,
    cx: &mut App,
) {
    if applied == 0 && failed == 0 {
        return;
    }
    let text = applied_text(assistant, applied, total);
    if applied == 0 {
        announce_failure(
            text,
            format!(
                "{} failed. The proposal's page lists why, with Try again.",
                changes_text(failed)
            ),
            cx,
        );
        return;
    }
    // Each step checks itself as it goes, and the end names those it
    // couldn't take back, so the batch's Undo stays while it is unused.
    let undo = (!batch.steps.is_empty()).then(|| {
        let assistant = assistant.to_owned();
        Undo::new(
            |_| true,
            move |window: &mut Window, cx: &mut App| undo_batch(assistant, batch, window, cx),
        )
    });
    // A long job's Undo stays until the reader closes it.
    let undo = announce_kept(text, undo, cx);
    // And in the activity log, after the notification is gone.
    if let Some(log) = ActivityModel::global(cx) {
        let summary = format!(
            "You applied {} of its proposed changes",
            if applied == total {
                count_text(applied)
            } else {
                format!("{} of {}", count_text(applied), count_text(total))
            }
        );
        log.update(cx, |m, cx| m.record_applied(assistant, summary, undo, cx));
    }
}

fn changes_text(n: usize) -> String {
    if n == 1 {
        "1 change".to_owned()
    } else {
        format!("{} changes", count_text(n))
    }
}

/// "Applied 40 of 42 changes from Claude Code", "Applied 1 change from …".
pub(super) fn applied_text(assistant: &str, applied: usize, total: usize) -> String {
    if applied == total {
        format!("Applied {} from {assistant}", changes_text(applied))
    } else {
        format!(
            "Applied {} of {} from {assistant}",
            count_text(applied),
            changes_text(total)
        )
    }
}

/// Takes back the batch's steps, each once the one before has landed:
/// first the books it added, the last first, whose removal takes back
/// everything else it did to them; then the rest, the last first. Then
/// says what it couldn't.
fn undo_batch(assistant: String, batch: Batch, window: &mut Window, cx: &mut App) {
    let Batch { steps, lasting, .. } = batch;
    let (adds, others): (Vec<Step>, Vec<Step>) = steps.into_iter().partition(|s| s.added);
    window
        .spawn(cx, async move |cx| {
            let mut taken = 0;
            let mut couldnt = Vec::new();
            let mut removed: HashSet<UserBookId> = HashSet::new();
            let run_step = async |step: Step, cx: &mut gpui_kit::AsyncWindowContext| {
                let Step { said, run, .. } = step;
                let task = cx.update(|window, cx| run(window, cx)).ok().flatten();
                let done = match task {
                    Some(task) => task.await,
                    None => false,
                };
                (done, said)
            };
            for step in adds.into_iter().rev() {
                let entry = step.entry;
                let (done, said) = run_step(step, cx).await;
                if done {
                    taken += 1;
                    removed.extend(entry);
                } else {
                    couldnt.push(said);
                }
            }
            let gone = |entry: Option<UserBookId>| entry.is_some_and(|e| removed.contains(&e));
            for step in others.into_iter().rev() {
                if gone(step.entry) {
                    taken += 1;
                    continue;
                }
                let (done, said) = run_step(step, cx).await;
                if done {
                    taken += 1;
                } else {
                    couldnt.push(said);
                }
            }
            for (entry, said) in lasting {
                if gone(entry) {
                    taken += 1;
                } else {
                    couldnt.push(said);
                }
            }
            let _ = cx.update(|_, cx| {
                let title = format!("Took back {} from {assistant}", changes_text(taken));
                if couldnt.is_empty() {
                    announce(title, None, cx);
                } else {
                    announce_failure(title, couldnt_text(&couldnt), cx);
                }
            });
        })
        .detach();
}

/// "Couldn't take back: added a past read of “Dune”, …, and 4 more."
pub(super) fn couldnt_text(lasting: &[String]) -> String {
    let named: Vec<&str> = lasting.iter().take(NAMED_MAX).map(String::as_str).collect();
    let more = lasting.len().saturating_sub(NAMED_MAX);
    if more == 0 {
        format!("Couldn't take back: {}.", named.join("; "))
    } else {
        format!(
            "Couldn't take back: {}; and {} more.",
            named.join("; "),
            count_text(more)
        )
    }
}

/// A library write as Undo sends it: the app's own failure notification.
fn undo_write<T: crate::library::model::Written>(
    model: &Entity<LibraryModel>,
    write: LibraryWrite<T>,
    window: &mut Window,
    cx: &mut App,
) -> Task<bool> {
    let outcome = model.update(cx, |m, cx| m.write(write, window, cx));
    cx.spawn(async move |_| matches!(outcome.await, WriteOutcome::Saved(_)))
}

/// A list's or the follows' write as Undo sends it, its failure in a
/// notification titled `title`.
fn undo_task(
    task: Task<Option<Result<(), SharedString>>>,
    title: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> Task<bool> {
    let handle = window.window_handle();
    cx.spawn(async move |cx| match task.await {
        Some(Ok(())) => true,
        Some(Err(message)) => {
            let _ = cx.update_window(handle, |_, window, cx| {
                use gpui_kit::component::WindowExt as _;
                window.push_notification(
                    gpui_kit::component::notification::Notification::error(message).title(title),
                    cx,
                );
            });
            false
        }
        None => false,
    })
}

/// The status write, the read it starts or finishes dated `date`.
fn status_write_on(
    library: &Entity<LibraryModel>,
    id: UserBookId,
    status: ReadingStatus,
    date: Option<Date>,
    cx: &App,
) -> LibraryWrite<LibraryEntry> {
    let mut write = LibraryWrite::entry(
        id,
        WriteKind::Status,
        "Couldn't change the status",
        move |client| client.set_status_on(id, status, date),
    );
    if let Some(entry) = library.read(cx).entry(id) {
        let mut foreseen = entry.clone();
        foreseen.status = status;
        write = write.shows(foreseen);
    }
    write
}

fn changed_since(now: &Plan) -> CallError {
    let what = match now {
        Plan::Change {
            note: Some(note), ..
        } => format!(" Now: {note}"),
        _ => String::new(),
    };
    CallError::failed(format!(
        "This changed since the review, so it wasn't sent.{what} Try again to send it as it is now."
    ))
}

/// The change planned now, from this run's copies.
fn plan_now(change: &ProposedChange, cx: &App) -> Plan {
    let Some(model) = ProposalsModel::global(cx) else {
        return Plan::Cannot("Signed out.".into());
    };
    let model = model.read(cx);
    let library = model.library().read(cx);
    let entry = change.book().and_then(|b| library.entry_for_book(b));
    let facts = model.facts(change, entry, crate::dates::today(), cx);
    plan(change, entry, &Projected::of(entry), &facts)
}

/// Whether `change` may go now: what it does must be what was agreed.
fn decide(change: &ProposedChange, agreed: &Plan, cx: &App) -> Result<Option<Plan>, CallError> {
    match plan_now(change, cx) {
        Plan::Already(_) => Ok(None),
        Plan::Cannot(why) => Err(CallError::failed(why)),
        Plan::Unknown => Err(CallError::failed(
            "Couldn't tell whether this is already so: your lists or follows didn't load. Try \
             again.",
        )),
        now if agreed.still_agreed(&now) => Ok(Some(now)),
        now => Err(changed_since(&now)),
    }
}

/// The checks before a change: the session may make it, and it isn't
/// stopped.
fn may_send(change: &ProposedChange, cx: &App) -> Result<(), CallError> {
    let model = ProposalsModel::global(cx).ok_or_else(super::super::not_signed_in)?;
    let session = model.read(cx).session().clone();
    if !session.is_alive() {
        return Err(super::super::not_signed_in());
    }
    if let Some(missing) = change.kind.scopes().iter().find(|s| !session.allows(s)) {
        return Err(CallError::failed(needs_permission(missing)));
    }
    Ok(())
}

fn book_of(change: &ProposedChange) -> BookId {
    change.book().expect("a book's change")
}

/// The book's title: the library's, else the catalogue's, else its id.
fn title_of(book: BookId, cx: &App) -> String {
    ProposalsModel::global(cx)
        .and_then(|m| m.read(cx).book(book, cx))
        .map_or_else(|| format!("book {book}"), |b| quoted(&b.title))
}

/// Applies one change.
async fn apply_one(
    change: &ProposedChange,
    agreed: &Plan,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<Applied, CallError> {
    cx.update(|cx| may_send(change, cx))?;
    match &change.kind {
        ChangeKind::AddToList(list) | ChangeKind::RemoveFromList(list) => {
            let add = matches!(change.kind, ChangeKind::AddToList(_));
            list_change(add, *list, change, agreed, context, batch, cx).await
        }
        ChangeKind::SetOwned(owned) => {
            owned_change(*owned, change, agreed, context, batch, cx).await
        }
        ChangeKind::FollowSeries => {
            let Subject::Series(series) = change.subject else {
                unreachable!("a series' change");
            };
            follow_change(series, change, agreed, context, batch, cx).await
        }
        _ => library_change(change, agreed, context, batch, cx).await,
    }
}

/// A change of the book's entry.
async fn library_change(
    change: &ProposedChange,
    agreed: &Plan,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<Applied, CallError> {
    let library = cx.update(loaded_library)?;
    let book = book_of(change);
    if cx.update(|cx| decide(change, agreed, cx))?.is_none() {
        return Ok(Applied::Already);
    }
    let entry = cx.update(|cx| library.read(cx).entry_for_book(book).cloned());
    let title = cx.update(|cx| title_of(book, cx));
    let last_written = batch.last_written.clone();
    let remember = move |entry: &LibraryEntry| {
        last_written
            .borrow_mut()
            .insert(entry.user_book_id, entry.clone());
    };
    match (&change.kind, entry) {
        (
            ChangeKind::AddToLibrary { status, date, .. } | ChangeKind::SetStatus { status, date },
            None,
        ) => {
            let (status, date) = (*status, *date);
            let write = LibraryWrite::add(book, "Couldn't add the book", move |c| {
                c.add_to_library_on(book, status, date)
            });
            let written = run_write(&library, write, context, cx).await?;
            remember(&written);
            let id = written.user_book_id;
            if fresh_add(&written, status, date, crate::dates::today()) {
                let (model, last) = (library.clone(), batch.last_written.clone());
                batch.steps.push(Step {
                    entry: Some(id),
                    added: true,
                    said: format!("added {} to your library", quoted(&written.book.title)),
                    run: Box::new(move |window, cx| {
                        let now = model.read(cx).entry(id)?;
                        // Only while nobody has changed it since the job did.
                        if !last
                            .borrow()
                            .get(&id)
                            .is_some_and(|left| as_left(left, now))
                        {
                            return None;
                        }
                        Some(undo_write(&model, remove_write(id), window, cx))
                    }),
                });
            } else {
                // Hardcover had it already (put there since the library last
                // synced): the add moved it, and removing it would lose what
                // the reader had.
                batch.lasting.push((
                    None,
                    format!(
                        "moved {} to {} (it was already in your library on Hardcover)",
                        quoted(&written.book.title),
                        status_label(status)
                    ),
                ));
            }
            edition_after(change, &written, context, batch, cx)
                .await
                .map_err(|e| {
                    CallError::failed(format!("Added to your library, but: {}", e.message))
                })?;
            Ok(Applied::Done)
        }
        // add_to_library leaves a book already in the library as it is.
        (ChangeKind::AddToLibrary { .. }, Some(_)) => Ok(Applied::Already),
        (ChangeKind::SetStatus { status, date }, Some(entry)) => {
            let (to, date, id) = (*status, *date, entry.user_book_id);
            // The status it had as the write went out: what Undo puts back.
            let from_then = Cell::new(entry.status);
            let sent = run_write_with(&library, WriteTarget::Entry(id), context, cx, |cx| {
                if decide(change, agreed, cx)?.is_none() {
                    return Ok(None);
                }
                let now = library.read(cx).entry(id).ok_or_else(left_meanwhile)?;
                from_then.set(now.status);
                Ok(Some(status_write_on(&library, id, to, date, cx)))
            })
            .await?;
            let Some(written) = sent else {
                return Ok(Applied::Already);
            };
            remember(&written);
            let from = from_then.get();
            {
                let said = format!("marked {title} as {}", status_label(to));
                if reversible(from, to) {
                    let model = library.clone();
                    batch.steps.push(Step {
                        entry: Some(id),
                        added: false,
                        said,
                        run: Box::new(move |window, cx| {
                            let now = model.read(cx).entry(id)?;
                            if now.status != to {
                                return None;
                            }
                            let write = LibraryWrite::entry(
                                id,
                                WriteKind::Status,
                                "Couldn't undo the status",
                                move |c| c.set_status(id, from),
                            );
                            Some(undo_write(&model, write, window, cx))
                        }),
                    });
                } else {
                    batch.lasting.push((Some(id), said));
                }
            }
            Ok(Applied::Done)
        }
        (_, None) => Err(CallError::failed("Not in your library: add it first.")),
        (ChangeKind::SetRating(rating), Some(entry)) => {
            let (id, rating) = (entry.user_book_id, *rating);
            // The rating it had as the write went out: what Undo puts back.
            let before_then = Cell::new(entry.rating);
            let written = run_write_with(&library, WriteTarget::Entry(id), context, cx, |cx| {
                if decide(change, agreed, cx)?.is_none() {
                    return Ok(None);
                }
                let now = library.read(cx).entry(id).ok_or_else(left_meanwhile)?;
                before_then.set(now.rating);
                let keep = now.status;
                Ok(Some(rating_write(
                    id,
                    rating,
                    keep,
                    "Couldn't save the rating",
                )))
            })
            .await?;
            let Some(written) = written else {
                return Ok(Applied::Already);
            };
            remember(&written);
            let before = before_then.get();
            let model = library.clone();
            batch.steps.push(Step {
                entry: Some(id),
                added: false,
                said: match rating {
                    Some(r) => format!("rated {title} {}", rating_text(r)),
                    None => format!("cleared your rating of {title}"),
                },
                run: Box::new(move |window, cx| {
                    let now = model.read(cx).entry(id)?;
                    if now.rating != rating {
                        return None;
                    }
                    let write = rating_write(id, before, now.status, "Couldn't undo the rating");
                    Some(undo_write(&model, write, window, cx))
                }),
            });
            Ok(Applied::Done)
        }
        (
            ChangeKind::SetReadDates {
                read,
                started,
                finished,
            },
            Some(entry),
        ) => {
            let (id, read, started, finished) = (entry.user_book_id, *read, *started, *finished);
            // The dates are worked out from the read as it is when the
            // write goes out: a field left out keeps what it has then.
            let sent = run_write_with(&library, WriteTarget::Entry(id), context, cx, |cx| {
                if decide(change, agreed, cx)?.is_none() {
                    return Ok(None);
                }
                let now = library.read(cx).entry(id).ok_or_else(left_meanwhile)?;
                let target = now.read(read).ok_or_else(|| {
                    CallError::failed("That read isn't one of this book's reads.")
                })?;
                let started = match started {
                    Field::Absent => target.started_at,
                    Field::Null => None,
                    Field::Set(day) => Some(day),
                };
                let finished = match finished {
                    Field::Set(day) => Some(day),
                    _ => target.finished_at,
                };
                Ok(Some(LibraryWrite::entry(
                    id,
                    WriteKind::Dates,
                    "Couldn't change the dates",
                    move |c| c.set_read_dates(read, started, finished),
                )))
            })
            .await?;
            let Some(written) = sent else {
                return Ok(Applied::Already);
            };
            remember(&written);
            batch
                .lasting
                .push((Some(id), format!("changed the dates of a read of {title}")));
            Ok(Applied::Done)
        }
        (ChangeKind::AddPastRead { started, finished }, Some(entry)) => {
            let (id, started, finished) = (entry.user_book_id, *started, *finished);
            // Decided again as it goes out: a read with those dates that
            // arrived meanwhile (a sync, the reader) isn't added twice.
            let sent = run_write_with(&library, WriteTarget::Entry(id), context, cx, |cx| {
                if decide(change, agreed, cx)?.is_none() {
                    return Ok(None);
                }
                let now = library.read(cx).entry(id).ok_or_else(left_meanwhile)?;
                let edition = now.edition.as_ref().map(|e| e.id);
                Ok(Some(LibraryWrite::entry(
                    id,
                    WriteKind::Reads,
                    "Couldn't add the read",
                    move |c| c.add_read(id, started, finished, edition),
                )))
            })
            .await?;
            let Some(written) = sent else {
                return Ok(Applied::Already);
            };
            remember(&written);
            batch
                .lasting
                .push((Some(id), format!("added a past read of {title}")));
            Ok(Applied::Done)
        }
        (ChangeKind::UpdateProgress(input), Some(entry)) => {
            let id = entry.user_book_id;
            let sending: RefCell<Option<Sending>> = RefCell::default();
            let sent = run_write_with(&library, WriteTarget::Entry(id), context, cx, |cx| {
                if decide(change, agreed, cx)?.is_none() {
                    return Ok(None);
                }
                let entry = library.read(cx).entry(id).ok_or_else(left_meanwhile)?;
                let update = position(entry, input)?;
                let read = entry.open_read().map(|r| r.id);
                let before = read.and_then(|_| current_position(entry));
                *sending.borrow_mut() = Some((read, update, before));
                Ok(Some(progress_write(
                    id,
                    read,
                    update,
                    "Couldn't update progress",
                )))
            })
            .await?;
            let Some(ProgressChange {
                entry: written,
                progress_left_out,
                ..
            }) = sent
            else {
                return Ok(Applied::Already);
            };
            remember(&written);
            if let Some(error) = progress_left_out {
                let why = cx.update(|cx| {
                    let session = ProposalsModel::global(cx).map(|m| m.read(cx).session().clone());
                    session.map_or_else(String::new, |session| {
                        session.error_message(
                            &error,
                            Some(hardcover_core::auth::scopes::WRITE_LIBRARY),
                            cx,
                        )
                    })
                });
                batch
                    .lasting
                    .push((Some(id), format!("moved {title} to Currently reading")));
                return Err(CallError::failed(format!(
                    "Moved to Currently reading, but the progress wasn't saved. {why}"
                )));
            }
            let Some((read, update, before)) = sending.take() else {
                return Ok(Applied::Done);
            };
            let said = format!("updated your progress in {title}");
            let still_open = read.is_some() && written.open_read().map(|r| r.id) == read;
            match before.filter(|_| still_open) {
                Some(before) => {
                    let model = library.clone();
                    batch.steps.push(Step {
                        entry: Some(id),
                        added: false,
                        said,
                        run: Box::new(move |window, cx| {
                            let now = model.read(cx).entry(id)?;
                            if now.open_read().map(|r| r.id) != read
                                || current_position(now) != Some(update)
                            {
                                return None;
                            }
                            let write =
                                progress_write(id, read, before, "Couldn't undo the progress");
                            Some(undo_write(&model, write, window, cx))
                        }),
                    });
                }
                None => batch.lasting.push((Some(id), said)),
            }
            Ok(Applied::Done)
        }
        _ => unreachable!("a library change"),
    }
}

/// add_to_library's edition, once the book is in the library.
async fn edition_after(
    change: &ProposedChange,
    entry: &LibraryEntry,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<(), CallError> {
    let ChangeKind::AddToLibrary {
        edition: Some(edition),
        ..
    } = change.kind
    else {
        return Ok(());
    };
    if entry.edition.as_ref().map(|e| e.id) == Some(edition) {
        return Ok(());
    }
    let library = cx.update(loaded_library)?;
    let session = cx
        .update(|cx| ProposalsModel::global(cx).map(|m| m.read(cx).session().clone()))
        .ok_or_else(super::super::not_signed_in)?;
    if !edition_of(&session, entry.book.id, edition, cx).await? {
        return Err(CallError::failed(format!(
            "Edition {edition} isn't an edition of this book, so it stays on the edition it had."
        )));
    }
    let written = run_write(
        &library,
        edition_write(entry.user_book_id, edition),
        context,
        cx,
    )
    .await?
    .entry;
    batch
        .last_written
        .borrow_mut()
        .insert(written.user_book_id, written.clone());
    batch.lasting.push((
        Some(written.user_book_id),
        format!("changed the edition of {}", quoted(&written.book.title)),
    ));
    Ok(())
}

/// Puts the book on a list or takes it off, as add_to_list and
/// remove_from_list do.
async fn list_change(
    add: bool,
    id: hardcover_core::ListId,
    change: &ProposedChange,
    agreed: &Plan,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<Applied, CallError> {
    let book = book_of(change);
    let lists = cx.update(|cx| lists_model(cx))?;
    let list = list_of(&lists, id, context, cx).await?;
    not_owned_list(&list)?;
    rows_of(&lists, book, context, cx).await?;
    if cx.update(|cx| decide(change, agreed, cx))?.is_none() {
        return Ok(Applied::Already);
    }
    let title = cx.update(|cx| title_of(book, cx));
    let removal = if add {
        None
    } else {
        Some(cx.update(|cx| list_removal(&lists, id, book, &title, cx))?)
    };
    let failure = if add {
        "Couldn't add the book"
    } else {
        "Couldn't remove the book"
    };
    let task = when_free(
        context,
        failure,
        cx,
        |cx| !lists.read(cx).is_busy(book),
        |cx| match &removal {
            None => Ok(lists.update(cx, |m, cx| m.add(id, book, None, None, cx))),
            Some(agreed) => {
                let now = list_removal(&lists, id, book, &title, cx)?;
                if now.rows != agreed.rows {
                    return Err(changed_since(&Plan::Unknown));
                }
                let ids = agreed.rows.iter().map(|r| r.id).collect();
                Ok(lists.update(cx, |m, cx| m.remove_rows(id, book, ids, cx)))
            }
        },
    );
    task.await?;
    let name = quoted(&list.name);
    let said = if add {
        format!("added {title} to {name}")
    } else {
        format!("took {title} off {name}")
    };
    match &removal {
        Some(removal) if removal.question.is_some() => batch.lasting.push((None, said)),
        _ => {
            let row = removal.as_ref().and_then(|r| r.rows.first().copied());
            batch.steps.push(Step {
                entry: None,
                added: false,
                said,
                run: Box::new(move |window, cx| {
                    let lists = crate::lists::model::ListsModel::global(cx)?;
                    if lists.read(cx).is_on(id, book) != Some(add) {
                        return None;
                    }
                    let task = lists.update(cx, |m, cx| match row {
                        None => m.remove(id, book, cx),
                        Some(row) => m.add(id, book, row.edition_id, row.position, cx),
                    });
                    Some(undo_task(task, "Couldn't change the list", window, cx))
                }),
            });
        }
    }
    Ok(Applied::Done)
}

/// Puts the book's edition on the Owned list or takes it off, as set_owned
/// does.
async fn owned_change(
    owned: bool,
    change: &ProposedChange,
    agreed: &Plan,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<Applied, CallError> {
    let book = book_of(change);
    let lists = cx.update(|cx| lists_model(cx))?;
    let library = cx.update(loaded_library)?;
    this_run(
        "your lists",
        context,
        cx,
        |cx| {
            lists.update(cx, |m, cx| {
                m.fetch_lists_now(cx);
                m.fetch_book_now(book, cx);
            });
        },
        |cx| {
            let model = lists.read(cx);
            if owned_rows(model, book).is_some() {
                ThisRun::Known(())
            } else {
                book_rows_pending(model, book)
            }
        },
    )
    .await?;
    if cx.update(|cx| decide(change, agreed, cx))?.is_none() {
        return Ok(Applied::Already);
    }
    let plan = cx.update(|cx| owned_plan(&lists, &library, book, owned, cx))?;
    let Some(plan) = plan else {
        return Ok(Applied::Already);
    };
    let task = when_free(
        context,
        "Couldn't change your Owned list",
        cx,
        |cx| !lists.read(cx).is_busy(book),
        |cx| {
            if owned_plan(&lists, &library, book, owned, cx)?.as_ref() != Some(&plan) {
                return Err(changed_since(&Plan::Unknown));
            }
            Ok(lists.update(cx, |m, cx| m.set_owned(book, plan.edition, owned, cx)))
        },
    );
    task.await?;
    let title = cx.update(|cx| title_of(book, cx));
    let said = if owned {
        format!("added {title} to your Owned list")
    } else {
        format!("took {title} off your Owned list")
    };
    match plan.rows.as_slice() {
        [row] if !owned && plan.question.is_none() => {
            let row = *row;
            batch.steps.push(Step {
                entry: None,
                added: false,
                said,
                run: Box::new(move |window, cx| {
                    let lists = crate::lists::model::ListsModel::global(cx)?;
                    if lists.read(cx).is_on(row.list_id, book) != Some(false) {
                        return None;
                    }
                    let task = lists.update(cx, |m, cx| {
                        m.add(row.list_id, book, row.edition_id, row.position, cx)
                    });
                    Some(undo_task(task, "Couldn't put the book back", window, cx))
                }),
            });
        }
        _ => batch.lasting.push((None, said)),
    }
    Ok(Applied::Done)
}

/// Follows the series, as follow_series does.
async fn follow_change(
    series: SeriesId,
    change: &ProposedChange,
    agreed: &Plan,
    context: &CallContext,
    batch: &mut Batch,
    cx: &mut AsyncApp,
) -> Result<Applied, CallError> {
    let follows = cx.update(|cx| follows_model(cx))?;
    follows_known(&follows, context, cx).await?;
    if cx.update(|cx| decide(change, agreed, cx))?.is_none() {
        return Ok(Applied::Already);
    }
    let task = when_free(
        context,
        "Couldn't follow the series",
        cx,
        |cx| !follows.read(cx).is_writing(series),
        |cx| Ok(follows.update(cx, |m, cx| m.follow(series, cx))),
    );
    task.await?;
    let name = cx
        .update(|cx| ProposalsModel::global(cx).and_then(|m| m.read(cx).series_name(series, cx)))
        .map_or_else(|| format!("series {series}"), |n| quoted(&n));
    batch.steps.push(Step {
        entry: None,
        added: false,
        said: format!("followed {name}"),
        run: Box::new(move |window, cx| {
            let follows = crate::series::follows::FollowsModel::global(cx)?;
            if !follows.read(cx).is_followed(series) {
                return None;
            }
            let task = follows.update(cx, |m, cx| m.unfollow(series, cx));
            Some(undo_task(task, "Couldn't undo the follow", window, cx))
        }),
    });
    Ok(Applied::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hardcover_core::{BookId, BookSummary, Rating, ReadId, ReadSession, UserId};

    fn added(status: ReadingStatus) -> LibraryEntry {
        let mut entry = LibraryEntry::new(
            UserBookId::new(7),
            UserId::new(1),
            BookSummary::new(BookId::new(1), "Dune"),
            status,
        );
        if status == ReadingStatus::Read {
            entry.reads.push(ReadSession::new(ReadId::new(1)));
        }
        entry
    }

    #[test]
    fn only_an_entry_the_add_made_counts_as_added() {
        let today: Date = "2026-12-05".parse().unwrap();
        let fresh = |entry: &LibraryEntry, status| fresh_add(entry, status, None, today);
        assert!(fresh(&added(ReadingStatus::Read), ReadingStatus::Read));
        assert!(fresh(
            &added(ReadingStatus::WantToRead),
            ReadingStatus::WantToRead
        ));
        // Hardcover answered with the reader's own entry, its status
        // overwritten: removing it would lose these.
        let mut rated = added(ReadingStatus::WantToRead);
        rated.rating = Rating::new(4.0);
        assert!(!fresh(&rated, ReadingStatus::WantToRead));
        let mut reviewed = added(ReadingStatus::Read);
        reviewed.has_review = Some(true);
        assert!(!fresh(&reviewed, ReadingStatus::Read));
        let mut noted = added(ReadingStatus::WantToRead);
        noted.private_notes = Some("Lent to Sam".into());
        assert!(!fresh(&noted, ReadingStatus::WantToRead));
        let mut read_before = added(ReadingStatus::Read);
        read_before.reads.push(ReadSession::new(ReadId::new(2)));
        assert!(!fresh(&read_before, ReadingStatus::Read));
        assert!(!fresh(
            &added(ReadingStatus::Read),
            ReadingStatus::WantToRead
        ));
        // Added today, or yesterday in an account's time zone behind this
        // computer's: the add's. Added a week ago: the reader's, bare as it
        // is, unless the add itself sent that day.
        let on = |day: &str| {
            let mut entry = added(ReadingStatus::WantToRead);
            entry.date_added = Some(day.parse().unwrap());
            entry
        };
        assert!(fresh(&on("2026-12-05"), ReadingStatus::WantToRead));
        assert!(fresh(&on("2026-12-04"), ReadingStatus::WantToRead));
        assert!(fresh(&on("2026-12-06"), ReadingStatus::WantToRead));
        assert!(!fresh(&on("2026-11-28"), ReadingStatus::WantToRead));
        let mut dated = on("2024-03-03");
        dated.status = ReadingStatus::Read;
        dated.reads.push(ReadSession::new(ReadId::new(1)));
        assert!(fresh_add(
            &dated,
            ReadingStatus::Read,
            Some("2024-03-03".parse().unwrap()),
            today
        ));
    }

    #[test]
    fn a_sync_that_changes_nothing_of_the_readers_leaves_an_add_as_left() {
        let left = added(ReadingStatus::Read);
        let mut synced = left.clone();
        synced.updated_at = Some("2026-12-04T10:00:00Z".parse().unwrap());
        synced.book.title = "Dune (Deluxe)".into();
        synced.privacy = None;
        assert!(as_left(&left, &synced));
        let mut rated = synced.clone();
        rated.rating = Rating::new(3.0);
        assert!(!as_left(&left, &rated), "the reader rated it since");
        let mut dated = synced;
        dated.reads[0].finished_at = Some("2020-01-01".parse().unwrap());
        assert!(!as_left(&left, &dated));
    }

    #[test]
    fn the_end_says_how_much_was_applied() {
        assert_eq!(
            applied_text("Claude Code", 40, 42),
            "Applied 40 of 42 changes from Claude Code"
        );
        assert_eq!(
            applied_text("Claude Code", 1, 1),
            "Applied 1 change from Claude Code"
        );
        assert_eq!(
            couldnt_text(&["a".into(), "b".into()]),
            "Couldn't take back: a; b."
        );
        assert_eq!(
            couldnt_text(&["a".into(), "b".into(), "c".into(), "d".into(), "e".into()]),
            "Couldn't take back: a; b; c; and 2 more."
        );
    }
}
