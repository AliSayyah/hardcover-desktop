//! The write tools against the demo, whose writes work in memory, in a
//! window with the kit's root, so questions show as dialogs and are
//! answered with the keyboard.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    AnyView, AppContext as _, Context, Entity, IntoElement, Render, TestAppContext,
    VisualTestContext, Window, div,
};
use hardcover_core::mcp::catalogue;
use hardcover_core::mcp::link::{CallReply, ClientInfo, ErrorKind};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::store::LibraryCache;
use hardcover_core::{BookId, Client, Length, LibraryEntry, ListId, Rating, ReadingStatus};
use serde_json::{Value, json};

use super::announce::shown;
use super::{CallContext, HANDLERS};
use crate::goals::model::GoalsModel;
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::mcp::activity::ActivityModel;
use crate::resource::Catalog;
use crate::series::follows::FollowsModel;
use crate::session::SessionScope;
use crate::ui::test_support::{press, redraw};
use crate::vibes::model::VibesModel;

/// Dune: read, rated 5, reviewed, two reads.
pub(super) const DUNE: i64 = 312_460;
/// Project Hail Mary: being read on paper, page 312.
pub(super) const HAIL_MARY: i64 = 427_578;
/// Being listened to: progress in seconds.
const AUDIOBOOK: i64 = 428_023;
/// Paused, with an open read at page 230.
const PAUSED: i64 = 89_871;
/// Being read on paper; it has an audiobook edition with no running time.
const CRUEL_PRINCE: i64 = 98_065;
/// On Want to read.
pub(super) const WANT: i64 = 427_393;
/// "Book club picks", unranked.
const BOOK_CLUB: i64 = 603;

/// The window's content: nothing, or the view a test shows in it.
#[derive(Default)]
pub(super) struct Blank {
    pub(super) child: Option<AnyView>,
}

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::{ParentElement as _, Styled as _};
        div().size_full().children(self.child.clone())
    }
}

/// The models the workspace makes, kept alive for the test.
pub(super) struct Workspace {
    pub(super) library: Entity<LibraryModel>,
    lists: Entity<ListsModel>,
    goals: Entity<GoalsModel>,
    follows: Entity<FollowsModel>,
    _vibes: Entity<VibesModel>,
    pub(super) activity: Entity<ActivityModel>,
    /// The window's content.
    pub(super) root: Entity<Blank>,
}

/// Signed in to the demo on `client`, every model loaded, in a window.
fn workspace_with(client: Client, cx: &mut TestAppContext) -> (Workspace, &mut VisualTestContext) {
    workspace_loading(client, true, cx)
}

/// [`workspace_with`], the follows loaded only when `follows` says so.
fn workspace_loading(
    client: Client,
    follows_loaded: bool,
    cx: &mut TestAppContext,
) -> (Workspace, &mut VisualTestContext) {
    workspace_on(client, None, follows_loaded, cx)
}

/// [`workspace_loading`], with the library cache `cache`.
pub(super) fn workspace_on(
    client: Client,
    cache: Option<Arc<LibraryCache>>,
    follows_loaded: bool,
    cx: &mut TestAppContext,
) -> (Workspace, &mut VisualTestContext) {
    shown::take();
    shown::failures();
    let session = SessionScope::for_tests(client, cache);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::kit::bind_keys(cx);
        // Nothing saved: no path.
        crate::preferences::init(Default::default(), None, cx);
        session.install(cx);
        Catalog::init(&session, cx);
    });
    let library = cx.new(|_| LibraryModel::new(session.clone()));
    let (lists, follows, vibes) = cx.update(|cx| {
        LibraryModel::install(&library, cx);
        (
            ListsModel::init(session.clone(), &library, cx),
            FollowsModel::init(session.clone(), &library, cx),
            VibesModel::init(session.clone(), &library, cx),
        )
    });
    let goals = cx.new(|cx| GoalsModel::new(session.clone(), &library, cx));
    cx.update(|cx| GoalsModel::install(&goals, cx));
    let activity = cx.update(|cx| ActivityModel::init(session.clone(), &library, cx));
    library.update(cx, LibraryModel::start);
    lists.update(cx, ListsModel::load);
    if follows_loaded {
        follows.update(cx, FollowsModel::load);
    }
    vibes.update(cx, VibesModel::load);
    cx.run_until_parked();
    let root_slot: Rc<RefCell<Option<Entity<Blank>>>> = Rc::default();
    let (_, cx) = cx.add_window_view({
        let slot = root_slot.clone();
        move |window, cx| {
            let blank = cx.new(|_| Blank::default());
            *slot.borrow_mut() = Some(blank.clone());
            let blank: AnyView = blank.into();
            gpui_kit::base::Root::new(blank, window, cx)
        }
    });
    cx.update(|window, _| window.activate_window());
    let root = root_slot.borrow().clone().expect("the window's content");
    let workspace = Workspace {
        library,
        lists,
        goals,
        follows,
        _vibes: vibes,
        activity,
        root,
    };
    (workspace, cx)
}

pub(super) fn workspace(cx: &mut TestAppContext) -> (Workspace, &mut VisualTestContext) {
    workspace_with(hardcover_core::demo::client(), cx)
}

/// Lets timers run: the questions and waits look every 100 ms.
pub(super) fn settle(cx: &mut VisualTestContext) {
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        redraw(cx);
    }
}

pub(super) type Slot = Rc<RefCell<Option<CallReply>>>;

/// Starts `tool` as Claude Code, with its own timeout or `deadline`, and
/// lets it run.
fn start(tool: &str, args: Value, deadline: Option<Instant>, cx: &mut VisualTestContext) -> Slot {
    let slot = begin(tool, args, deadline, cx);
    settle(cx);
    slot
}

/// Starts `tool` as Claude Code, without letting it run yet.
fn begin(tool: &str, args: Value, deadline: Option<Instant>, cx: &mut VisualTestContext) -> Slot {
    begin_ending(tool, args, deadline, Arc::default(), cx)
}

/// [`begin`], the call ending when `cancelled` is set.
fn begin_ending(
    tool: &str,
    args: Value,
    deadline: Option<Instant>,
    cancelled: Arc<AtomicBool>,
    cx: &mut VisualTestContext,
) -> Slot {
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, h)| *h)
        .unwrap();
    let mut context = CallContext::starting(
        ClientInfo {
            name: "claude-code".into(),
            version: None,
        },
        cancelled,
        catalogue::tool(tool).unwrap(),
    );
    if let Some(deadline) = deadline {
        context.ask_by = deadline;
    }
    let Value::Object(args) = args else {
        panic!("arguments are an object");
    };
    let slot: Slot = Rc::default();
    let filled = slot.clone();
    cx.update(|_, cx| {
        let task = handler(args, context, cx);
        cx.spawn(async move |_| *filled.borrow_mut() = Some(task.await))
            .detach();
    });
    slot
}

/// The reply, once there is one.
pub(super) fn reply(slot: &Slot, cx: &mut VisualTestContext) -> CallReply {
    for _ in 0..40 {
        if let Some(reply) = slot.borrow_mut().take() {
            return reply;
        }
        settle(cx);
    }
    panic!("no reply");
}

/// Runs `tool` to its answer and checks it against its output schema.
fn answer(tool: &str, args: Value, cx: &mut VisualTestContext) -> ToolOutput {
    let slot = start(tool, args, None, cx);
    let output = reply(&slot, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
    if let Err(e) = catalogue::tool(tool)
        .unwrap()
        .check_answer(&output.structured)
    {
        panic!(
            "{tool}'s answer breaks its schema: {e}\n{:#}",
            output.structured
        );
    }
    output
}

fn error(tool: &str, args: Value, cx: &mut VisualTestContext) -> (ErrorKind, String) {
    let slot = start(tool, args, None, cx);
    let e = reply(&slot, cx).expect_err("an error");
    (e.kind, e.message)
}

pub(super) fn dialog_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// Escape, as the reader closes the question.
pub(super) fn decline(cx: &mut VisualTestContext) {
    assert!(dialog_open(cx), "the reader is asked");
    press(cx, "escape");
    settle(cx);
}

/// Tab from Cancel, where focus opens, to the result, then Enter.
pub(super) fn accept(cx: &mut VisualTestContext) {
    assert!(dialog_open(cx), "the reader is asked");
    press(cx, "tab");
    redraw(cx);
    press(cx, "enter");
    settle(cx);
}

pub(super) fn entry(book: i64, ws: &Workspace, cx: &mut VisualTestContext) -> Option<LibraryEntry> {
    ws.library
        .read_with(cx, |m, _| m.entry_for_book(BookId::new(book)).cloned())
}

/// The last announcement's text.
fn announced() -> String {
    shown::take().pop().expect("an announcement").0
}

#[gpui_kit::test]
fn a_rating_is_saved_announced_and_undone(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let before = entry(HAIL_MARY, &ws, cx).unwrap();
    let out = answer(
        "set_rating",
        json!({ "book_id": HAIL_MARY, "rating": 4.5 }),
        cx,
    );
    assert_eq!(out.structured["changed"], true);
    assert_eq!(out.structured["entry"]["rating"], 4.5);
    let after = entry(HAIL_MARY, &ws, cx).unwrap();
    assert_eq!(after.rating, Rating::new(4.5));
    assert_eq!(after.status, before.status, "the status stays");

    let mut notes = shown::take();
    let (text, undo) = notes.pop().unwrap();
    assert_eq!(text, "Claude Code rated “Project Hail Mary” 4.5 stars");
    let undo = undo.expect("a rating can be undone");
    assert!(cx.update(|_, cx| undo.available(cx)), "still exact");
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().rating, before.rating);

    // The same rating again changes nothing and says so.
    let same = answer("set_rating", json!({ "book_id": DUNE, "rating": 5 }), cx);
    assert_eq!(same.structured["changed"], false);
    assert!(shown::take().is_empty(), "nothing to announce");
    let cleared = answer("set_rating", json!({ "book_id": DUNE, "rating": null }), cx);
    assert!(cleared.structured["entry"].get("rating").is_none());
    assert_eq!(announced(), "Claude Code cleared your rating of “Dune”");

    let (kind, _) = error("set_rating", json!({ "book_id": DUNE, "rating": 4.2 }), cx);
    assert_eq!(kind, ErrorKind::InvalidArguments);
    let (_, message) = error("set_rating", json!({ "book_id": 1, "rating": 3 }), cx);
    assert!(message.contains("isn't in your library"), "{message}");
}

#[gpui_kit::test]
fn a_refused_scope_says_which_permission(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("scope=write:library").unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    cx.update(|_, cx| {
        SessionScope::current(cx)
            .cloned()
            .unwrap()
            .set_scopes(faults.granted_scopes(), cx);
    });
    let (_, message) = error("set_rating", json!({ "book_id": DUNE, "rating": 3 }), cx);
    assert!(message.contains("permission"), "{message}");
    assert_eq!(entry(DUNE, &ws, cx).unwrap().rating, Rating::new(5.0));
}

#[gpui_kit::test]
fn a_status_that_starts_nothing_goes_at_once_and_can_be_undone(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let out = answer(
        "set_status",
        json!({ "book_id": WANT, "status": "paused" }),
        cx,
    );
    assert_eq!(out.structured["entry"]["status"], "paused");
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.ends_with("as Paused"), "{text}");
    let undo = undo.expect("Undo");
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(
        entry(WANT, &ws, cx).unwrap().status,
        ReadingStatus::WantToRead
    );

    // Want to read to Currently reading starts a read: at once, no Undo.
    answer(
        "set_status",
        json!({ "book_id": WANT, "status": "currently_reading" }),
        cx,
    );
    assert!(!dialog_open(cx));
    assert!(shown::take().pop().unwrap().1.is_none(), "no Undo");
}

#[gpui_kit::test]
fn a_status_that_starts_a_read_asks_first(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let args = json!({ "book_id": PAUSED, "status": "currently_reading" });

    let slot = start("set_status", args.clone(), None, cx);
    decline(cx);
    let e = reply(&slot, cx).expect_err("declined");
    assert_eq!(e.kind, ErrorKind::Declined);
    assert_eq!(
        entry(PAUSED, &ws, cx).unwrap().status,
        ReadingStatus::Paused
    );
    assert!(shown::take().is_empty());

    let slot = start("set_status", args, None, cx);
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["entry"]["status"], "currently_reading");
    assert!(!dialog_open(cx));
    let (text, undo) = shown::take().pop().unwrap();
    let title = entry(PAUSED, &ws, cx).unwrap().book.title;
    assert_eq!(
        text,
        format!("Claude Code marked “{title}” as Currently reading")
    );
    assert!(undo.is_none(), "a new read can't be undone");
}

#[gpui_kit::test]
fn a_book_not_in_the_library_is_added_and_undo_removes_it(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let catalogue: Value = serde_json::from_str(include_str!(
        "../../../../hardcover-core/src/demo/catalogue.json"
    ))
    .unwrap();
    let book = catalogue["books"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["id"].as_i64())
        .find(|id| entry(*id, &ws, cx).is_none())
        .expect("a catalogue book outside the library");
    let out = answer(
        "set_status",
        json!({ "book_id": book, "status": "want_to_read" }),
        cx,
    );
    assert_eq!(out.structured["entry"]["status"], "want_to_read");
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.contains("added"), "{text}");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert!(entry(book, &ws, cx).is_none(), "Undo removed it");
}

/// A catalogue book the library doesn't have.
fn book_outside_the_library(ws: &Workspace, cx: &mut VisualTestContext) -> i64 {
    let catalogue: Value = serde_json::from_str(include_str!(
        "../../../../hardcover-core/src/demo/catalogue.json"
    ))
    .unwrap();
    catalogue["books"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["id"].as_i64())
        .find(|id| entry(*id, ws, cx).is_none())
        .expect("a catalogue book outside the library")
}

#[gpui_kit::test]
fn an_add_of_a_book_hardcover_already_had_offers_no_undo(cx: &mut TestAppContext) {
    let client = hardcover_core::demo::client();
    let (ws, cx) = workspace_with(client.clone(), cx);
    let book = book_outside_the_library(&ws, cx);
    // Put in the library and rated on the website since the last sync.
    let there = client
        .add_to_library(BookId::new(book), ReadingStatus::WantToRead)
        .unwrap();
    client
        .set_rating(
            there.user_book_id,
            Rating::new(4.0),
            ReadingStatus::WantToRead,
        )
        .unwrap();
    assert!(entry(book, &ws, cx).is_none(), "the app hasn't synced it");
    let out = answer(
        "set_status",
        json!({ "book_id": book, "status": "paused" }),
        cx,
    );
    assert_eq!(out.structured["entry"]["status"], "paused");
    assert!(out.text.contains("already in your library"), "{}", out.text);
    let (text, undo) = shown::take().pop().unwrap();
    assert!(
        text.contains("moved") && text.contains("already in your library on Hardcover"),
        "{text}"
    );
    assert!(undo.is_none(), "removing it would lose the reader's rating");
    let kept = entry(book, &ws, cx).unwrap();
    assert_eq!(kept.rating, Rating::new(4.0));
}

#[gpui_kit::test]
fn progress_takes_pages_times_and_percentages(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // Pages, and Undo puts the page back.
    let out = answer(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "page": 320 }),
        cx,
    );
    assert_eq!(out.structured["entry"]["progress"]["value"], 320);
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.contains("to page 320"), "{text}");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    let page = |cx: &mut VisualTestContext| {
        entry(HAIL_MARY, &ws, cx)
            .unwrap()
            .open_read()
            .and_then(|r| r.progress_pages)
    };
    assert_eq!(page(cx), Some(312));

    // A percentage becomes a page, with the edition's length.
    let total = match entry(HAIL_MARY, &ws, cx).unwrap().length() {
        Some(Length::Pages(total)) => total,
        other => panic!("Hail Mary counts pages: {other:?}"),
    };
    answer(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "percent": 50 }),
        cx,
    );
    assert_eq!(page(cx), Some(total / 2));
    let (_, message) = error(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "time": "2:05" }),
        cx,
    );
    assert!(message.contains("give `page` or `percent`"), "{message}");
    let (kind, _) = error(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "page": 1, "percent": 2 }),
        cx,
    );
    assert_eq!(kind, ErrorKind::InvalidArguments);

    // An audiobook counts time, and never takes a page.
    let out = answer(
        "update_progress",
        json!({ "book_id": AUDIOBOOK, "time": "2h 30m" }),
        cx,
    );
    assert_eq!(out.structured["entry"]["progress"]["unit"], "seconds");
    assert_eq!(out.structured["entry"]["progress"]["value"], 9000);
    let (_, message) = error(
        "update_progress",
        json!({ "book_id": AUDIOBOOK, "page": 10 }),
        cx,
    );
    assert!(message.contains("audiobook"), "{message}");

    // A book whose length isn't known can't take a percentage: the
    // dialog's own reason. The Cruel Prince's second audiobook edition lists
    // no running time.
    answer(
        "set_edition",
        json!({ "book_id": CRUEL_PRINCE, "edition_id": 5_751_956 }),
        cx,
    );
    let unknown = entry(CRUEL_PRINCE, &ws, cx).unwrap();
    assert!(unknown.length().is_none());
    let native = crate::book::progress_input::InputUnit::native(unknown.measure());
    assert_eq!(native, crate::book::progress_input::InputUnit::Time);
    let (_, message) = error(
        "update_progress",
        json!({ "book_id": CRUEL_PRINCE, "percent": 10 }),
        cx,
    );
    assert_eq!(
        message,
        crate::book::progress_dialog::percent_unavailable(native)
    );
}

#[gpui_kit::test]
fn notes_reviews_reads_and_editions(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // Notes, and Undo puts the old ones back.
    let before = entry(HAIL_MARY, &ws, cx).unwrap().private_notes;
    let out = answer(
        "set_notes",
        json!({ "book_id": HAIL_MARY, "text": "Rocky!" }),
        cx,
    );
    assert_eq!(out.structured["entry"]["notes"], "Rocky!");
    let undo = shown::take().pop().unwrap().1.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().private_notes, before);
    assert!(!cx.update(|_, cx| undo.available(cx)), "used once");
    let cleared = answer("set_notes", json!({ "book_id": DUNE, "text": "" }), cx);
    assert!(cleared.structured["entry"].get("notes").is_none());

    // A new review, then a change to it.
    let out = answer(
        "set_review",
        json!({ "book_id": HAIL_MARY, "markdown": "A *joy*.", "spoilers": false }),
        cx,
    );
    assert_eq!(out.structured["entry"]["review"]["text"], "A *joy*.");
    assert_eq!(
        announced(),
        "Claude Code wrote a review of “Project Hail Mary”"
    );
    answer(
        "set_review",
        json!({ "book_id": HAIL_MARY, "markdown": "A joy." }),
        cx,
    );
    assert_eq!(
        announced(),
        "Claude Code changed your review of “Project Hail Mary”"
    );

    // Reads: a past one added, its dates changed.
    let out = answer(
        "add_past_read",
        json!({ "book_id": DUNE, "started": "2019-01-02", "finished": "2019-02-03" }),
        cx,
    );
    let reads = out.structured["entry"]["reads"].as_array().unwrap();
    let added = reads
        .iter()
        .find(|r| r["finished"] == "2019-02-03")
        .expect("the read is there");
    let read = added["read_id"].as_i64().unwrap();
    let out = answer(
        "set_read_dates",
        json!({ "book_id": DUNE, "read_id": read, "started": "2019-01-05" }),
        cx,
    );
    let changed = out.structured["entry"]["reads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["read_id"] == read)
        .cloned()
        .unwrap();
    assert_eq!(changed["started"], "2019-01-05");
    assert_eq!(changed["finished"], "2019-02-03");
    let open = entry(HAIL_MARY, &ws, cx)
        .unwrap()
        .open_read()
        .unwrap()
        .id
        .get();
    let (_, message) = error(
        "set_read_dates",
        json!({ "book_id": HAIL_MARY, "read_id": open, "finished": "2026-01-01" }),
        cx,
    );
    assert!(message.contains("set_status read"), "{message}");

    // An edition of the book; another book's is refused.
    let client = hardcover_core::demo::client();
    let editions = client
        .book_editions(BookId::new(HAIL_MARY), 0)
        .unwrap()
        .items;
    let current = entry(HAIL_MARY, &ws, cx).unwrap().edition.map(|e| e.id);
    let other = editions
        .iter()
        .find(|e| Some(e.id) != current)
        .expect("Hail Mary has more than one edition");
    let out = answer(
        "set_edition",
        json!({ "book_id": HAIL_MARY, "edition_id": other.id.get() }),
        cx,
    );
    assert_eq!(
        out.structured["entry"]["edition"]["edition_id"],
        other.id.get()
    );
    let dune = client.book_editions(BookId::new(DUNE), 0).unwrap().items;
    let (_, message) = error(
        "set_edition",
        json!({ "book_id": HAIL_MARY, "edition_id": dune[0].id.get() }),
        cx,
    );
    assert!(message.contains("isn't an edition"), "{message}");
}

/// Each destructive tool asks, and a decline changes nothing.
#[gpui_kit::test]
fn every_destructive_tool_asks_and_a_decline_changes_nothing(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let dune_read = entry(DUNE, &ws, cx).unwrap().reads[0].id.get();
    let vibe_book = cx.update(|_, cx| {
        let vibes = VibesModel::global(cx).unwrap();
        let vibe = vibes
            .read(cx)
            .system_vibe(hardcover_core::VibeKind::Recommendations)
            .cloned()
            .unwrap();
        VibesModel::shown_books(&vibe, cx)[0].get()
    });
    for (tool, args) in [
        ("remove_from_library", json!({ "book_id": DUNE })),
        ("delete_review", json!({ "book_id": DUNE })),
        (
            "delete_read",
            json!({ "book_id": DUNE, "read_id": dune_read }),
        ),
        ("delete_list", json!({ "list_id": BOOK_CLUB })),
        ("delete_goal", json!({ "goal_id": 901 })),
        ("never_recommend", json!({ "book_id": vibe_book })),
    ] {
        let slot = start(tool, args, None, cx);
        decline(cx);
        let e = reply(&slot, cx).expect_err(tool);
        assert_eq!(e.kind, ErrorKind::Declined, "{tool}");
        assert!(!dialog_open(cx), "{tool}");
    }
    assert!(shown::take().is_empty(), "nothing was done");
    let dune = entry(DUNE, &ws, cx).expect("still in the library");
    assert!(dune.read(hardcover_core::ReadId::new(dune_read)).is_some());
    assert!(
        ws.lists
            .read_with(cx, |m, _| m.list(ListId::new(BOOK_CLUB)).is_some())
    );
    assert!(ws.goals.read_with(cx, |m, _| !m.goals().is_empty()));
}

#[gpui_kit::test]
fn an_accepted_removal_removes(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let slot = start("remove_from_library", json!({ "book_id": DUNE }), None, cx);
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["removed"], true);
    assert!(entry(DUNE, &ws, cx).is_none());
    assert_eq!(announced(), "Claude Code removed “Dune” from your library");
}

/// With "Make changes without asking" on, nothing is asked: every change
/// that would ask goes ahead and is announced.
#[gpui_kit::test]
fn changes_go_ahead_without_asking_when_the_reader_says_so(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    cx.update(|_, cx| {
        crate::preferences::AppPreferences::global(cx)
            .clone()
            .update(cx, |p, cx| p.set_ai_changes_without_asking(true, cx));
    });
    let dune_read = entry(DUNE, &ws, cx).unwrap().reads[0].id.get();
    let vibe_book = cx.update(|_, cx| {
        let vibes = VibesModel::global(cx).unwrap();
        let vibe = vibes
            .read(cx)
            .system_vibe(hardcover_core::VibeKind::Recommendations)
            .cloned()
            .unwrap();
        VibesModel::shown_books(&vibe, cx)[0].get()
    });
    let total = match entry(HAIL_MARY, &ws, cx).unwrap().length() {
        Some(Length::Pages(total)) => total,
        other => panic!("Hail Mary counts pages: {other:?}"),
    };
    for (tool, args) in [
        (
            "set_status",
            json!({ "book_id": PAUSED, "status": "currently_reading" }),
        ),
        (
            "update_progress",
            json!({ "book_id": HAIL_MARY, "page": total }),
        ),
        ("set_owned", json!({ "book_id": DUNE, "owned": false })),
        ("delete_review", json!({ "book_id": DUNE })),
        (
            "delete_read",
            json!({ "book_id": DUNE, "read_id": dune_read }),
        ),
        ("remove_from_library", json!({ "book_id": DUNE })),
        ("delete_list", json!({ "list_id": BOOK_CLUB })),
        ("delete_goal", json!({ "goal_id": 901 })),
        ("never_recommend", json!({ "book_id": vibe_book })),
    ] {
        let slot = begin(tool, args, None, cx);
        cx.run_until_parked();
        assert!(!dialog_open(cx), "{tool}: nothing was asked");
        let out = reply(&slot, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
        assert_ne!(out.structured["changed"], false, "{tool}");
        assert!(!shown::take().is_empty(), "{tool}: announced");
    }
    assert_eq!(
        entry(PAUSED, &ws, cx).unwrap().status,
        ReadingStatus::CurrentlyReading
    );
    assert_eq!(
        entry(HAIL_MARY, &ws, cx).unwrap().status,
        ReadingStatus::Read
    );
    assert!(entry(DUNE, &ws, cx).is_none());
    assert!(
        ws.lists
            .read_with(cx, |m, _| m.list(ListId::new(BOOK_CLUB)).is_none())
    );
    assert!(ws.goals.read_with(cx, |m, _| m.goals().is_empty()));
}

/// A question whose time runs out closes, and says so.
#[gpui_kit::test]
fn an_unanswered_question_closes_at_the_deadline(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let soon = Instant::now() + Duration::from_secs(1);
    let slot = start(
        "remove_from_library",
        json!({ "book_id": DUNE }),
        Some(soon),
        cx,
    );
    assert!(dialog_open(cx), "the reader is asked");
    std::thread::sleep(Duration::from_millis(1100));
    let e = reply(&slot, cx).expect_err("unanswered");
    assert_eq!(e.kind, ErrorKind::Timeout);
    assert!(!dialog_open(cx), "the question closed");
    assert!(entry(DUNE, &ws, cx).is_some());
}

/// A question closes early enough for the write after it to be answered
/// within the call.
#[test]
fn a_question_leaves_the_write_its_time() {
    let tool = catalogue::tool("remove_from_library").unwrap();
    let context = CallContext::starting(
        ClientInfo::unknown(),
        Arc::new(AtomicBool::new(false)),
        tool,
    );
    assert_eq!(context.deadline - context.ask_by, super::WRITE_ROOM);
    assert!(context.ask_by > Instant::now() + Duration::from_secs(80));
}

/// The call ends (its handler dropped) after the reader agreed: the write
/// still lands, and the reader is still told who made it.
#[gpui_kit::test]
fn a_write_outlives_its_call_and_is_announced(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == "remove_from_library")
        .map(|(_, h)| *h)
        .unwrap();
    let context = CallContext::starting(
        ClientInfo {
            name: "claude-code".into(),
            version: None,
        },
        Arc::new(AtomicBool::new(false)),
        catalogue::tool("remove_from_library").unwrap(),
    );
    let Value::Object(args) = json!({ "book_id": DUNE }) else {
        unreachable!()
    };
    let task = cx.update(|_, cx| handler(args, context, cx));
    settle(cx);
    assert!(dialog_open(cx), "the reader is asked");
    press(cx, "tab");
    redraw(cx);
    press(cx, "enter");
    drop(task);
    settle(cx);
    assert!(entry(DUNE, &ws, cx).is_none(), "the write landed");
    assert_eq!(announced(), "Claude Code removed “Dune” from your library");
}

#[gpui_kit::test]
fn follows_lists_and_goals(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // A followed series, unfollowed and followed again by Undo.
    let followed = ws.follows.read_with(cx, |m, _| m.ids().unwrap()[0].get());
    let out = answer("unfollow_series", json!({ "series_id": followed }), cx);
    assert_eq!(out.structured["followed"], false);
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.starts_with("Claude Code unfollowed “"), "{text}");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    let id = hardcover_core::SeriesId::new(followed);
    assert!(ws.follows.read_with(cx, |m, _| m.is_followed(id)));
    let again = answer("follow_series", json!({ "series_id": followed }), cx);
    assert_eq!(again.structured["changed"], false);

    // A book on a list, taken off by Undo.
    let out = answer(
        "add_to_list",
        json!({ "list_id": BOOK_CLUB, "book_id": DUNE }),
        cx,
    );
    assert_eq!(out.structured["on_list"], true);
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Claude Code added “Dune” to “Book club picks”");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    let on = ws.lists.read_with(cx, |m, _| {
        m.is_on(ListId::new(BOOK_CLUB), BookId::new(DUNE))
    });
    assert_eq!(on, Some(false));
    let (_, message) = error(
        "add_to_list",
        json!({ "list_id": 601, "book_id": DUNE }),
        cx,
    );
    assert!(message.contains("set_owned"), "{message}");

    // A new list, changed.
    let out = answer(
        "create_list",
        json!({ "name": "Rainy days", "ranked": true }),
        cx,
    );
    let list = out.structured["list"]["list_id"].as_i64().unwrap();
    assert_eq!(out.structured["list"]["ranked"], true);
    let out = answer(
        "update_list",
        json!({ "list_id": list, "description": "Cosy ones.", "privacy": "private" }),
        cx,
    );
    assert_eq!(out.structured["list"]["description"], "Cosy ones.");
    assert_eq!(out.structured["list"]["name"], "Rainy days");

    // A goal, and a new target.
    let out = answer(
        "create_goal",
        json!({ "metric": "pages", "target": 5000 }),
        cx,
    );
    let goal = out.structured["goal"]["goal_id"].as_i64().unwrap();
    assert_eq!(out.structured["goal"]["metric"], "pages");
    let out = answer(
        "update_goal",
        json!({ "goal_id": goal, "target": 6000 }),
        cx,
    );
    assert_eq!(out.structured["goal"]["target"], 6000);
    assert!(ws.goals.read_with(cx, |m, _| m.goals().len() >= 2));
}

#[gpui_kit::test]
fn marking_a_book_owned_asks_first(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // A book with an edition, not on the Owned list.
    let owned = [312_460, 2_459_845, 386_446, 369_692, 379_647, 428_023];
    let book = ws.library.read_with(cx, |m, _| {
        m.entries()
            .iter()
            .find(|e| e.edition.is_some() && !owned.contains(&e.book.id.get()))
            .map(|e| e.book.id.get())
            .expect("an entry with an edition, not owned")
    });
    let slot = start(
        "set_owned",
        json!({ "book_id": book, "owned": true }),
        None,
        cx,
    );
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["owned"], true);
    assert!(announced().contains("Owned list"));
    let rows = ws
        .lists
        .read_with(cx, |m, _| m.owned_rows(BookId::new(book)));
    assert!(rows.is_some_and(|r| !r.is_empty()));

    // Taking the entry's own edition off doesn't ask, as the switch
    // doesn't: Undo puts it back.
    let out = answer("set_owned", json!({ "book_id": book, "owned": false }), cx);
    assert!(!dialog_open(cx), "no question");
    assert_eq!(out.structured["changed"], true);
    let owned_now = |cx: &mut VisualTestContext| {
        ws.lists
            .read_with(cx, |m, _| m.owned_rows(BookId::new(book)))
            .is_some_and(|r| !r.is_empty())
    };
    assert!(!owned_now(cx));
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.ends_with("off your Owned list"), "{text}");
    let undo = undo.expect("Undo");
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert!(owned_now(cx), "back on the Owned list");

    // Dune's owned edition isn't its entry's (it has none): taking it off
    // asks, as the Owned switch does.
    let slot = start(
        "set_owned",
        json!({ "book_id": DUNE, "owned": false }),
        None,
        cx,
    );
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["changed"], true);
    let rows = ws
        .lists
        .read_with(cx, |m, _| m.owned_rows(BookId::new(DUNE)));
    assert_eq!(rows, Some(Vec::new()));
}

#[gpui_kit::test]
fn signed_out_every_write_says_to_sign_in(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let blank: AnyView = cx.new(|_| Blank::default()).into();
        gpui_kit::base::Root::new(blank, window, cx)
    });
    for (tool, args) in [
        ("set_status", json!({ "book_id": DUNE, "status": "read" })),
        ("update_progress", json!({ "book_id": DUNE, "page": 3 })),
        ("set_rating", json!({ "book_id": DUNE, "rating": 3 })),
        ("set_review", json!({ "book_id": DUNE, "markdown": "x" })),
        ("set_notes", json!({ "book_id": DUNE, "text": "" })),
        (
            "set_read_dates",
            json!({ "book_id": DUNE, "read_id": 1, "started": null }),
        ),
        (
            "add_past_read",
            json!({ "book_id": DUNE, "finished": "2020-01-01" }),
        ),
        ("set_edition", json!({ "book_id": DUNE, "edition_id": 1 })),
        ("remove_from_library", json!({ "book_id": DUNE })),
        ("delete_review", json!({ "book_id": DUNE })),
        ("delete_read", json!({ "book_id": DUNE, "read_id": 1 })),
        ("follow_series", json!({ "series_id": 1 })),
        ("unfollow_series", json!({ "series_id": 1 })),
        ("add_to_list", json!({ "list_id": 1, "book_id": DUNE })),
        ("remove_from_list", json!({ "list_id": 1, "book_id": DUNE })),
        ("create_list", json!({ "name": "x" })),
        ("update_list", json!({ "list_id": 1, "name": "x" })),
        ("set_owned", json!({ "book_id": DUNE, "owned": true })),
        ("create_goal", json!({ "target": 3 })),
        ("update_goal", json!({ "goal_id": 1, "target": 3 })),
        ("delete_list", json!({ "list_id": 1 })),
        ("delete_goal", json!({ "goal_id": 1 })),
        ("never_recommend", json!({ "book_id": DUNE })),
    ] {
        let (kind, message) = error(tool, args, cx);
        assert_eq!(kind, ErrorKind::NotSignedIn, "{tool}: {message}");
    }
}

/// An assistant sends calls in parallel: writes on one book wait their
/// turn rather than fail.
#[gpui_kit::test]
fn parallel_writes_on_one_book_wait_their_turn(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let rating = begin(
        "set_rating",
        json!({ "book_id": HAIL_MARY, "rating": 3.5 }),
        None,
        cx,
    );
    let notes = begin(
        "set_notes",
        json!({ "book_id": HAIL_MARY, "text": "Amaze." }),
        None,
        cx,
    );
    let progress = begin(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "page": 330 }),
        None,
        cx,
    );
    for slot in [rating, notes, progress] {
        reply(&slot, cx).expect("each write went through");
    }
    let entry = entry(HAIL_MARY, &ws, cx).unwrap();
    assert_eq!(entry.rating, Rating::new(3.5));
    assert_eq!(entry.private_notes.as_deref(), Some("Amaze."));
    assert_eq!(entry.open_read().and_then(|r| r.progress_pages), Some(330));
}

/// Questions come one at a time, in order: the second shows once the
/// first is answered, with focus on its Cancel again.
#[gpui_kit::test]
fn questions_wait_their_turn(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let first = begin("remove_from_library", json!({ "book_id": DUNE }), None, cx);
    let second = begin("delete_list", json!({ "list_id": BOOK_CLUB }), None, cx);
    settle(cx);
    decline(cx);
    let e = reply(&first, cx).expect_err("declined");
    assert_eq!(e.kind, ErrorKind::Declined);
    assert!(second.borrow().is_none(), "the second waits for its turn");
    settle(cx);
    accept(cx);
    let out = reply(&second, cx).unwrap();
    assert_eq!(out.structured["deleted"], true);
    assert!(entry(DUNE, &ws, cx).is_some(), "the first changed nothing");
    assert!(
        ws.lists
            .read_with(cx, |m, _| m.list(ListId::new(BOOK_CLUB)).is_none())
    );
    assert_eq!(
        announced(),
        "Claude Code deleted the list “Book club picks”"
    );
}

/// Progress on a book with no open read starts one: asked as moving it to
/// Currently reading is.
#[gpui_kit::test]
fn progress_that_starts_a_read_asks_first(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let slot = start(
        "update_progress",
        json!({ "book_id": DUNE, "page": 10 }),
        None,
        cx,
    );
    decline(cx);
    assert_eq!(reply(&slot, cx).unwrap_err().kind, ErrorKind::Declined);
    assert_eq!(entry(DUNE, &ws, cx).unwrap().status, ReadingStatus::Read);
}

/// The destructive tools, accepted.
#[gpui_kit::test]
fn accepted_deletions_delete(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let accepted = |tool: &str, args: Value, cx: &mut VisualTestContext| {
        let slot = start(tool, args, None, cx);
        accept(cx);
        let out = reply(&slot, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
        catalogue::tool(tool)
            .unwrap()
            .check_answer(&out.structured)
            .unwrap();
        out
    };

    let out = accepted("delete_review", json!({ "book_id": DUNE }), cx);
    assert_eq!(out.structured["entry"]["has_review"], false);
    assert_eq!(announced(), "Claude Code deleted your review of “Dune”");

    let read = entry(DUNE, &ws, cx).unwrap().reads[0].id;
    accepted(
        "delete_read",
        json!({ "book_id": DUNE, "read_id": read.get() }),
        cx,
    );
    assert!(entry(DUNE, &ws, cx).unwrap().read(read).is_none());

    accepted("delete_goal", json!({ "goal_id": 901 }), cx);
    assert!(ws.goals.read_with(cx, |m, _| m.goals().is_empty()));

    let (vibe, book) = cx.update(|_, cx| {
        let vibes = VibesModel::global(cx).unwrap();
        let vibe = vibes
            .read(cx)
            .system_vibe(hardcover_core::VibeKind::Recommendations)
            .cloned()
            .unwrap();
        let book = VibesModel::shown_books(&vibe, cx)[0];
        (vibe, book)
    });
    let out = accepted("never_recommend", json!({ "book_id": book.get() }), cx);
    assert_eq!(out.structured["excluded"], true);
    let shown = cx.update(|_, cx| VibesModel::shown_books(&vibe, cx));
    assert!(!shown.contains(&book), "left out of the vibe");
}

#[gpui_kit::test]
fn a_follow_and_a_ranked_list_change(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let followed = ws.follows.read_with(cx, |m, _| m.ids().unwrap()[0]);
    answer(
        "unfollow_series",
        json!({ "series_id": followed.get() }),
        cx,
    );
    let out = answer("follow_series", json!({ "series_id": followed.get() }), cx);
    assert_eq!(out.structured["changed"], true);
    assert!(ws.follows.read_with(cx, |m, _| m.is_followed(followed)));
    shown::take();

    // Hail Mary off the ranked list: Undo puts it back at its place.
    let ranked = ListId::new(602);
    let row = |cx: &mut VisualTestContext| {
        ws.lists.read_with(cx, |m, _| {
            m.rows_for(BookId::new(HAIL_MARY))
                .unwrap()
                .into_iter()
                .find(|r| r.list_id == ranked)
        })
    };
    ws.lists
        .update(cx, |m, cx| m.ensure_book(BookId::new(HAIL_MARY), cx));
    settle(cx);
    let before = row(cx).expect("on the ranked list");
    assert!(before.position.is_some(), "a ranked list's place is known");
    let out = answer(
        "remove_from_list",
        json!({ "list_id": 602, "book_id": HAIL_MARY }),
        cx,
    );
    assert!(!dialog_open(cx), "Undo can put it back: no question");
    assert_eq!(out.structured["on_list"], false);
    assert_eq!(out.structured["changed"], true);
    assert!(row(cx).is_none());
    let (text, undo) = shown::take().pop().unwrap();
    assert!(text.starts_with("Claude Code took"), "{text}");
    let undo = undo.expect("Undo");
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    let after = row(cx).expect("back on the ranked list");
    assert_eq!(after.position, before.position, "at its place");
    assert_eq!(after.edition_id, before.edition_id, "as the same edition");
}

/// A book on a list as several editions can't be put back as it was: taking
/// it off asks first, and has no Undo.
#[gpui_kit::test]
fn several_editions_off_a_list_ask_first(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let list = ListId::new(BOOK_CLUB);
    let on_list = |cx: &mut VisualTestContext| {
        ws.lists.read_with(cx, |m, _| {
            m.rows_for(BookId::new(DUNE))
                .unwrap()
                .into_iter()
                .filter(|r| r.list_id == list)
                .count()
        })
    };
    shown::take();
    ws.lists
        .update(cx, |m, cx| m.ensure_book(BookId::new(DUNE), cx));
    settle(cx);
    for edition in [1, 2] {
        ws.lists.update(cx, |m, cx| {
            m.add(
                list,
                BookId::new(DUNE),
                Some(hardcover_core::EditionId::new(edition)),
                None,
                cx,
            )
            .detach();
        });
        settle(cx);
    }
    let editions = on_list(cx);
    assert!(editions >= 2, "{editions}");
    let args = json!({ "list_id": BOOK_CLUB, "book_id": DUNE });

    let slot = start("remove_from_list", args.clone(), None, cx);
    decline(cx);
    let e = reply(&slot, cx).expect_err("declined");
    assert_eq!(e.kind, ErrorKind::Declined);
    assert_eq!(on_list(cx), editions, "nothing changed");

    let slot = start("remove_from_list", args, None, cx);
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["changed"], true);
    assert_eq!(on_list(cx), 0, "every edition came off");
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Claude Code took “Dune” off “Book club picks”");
    assert!(undo.is_none(), "asked instead");
}

/// A rating resends the status the book has when the rating goes out, not
/// the one it had when the call came: progress sent just before moved a
/// Want to read book to Currently reading, and the rating keeps it there.
#[gpui_kit::test]
fn a_rating_after_progress_keeps_the_status_progress_set(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let progress = begin(
        "update_progress",
        json!({ "book_id": WANT, "page": 10 }),
        None,
        cx,
    );
    let rating = begin(
        "set_rating",
        json!({ "book_id": WANT, "rating": 4 }),
        None,
        cx,
    );
    reply(&progress, cx).expect("the progress went through");
    reply(&rating, cx).expect("the rating went through");
    let entry = entry(WANT, &ws, cx).unwrap();
    assert_eq!(entry.status, ReadingStatus::CurrentlyReading);
    assert_eq!(entry.rating, Rating::new(4.0));
    assert_eq!(entry.open_read().and_then(|r| r.progress_pages), Some(10));
}

/// Progress that moved the book to Currently reading but wasn't saved: the
/// move is announced (a read started), and the error says the book moved.
#[gpui_kit::test]
fn progress_left_out_announces_the_move(cx: &mut TestAppContext) {
    let faults =
        hardcover_core::demo::Faults::parse("500,op=UpdateUserBookRead,op=InsertUserBookRead")
            .unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    let title = entry(WANT, &ws, cx).unwrap().book.title;
    let slot = start(
        "update_progress",
        json!({ "book_id": WANT, "page": 10 }),
        None,
        cx,
    );
    let e = reply(&slot, cx).expect_err("the progress wasn't saved");
    assert!(
        e.message
            .starts_with(&format!("Moved “{title}” to Currently reading")),
        "{}",
        e.message
    );
    assert_eq!(
        entry(WANT, &ws, cx).unwrap().status,
        ReadingStatus::CurrentlyReading
    );
    let (text, undo) = shown::take().pop().expect("the move is announced");
    assert_eq!(
        text,
        format!("Claude Code moved “{title}” to Currently reading")
    );
    assert!(undo.is_none(), "a new read can't be undone");
    assert!(shown::failures().is_empty(), "the assistant is told");
}

/// The same once the call has ended: the window tells the reader what
/// became of the progress, in their words, not the assistant's (no tool to
/// check with); the assistant's error still says what to do.
#[gpui_kit::test]
fn progress_left_out_after_the_call_ended_tells_the_reader(cx: &mut TestAppContext) {
    // Every request takes a while; the progress times out after the move.
    let faults = hardcover_core::demo::Faults::parse(
        "latency=150ms,timeout,op=UpdateUserBookRead,op=InsertUserBookRead",
    )
    .unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    let cancelled = Arc::new(AtomicBool::new(false));
    let slot = begin_ending(
        "update_progress",
        json!({ "book_id": WANT, "page": 10 }),
        None,
        cancelled.clone(),
        cx,
    );
    // The call ends while the write is on its way.
    let ending = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancelled.store(true, std::sync::atomic::Ordering::Release);
    });
    let e = reply(&slot, cx).expect_err("the progress wasn't confirmed");
    ending.join().unwrap();
    assert!(e.message.contains("library_entry"), "{}", e.message);
    assert_eq!(
        entry(WANT, &ws, cx).unwrap().status,
        ReadingStatus::CurrentlyReading
    );
    let failures = shown::failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].0, "Claude Code couldn't update progress");
    assert_eq!(
        failures[0].1,
        "Hardcover didn't confirm the progress, so it may have been saved."
    );
}

/// A question whose call ends while focus is on the dialog itself (its
/// shell, not a button) still closes: it is the dialog in front.
#[gpui_kit::test]
fn a_question_closes_with_focus_on_the_dialog_itself(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let soon = Instant::now() + Duration::from_secs(1);
    let slot = start(
        "remove_from_library",
        json!({ "book_id": DUNE }),
        Some(soon),
        cx,
    );
    assert!(dialog_open(cx), "the reader is asked");
    let shell = super::confirm::shown::shell();
    // The handle kept is the dialog's own: Cancel, which has the focus, is
    // inside it.
    cx.update(|window, cx| {
        assert!(!shell.is_focused(window));
        assert!(shell.contains_focused(window, cx));
        shell.focus(window, cx);
    });
    redraw(cx);
    std::thread::sleep(Duration::from_millis(1100));
    let e = reply(&slot, cx).expect_err("unanswered");
    assert_eq!(e.kind, ErrorKind::Timeout);
    assert!(!dialog_open(cx), "the question closed");
    assert!(entry(DUNE, &ws, cx).is_some());
}

/// A question whose call ends under the reader's own dialog never closes
/// the reader's: it stays, saying the request ended, and changes nothing.
#[gpui_kit::test]
fn an_ended_question_leaves_the_readers_dialog_open(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let soon = Instant::now() + Duration::from_secs(1);
    let slot = start(
        "remove_from_library",
        json!({ "book_id": DUNE }),
        Some(soon),
        cx,
    );
    assert!(dialog_open(cx), "the reader is asked");
    let drawn = Rc::new(std::cell::Cell::new(0));
    cx.update(|window, cx| {
        let drawn = drawn.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            drawn.set(drawn.get() + 1);
            dialog.title("The reader's own")
        });
    });
    redraw(cx);
    std::thread::sleep(Duration::from_millis(1100));
    let e = reply(&slot, cx).expect_err("unanswered");
    assert_eq!(e.kind, ErrorKind::Timeout);
    let before = drawn.get();
    redraw(cx);
    assert!(drawn.get() > before, "the reader's dialog is still open");

    // The reader closes theirs; the question is still there, ended.
    cx.update(|window, cx| window.close_dialog(cx));
    settle(cx);
    let before = drawn.get();
    redraw(cx);
    assert_eq!(drawn.get(), before, "the reader's dialog closed");
    assert!(dialog_open(cx), "the ended question stays for the reader");
    cx.update(|window, cx| window.close_dialog(cx));
    settle(cx);
    assert!(!dialog_open(cx));
    assert!(entry(DUNE, &ws, cx).is_some(), "nothing changed");
    assert!(shown::take().is_empty(), "nothing to announce");
}

/// An ended question back in front closes from the keyboard: focus comes
/// back to it when the reader's own dialog closes, though Cancel is gone.
#[gpui_kit::test]
fn an_ended_question_closes_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    for key in ["enter", "escape"] {
        let soon = Instant::now() + Duration::from_secs(1);
        let slot = start(
            "remove_from_library",
            json!({ "book_id": DUNE }),
            Some(soon),
            cx,
        );
        assert!(dialog_open(cx), "the reader is asked");
        cx.update(|window, cx| {
            window.open_dialog(cx, |dialog, _, _| dialog.title("The reader's own"));
        });
        redraw(cx);
        std::thread::sleep(Duration::from_millis(1100));
        let e = reply(&slot, cx).expect_err("unanswered");
        assert_eq!(e.kind, ErrorKind::Timeout);

        // Escape closes the reader's; the ended question is in front.
        press(cx, "escape");
        settle(cx);
        assert!(dialog_open(cx), "the ended question stays for the reader");
        let shell = super::confirm::shown::shell();
        cx.update(|window, cx| {
            assert!(
                shell.contains_focused(window, cx),
                "focus is in the question"
            );
        });
        press(cx, key);
        settle(cx);
        assert!(!dialog_open(cx), "{key} closes the ended question");
    }
    assert!(entry(DUNE, &ws, cx).is_some(), "nothing changed");
    assert!(shown::take().is_empty(), "nothing to announce");
}

/// A window closed on a question is no answer from the reader: the call
/// fails saying so, not that they declined.
#[gpui_kit::test]
fn a_closed_window_isnt_a_decline(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let slot = start("remove_from_library", json!({ "book_id": DUNE }), None, cx);
    assert!(dialog_open(cx), "the reader is asked");
    cx.update(|window, _| window.remove_window());
    let e = loop {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if let Some(reply) = slot.borrow_mut().take() {
            break reply.expect_err("no answer");
        }
    };
    assert_eq!(e.kind, ErrorKind::Failed);
    assert_eq!(e.message, super::confirm::WINDOW_CLOSED);
    assert!(entry(DUNE, &ws, cx).is_some(), "nothing changed");
}

/// Cancel, which has the focus, declines as Escape does.
#[gpui_kit::test]
fn cancel_declines(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let slot = start("remove_from_library", json!({ "book_id": DUNE }), None, cx);
    assert!(dialog_open(cx), "the reader is asked");
    press(cx, "enter");
    settle(cx);
    let e = reply(&slot, cx).expect_err("declined");
    assert_eq!(e.kind, ErrorKind::Declined);
    assert!(!dialog_open(cx));
    assert!(entry(DUNE, &ws, cx).is_some());
}

/// Progress at the end finishes the read and moves the book to Read: asked
/// first, as marking it read is; declined, nothing changes.
#[gpui_kit::test]
fn progress_at_the_end_asks_before_finishing_the_read(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let total = match entry(HAIL_MARY, &ws, cx).unwrap().length() {
        Some(Length::Pages(total)) => total,
        other => panic!("Hail Mary counts pages: {other:?}"),
    };
    let page = |cx: &mut VisualTestContext| {
        entry(HAIL_MARY, &ws, cx)
            .unwrap()
            .open_read()
            .and_then(|r| r.progress_pages)
    };
    for args in [
        json!({ "book_id": HAIL_MARY, "page": total }),
        json!({ "book_id": HAIL_MARY, "percent": 100 }),
    ] {
        let slot = start("update_progress", args, None, cx);
        decline(cx);
        assert_eq!(reply(&slot, cx).unwrap_err().kind, ErrorKind::Declined);
        assert_eq!(page(cx), Some(312), "nothing changed");
        assert_eq!(
            entry(HAIL_MARY, &ws, cx).unwrap().status,
            ReadingStatus::CurrentlyReading
        );
    }
    assert!(shown::take().is_empty());

    // Short of the end, nothing is asked.
    answer(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "page": total - 1 }),
        cx,
    );
    assert!(!dialog_open(cx));
    shown::take();

    let slot = start(
        "update_progress",
        json!({ "book_id": HAIL_MARY, "page": total }),
        None,
        cx,
    );
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["entry"]["status"], "read");
    let finished = entry(HAIL_MARY, &ws, cx).unwrap();
    assert_eq!(finished.status, ReadingStatus::Read);
    assert!(finished.open_read().is_none(), "the read finished");
    let text = announced();
    assert!(text.ends_with(", and marked it as Read"), "{text}");
}

/// A follow written before the follows are known would report a change and
/// offer an Undo that takes back a follow the reader had long before: it
/// waits for them instead.
#[gpui_kit::test]
fn a_follow_waits_until_the_follows_are_known(cx: &mut TestAppContext) {
    let (ws, cx) = workspace_loading(hardcover_core::demo::client(), false, cx);
    assert!(ws.follows.read_with(cx, |m, _| m.followed().is_none()));
    let followed = hardcover_core::demo::client().followed_series().unwrap()[0].id;
    let out = answer("follow_series", json!({ "series_id": followed.get() }), cx);
    assert_eq!(out.structured["changed"], false);
    assert!(out.text.starts_with("You already follow"), "{}", out.text);
    assert!(shown::take().is_empty(), "nothing to announce or undo");
    assert!(ws.follows.read_with(cx, |m, _| m.is_followed(followed)));
}

/// The last launch's saved follows aren't trusted: a follow waits for this
/// run's.
#[gpui_kit::test]
fn a_follow_doesnt_trust_the_saved_follows(cx: &mut TestAppContext) {
    let (ws, cx) = workspace_loading(hardcover_core::demo::client(), false, cx);
    // Saved before the reader followed anything.
    ws.follows
        .update(cx, |m, _| m.hydrate_for_tests(Vec::new()));
    let followed = hardcover_core::demo::client().followed_series().unwrap()[0].id;
    let out = answer("follow_series", json!({ "series_id": followed.get() }), cx);
    assert_eq!(out.structured["changed"], false, "{}", out.text);
    assert!(shown::take().is_empty(), "nothing to announce or undo");
}

/// The last launch's saved lists and goals aren't trusted either: a list or
/// goal made since, or a book put on the Owned list since, is found in this
/// run's.
#[gpui_kit::test]
fn lists_and_goals_dont_trust_the_saved_copies(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    // Saved before the reader made any list or goal.
    let nothing = || hardcover_core::ListMemberships {
        rows: Vec::new(),
        complete: true,
    };
    ws.lists
        .update(cx, |m, _| m.hydrate_for_tests(Vec::new(), nothing()));
    ws.goals.update(cx, |m, _| m.hydrate_for_tests(Vec::new()));

    // A list and a goal made on the saved copies answer from the model, as
    // the write left it, and the copies with them applied still aren't
    // this run's.
    let out = answer("create_list", json!({ "name": "Summer" }), cx);
    assert_eq!(out.structured["list"]["name"], "Summer", "{}", out.text);
    assert_eq!(announced(), "Claude Code created the list “Summer”");
    let out = answer("create_goal", json!({ "target": 7 }), cx);
    assert_eq!(out.structured["goal"]["target"], 7, "{}", out.text);
    assert!(announced().starts_with("Claude Code created a reading goal"));
    assert!(ws.lists.read_with(cx, |m, _| !m.lists_known_this_run()));
    assert!(ws.goals.read_with(cx, |m, _| !m.known_this_run()));

    let out = answer(
        "add_to_list",
        json!({ "list_id": BOOK_CLUB, "book_id": HAIL_MARY }),
        cx,
    );
    assert_eq!(out.structured["list"]["list_id"], BOOK_CLUB, "{}", out.text);
    shown::take();

    ws.goals.update(cx, |m, _| m.hydrate_for_tests(Vec::new()));
    let out = answer("update_goal", json!({ "goal_id": 901, "target": 31 }), cx);
    assert_eq!(out.structured["goal"]["target"], 31, "{}", out.text);
    shown::take();

    // Dune is on the Owned list, which the saved copy doesn't have.
    ws.lists
        .update(cx, |m, _| m.hydrate_for_tests(Vec::new(), nothing()));
    let slot = start(
        "set_owned",
        json!({ "book_id": DUNE, "owned": false }),
        None,
        cx,
    );
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["changed"], true, "{}", out.text);
}

/// Follows that can't be loaded make the call fail, saying why.
#[gpui_kit::test]
fn a_follow_fails_when_the_follows_dont_load(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("500").unwrap();
    let (ws, cx) = workspace_loading(hardcover_core::demo::client_with(&faults), false, cx);
    for tool in ["follow_series", "unfollow_series"] {
        let (_, message) = error(tool, json!({ "series_id": 1 }), cx);
        assert!(
            message.starts_with("Couldn't load the series you follow."),
            "{tool}: {message}"
        );
    }
    assert!(shown::take().is_empty());
    assert!(ws.follows.read_with(cx, |m, _| m.followed().is_none()));
}

/// The tools that read the catalogue (a book's editions, a title not in
/// the library) need `read:catalog` too.
#[gpui_kit::test]
fn catalogue_readers_need_read_catalog(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("scope=read:catalog").unwrap();
    let (_, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    cx.update(|_, cx| {
        SessionScope::current(cx)
            .cloned()
            .unwrap()
            .set_scopes(faults.granted_scopes(), cx);
    });
    for (tool, args) in [
        ("set_edition", json!({ "book_id": DUNE, "edition_id": 1 })),
        (
            "add_to_list",
            json!({ "list_id": BOOK_CLUB, "book_id": DUNE }),
        ),
        (
            "remove_from_list",
            json!({ "list_id": BOOK_CLUB, "book_id": DUNE }),
        ),
        ("never_recommend", json!({ "book_id": DUNE })),
    ] {
        let (_, message) = error(tool, args, cx);
        assert!(message.contains("permission"), "{tool}: {message}");
    }
}

/// The Owned list's question is made when it shows: one whose book came off
/// the list while it waited its turn isn't asked at all.
#[gpui_kit::test]
fn the_owned_question_is_made_when_it_shows(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let first = begin("delete_list", json!({ "list_id": BOOK_CLUB }), None, cx);
    settle(cx);
    let owned = begin(
        "set_owned",
        json!({ "book_id": DUNE, "owned": false }),
        None,
        cx,
    );
    settle(cx);
    assert!(owned.borrow().is_none(), "it waits for its turn");
    // Meanwhile the reader takes Dune off the Owned list themselves.
    ws.lists.update(cx, |m, cx| {
        m.set_owned(BookId::new(DUNE), None, false, cx).detach();
    });
    settle(cx);
    decline(cx);
    assert_eq!(reply(&first, cx).unwrap_err().kind, ErrorKind::Declined);
    let e = reply(&owned, cx).expect_err("nothing left to ask");
    assert!(e.message.contains("changed"), "{}", e.message);
    assert!(!dialog_open(cx), "no question about what is already done");
    assert!(shown::take().is_empty());
}

/// A status change is decided again as it goes out: progress sent just
/// before already started the read that moving a Want to read book to
/// Currently reading would start, so the status sends nothing and no second
/// read starts.
#[gpui_kit::test]
fn a_status_after_progress_starts_no_second_read(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let progress = begin(
        "update_progress",
        json!({ "book_id": WANT, "page": 10 }),
        None,
        cx,
    );
    let status = begin(
        "set_status",
        json!({ "book_id": WANT, "status": "currently_reading" }),
        None,
        cx,
    );
    reply(&progress, cx).expect("the progress went through");
    let out = reply(&status, cx).expect("the status answered");
    assert_eq!(out.structured["changed"], false, "{}", out.text);
    let entry = entry(WANT, &ws, cx).unwrap();
    assert_eq!(entry.status, ReadingStatus::CurrentlyReading);
    let open = entry
        .reads
        .iter()
        .filter(|r| r.finished_at.is_none())
        .count();
    assert_eq!(open, 1, "one read, the one progress started");
    assert_eq!(entry.open_read().and_then(|r| r.progress_pages), Some(10));
}

/// A call that ends between the reader's yes and the write sends nothing.
#[gpui_kit::test]
fn nothing_is_sent_once_the_call_ended(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == "remove_from_library")
        .map(|(_, h)| *h)
        .unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let context = CallContext::starting(
        ClientInfo {
            name: "claude-code".into(),
            version: None,
        },
        cancelled.clone(),
        catalogue::tool("remove_from_library").unwrap(),
    );
    let Value::Object(args) = json!({ "book_id": DUNE }) else {
        unreachable!()
    };
    let task = cx.update(|_, cx| handler(args, context, cx));
    settle(cx);
    assert!(dialog_open(cx), "the reader is asked");
    press(cx, "tab");
    redraw(cx);
    press(cx, "enter");
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    drop(task);
    settle(cx);
    assert!(entry(DUNE, &ws, cx).is_some(), "nothing was sent");
    assert!(shown::take().is_empty(), "nothing to announce");
    // The reader said yes: they are told nothing changed.
    assert_eq!(
        shown::failures(),
        [(
            "Claude Code wants to remove “Dune” from your library".to_owned(),
            super::ENDED_AFTER_YES.to_owned()
        )]
    );
}

/// A write sent before its call ended that then fails is said in the
/// window, naming the assistant: nobody can tell the assistant any more.
#[gpui_kit::test]
fn a_write_that_fails_after_its_call_ended_says_so(cx: &mut TestAppContext) {
    // Every request takes a while; writes fail.
    let faults = hardcover_core::demo::Faults::parse("latency=150ms,500,writes").unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    let before = entry(HAIL_MARY, &ws, cx).unwrap().rating;
    let cancelled = Arc::new(AtomicBool::new(false));
    let slot = begin_ending(
        "set_rating",
        json!({ "book_id": HAIL_MARY, "rating": 2 }),
        None,
        cancelled.clone(),
        cx,
    );
    // The call ends while the write is on its way.
    let ending = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancelled.store(true, std::sync::atomic::Ordering::Release);
    });
    let e = reply(&slot, cx).expect_err("the write failed");
    ending.join().unwrap();
    assert_eq!(entry(HAIL_MARY, &ws, cx).unwrap().rating, before);
    let failures = shown::failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].0, "Claude Code couldn't save the rating");
    assert_eq!(failures[0].1, e.message);
    assert!(shown::take().is_empty(), "nothing to announce");

    // A failure within the call is the call's error only.
    let (_, message) = error(
        "set_rating",
        json!({ "book_id": HAIL_MARY, "rating": 2 }),
        cx,
    );
    assert!(!message.is_empty());
    assert!(shown::failures().is_empty(), "the assistant is told");
}

/// Offline, with no index saved, the list tools say the lists couldn't
/// load, rather than waiting out the call.
#[gpui_kit::test]
fn list_tools_fail_when_the_index_doesnt_load(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("offline,op=ListMemberships").unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    for (tool, args) in [
        (
            "add_to_list",
            json!({ "list_id": BOOK_CLUB, "book_id": HAIL_MARY }),
        ),
        (
            "remove_from_list",
            json!({ "list_id": BOOK_CLUB, "book_id": DUNE }),
        ),
        ("set_owned", json!({ "book_id": DUNE, "owned": false })),
    ] {
        let (_, message) = error(tool, args, cx);
        assert!(
            message.starts_with("Couldn't load your lists. "),
            "{tool}: {message}"
        );
    }
    assert!(shown::take().is_empty());
    assert!(!dialog_open(cx));
    let book = BookId::new(DUNE);
    assert!(
        ws.lists
            .read_with(cx, |m, _| m.rows_this_run(book).is_none())
    );
}

/// An index whose last fetch failed is asked for again, once per call, so
/// the list tools work again once Hardcover answers, without a Refresh:
/// with nothing saved, and beside the last launch's saved copy.
#[gpui_kit::test]
fn a_failed_index_is_asked_for_again(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    let offline = "Couldn't reach Hardcover.";
    ws.lists
        .update(cx, |m, _| m.fail_index_for_tests(None, offline));
    let out = answer(
        "add_to_list",
        json!({ "list_id": BOOK_CLUB, "book_id": HAIL_MARY }),
        cx,
    );
    assert_eq!(out.structured["changed"], true, "{}", out.text);
    shown::take();

    // The saved copy has nothing on any list; this run's does.
    let saved = || hardcover_core::ListMemberships {
        rows: Vec::new(),
        complete: true,
    };
    ws.lists
        .update(cx, |m, _| m.fail_index_for_tests(Some(saved()), offline));
    let out = answer(
        "remove_from_list",
        json!({ "list_id": BOOK_CLUB, "book_id": HAIL_MARY }),
        cx,
    );
    assert_eq!(out.structured["changed"], true, "{}", out.text);
    shown::take();

    ws.lists
        .update(cx, |m, _| m.fail_index_for_tests(Some(saved()), offline));
    let slot = start(
        "set_owned",
        json!({ "book_id": DUNE, "owned": false }),
        None,
        cx,
    );
    accept(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["changed"], true, "{}", out.text);
}

/// A fetch that a parallel write drops is asked for again: `update_goal`
/// beside `create_goal` waits for this run's goals instead of failing, and
/// `update_list` beside `create_list` for this run's lists.
#[gpui_kit::test]
fn a_fetch_dropped_by_a_write_is_asked_for_again(cx: &mut TestAppContext) {
    let (ws, cx) = workspace(cx);
    ws.goals.update(cx, |m, _| m.hydrate_for_tests(Vec::new()));
    let update = begin(
        "update_goal",
        json!({ "goal_id": 901, "target": 31 }),
        None,
        cx,
    );
    let create = begin("create_goal", json!({ "target": 7 }), None, cx);
    let out = reply(&update, cx).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(out.structured["goal"]["target"], 31, "{}", out.text);
    let out = reply(&create, cx).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(out.structured["goal"]["target"], 7, "{}", out.text);
    assert!(ws.goals.read_with(cx, |m, _| m.known_this_run()));

    let nothing = hardcover_core::ListMemberships {
        rows: Vec::new(),
        complete: true,
    };
    ws.lists
        .update(cx, |m, _| m.hydrate_for_tests(Vec::new(), nothing));
    let update = begin(
        "update_list",
        json!({ "list_id": BOOK_CLUB, "description": "Ours." }),
        None,
        cx,
    );
    let create = begin("create_list", json!({ "name": "Summer" }), None, cx);
    let out = reply(&update, cx).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        out.structured["list"]["description"], "Ours.",
        "{}",
        out.text
    );
    let out = reply(&create, cx).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(out.structured["list"]["name"], "Summer", "{}", out.text);
    assert!(ws.lists.read_with(cx, |m, _| m.lists_known_this_run()));
}

/// A goal a write made or changed this run is known from the write's own
/// result: changing it again needs no fetch of the goals. Any other goal
/// still waits for one.
#[gpui_kit::test]
fn a_goal_written_this_run_needs_no_fetch(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("500,op=Goals").unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    let out = answer("create_goal", json!({ "target": 7 }), cx);
    let goal = out.structured["goal"]["goal_id"].as_i64().unwrap();
    let out = answer("update_goal", json!({ "goal_id": goal, "target": 9 }), cx);
    assert_eq!(out.structured["goal"]["target"], 9, "{}", out.text);
    let (_, message) = error("update_goal", json!({ "goal_id": 901, "target": 31 }), cx);
    assert!(
        message.starts_with("Couldn't load your reading goals. "),
        "{message}"
    );
    assert!(ws.goals.read_with(cx, |m, _| !m.known_this_run()));
}

/// A list made this run is known from the write: changing it beside a
/// failed fetch of the lists works.
#[gpui_kit::test]
fn a_list_written_this_run_needs_no_fetch(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("500,op=Lists").unwrap();
    let (ws, cx) = workspace_with(hardcover_core::demo::client_with(&faults), cx);
    let out = answer("create_list", json!({ "name": "Rainy days" }), cx);
    let list = out.structured["list"]["list_id"].as_i64().unwrap();
    let out = answer(
        "update_list",
        json!({ "list_id": list, "description": "Cosy ones." }),
        cx,
    );
    assert_eq!(out.structured["list"]["description"], "Cosy ones.");
    let (_, message) = error(
        "update_list",
        json!({ "list_id": BOOK_CLUB, "description": "Ours." }),
        cx,
    );
    assert!(
        message.starts_with("Couldn't load your lists. "),
        "{message}"
    );
    assert!(ws.lists.read_with(cx, |m, _| !m.lists_known_this_run()));
}
