//! The activity log as calls go through `serve`, as the socket's would: a
//! row for every call with its summary and outcome, the private-text mark,
//! Undo from the log while it is still exact, the assistants' modes, and
//! the rows kept in the library cache.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{AppContext as _, TestAppContext};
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
use crate::mcp::activity::view::ActivityView;
use crate::mcp::activity::{ActivityModel, CallRecord, Entry, Outcome};
use crate::preferences::AppPreferences;
use crate::settings_view::SettingsView;
use crate::ui::test_support::{press, redraw};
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

/// Shows `make`'s view in the test's window.
fn show<V: gpui_kit::Render>(
    ws: &Workspace,
    cx: &mut VisualTestContext,
    make: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::Context<V>) -> V + 'static,
) -> gpui_kit::Entity<V> {
    let root = ws.root.clone();
    let view = cx.update(|window, cx| {
        let view = cx.new(|cx| make(window, cx));
        root.update(cx, |r, cx| {
            r.child = Some(view.clone().into());
            cx.notify();
        });
        view
    });
    redraw(cx);
    view
}

#[gpui_kit::test]
fn the_page_lists_the_calls_by_day_and_undoes_from_the_keys(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    cx.update(|_, cx| cx.bind_keys(crate::mcp::activity::view::key_bindings()));
    let before = entry(HAIL_MARY, &ws, cx).unwrap().rating;
    reply(&call("library", json!({}), cx), cx).unwrap();
    reply(&call("library_entry", json!({ "book_id": 1 }), cx), cx).unwrap_err();
    reply(
        &call(
            "set_rating",
            json!({ "book_id": HAIL_MARY, "rating": 4.5 }),
            cx,
        ),
        cx,
    )
    .unwrap();
    let rows: Vec<Entry> = ws.activity.read_with(cx, |m, _| m.entries().to_vec());
    let (activity, library) = (ws.activity.clone(), ws.library.clone());
    let view = show(&ws, cx, move |window, cx| {
        ActivityView::new(activity, &library, window, cx)
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.show(window, cx);
            v.focus(window, cx);
        });
    });
    redraw(cx);
    // One day, every row one height, as the kit's list measures them.
    assert!(cx.debug_bounds("activity-day-0").is_some());
    assert!(cx.debug_bounds("activity-day-1").is_none());
    let heights: Vec<_> = rows
        .iter()
        .map(|r| {
            let name = format!("activity-row-{}", r.id);
            cx.debug_bounds(Box::leak(name.into_boxed_str()))
                .expect("drawn")
                .size
                .height
        })
        .collect();
    assert!(heights.iter().all(|h| *h == heights[0]), "{heights:?}");
    // Focus lands on the newest, the rating; Ctrl+Z takes it back.
    press(cx, "ctrl-z");
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().rating, before);
    let newest = rows.last().unwrap().id;
    assert!(
        !ws.activity
            .read_with(cx, |m, cx| m.undo(newest, cx).is_some())
    );
}

#[gpui_kit::test]
fn settings_lists_each_assistant_with_its_mode(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    cx.update(|_, cx| {
        let prefs = AppPreferences::global(cx).clone();
        prefs.update(cx, |p, cx| {
            p.set_automatic_update_checks(false, cx);
            p.set_ai_assistants(true, cx);
        });
        crate::update::init(None, cx);
    });
    reply(&call("library", json!({}), cx), cx).unwrap();
    reply(&call_as("codex", "goals", json!({}), cx), cx).unwrap();
    // Given a mode in an earlier session: the log no longer has it.
    set_mode("Zed", AssistantMode::WithoutAsking, cx);
    let library = ws.library.clone();
    let settings = show(&ws, cx, move |window, cx| {
        SettingsView::new(library, window, cx)
    });
    settings.read_with(cx, |s, cx| {
        assert_eq!(s.assistant_names(), ["Codex", "Claude Code", "Zed"]);
        // Codex follows the switch: "As set above".
        assert_eq!(s.shown_mode("codex", cx), Some(None));
        assert_eq!(
            s.shown_mode("zed", cx),
            Some(Some(AssistantMode::WithoutAsking))
        );
    });
    let own = |key: &'static str, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            AppPreferences::global(cx)
                .read(cx)
                .assistant_settings()
                .get(key)
                .cloned()
        })
    };
    // Choosing a mode keeps it, by the assistant's key and name.
    settings.update(cx, |s, cx| {
        s.choose_mode("codex", Some(AssistantMode::ReadOnly), cx)
    });
    assert_eq!(
        own("codex", cx).map(|s| (s.name, s.mode)),
        Some(("Codex".to_owned(), AssistantMode::ReadOnly))
    );
    // Choosing the mode the switch gives is a mode of its own too.
    settings.update(cx, |s, cx| {
        s.choose_mode("claude code", Some(AssistantMode::AskFirst), cx)
    });
    assert_eq!(
        own("claude code", cx).map(|s| s.mode),
        Some(AssistantMode::AskFirst)
    );
    // The switch moves those not set, and says so in their first choice.
    cx.update(|_, cx| {
        let prefs = AppPreferences::global(cx).clone();
        prefs.update(cx, |p, cx| p.set_ai_changes_without_asking(true, cx));
    });
    redraw(cx);
    settings.read_with(cx, |s, cx| {
        assert_eq!(
            s.shown_mode("claude code", cx),
            Some(Some(AssistantMode::AskFirst))
        );
        assert_eq!(
            s.shown_mode("codex", cx),
            Some(Some(AssistantMode::ReadOnly))
        );
    });
    // "As set above" takes the mode away: no entry, and Claude Code
    // follows the switch again.
    settings.update(cx, |s, cx| s.choose_mode("claude code", None, cx));
    assert_eq!(own("claude code", cx), None);
    let mode = cx.update(|_, cx| {
        AppPreferences::global(cx)
            .read(cx)
            .assistant_mode("claude code")
    });
    assert_eq!(mode, AssistantMode::WithoutAsking);
    // Zed, found only by its mode, stays listed once it has none, so the
    // row under the reader's focus doesn't go.
    settings.update(cx, |s, cx| s.choose_mode("zed", None, cx));
    redraw(cx);
    assert_eq!(own("zed", cx), None);
    settings.read_with(cx, |s, cx| {
        assert_eq!(s.assistant_names(), ["Codex", "Claude Code", "Zed"]);
        assert_eq!(s.shown_mode("zed", cx), Some(None));
        assert_eq!(s.shown_mode("claude code", cx), Some(None));
    });
}

/// Settings at the window's smallest: Tab reaches the account section at
/// the bottom, below the fold, and the dialog's body scrolls it into view.
#[gpui_kit::test]
fn settings_scrolls_to_keyboard_focus(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    cx.update(|_, cx| {
        let prefs = AppPreferences::global(cx).clone();
        prefs.update(cx, |p, cx| {
            p.set_automatic_update_checks(false, cx);
            p.set_ai_assistants(true, cx);
        });
        crate::update::init(None, cx);
    });
    reply(&call("library", json!({}), cx), cx).unwrap();
    reply(&call_as("codex", "goals", json!({}), cx), cx).unwrap();
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(800.), gpui_kit::px(560.)));
    let library = ws.library.clone();
    cx.update(|window, cx| {
        let view = cx.new(|cx| SettingsView::new(library, window, cx));
        crate::settings_view::open_settings_dialog(view, window, cx);
    });
    redraw(cx);
    let height = cx.update(|window, _| window.viewport_size().height);
    let account = |cx: &mut VisualTestContext| {
        cx.debug_bounds("settings-account")
            .expect("the account section is drawn")
    };
    assert!(
        account(cx).bottom() > height,
        "the account section starts below the fold"
    );
    let mut shown = false;
    for _ in 0..40 {
        press(cx, "tab");
        redraw(cx);
        redraw(cx);
        let bounds = account(cx);
        if bounds.top() >= gpui_kit::px(0.) && bounds.bottom() <= height {
            shown = true;
            break;
        }
    }
    assert!(shown, "Tab to Sign out scrolls it into view");
}

/// Settings in a tall window: all of it shows, the dialog ending under the
/// account section, with nothing to scroll.
#[gpui_kit::test]
fn settings_that_fit_show_whole(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    cx.update(|_, cx| crate::update::init(None, cx));
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1600.)));
    let library = ws.library.clone();
    cx.update(|window, cx| {
        let view = cx.new(|cx| SettingsView::new(library, window, cx));
        crate::settings_view::open_settings_dialog(view, window, cx);
    });
    redraw(cx);
    let account = cx.debug_bounds("settings-account").expect("drawn");
    assert!(account.bottom() < gpui_kit::px(1000.), "{account:?}");
    // The scroller is as tall as its content: the dialog shrinks to it.
    let scroller = cx.debug_bounds("settings-body").expect("drawn");
    let content = cx.debug_bounds("settings-content").expect("drawn");
    assert_eq!(scroller.size.height, content.size.height);
    assert!(content.bottom() - account.bottom() < gpui_kit::px(1.));
    for _ in 0..12 {
        press(cx, "tab");
        redraw(cx);
    }
    assert_eq!(
        cx.debug_bounds("settings-account"),
        Some(account),
        "nothing scrolled"
    );
}

#[gpui_kit::test]
fn only_the_newest_rows_are_kept(cx: &mut TestAppContext) {
    let cache = Arc::new(LibraryCache::open_in_memory().unwrap());
    let (ws, cx) = workspace_on(
        hardcover_core::demo::client(),
        Some(cache.clone()),
        true,
        cx,
    );
    let over = crate::mcp::activity::KEPT + 3;
    ws.activity.update(cx, |m, cx| {
        for n in 0..over {
            let id = m.start(
                crate::mcp::activity::Started {
                    assistant: "Codex".into(),
                    key: "codex".into(),
                    tool: "goals".into(),
                    summary: format!("Call {n}"),
                    book: None,
                },
                cx,
            );
            m.finish(
                id,
                crate::mcp::activity::Finished {
                    summary: format!("Call {n}"),
                    book: None,
                    outcome: Outcome::Done,
                    private: false,
                    undo: None,
                },
                cx,
            );
        }
    });
    settle(cx);
    let entries = ws.activity.read_with(cx, |m, _| m.entries().to_vec());
    assert_eq!(entries.len(), crate::mcp::activity::KEPT);
    assert_eq!(entries[0].summary, "Call 3", "the oldest went");
    let kept: Vec<(String, Entry)> = cache.load_companions(crate::mcp::activity::KIND).unwrap();
    assert_eq!(kept.len(), crate::mcp::activity::KEPT);
}

#[gpui_kit::test]
fn a_call_the_assistant_hangs_up_on_is_recorded_as_cancelled(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slot: Slot = Rc::default();
    let filled = slot.clone();
    let flag = cancelled.clone();
    cx.update(|_, cx| {
        super::serve(
            CallRequest {
                version: LINK_VERSION,
                tool: "remove_from_library".into(),
                arguments: json!({ "book_id": DUNE }).as_object().unwrap().clone(),
                client: ClientInfo {
                    name: "claude-code".into(),
                    version: None,
                },
            },
            flag,
            move |reply| *filled.borrow_mut() = Some(reply),
            cx,
        );
    });
    settle(cx);
    assert!(dialog_open(cx), "waiting on the reader");
    assert_eq!(last(&ws, cx).outcome, Outcome::Running);
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    settle(cx);
    // Whatever the handler says now (the link drops it), the row says why.
    if let Some(reply) = slot.borrow_mut().take() {
        assert!(reply.is_err());
    }
    assert_eq!(last(&ws, cx).outcome, Outcome::Cancelled);
    assert!(entry(DUNE, &ws, cx).is_some());
}

/// A write that lands after its call ended (`finishing`) amends the row:
/// it happened, with its Undo; one that fails then says so. A call that ran
/// past its deadline reads as timed out.
#[gpui_kit::test]
fn a_change_landing_after_its_call_ended_amends_its_row(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let client = ClientInfo {
        name: "claude-code".into(),
        version: None,
    };
    let args = json!({ "book_id": HAIL_MARY, "rating": 4 });
    let args = args.as_object().unwrap().clone();
    let record = cx.update(|_, cx| CallRecord::begin(&client, "set_rating", &args, cx));
    cx.update(|_, cx| CallRecord::abandoned(&record, true, cx));
    let row = last(&ws, cx);
    assert_eq!(row.outcome, Outcome::TimedOut);
    assert_eq!(row.summary, "Asked to rate “Project Hail Mary” 4 stars");
    let undo = super::announce::UndoHandle::new(super::announce::Undo::new(|_| true, |_, _| {}));
    cx.update(|_, cx| {
        CallRecord::announced(&record, "rated “Project Hail Mary” 4 stars", Some(undo), cx);
    });
    let row = last(&ws, cx);
    assert_eq!(row.outcome, Outcome::Done);
    assert_eq!(row.summary, "Rated “Project Hail Mary” 4 stars");
    assert!(
        ws.activity
            .read_with(cx, |m, cx| m.undo(row.id, cx).is_some())
    );

    let record = cx.update(|_, cx| CallRecord::begin(&client, "set_rating", &args, cx));
    cx.update(|_, cx| {
        CallRecord::abandoned(&record, false, cx);
        CallRecord::failed_late(&record, "Hardcover is offline.", cx);
    });
    assert_eq!(
        last(&ws, cx).outcome,
        Outcome::Failed("Hardcover is offline.".to_owned())
    );
}

/// A row saved before the move to jiff (chrono's serde, nanoseconds and a
/// `Z`) reads back at the same moment.
#[test]
fn a_row_saved_by_an_earlier_version_reads() {
    use crate::mcp::activity::{Entry, Outcome};
    let saved = json!({
        "id": 1_765_700_000_000_u64,
        "at": "2026-12-14T10:30:12.123456789Z",
        "assistant": "Claude Code",
        "key": "claude code",
        "tool": "set_rating",
        "summary": "Rated “Dune” 4 stars",
        "outcome": {"kind": "done"},
        "private": false,
    });
    let entry: Entry = serde_json::from_value(saved).unwrap();
    assert_eq!(entry.at.to_string(), "2026-12-14T10:30:12.123456789Z");
    assert_eq!(entry.outcome, Outcome::Done);
}
