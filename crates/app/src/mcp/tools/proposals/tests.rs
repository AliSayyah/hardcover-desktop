//! Proposals against the demo, whose writes work in memory: the tools'
//! answers, the model's states and the job's outcomes, the batch's Undo,
//! and the review page in a window, driven with the keyboard.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AnyView, AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext,
};
use hardcover_core::mcp::catalogue;
use hardcover_core::mcp::link::{CallReply, ClientInfo, ErrorKind};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{BookId, LibraryEntry, ListId, Rating, ReadingStatus, SeriesId};
use serde_json::{Value, json};

use super::model::{EXPIRE_AFTER, Outcome, ProposalsModel, State};
use super::view::ProposalView;
use crate::catalog::navigation::Page;
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::mcp::tools::announce::shown;
use crate::mcp::tools::{CallContext, HANDLERS};
use crate::resource::Catalog;
use crate::series::follows::FollowsModel;
use crate::session::SessionScope;
use crate::ui::test_support::{press, redraw};

/// Dune: read, rated 5.
const DUNE: i64 = 312_460;
/// Project Hail Mary: being read.
const HAIL_MARY: i64 = 427_578;
/// On Want to read.
const WANT: i64 = 427_393;
/// Children of Dune: not in the library.
const CHILDREN: i64 = 427_314;
/// "Book club picks", unranked.
const BOOK_CLUB: i64 = 603;

struct Models {
    session: SessionScope,
    library: Entity<LibraryModel>,
    lists: Entity<ListsModel>,
    follows: Entity<FollowsModel>,
    proposals: Entity<ProposalsModel>,
    view: Entity<ProposalView>,
}

/// Signed in to the demo, every model loaded, the review page in a window.
fn setup(cx: &mut TestAppContext) -> (Models, &mut VisualTestContext) {
    setup_with(hardcover_core::demo::client(), cx)
}

/// [`setup`] on `client`.
fn setup_with(
    client: hardcover_core::Client,
    cx: &mut TestAppContext,
) -> (Models, &mut VisualTestContext) {
    shown::take();
    shown::failures();
    let session = SessionScope::for_tests(client, None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::kit::bind_keys(cx);
        cx.bind_keys(super::view::key_bindings());
        crate::preferences::init(Default::default(), None, cx);
        session.install(cx);
        Catalog::init(&session, cx);
    });
    let library = cx.new(|_| LibraryModel::new(session.clone()));
    let (lists, follows, proposals) = cx.update(|cx| {
        LibraryModel::install(&library, cx);
        (
            ListsModel::init(session.clone(), &library, cx),
            FollowsModel::init(session.clone(), &library, cx),
            ProposalsModel::init(session.clone(), &library, cx),
        )
    });
    library.update(cx, LibraryModel::start);
    lists.update(cx, ListsModel::load);
    follows.update(cx, FollowsModel::load);
    cx.run_until_parked();
    let view_slot: Rc<RefCell<Option<Entity<ProposalView>>>> = Rc::default();
    let (_, cx) = cx.add_window_view({
        let (proposals, library, slot) = (proposals.clone(), library.clone(), view_slot.clone());
        move |window, cx| {
            let view = cx.new(|cx| ProposalView::new(proposals.clone(), &library, window, cx));
            *slot.borrow_mut() = Some(view.clone());
            let view: AnyView = view.into();
            gpui_kit::base::Root::new(view, window, cx)
        }
    });
    cx.update(|window, _| window.activate_window());
    let view = view_slot.borrow().clone().unwrap();
    let models = Models {
        session,
        library,
        lists,
        follows,
        proposals,
        view,
    };
    (models, cx)
}

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        redraw(cx);
    }
}

type Slot = Rc<RefCell<Option<CallReply>>>;

fn begin(tool: &str, args: Value, cx: &mut VisualTestContext) -> Slot {
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, h)| *h)
        .unwrap();
    let context = CallContext::starting(
        ClientInfo {
            name: "claude-code".into(),
            version: None,
        },
        Arc::default(),
        catalogue::tool(tool).unwrap(),
    );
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

fn reply(slot: &Slot, cx: &mut VisualTestContext) -> CallReply {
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
    let slot = begin(tool, args, cx);
    settle(cx);
    let output = reply(&slot, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
    let schema = &catalogue::tool(tool).unwrap().output_schema;
    if let Err(e) = catalogue::conforms(schema, &output.structured) {
        panic!(
            "{tool}'s answer breaks its schema: {e}\n{:#}",
            output.structured
        );
    }
    output
}

fn entry(book: i64, m: &Models, cx: &mut VisualTestContext) -> Option<LibraryEntry> {
    m.library
        .read_with(cx, |l, _| l.entry_for_book(BookId::new(book)).cloned())
}

/// A series of the library's books that the reader doesn't follow.
fn unfollowed_series(m: &Models, cx: &mut VisualTestContext) -> SeriesId {
    let follows = m.follows.clone();
    m.library.read_with(cx, |l, cx| {
        l.entries()
            .iter()
            .flat_map(|e| &e.series)
            .filter_map(|s| s.id)
            .find(|id| !follows.read(cx).is_followed(*id))
            .unwrap()
    })
}

fn outcomes(m: &Models, id: &str, cx: &mut VisualTestContext) -> Vec<Outcome> {
    m.proposals.read_with(cx, |p, _| {
        p.get(id)
            .unwrap()
            .items
            .iter()
            .map(|i| i.outcome.clone())
            .collect()
    })
}

fn state(m: &Models, id: &str, cx: &mut VisualTestContext) -> State {
    m.proposals.read_with(cx, |p, _| p.get(id).unwrap().state)
}

fn propose(changes: Value, cx: &mut VisualTestContext) -> (String, ToolOutput) {
    let out = answer(
        "propose_changes",
        json!({ "title": "Import from Goodreads", "summary": "Your shelves there.", "changes": changes }),
        cx,
    );
    (
        out.structured["proposal_id"].as_str().unwrap().to_owned(),
        out,
    )
}

#[gpui_kit::test]
fn a_bad_change_refuses_the_proposal(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let slot = begin(
        "propose_changes",
        json!({ "title": "T", "changes": [
            { "change": "set_rating", "book_id": DUNE, "rating": 4 },
            { "change": "delete_read", "book_id": DUNE, "read_id": 1 },
        ]}),
        cx,
    );
    settle(cx);
    let e = reply(&slot, cx).expect_err("refused");
    assert_eq!(e.kind, ErrorKind::InvalidArguments);
    assert!(
        e.message.starts_with("changes[1] (delete_read)"),
        "{}",
        e.message
    );
    assert!(m.proposals.read_with(cx, |p, _| p.get("p1").is_none()));
}

#[gpui_kit::test]
fn a_proposal_is_reviewed_applied_and_undone_as_one(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let series = unfollowed_series(&m, cx);
    let (id, out) = propose(
        json!([
            { "change": "add_to_library", "book_id": CHILDREN, "status": "read", "date": "2024-03-03", "reason": "Read on Goodreads" },
            { "change": "set_rating", "book_id": CHILDREN, "rating": 4 },
            { "change": "set_rating", "book_id": DUNE, "rating": 5 },
            { "change": "set_status", "book_id": WANT, "status": "paused" },
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 3 },
            { "change": "add_to_list", "book_id": WANT, "list_id": BOOK_CLUB },
            { "change": "follow_series", "series_id": series.get() },
            { "change": "set_read_dates", "book_id": DUNE, "read_id": 999_999, "finished": "2020-01-01" },
        ]),
        cx,
    );
    assert_eq!(out.structured["state"], "awaiting_review");
    assert_eq!(out.structured["counts"]["total"], 8);
    assert_eq!(
        out.structured["counts"]["already_done"], 1,
        "Dune is rated 5"
    );
    assert_eq!(
        shown::take().pop().unwrap().0,
        "Claude Code proposes 8 changes"
    );
    assert!(
        entry(CHILDREN, &m, cx).is_none(),
        "nothing changes until applied"
    );

    // The reader unchecks Hail Mary's rating, then applies.
    m.proposals.update(cx, |p, cx| {
        p.set_approved(&id, 4, false, cx);
        p.apply(&id, cx);
    });
    settle(cx);
    settle(cx);
    assert_eq!(state(&m, &id, cx), State::Done);
    let got = outcomes(&m, &id, cx);
    assert_eq!(got[0], Outcome::Applied);
    assert_eq!(got[1], Outcome::Applied);
    assert_eq!(got[2], Outcome::Already);
    assert_eq!(got[3], Outcome::Applied);
    assert_eq!(got[4], Outcome::Skipped);
    assert_eq!(got[5], Outcome::Applied);
    assert_eq!(got[6], Outcome::Applied);
    assert!(matches!(got[7], Outcome::Failed(_)), "{:?}", got[7]);

    let children = entry(CHILDREN, &m, cx).expect("added");
    assert_eq!(children.status, ReadingStatus::Read);
    assert_eq!(children.rating, Rating::new(4.0));
    assert_eq!(children.reads.len(), 1, "one read, on the day given");
    assert_eq!(
        children.reads[0].finished_at,
        Some("2024-03-03".parse().unwrap())
    );
    assert_eq!(entry(WANT, &m, cx).unwrap().status, ReadingStatus::Paused);
    assert_eq!(entry(HAIL_MARY, &m, cx).unwrap().rating, None, "skipped");
    assert_eq!(
        m.lists.read_with(cx, |l, _| l
            .is_on(ListId::new(BOOK_CLUB), BookId::new(WANT))),
        Some(true)
    );
    assert!(m.follows.read_with(cx, |f, _| f.is_followed(series)));

    let status = answer("proposal_status", json!({ "proposal_id": id }), cx);
    assert_eq!(status.structured["state"], "done");
    assert_eq!(status.structured["counts"]["applied"], 5);
    assert_eq!(status.structured["counts"]["failed"], 1);
    assert_eq!(status.structured["counts"]["skipped_by_reader"], 1);
    assert_eq!(status.structured["counts"]["already_done"], 1);
    assert_eq!(status.structured["changes"][7]["outcome"], "failed");
    assert!(status.structured["changes"][7]["error"].is_string());

    // One notification for the batch, with Undo taking back all of it.
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Applied 5 of 6 changes from Claude Code");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    settle(cx);
    assert!(
        entry(CHILDREN, &m, cx).is_none(),
        "the book added is removed"
    );
    assert_eq!(
        entry(WANT, &m, cx).unwrap().status,
        ReadingStatus::WantToRead
    );
    assert_eq!(
        m.lists.read_with(cx, |l, _| l
            .is_on(ListId::new(BOOK_CLUB), BookId::new(WANT))),
        Some(false)
    );
    assert!(!m.follows.read_with(cx, |f, _| f.is_followed(series)));
    assert_eq!(
        shown::take().pop().unwrap().0,
        "Took back 5 changes from Claude Code"
    );
}

#[gpui_kit::test]
fn what_undo_cant_take_back_is_named(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([
            { "change": "add_past_read", "book_id": DUNE, "started": "2001-01-02", "finished": "2001-02-03" },
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 },
        ]),
        cx,
    );
    shown::take();
    m.proposals.update(cx, |p, cx| p.apply(&id, cx));
    settle(cx);
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Applied 2 changes from Claude Code");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &m, cx).unwrap().rating, None);
    let (title, message) = shown::failures().pop().unwrap();
    assert_eq!(title, "Took back 1 change from Claude Code");
    assert_eq!(message, "Couldn't take back: added a past read of “Dune”.");
}

#[gpui_kit::test]
fn a_failed_change_can_be_tried_again(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    // The rating needs the book, whose add the reader leaves out.
    let (id, _) = propose(
        json!([
            { "change": "add_to_library", "book_id": CHILDREN },
            { "change": "set_rating", "book_id": CHILDREN, "rating": 3 },
        ]),
        cx,
    );
    m.proposals.update(cx, |p, cx| {
        p.set_approved(&id, 0, false, cx);
        p.apply(&id, cx);
    });
    settle(cx);
    let got = outcomes(&m, &id, cx);
    assert_eq!(got[0], Outcome::Skipped);
    let Outcome::Failed(why) = &got[1] else {
        panic!("{:?}", got[1]);
    };
    assert!(why.contains("Not in your library"), "{why}");
    assert!(shown::failures().is_empty(), "nothing was sent");

    // The reader adds the book themselves, then tries again.
    let library = m.library.clone();
    cx.update(|window, cx| {
        let write =
            crate::library::writes::add_write(BookId::new(CHILDREN), ReadingStatus::WantToRead);
        drop(library.update(cx, |l, cx| l.write(write, window, cx)));
    });
    settle(cx);
    m.proposals.update(cx, |p, cx| p.retry_failed(&id, cx));
    settle(cx);
    assert_eq!(outcomes(&m, &id, cx)[1], Outcome::Applied);
    assert_eq!(state(&m, &id, cx), State::Done);
    assert_eq!(entry(CHILDREN, &m, cx).unwrap().rating, Rating::new(3.0));
}

#[gpui_kit::test]
fn a_proposal_can_be_discarded_or_expire(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let changes = json!([{ "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 }]);
    let (discarded, _) = propose(changes.clone(), cx);
    m.proposals.update(cx, |p, cx| p.discard(&discarded, cx));
    assert_eq!(state(&m, &discarded, cx), State::Discarded);
    m.proposals.update(cx, |p, cx| p.apply(&discarded, cx));
    settle(cx);
    assert_eq!(
        entry(HAIL_MARY, &m, cx).unwrap().rating,
        None,
        "nothing applied"
    );

    let (expiring, _) = propose(changes, cx);
    cx.executor()
        .advance_clock(EXPIRE_AFTER + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(state(&m, &expiring, cx), State::Expired);
    let status = answer("proposal_status", json!({ "proposal_id": expiring }), cx);
    assert_eq!(status.structured["state"], "expired");
}

#[gpui_kit::test]
fn a_session_that_ends_stops_the_job(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 },
            // Can't be made: counted as failed before the job starts.
            { "change": "set_read_dates", "book_id": DUNE, "read_id": 999_999, "finished": "2020-01-01" },
        ]),
        cx,
    );
    shown::take();
    m.session.end();
    m.proposals.update(cx, |p, cx| p.apply(&id, cx));
    settle(cx);
    assert_eq!(outcomes(&m, &id, cx)[0], Outcome::Pending, "nothing sent");
    assert_eq!(entry(HAIL_MARY, &m, cx).unwrap().rating, None);
    assert!(
        shown::take().is_empty() && shown::failures().is_empty(),
        "no “Applied 0 of 2” with an Undo nobody can use after signing out"
    );
}

#[gpui_kit::test]
fn status_waits_for_a_change_and_pages(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([{ "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 }]),
        cx,
    );
    let slot = begin(
        "proposal_status",
        json!({ "proposal_id": id, "wait_seconds": 30 }),
        cx,
    );
    settle(cx);
    assert!(slot.borrow().is_none(), "waits while nothing moves");
    m.proposals
        .update(cx, |p, cx| p.set_approved(&id, 0, false, cx));
    settle(cx);
    let out = reply(&slot, cx).unwrap();
    assert_eq!(out.structured["counts"]["approved"], 0);

    let e = reply(
        &begin("proposal_status", json!({ "proposal_id": "p0-0" }), cx),
        cx,
    )
    .expect_err("unknown");
    assert!(e.message.contains("no proposal"), "{}", e.message);

    let many: Vec<Value> = (0..150)
        .map(|i| json!({ "change": "follow_series", "series_id": 9_000 + i }))
        .collect();
    let (big, _) = propose(Value::Array(many), cx);
    let first = answer("proposal_status", json!({ "proposal_id": big }), cx);
    assert_eq!(first.structured["changes"].as_array().unwrap().len(), 100);
    let cursor = first.structured["next_cursor"].as_str().unwrap();
    let next = answer(
        "proposal_status",
        json!({ "proposal_id": big, "cursor": cursor }),
        cx,
    );
    assert_eq!(next.structured["changes"].as_array().unwrap().len(), 50);
    assert_eq!(next.structured["changes"][0]["index"], 100);
    assert!(next.structured.get("next_cursor").is_none());
}

#[gpui_kit::test]
fn the_page_is_reviewed_with_the_keyboard(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 },
            { "change": "set_rating", "book_id": DUNE, "rating": 5 },
            { "change": "set_status", "book_id": WANT, "status": "paused" },
        ]),
        cx,
    );
    let view = m.view.clone();
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.show(id.clone().into(), window, cx);
            v.focus(window, cx);
        });
    });
    redraw(cx);
    // Space unchecks the first change; Down passes Dune's (already so).
    press(cx, "space");
    redraw(cx);
    let approved = |cx: &mut VisualTestContext| {
        m.proposals.read_with(cx, |p, _| {
            p.get(&id)
                .unwrap()
                .items
                .iter()
                .map(|i| i.approved)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(approved(cx), [false, true, true]);
    press(cx, "down");
    press(cx, "down");
    redraw(cx);
    press(cx, "enter");
    redraw(cx);
    assert_eq!(approved(cx), [false, true, false]);
    press(cx, "enter");
    redraw(cx);
    assert_eq!(approved(cx), [false, true, true]);
    // Back up the Tab order to Apply, past Select none and Select all.
    for _ in 0..3 {
        cx.update(gpui_kit::Window::focus_prev);
    }
    redraw(cx);
    press(cx, "enter");
    settle(cx);
    assert_eq!(state(&m, &id, cx), State::Done);
    assert_eq!(entry(WANT, &m, cx).unwrap().status, ReadingStatus::Paused);
    assert_eq!(entry(HAIL_MARY, &m, cx).unwrap().rating, None);
    let _ = view.read_with(cx, |v, cx| v.focus_handle(cx));
    let _ = Page::Proposal(id.into());
}

/// The kit's list measures one header and one row for all: every kind of
/// row must draw at that height.
#[gpui_kit::test]
fn every_row_and_header_is_one_height(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let series = unfollowed_series(&m, cx);
    let (id, _) = propose(
        json!([
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 2, "reason": "A long reason that goes on and on so that it would wrap if it could, which it must not do" },
            { "change": "set_rating", "book_id": DUNE, "rating": 5 },
            { "change": "set_status", "book_id": WANT, "status": "read" },
            { "change": "set_rating", "book_id": CHILDREN, "rating": 2 },
            { "change": "follow_series", "series_id": series.get() },
            { "change": "add_past_read", "book_id": HAIL_MARY, "finished": "2001-02-03" },
        ]),
        cx,
    );
    let view = m.view.clone();
    cx.update(|window, cx| view.update(cx, |v, cx| v.show(id.clone().into(), window, cx)));
    redraw(cx);
    let height = |cx: &mut VisualTestContext, name: String| {
        cx.debug_bounds(Box::leak(name.into_boxed_str()))
            .unwrap_or_else(|| panic!("drawn"))
            .size
            .height
    };
    let heads: Vec<_> = (0..5)
        .map(|i| height(cx, format!("proposal-head-{i}")))
        .collect();
    let rows: Vec<_> = (0..6)
        .map(|i| height(cx, format!("proposal-row-{i}")))
        .collect();
    assert_eq!(heads.len(), 5);
    assert_eq!(rows.len(), 6);
    assert!(heads.iter().all(|h| *h == heads[0]), "{heads:?}");
    assert!(rows.iter().all(|h| *h == rows[0]), "{rows:?}");
}

/// A book added and then moved to Read: the move's question is worked out
/// from the add, so it goes without Try again.
#[gpui_kit::test]
fn a_book_added_then_finished_goes_in_one_apply(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([
            { "change": "add_to_library", "book_id": CHILDREN },
            { "change": "set_status", "book_id": CHILDREN, "status": "read", "date": "2024-03-03" },
            { "change": "add_past_read", "book_id": CHILDREN, "finished": "2020-05-01" },
        ]),
        cx,
    );
    m.proposals.update(cx, |p, cx| p.apply(&id, cx));
    settle(cx);
    assert_eq!(
        outcomes(&m, &id, cx),
        [Outcome::Applied, Outcome::Applied, Outcome::Applied]
    );
    let children = entry(CHILDREN, &m, cx).unwrap();
    assert_eq!(children.status, ReadingStatus::Read);
    assert_eq!(children.reads.len(), 2);

    // Undo removes the book, which takes back its read and its past read:
    // nothing is left that it couldn't.
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Applied 3 changes from Claude Code");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert!(entry(CHILDREN, &m, cx).is_none());
    assert!(shown::failures().is_empty(), "{:?}", shown::failures());
    assert_eq!(
        shown::take().pop().unwrap().0,
        "Took back 3 changes from Claude Code"
    );
}

/// A book put in the library on the website since the last sync: the add
/// comes back as the reader's own entry, its status overwritten, which is
/// a move the batch's Undo never takes back by removing the book.
#[gpui_kit::test]
fn an_add_of_a_book_hardcover_already_had_is_never_undone_by_removing_it(cx: &mut TestAppContext) {
    let client = hardcover_core::demo::client();
    let (m, cx) = setup_with(client.clone(), cx);
    let there = client
        .add_to_library(BookId::new(CHILDREN), ReadingStatus::WantToRead)
        .unwrap();
    client
        .set_rating(
            there.user_book_id,
            Rating::new(4.0),
            ReadingStatus::WantToRead,
        )
        .unwrap();
    assert!(
        entry(CHILDREN, &m, cx).is_none(),
        "the app hasn't synced it"
    );
    let (id, _) = propose(
        json!([
            { "change": "add_to_library", "book_id": CHILDREN, "status": "read", "date": "2024-03-03" },
            { "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 },
        ]),
        cx,
    );
    m.proposals.update(cx, |p, cx| p.apply(&id, cx));
    settle(cx);
    assert_eq!(outcomes(&m, &id, cx), [Outcome::Applied, Outcome::Applied]);
    let children = entry(CHILDREN, &m, cx).unwrap();
    assert_eq!(children.status, ReadingStatus::Read);
    assert_eq!(children.rating, Rating::new(4.0));
    let (_, undo) = shown::take().pop().unwrap();
    cx.update(|window, cx| undo.unwrap().run(window, cx));
    settle(cx);
    // The rating is taken back; the book stays, with the reader's rating,
    // and the end names it as a move Undo couldn't take back.
    assert!(entry(HAIL_MARY, &m, cx).unwrap().rating != Rating::new(2.0));
    let kept = entry(CHILDREN, &m, cx).expect("the reader's entry stays");
    assert_eq!(kept.rating, Rating::new(4.0));
    let failures = shown::failures();
    assert!(
        failures
            .iter()
            .any(|(_, message)| message.contains("Children of Dune")),
        "{failures:?}"
    );
}

#[gpui_kit::test]
fn discarding_asks_first(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (id, _) = propose(
        json!([{ "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 }]),
        cx,
    );
    let view = m.view.clone();
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.show(id.clone().into(), window, cx);
            v.focus(window, cx);
        });
    });
    redraw(cx);
    // Back from the rows past Select none, Select all and Apply.
    for _ in 0..4 {
        cx.update(gpui_kit::Window::focus_prev);
    }
    redraw(cx);
    press(cx, "enter");
    settle(cx);
    assert!(cx.update(|window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.has_active_dialog(cx)
    }));
    assert_eq!(state(&m, &id, cx), State::AwaitingReview, "not yet");
    press(cx, "tab");
    redraw(cx);
    press(cx, "enter");
    settle(cx);
    assert_eq!(state(&m, &id, cx), State::Discarded);
}

/// Two jobs rating the same book: the second waits for the first, and its
/// Undo puts back the first's rating, the one it replaced, not the one the
/// book had when it was applied.
#[gpui_kit::test]
fn undo_puts_back_what_the_change_replaced_as_it_went_out(cx: &mut TestAppContext) {
    let (m, cx) = setup(cx);
    let (first, _) = propose(
        json!([{ "change": "set_rating", "book_id": HAIL_MARY, "rating": 2 }]),
        cx,
    );
    let (second, _) = propose(
        json!([{ "change": "set_rating", "book_id": HAIL_MARY, "rating": 4 }]),
        cx,
    );
    shown::take();
    m.proposals.update(cx, |p, cx| {
        p.apply(&first, cx);
        p.apply(&second, cx);
    });
    settle(cx);
    settle(cx);
    assert_eq!(entry(HAIL_MARY, &m, cx).unwrap().rating, Rating::new(4.0));
    let (text, undo) = shown::take().pop().unwrap();
    assert_eq!(text, "Applied 1 change from Claude Code");
    let undo = undo.unwrap();
    cx.update(|window, cx| undo.run(window, cx));
    settle(cx);
    assert_eq!(
        entry(HAIL_MARY, &m, cx).unwrap().rating,
        Rating::new(2.0),
        "the first job's rating, which the second replaced"
    );
}
