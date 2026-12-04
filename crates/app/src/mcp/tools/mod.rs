//! The app's answers to the assistants' tools: one handler per tool of the
//! catalogue (`hardcover_core::mcp::catalogue`), one file per area.
//!
//! A handler takes the call's arguments and context and returns a task of
//! its reply. It runs on the foreground and must never block: it reads the
//! models, or runs core calls through `SessionScope::run` (reads at
//! background priority). Its errors are messages for the model, made with
//! `SessionScope::error_message`, so a refused scope shows "Sign in again…"
//! in the app as for any other request.
//!
//! A write goes through the model the views write with, so it shows in the
//! window at once ([`writes_library`], [`writes_account`]); the reader sees
//! a notification naming the assistant ([`announce`]), and is asked in the
//! window first before anything is removed or deleted ([`confirm`]).
//!
//! To add a tool: its entry in the catalogue, its handler here (in
//! [`HANDLERS`]), and a test that runs it against the demo and checks its
//! answer against the tool's output schema.

pub mod announce;
mod app;
mod catalog;
mod confirm;
mod discover;
mod journal;
mod library;
mod lists;
mod matching;
pub mod mode;
mod pages;
pub mod proposals;
mod reading;
mod reads;
mod shape;
mod wait;
mod writes_account;
mod writes_library;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyWindowHandle, App, AsyncApp, Entity, FutureExt as _, SharedString, Task, Window,
};
use hardcover_core::mcp::catalogue::{self, Tool};
use hardcover_core::mcp::link::{
    CallError, CallReply, CallRequest, ClientInfo, ErrorKind, OUTDATED, Responder,
};
use serde_json::{Map, Value};

use super::activity::{CallRecord, Recorder};
use crate::format;
use crate::library::model::{
    LibraryModel, LibraryWrite, STILL_SAVING, WriteOutcome, WriteTarget, Written,
};
use crate::session::SessionScope;

/// What a handler knows of its call besides the arguments.
#[derive(Clone)]
pub struct CallContext {
    /// The assistant, as it named itself: for notifications such as "Claude
    /// Code marked “Dune” as Read", and the questions it asks.
    pub client: ClientInfo,
    /// True once the call was cancelled or timed out. A handler that waits
    /// on the reader (a confirmation) gives up then.
    pub cancelled: Arc<AtomicBool>,
    /// When a handler must have answered, a little before the tool's
    /// timeout, so a wait that runs out can still say why ([`answer_by`]).
    pub deadline: Instant,
    /// When a question to the reader must have its answer: [`WRITE_ROOM`]
    /// before `deadline`, so the write it allows still has time to go out
    /// and be answered within the call ([`confirm`]).
    pub ask_by: Instant,
    /// The question the reader said yes to, as it was titled, once they
    /// have ([`confirm::ask`]): a change they agreed to that the call's end
    /// then stops is said in the window ([`CallContext::ended`]).
    pub agreed: Rc<RefCell<Option<String>>>,
    /// The call's row in the activity log, which its notification and Undo
    /// go to ([`CallContext::announce`]).
    pub record: Recorder,
}

impl CallContext {
    /// The context of a call of `tool` starting now.
    fn starting(client: ClientInfo, cancelled: Arc<AtomicBool>, tool: &Tool) -> Self {
        let deadline = answer_by(tool);
        Self {
            client,
            cancelled,
            deadline,
            ask_by: ask_by(deadline),
            agreed: Rc::default(),
            record: Rc::default(),
        }
    }

    /// Shows the call's change in the window, naming the assistant (`said`
    /// is "rated “Dune” 4 stars"), with `undo`, and gives both to the
    /// call's row in the activity log.
    fn announce(&self, said: &str, undo: Option<announce::Undo>, cx: &mut App) {
        let who = announce::assistant_name(&self.client);
        let undo = announce::announce(format!("{who} {said}"), undo, cx);
        CallRecord::announced(&self.record, said, undo, cx);
    }

    /// The call was cancelled or timed out: nothing more is sent for it.
    fn has_ended(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Why nothing is sent once the call has ended. The reader is told in
    /// the window when they had said yes to it: nobody else will tell them
    /// that nothing changed.
    fn ended(&self, cx: &mut App) -> CallError {
        if let Some(title) = self.agreed.borrow().clone() {
            announce::announce_failure(title, ENDED_AFTER_YES.to_owned(), cx);
        }
        CallError::failed(CALL_ENDED)
    }

    /// A change sent for this call failed with `message`. Once the call has
    /// ended nobody can tell the assistant, so the window says it, titled
    /// with the app's own failure title (`failed`) for the assistant:
    /// "Claude Code couldn't save the rating".
    fn failed_late(&self, failed: &str, message: &str, cx: &mut App) {
        if self.has_ended() {
            let title = announce::failed_for(&announce::assistant_name(&self.client), failed);
            announce::announce_failure(title, message.to_owned(), cx);
            CallRecord::failed_late(&self.record, message, cx);
        }
    }
}

/// How long before its tool's timeout a call should have answered: room
/// for the reply to reach the assistant before the link gives up on it.
const ANSWER_MARGIN: Duration = Duration::from_secs(5);

/// How long a question leaves the write after it: in a 120 s call, the
/// reader has 90 s to answer. A request may take longer still (its own
/// timeout is 35 s), so a write that lands after the call ended is
/// announced all the same ([`finishing`]).
const WRITE_ROOM: Duration = Duration::from_secs(25);

/// When a call of `tool` starting now must have answered.
fn answer_by(tool: &Tool) -> Instant {
    Instant::now() + tool.timeout.saturating_sub(ANSWER_MARGIN)
}

/// When a question asked in a call that must answer by `deadline` closes.
fn ask_by(deadline: Instant) -> Instant {
    deadline
        .checked_sub(WRITE_ROOM)
        .map_or_else(Instant::now, |at| at.max(Instant::now()))
}

/// Why nothing was sent: the call ended first.
const CALL_ENDED: &str = "The call ended before the change was sent. Nothing changed.";

/// What the reader is told when a change they said yes to wasn't sent
/// because the assistant's request had ended meanwhile.
pub const ENDED_AFTER_YES: &str =
    "The request ended before the change was sent, so nothing changed.";

/// A tool's answer, as a task on the foreground.
type Handler = fn(Map<String, Value>, CallContext, &mut App) -> Task<CallReply>;

/// Every tool's handler, by name.
const HANDLERS: &[(&str, Handler)] = &[
    ("library", library::library),
    ("library_entry", library::library_entry),
    ("search", catalog::search),
    ("book", catalog::book),
    ("open_in_app", app::open_in_app),
    ("show_books", app::show_books),
    ("reading_digest", reading::reading_digest),
    ("goals", reading::goals),
    ("stats", reading::stats),
    ("followed_series", reading::followed_series),
    ("coming_soon", reading::coming_soon),
    ("lists", lists::lists),
    ("list_books", lists::list_books),
    ("series", pages::series),
    ("author", pages::author),
    ("book_reviews", pages::book_reviews),
    ("editions", pages::editions),
    ("recommendations", discover::recommendations),
    ("vibe_books", discover::vibe_books),
    ("trending", discover::trending),
    ("books_by_tag", discover::books_by_tag),
    ("set_status", writes_library::set_status),
    ("update_progress", writes_library::update_progress),
    ("set_rating", writes_library::set_rating),
    ("set_review", writes_library::set_review),
    ("set_notes", writes_library::set_notes),
    ("set_read_dates", writes_library::set_read_dates),
    ("add_past_read", writes_library::add_past_read),
    ("set_edition", writes_library::set_edition),
    ("remove_from_library", writes_library::remove_from_library),
    ("delete_review", writes_library::delete_review),
    ("delete_read", writes_library::delete_read),
    ("follow_series", writes_account::follow_series),
    ("unfollow_series", writes_account::unfollow_series),
    ("add_to_list", writes_account::add_to_list),
    ("remove_from_list", writes_account::remove_from_list),
    ("create_list", writes_account::create_list),
    ("update_list", writes_account::update_list),
    ("set_owned", writes_account::set_owned),
    ("create_goal", writes_account::create_goal),
    ("update_goal", writes_account::update_goal),
    ("delete_list", writes_account::delete_list),
    ("delete_goal", writes_account::delete_goal),
    ("never_recommend", writes_account::never_recommend),
    ("reading_log", journal::reading_log),
    ("search_notes", journal::search_notes),
    ("match_books", matching::match_books),
    ("propose_changes", proposals::propose_changes),
    ("proposal_status", proposals::proposal_status),
];

/// How often a call's waiter looks for a cancel.
const CANCEL_POLL: Duration = Duration::from_millis(250);

/// Starts answering `request`; the reply goes to `responder` when it ends.
/// A call cancelled or timed out meanwhile drops its handler's task.
pub fn dispatch(request: CallRequest, responder: Responder, cx: &mut App) {
    let cancelled = responder.cancelled_flag();
    serve(request, cancelled, move |reply| responder.send(reply), cx);
}

/// [`dispatch`], the reply going to `send`. Every call is recorded in the
/// activity log, whatever becomes of it ([`CallRecord`]).
fn serve(
    request: CallRequest,
    cancelled: Arc<AtomicBool>,
    send: impl FnOnce(CallReply) + 'static,
    cx: &mut App,
) {
    let record = CallRecord::begin(&request.client, &request.tool, &request.arguments, cx);
    let found = HANDLERS
        .iter()
        .find(|(name, _)| *name == request.tool)
        .zip(catalogue::tool(&request.tool));
    let Some(((_, handler), tool)) = found else {
        let reply = Err(CallError::new(ErrorKind::Outdated, OUTDATED));
        CallRecord::finish(&record, &reply, cx);
        send(reply);
        return;
    };
    if let Some(refused) = mode::refusal(tool, &request.client, cx) {
        CallRecord::refused(&record, cx);
        send(Err(refused));
        return;
    }
    let mut context = CallContext::starting(request.client, cancelled.clone(), tool);
    context.record = record.clone();
    let deadline = context.deadline;
    let mut task = handler(request.arguments, context, cx);
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        loop {
            match (&mut task).with_timeout(CANCEL_POLL, &executor).await {
                Ok(reply) => {
                    // A reply made once the call had ended (a question
                    // closed by it) reaches nobody: the call was cancelled.
                    if cancelled.load(Ordering::Acquire) {
                        let timed_out = Instant::now() >= deadline;
                        cx.update(|cx| CallRecord::abandoned(&record, timed_out, cx));
                    } else {
                        cx.update(|cx| CallRecord::finish(&record, &reply, cx));
                    }
                    send(reply);
                    return;
                }
                // Dropping the task ends the handler.
                Err(_) if cancelled.load(Ordering::Acquire) => {
                    let timed_out = Instant::now() >= deadline;
                    cx.update(|cx| CallRecord::abandoned(&record, timed_out, cx));
                    return;
                }
                Err(_) => {}
            }
        }
    })
    .detach();
}

/// The tool named `name` in the catalogue.
fn tool(name: &str) -> &'static Tool {
    catalogue::tool(name).expect("every handler's tool is in the catalogue")
}

/// Why nothing can be answered while signed out.
fn not_signed_in() -> CallError {
    CallError::new(
        ErrorKind::NotSignedIn,
        "Sign in to Hardcover Desktop first.",
    )
}

fn invalid(message: String) -> CallError {
    CallError::new(ErrorKind::InvalidArguments, message)
}

/// The signed-in session, if it may make `tool`'s calls.
fn session_for(tool: &Tool, cx: &App) -> Result<SessionScope, CallError> {
    let session = SessionScope::current(cx)
        .cloned()
        .ok_or_else(not_signed_in)?;
    if !session.is_alive() {
        return Err(not_signed_in());
    }
    if let Some(missing) = tool.scopes.iter().find(|s| !session.allows(s)) {
        return Err(CallError::failed(format::needs_permission(missing)));
    }
    Ok(session)
}

/// The library model, once signed in.
fn library_model(cx: &App) -> Result<Entity<LibraryModel>, CallError> {
    LibraryModel::global(cx).ok_or_else(not_signed_in)
}

/// The library, once it has loaded: from the cache or a sync. It syncs
/// again meanwhile if its last sync is old, as coming back to the window
/// does, for the next call (`reads::refresh_library`).
fn loaded_library(cx: &mut App) -> Result<Entity<LibraryModel>, CallError> {
    let model = library_model(cx)?;
    model.update(cx, reads::refresh_library);
    let library = model.read(cx);
    if !library.is_loaded() {
        return Err(CallError::failed(match library.load_failure() {
            Some(why) => format!("Your library hasn't loaded yet. {why}"),
            None => "Your library is still loading. Try again in a moment.".to_owned(),
        }));
    }
    Ok(model)
}

/// The app's window, where writes report and questions show.
fn main_window(cx: &App) -> Result<AnyWindowHandle, CallError> {
    cx.windows()
        .into_iter()
        .next()
        .ok_or_else(|| CallError::failed("Hardcover Desktop's window isn't open."))
}

/// Runs a library write as the views do (`LibraryModel::write`), its
/// failure the call's error rather than a notification. A write already
/// running on the same book (an assistant sends calls in parallel) is
/// waited for, until the call's deadline.
async fn run_write<T: Written>(
    model: &Entity<LibraryModel>,
    write: LibraryWrite<T>,
    context: &CallContext,
    cx: &mut AsyncApp,
) -> Result<T, CallError> {
    let target = write.target();
    run_write_with(model, target, context, cx, move |_| Ok(Some(write)))
        .await?
        .ok_or_else(|| CallError::failed(STILL_SAVING))
}

/// [`run_write`], the write built by `build` once `target` is free, from
/// the library as it is then: what another write changed meanwhile (a
/// status a rating must resend) is what it sends. `build` may find nothing
/// left to send (`None`: the book already is as asked), or say why it can't
/// be sent any more. Nothing is sent once the call has ended.
async fn run_write_with<T: Written>(
    model: &Entity<LibraryModel>,
    target: WriteTarget,
    context: &CallContext,
    cx: &mut AsyncApp,
    build: impl FnOnce(&App) -> Result<Option<LibraryWrite<T>>, CallError>,
) -> Result<Option<T>, CallError> {
    let mut build = Some(build);
    let failed = Cell::new("");
    let executor = cx.background_executor().clone();
    let outcome = loop {
        let started = cx.update(|cx| {
            if context.has_ended() {
                return Err(context.ended(cx));
            }
            let library = model.read(cx);
            let busy = match target {
                WriteTarget::Entry(id) => library.pending_write(id).is_some(),
                WriteTarget::Add(book) => library.is_adding(book),
            };
            if busy {
                return Ok(None);
            }
            let window = main_window(cx)?;
            let build = build.take().expect("sent once");
            let Some(write) = build(cx)? else {
                return Ok(Some(None));
            };
            failed.set(write.failure_title());
            let write = write.reported_by_caller();
            window
                .update(cx, |_, window, cx| {
                    model.update(cx, |m, cx| m.write(write, window, cx))
                })
                .map(|outcome| Some(Some(outcome)))
                .map_err(|_| CallError::failed("Hardcover Desktop's window isn't open."))
        })?;
        match started {
            Some(Some(outcome)) => break outcome,
            Some(None) => return Ok(None),
            None => {}
        }
        if Instant::now() >= context.deadline {
            return Err(CallError::failed(STILL_SAVING));
        }
        executor.timer(UNTIL_POLL).await;
    };
    match outcome.await {
        WriteOutcome::Saved(value) => Ok(Some(value)),
        WriteOutcome::Failed { message, .. } => {
            cx.update(|cx| context.failed_late(failed.get(), &message, cx));
            Err(CallError::failed(message.to_string()))
        }
        WriteOutcome::Busy => Err(CallError::failed(STILL_SAVING)),
        WriteOutcome::InLibrary => Err(CallError::failed("The book is already in your library.")),
        WriteOutcome::Ended => Err(not_signed_in()),
    }
}

/// Starts a model's write once `free` says nothing it would refuse is
/// running (the lists', goals', follows' and vibes' models take one write
/// at a time), waiting until the call's deadline; its result, or why there
/// is none. `start` sees the model as it is then, and may say why there is
/// nothing to send any more. Nothing is sent once the call has ended. A
/// failure is titled `failed` in the window if the call has ended by then
/// ([`CallContext::failed_late`]).
async fn when_free<T: 'static>(
    context: &CallContext,
    failed: &'static str,
    cx: &mut AsyncApp,
    free: impl Fn(&App) -> bool,
    start: impl FnOnce(&mut App) -> Result<Task<Option<Result<T, SharedString>>>, CallError>,
) -> Result<T, CallError> {
    let mut start = Some(start);
    let executor = cx.background_executor().clone();
    let task = loop {
        let started = cx.update(|cx| {
            if context.has_ended() {
                return Err(context.ended(cx));
            }
            if !free(cx) {
                return Ok(None);
            }
            start.take().expect("started once")(cx).map(Some)
        })?;
        if let Some(task) = started {
            break task;
        }
        if Instant::now() >= context.deadline {
            return Err(CallError::failed(STILL_SAVING));
        }
        executor.timer(UNTIL_POLL).await;
    };
    match task.await {
        None => Err(not_signed_in()),
        Some(Ok(value)) => Ok(value),
        Some(Err(message)) => {
            cx.update(|cx| context.failed_late(failed, &message, cx));
            Err(CallError::failed(message.to_string()))
        }
    }
}

/// Runs a write handler's `body` to its end even when the call ends first:
/// `dispatch` drops the handler's task then, but a write already sent still
/// lands, so its notification must still show. The call's end stops
/// whatever hasn't been sent yet ([`run_write`], [`when_free`]).
fn finishing<T: 'static>(
    cx: &mut App,
    body: impl AsyncFnOnce(&mut AsyncApp) -> Result<T, CallError> + 'static,
) -> Task<Result<T, CallError>> {
    let (tx, rx) = async_channel::bounded(1);
    cx.spawn(async move |cx| {
        let _ = tx.try_send(body(cx).await);
    })
    .detach();
    cx.spawn(async move |_| {
        rx.recv()
            .await
            .unwrap_or_else(|_| Err(CallError::failed(CALL_ENDED)))
    })
}

/// Runs a library write from the window (an Undo), as the views do: a
/// failure is the app's own notification.
fn write_now<T: Written>(
    model: &Entity<LibraryModel>,
    write: LibraryWrite<T>,
    window: &mut Window,
    cx: &mut App,
) {
    drop(model.update(cx, |m, cx| m.write(write, window, cx)));
}

/// How often [`until`] looks again.
const UNTIL_POLL: Duration = Duration::from_millis(100);

/// Waits until `check` has an answer, looking every [`UNTIL_POLL`], or
/// fails with `slow` at `deadline`.
async fn until<T>(
    deadline: Instant,
    slow: &str,
    cx: &mut AsyncApp,
    mut check: impl FnMut(&mut App) -> Option<Result<T, CallError>>,
) -> Result<T, CallError> {
    let executor = cx.background_executor().clone();
    loop {
        if let Some(answer) = cx.update(&mut check) {
            return answer;
        }
        if Instant::now() >= deadline {
            return Err(CallError::failed(slow));
        }
        executor.timer(UNTIL_POLL).await;
    }
}

/// A book's title: the library's, else the catalogue's.
async fn book_title(
    book: hardcover_core::BookId,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<String, CallError> {
    let known = cx.update(|cx| {
        LibraryModel::global(cx).and_then(|m| {
            m.read(cx)
                .entry_for_book(book)
                .map(|e| e.book.title.clone())
        })
    });
    match known {
        Some(title) => Ok(title),
        None => Ok(catalog::details(book, deadline, cx)
            .await?
            .summary
            .title
            .clone()),
    }
}

/// A handler's answer when it has it at once.
fn ready(reply: CallReply) -> Task<CallReply> {
    Task::ready(reply)
}

#[cfg(test)]
mod activity_tests;
#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod writes_tests;
