//! The activity log as calls go through `serve`, as the socket's would: a
//! row for every call with its summary and outcome, the private-text mark,
//! Undo from the log while it is still exact, the assistants' modes, and
//! the rows kept in the library cache.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::TestAppContext;
use hardcover_core::mcp::link::{CallRequest, ClientInfo, ErrorKind, LINK_VERSION};
use hardcover_core::prefs::AssistantMode;
use hardcover_core::store::LibraryCache;
use hardcover_core::{BookId, Rating};
use serde_json::{Value, json};

use super::announce::shown;
use super::writes_tests::{
    DUNE, HAIL_MARY, Slot, WANT, Workspace, accept, decline, dialog_open, entry, reply, settle,
    workspace, workspace_on,
};
use crate::mcp::activity::{ActivityModel, Entry, Outcome};
use crate::preferences::AppPreferences;
use gpui_kit::VisualTestContext;

/// Starts `tool` as the assistant called `who`, through `serve`.
fn call_as(who: &str, tool: &str, args: Value, cx: &mut VisualTestContext) -> Slot {
    let Value::Object(arguments) = args else {
        panic!("arguments are an object");
    };
    let slot: Slot = Rc::default();
    let filled = slot.clone();
    cx.update(|_, cx| {
        super::serve(
            CallRequest {
                version: LINK_VERSION,
                tool: tool.into(),
                arguments,
                client: ClientInfo {
                    name: who.into(),
                    version: None,
                },
            },
            Arc::default(),
            move |reply| *filled.borrow_mut() = Some(reply),
            cx,
        );
    });
    settle(cx);
    slot
}

fn call(tool: &str, args: Value, cx: &mut VisualTestContext) -> Slot {
    call_as("claude-code", tool, args, cx)
}

/// The newest row.
fn last(ws: &Workspace, cx: &mut VisualTestContext) -> Entry {
    ws.activity
        .read_with(cx, |m, _| m.entries().last().cloned())
        .expect("a row")
}

fn set_mode(name: &str, mode: AssistantMode, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let prefs = AppPreferences::global(cx).clone();
        prefs.update(cx, |p, cx| {
            p.set_assistant_mode(name.to_lowercase(), name.to_owned(), mode, cx);
        });
    });
}

#[gpui_kit::test]
fn every_call_is_recorded_in_the_readers_words(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    reply(&call("library", json!({}), cx), cx).unwrap();
    let row = last(&ws, cx);
    assert!(
        row.summary.starts_with("Read your library ("),
        "{}",
        row.summary
    );
    assert_eq!(row.outcome, Outcome::Done);
    assert_eq!(row.assistant, "Claude Code");
    assert!(!row.private);

    // Reading an entry with notes touches private text.
    reply(&call("library_entry", json!({ "book_id": DUNE }), cx), cx).unwrap();
    let row = last(&ws, cx);
    assert_eq!(row.summary, "Read your entry for “Dune”");
    assert!(row.private, "Dune has notes and a review");
    assert_eq!(row.book.as_ref().map(|b| b.id), Some(BookId::new(DUNE)));

    // A failure says what was asked, with why.
    reply(&call("library_entry", json!({ "book_id": 1 }), cx), cx).unwrap_err();
    let row = last(&ws, cx);
    assert!(
        row.summary.starts_with("Asked to read your entry"),
        "{}",
        row.summary
    );
    assert!(matches!(row.outcome, Outcome::Failed(_)));

    // A tool this build doesn't know is recorded too.
    reply(&call("no_such_tool", json!({}), cx), cx).unwrap_err();
    assert!(matches!(last(&ws, cx).outcome, Outcome::Failed(_)));
}

#[gpui_kit::test]
fn a_change_keeps_its_undo_in_the_log_while_it_is_exact(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let before = entry(HAIL_MARY, &ws, cx).unwrap().rating;
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 4.5 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    let row = last(&ws, cx);
    assert_eq!(row.summary, "Rated “Project Hail Mary” 4.5 stars");
    assert_eq!(row.outcome, Outcome::Done);
    let available = |cx: &mut VisualTestContext| {
        ws.activity
            .read_with(cx, |m, cx| m.undo(row.id, cx).is_some())
    };
    assert!(available(cx), "the notification's Undo, in the log");

    // Undo from the log: the rating goes back, and Undo is gone from both.
    let undo = ws
        .activity
        .read_with(cx, |m, cx| m.undo(row.id, cx).cloned())
        .unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().rating, before);
    assert!(!available(cx));
    let (_, note_undo) = shown::take()
        .into_iter()
        .find(|(text, _)| text.contains("4.5"))
        .unwrap();
    assert!(!cx.update(|_, cx| note_undo.unwrap().available(cx)));

    // Changed since: Undo is no longer exact, so the log offers none.
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 3 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    let rated = last(&ws, cx);
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 2 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    assert!(
        !ws.activity
            .read_with(cx, |m, cx| m.undo(rated.id, cx).is_some()),
        "the rating changed since"
    );
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().rating, Rating::new(2.0));

    // Nothing to change: recorded as such, with no Undo.
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 2 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    let same = last(&ws, cx);
    assert_eq!(same.outcome, Outcome::Unchanged);
    assert!(
        same.summary.starts_with("Asked to rate"),
        "{}",
        same.summary
    );
}

#[gpui_kit::test]
fn a_declined_question_is_recorded_as_declined(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let slot = call("remove_from_library", json!({ "book_id": DUNE }), cx);
    // Waiting on the reader: the row says what was asked.
    let waiting = last(&ws, cx);
    assert_eq!(waiting.outcome, Outcome::Running);
    assert_eq!(waiting.summary, "Asked to remove “Dune” from your library");
    decline(cx);
    assert_eq!(reply(&slot, cx).unwrap_err().kind, ErrorKind::Declined);
    let row = last(&ws, cx);
    assert_eq!(row.id, waiting.id, "the same row, ended");
    assert_eq!(row.outcome, Outcome::Declined);
    assert!(entry(DUNE, &ws, cx).is_some());
}

#[gpui_kit::test]
fn a_read_only_assistant_reads_and_shows_but_changes_nothing(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    set_mode("Claude Code", AssistantMode::ReadOnly, cx);
    let refused = reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 1 }),
            cx,
        ),
        cx,
    )
    .unwrap_err();
    assert_eq!(
        refused.message,
        "Hardcover Desktop is set to let Claude Code read only. The reader can change this \
         in Settings → AI assistants."
    );
    assert_eq!(last(&ws, cx).outcome, Outcome::NotAllowed);
    assert_ne!(entry(HAIL_MARY, &ws, cx).unwrap().rating, Rating::new(1.0));
    // Proposing is a change too.
    let proposed = reply(
        &call(
            "propose_changes",
            json!({ "title": "Import", "changes": [
                { "change": "set_rating", "book_id": HAIL_MARY, "rating": 1 }
            ] }),
            cx,
        ),
        cx,
    );
    assert!(proposed.unwrap_err().message.contains("read only"));
    // Reads, and showing something in the window, still go.
    reply(&call("library", json!({}), cx), cx).unwrap();
    assert_eq!(last(&ws, cx).outcome, Outcome::Done);
    reply(&call("open_in_app", json!({ "series_id": 1 }), cx), cx).unwrap();
    // Another assistant isn't held to it.
    reply(
        &call_as(
            "codex",
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 1 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    assert_eq!(last(&ws, cx).assistant, "Codex");
}

#[gpui_kit::test]
fn each_assistant_asks_first_or_not_as_set(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // Codex may change without asking; Claude Code asks, the default.
    set_mode("Codex", AssistantMode::WithoutAsking, cx);
    let slot = call_as(
        "codex",
        "remove_from_library",
        json!({ "book_id": DUNE }),
        cx,
    );
    assert!(!dialog_open(cx), "no question for Codex");
    reply(&slot, cx).unwrap();
    assert!(entry(DUNE, &ws, cx).is_none());

    let slot = call("remove_from_library", json!({ "book_id": HAIL_MARY }), cx);
    assert!(dialog_open(cx), "Claude Code asks");
    accept(cx);
    reply(&slot, cx).unwrap();
    assert!(entry(HAIL_MARY, &ws, cx).is_none());

    // The switch is the default of those not set: Claude Code follows it,
    // an assistant set to ask first still asks.
    cx.update(|_, cx| {
        let prefs = AppPreferences::global(cx).clone();
        prefs.update(cx, |p, cx| p.set_ai_changes_without_asking(true, cx));
    });
    set_mode("Zed", AssistantMode::AskFirst, cx);
    let slot = call_as("zed", "remove_from_library", json!({ "book_id": WANT }), cx);
    assert!(dialog_open(cx), "Zed asks first");
    decline(cx);
    let _ = reply(&slot, cx);
}

#[gpui_kit::test]
fn the_log_is_kept_in_the_library_cache(cx: &mut TestAppContext) {
    let cache = Arc::new(LibraryCache::open_in_memory().unwrap());
    let client = hardcover_core::demo::client();
    let (ws, cx) = workspace_on(client.clone(), Some(cache.clone()), true, cx);
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 4.5 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    reply(&call("library_entry", json!({ "book_id": DUNE }), cx), cx).unwrap();
    let rows = ws.activity.read_with(cx, |m, _| m.entries().to_vec());
    assert_eq!(rows.len(), 2);
    let kept: Vec<(String, Entry)> = cache.load_companions(crate::mcp::activity::KIND).unwrap();
    let kept: Vec<Entry> = kept.into_iter().map(|(_, e)| e).collect();
    assert_eq!(kept, rows, "each row, as it ended");

    // A later run reads them back, without Undo: that was this run's.
    let session = crate::session::SessionScope::for_tests(client, Some(cache));
    let later = cx.update(|_, cx| ActivityModel::init(session, &ws.library, cx));
    settle(cx);
    later.read_with(cx, |m, cx| {
        assert_eq!(m.entries(), rows.as_slice());
        assert!(m.undo(rows[0].id, cx).is_none());
    });
}
