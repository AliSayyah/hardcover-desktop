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
//! To add a tool: its entry in the catalogue, its handler here (in
//! [`HANDLERS`]), and a test that runs it against the demo and checks its
//! answer against the tool's output schema.

mod app;
mod catalog;
mod discover;
mod library;
mod lists;
mod pages;
mod reading;
mod reads;
mod shape;
mod wait;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity, FutureExt as _, Task};
use hardcover_core::mcp::catalogue::{self, Tool};
use hardcover_core::mcp::link::{
    CallError, CallReply, CallRequest, ClientInfo, ErrorKind, OUTDATED, Responder,
};
use serde_json::{Map, Value};

use crate::format;
use crate::library::model::LibraryModel;
use crate::session::SessionScope;

/// What a handler knows of its call besides the arguments.
#[derive(Clone)]
pub struct CallContext {
    /// The assistant, as it named itself: for notifications such as "Claude
    /// marked Dune as read" once tools write.
    #[expect(dead_code, reason = "the first writes will name it")]
    pub client: ClientInfo,
    /// True once the call was cancelled or timed out. A handler that waits
    /// on the reader (a confirmation) gives up then.
    #[expect(dead_code, reason = "no handler waits on the reader yet")]
    pub cancelled: Arc<AtomicBool>,
    /// When a handler must have answered, a little before the tool's
    /// timeout, so a wait that runs out can still say why ([`answer_by`]).
    pub deadline: Instant,
}

/// How long before its tool's timeout a call should have answered: room
/// for the reply to reach the assistant before the link gives up on it.
const ANSWER_MARGIN: Duration = Duration::from_secs(5);

/// When a call of `tool` starting now must have answered.
fn answer_by(tool: &Tool) -> Instant {
    Instant::now() + tool.timeout.saturating_sub(ANSWER_MARGIN)
}

/// A tool's answer, as a task on the foreground.
type Handler = fn(Map<String, Value>, CallContext, &mut App) -> Task<CallReply>;

/// Every tool's handler, by name.
const HANDLERS: &[(&str, Handler)] = &[
    ("library", library::library),
    ("library_entry", library::library_entry),
    ("search", catalog::search),
    ("book", catalog::book),
    ("open_in_app", app::open_in_app),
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
];

/// How often a call's waiter looks for a cancel.
const CANCEL_POLL: Duration = Duration::from_millis(250);

/// Starts answering `request`; the reply goes to `responder` when it ends.
/// A call cancelled or timed out meanwhile drops its handler's task.
pub fn dispatch(request: CallRequest, responder: Responder, cx: &mut App) {
    let found = HANDLERS
        .iter()
        .find(|(name, _)| *name == request.tool)
        .zip(catalogue::tool(&request.tool));
    let Some(((_, handler), tool)) = found else {
        responder.send(Err(CallError::new(ErrorKind::Outdated, OUTDATED)));
        return;
    };
    let cancelled = responder.cancelled_flag();
    let context = CallContext {
        client: request.client,
        cancelled: cancelled.clone(),
        deadline: answer_by(tool),
    };
    let mut task = handler(request.arguments, context, cx);
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        loop {
            match (&mut task).with_timeout(CANCEL_POLL, &executor).await {
                Ok(reply) => {
                    responder.send(reply);
                    return;
                }
                // Dropping the task ends the handler.
                Err(_) if cancelled.load(Ordering::Acquire) => return,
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

/// A handler's answer when it has it at once.
fn ready(reply: CallReply) -> Task<CallReply> {
    Task::ready(reply)
}

#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod tests;
