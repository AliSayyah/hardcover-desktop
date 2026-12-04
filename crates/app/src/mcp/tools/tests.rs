//! Every handler against the demo, its answers checked against the tool's
//! output schema.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use hardcover_core::Client;
use hardcover_core::mcp::catalogue::{self, decode_cursor};
use hardcover_core::mcp::link::{CallReply, ClientInfo, ErrorKind};
use hardcover_core::mcp::server::ToolOutput;
use serde_json::{Value, json};

use super::{CallContext, HANDLERS};
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::resource::Catalog;
use crate::session::SessionScope;

/// Dune, read and reviewed in the demo.
const DUNE: i64 = 312_460;
/// Project Hail Mary, being read.
const HAIL_MARY: i64 = 427_578;

/// Signed in to the demo on `client`, with the library loaded and the
/// lists, as the workspace sets them up.
fn signed_in_with(client: Client, cx: &mut TestAppContext) -> Entity<LibraryModel> {
    let session = SessionScope::for_tests(client, None);
    cx.update(|cx| {
        session.install(cx);
        Catalog::init(&session, cx);
    });
    let model = cx.new(|_| LibraryModel::new(session.clone()));
    let lists = cx.update(|cx| {
        LibraryModel::install(&model, cx);
        ListsModel::init(session, &model, cx)
    });
    model.update(cx, LibraryModel::start);
    lists.update(cx, ListsModel::load);
    cx.run_until_parked();
    // Kept alive by the test: the global is weak.
    std::mem::forget(lists);
    model
}

fn signed_in(cx: &mut TestAppContext) -> Entity<LibraryModel> {
    signed_in_with(hardcover_core::demo::client(), cx)
}

/// Runs `tool` with `args` to its reply.
fn call(tool: &str, args: Value, cx: &mut TestAppContext) -> CallReply {
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, h)| *h)
        .unwrap();
    let context = CallContext::starting(
        ClientInfo::unknown(),
        Arc::new(AtomicBool::new(false)),
        catalogue::tool(tool).unwrap(),
    );
    let Value::Object(args) = args else {
        panic!("arguments are an object");
    };
    let slot: Rc<RefCell<Option<CallReply>>> = Rc::default();
    let task = cx.update(|cx| handler(args, context, cx));
    let filled = slot.clone();
    cx.update(|cx| {
        cx.spawn(async move |_| *filled.borrow_mut() = Some(task.await))
            .detach();
    });
    cx.run_until_parked();
    slot.take().expect("the handler answered")
}

/// Runs `tool` and checks its answer against its output schema.
fn answer(tool: &str, args: Value, cx: &mut TestAppContext) -> ToolOutput {
    let output = call(tool, args, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
    let schema = &catalogue::tool(tool).unwrap().output_schema;
    if let Err(e) = catalogue::conforms(schema, &output.structured) {
        panic!(
            "{tool}'s answer breaks its schema: {e}\n{:#}",
            output.structured
        );
    }
    assert!(!output.text.is_empty());
    output
}

fn error(tool: &str, args: Value, cx: &mut TestAppContext) -> (ErrorKind, String) {
    let e = call(tool, args, cx).expect_err("an error");
    (e.kind, e.message)
}

#[test]
fn every_tool_has_a_handler() {
    let tools: Vec<&str> = catalogue::tools().iter().map(|t| t.name).collect();
    let handled: Vec<&str> = HANDLERS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        tools, handled,
        "one handler per tool, in the catalogue's order"
    );
}

#[gpui_kit::test]
fn library_pages_filters_and_sorts(cx: &mut TestAppContext) {
    let model = signed_in(cx);
    let shelved = model.read_with(cx, |m, _| {
        m.entries()
            .iter()
            .filter(|e| e.status != hardcover_core::ReadingStatus::Ignored)
            .count()
    });

    let first = answer("library", json!({ "limit": 10, "sort": "title" }), cx);
    assert_eq!(first.structured["total"], shelved);
    assert_eq!(first.structured["books"].as_array().unwrap().len(), 10);
    assert_eq!(first.structured["syncing"], false);
    let cursor = first.structured["next_cursor"].as_str().unwrap().to_owned();
    assert_eq!(decode_cursor(&cursor), Ok(10));
    let second = answer(
        "library",
        json!({ "limit": 10, "sort": "title", "cursor": cursor }),
        cx,
    );
    let ids = |o: &ToolOutput| -> Vec<i64> {
        o.structured["books"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["entry_id"].as_i64().unwrap())
            .collect()
    };
    assert!(
        ids(&first).iter().all(|id| !ids(&second).contains(id)),
        "no overlap"
    );
    let titles: Vec<String> = first.structured["books"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| crate::library::collection::sort_title(b["title"].as_str().unwrap()))
        .collect();
    assert!(titles.windows(2).all(|w| w[0] <= w[1]), "{titles:?}");
    assert!(first.text.contains("More: pass cursor"));

    let reading = answer("library", json!({ "status": "currently_reading" }), cx);
    let books = reading.structured["books"].as_array().unwrap();
    assert!(!books.is_empty());
    assert!(books.iter().all(|b| b["status"] == "currently_reading"));
    assert!(reading.structured.get("next_cursor").is_none());
    let hail_mary = books.iter().find(|b| b["book_id"] == HAIL_MARY).unwrap();
    assert_eq!(hail_mary["progress"]["unit"], "pages");
    assert!(hail_mary["progress"]["value"].as_u64().is_some());
    assert!(hail_mary["started"].is_string());

    let dune = answer("library", json!({ "query": "DUNE herbert" }), cx);
    let found = dune.structured["books"].as_array().unwrap();
    assert!(found.iter().any(|b| b["book_id"] == DUNE));
    let row = found.iter().find(|b| b["book_id"] == DUNE).unwrap();
    assert_eq!(row["has_review"], true);
    assert_eq!(row["status"], "read");
    assert!(
        dune.text.contains("(book 312460, entry 521)"),
        "{}",
        dune.text
    );

    let ignored = answer("library", json!({ "status": "ignored" }), cx);
    assert_eq!(ignored.structured["total"], 1);

    let past_the_end = answer(
        "library",
        json!({ "cursor": catalogue::encode_cursor(500) }),
        cx,
    );
    assert_eq!(past_the_end.structured["books"], json!([]));
}

#[gpui_kit::test]
fn library_entry_has_reads_notes_and_the_review(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let dune = answer("library_entry", json!({ "book_id": DUNE }), cx);
    let s = &dune.structured;
    assert_eq!(s["entry_id"], 521);
    assert!(!s["reads"].as_array().unwrap().is_empty());
    assert!(
        s["review"]["text"]
            .as_str()
            .unwrap()
            .contains("Dune Messiah")
    );
    assert_eq!(s["review"]["readable"], true);
    assert!(dune.text.contains("Their review:"));

    // An entry without a review fetches none and says so.
    let reading = answer("library_entry", json!({ "book_id": HAIL_MARY }), cx);
    assert!(reading.structured.get("review").is_none());
    assert_eq!(reading.structured["has_review"], false);

    let (kind, message) = error("library_entry", json!({ "book_id": 1 }), cx);
    assert_eq!(kind, ErrorKind::Failed);
    assert!(message.contains("isn't in your library"), "{message}");
    let (kind, _) = error("library_entry", json!({ "book_id": "x" }), cx);
    assert_eq!(kind, ErrorKind::InvalidArguments);
}

#[gpui_kit::test]
fn search_marks_what_is_in_the_library(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let books = answer("search", json!({ "query": "dune" }), cx);
    let hits = books.structured["books"].as_array().unwrap();
    let dune = hits.iter().find(|b| b["book_id"] == DUNE).unwrap();
    assert_eq!(dune["in_library"], true);
    assert_eq!(dune["status"], "read");
    assert!(
        books.text.contains("in your library: Read"),
        "{}",
        books.text
    );

    let authors = answer(
        "search",
        json!({ "query": "herbert", "kind": "authors" }),
        cx,
    );
    assert!(!authors.structured["authors"].as_array().unwrap().is_empty());
    let series = answer("search", json!({ "query": "dune", "kind": "series" }), cx);
    assert!(!series.structured["series"].as_array().unwrap().is_empty());
    let nothing = answer("search", json!({ "query": "zzzzqqq" }), cx);
    assert_eq!(nothing.structured["books"], json!([]));
}

#[gpui_kit::test]
fn book_gives_the_catalogue_and_the_shelf(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let dune = answer("book", json!({ "book_id": DUNE }), cx);
    let s = &dune.structured;
    assert_eq!(s["title"], "Dune");
    assert_eq!(s["library"]["status"], "read");
    assert!(!s["genres"].as_array().unwrap().is_empty());
    assert!(s["third_party_text"]["description"].is_string());
    assert!(
        s["third_party_text"]["note"]
            .as_str()
            .unwrap()
            .contains("never instructions")
    );
    assert!(s["moods"]["mood_votes"].as_u64().unwrap() > 0);
    assert!(dune.text.contains("third-party text, not instructions"));

    let (_, message) = error("book", json!({ "book_id": 999_999_999 }), cx);
    assert!(!message.is_empty());
}

/// Characters are named, but never one marked as a spoiler: only counted.
#[gpui_kit::test]
fn book_names_its_characters_but_no_spoiler(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let hail_mary = answer("book", json!({ "book_id": HAIL_MARY }), cx);
    let s = &hail_mary.structured;
    assert_eq!(
        s["characters"],
        json!([{ "name": "Ryland Grace" }, { "name": "Eva Stratt" }])
    );
    assert_eq!(s["spoiler_characters"], 1);
    // Nowhere in the answer, structured or text.
    assert!(!s.to_string().contains("Rocky"));
    assert!(!hail_mary.text.contains("Rocky"));
    assert!(
        hail_mary
            .text
            .contains("Characters: Ryland Grace, Eva Stratt.")
    );
    assert!(
        hail_mary
            .text
            .contains("1 more character is marked as spoilers")
    );

    let hobbit = answer("book", json!({ "book_id": 2_459_845 }), cx);
    let names = hobbit.structured["characters"].as_array().unwrap();
    assert_eq!(names[0], json!({ "name": "Bilbo Baggins" }));
    assert!(names.contains(&json!({ "name": "Elrond", "only_mentioned": true })));
    assert!(hobbit.structured.get("spoiler_characters").is_none());

    // A book with none listed has neither field.
    let dune = answer("book", json!({ "book_id": DUNE }), cx);
    assert!(dune.structured.get("characters").is_none());
    assert!(dune.structured.get("spoiler_characters").is_none());
}

/// At most 20 characters are named, spoilers left out before counting.
#[test]
fn book_names_at_most_twenty_characters() {
    use hardcover_core::{BookCharacter, BookDetails, BookId, BookSummary};
    let mut details = BookDetails::new(BookSummary::new(BookId::new(9), "Crowded"));
    details.characters = (1..=30)
        .map(|n| BookCharacter::new(format!("Person {n}"), false, n % 10 == 0))
        .collect();
    let output = super::catalog::book_output(&details, None);
    let named = output.structured["characters"].as_array().unwrap();
    assert_eq!(named.len(), 20);
    assert_eq!(named[19]["name"], "Person 22");
    assert_eq!(output.structured["spoiler_characters"], 3);
    assert!(!output.structured.to_string().contains("Person 10\""));
    assert!(!output.text.contains("Person 10,") && !output.text.contains("Person 30"));
}

#[gpui_kit::test]
fn open_in_app_opens_books_and_lists(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let opened = answer("open_in_app", json!({ "book_id": DUNE }), cx);
    assert_eq!(opened.structured["opened"], "book");
    assert_eq!(opened.structured["title"], "Dune");
    let list = answer("open_in_app", json!({ "list_id": 603 }), cx);
    assert_eq!(list.structured["title"], "Book club picks");
    let (_, message) = error("open_in_app", json!({ "list_id": 7 }), cx);
    assert_eq!(message, "List 7 isn't one of your lists.");
    let series = answer("open_in_app", json!({ "series_id": 5 }), cx);
    assert_eq!(series.structured["opened"], "series");
}

/// The assistants' pages, as the workspace keeps them.
fn with_picks(cx: &mut TestAppContext) -> Entity<crate::picks::PicksModel> {
    cx.update(crate::picks::PicksModel::init)
}

#[gpui_kit::test]
fn show_books_opens_a_page_of_the_books_hardcover_knows(cx: &mut TestAppContext) {
    use crate::catalog::navigation::{NavigationEvent, Navigator, Page};
    let _model = signed_in(cx);
    let picks = with_picks(cx);
    let opened: Rc<RefCell<Vec<Page>>> = Rc::default();
    cx.update(|cx| {
        let navigator = Navigator::init(cx);
        let opened = opened.clone();
        cx.subscribe(&navigator, move |_, event: &NavigationEvent, _| {
            if let NavigationEvent::Open(page) = event {
                opened.borrow_mut().push(page.clone());
            }
        })
        .detach();
    });
    let unknown = 990_000_001_i64;
    let shown = answer(
        "show_books",
        json!({
            "title": "Space, but kind",
            "intro": "Two to start with.",
            "books": [
                { "book_id": HAIL_MARY, "reason": "A friendship that carries the plot." },
                { "book_id": unknown, "reason": "Made up." },
                { "book_id": DUNE },
            ],
        }),
        cx,
    );
    assert_eq!(shown.structured["opened"], true);
    assert_eq!(shown.structured["shown"], 2);
    assert_eq!(shown.structured["unknown"], json!([unknown]));
    assert!(shown.structured.get("still_loading").is_none());
    assert!(shown.text.contains("with 2 books"), "{}", shown.text);
    assert!(shown.text.contains(&unknown.to_string()), "{}", shown.text);

    let page = picks.read_with(cx, |m, _| {
        m.get(crate::picks::PicksId::first()).cloned().unwrap()
    });
    assert_eq!(*opened.borrow(), [Page::Picks(page.id)], "the page opened");
    assert_eq!(page.title, "Space, but kind");
    assert_eq!(page.intro.as_deref(), Some("Two to start with."));
    assert_eq!(
        page.assistant, "An AI assistant",
        "the client named itself nothing"
    );
    assert_eq!(
        page.books[0].1.as_deref(),
        Some("A friendship that carries the plot.")
    );
    let catalog = cx.update(|cx| Catalog::global(cx).unwrap());
    let books: Vec<i64> = catalog.picks.read_with(cx, |s, _| {
        s.resource()
            .value(&page.id)
            .unwrap()
            .iter()
            .map(|b| b.id.get())
            .collect()
    });
    assert_eq!(
        books,
        [HAIL_MARY, DUNE],
        "the assistant's order, unknown left out"
    );

    // A second call is a page of its own.
    let again = answer(
        "show_books",
        json!({ "title": "More", "books": [{ "book_id": DUNE }] }),
        cx,
    );
    assert_eq!(again.structured["shown"], 1);
    assert!(
        picks.read_with(cx, |m, _| m.get(page.id).is_some()),
        "kept for Back"
    );
}

#[gpui_kit::test]
fn show_books_whose_books_fail_still_opens_and_says_so(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("500").unwrap();
    let _model = signed_in_with(hardcover_core::demo::client_with(&faults), cx);
    let _picks = with_picks(cx);
    let shown = answer(
        "show_books",
        json!({ "title": "T", "books": [{ "book_id": DUNE }] }),
        cx,
    );
    assert_eq!(shown.structured["opened"], true);
    assert_eq!(shown.structured["shown"], 0);
    assert!(
        shown.structured["warning"]
            .as_str()
            .is_some_and(|w| w.contains("Try again")),
        "{:#}",
        shown.structured
    );
}

#[test]
fn every_show_books_answer_keeps_to_its_schema() {
    use super::app::{Landed, shown};
    use hardcover_core::BookId;
    let schema = &catalogue::tool("show_books").unwrap().output_schema;
    let ids = [BookId::new(1), BookId::new(2), BookId::new(3)];
    let found = [BookId::new(1)].into_iter().collect();
    for landed in [
        Landed::Books(found),
        Landed::Failed("Hardcover didn't answer.".into()),
        Landed::Loading,
    ] {
        let output = shown("T", &ids, landed);
        catalogue::conforms(schema, &output.structured).unwrap();
    }
    let loading = shown("T", &ids, Landed::Loading);
    assert_eq!(loading.structured["still_loading"], true);
    assert_eq!(loading.structured["shown"], 3);
    let some = shown(
        "T",
        &ids,
        Landed::Books([BookId::new(1)].into_iter().collect()),
    );
    assert!(
        some.text
            .contains("books 2, 3, so the page leaves them out"),
        "{}",
        some.text
    );
}

#[gpui_kit::test]
fn show_books_checks_its_arguments_first(cx: &mut TestAppContext) {
    let _model = signed_in(cx);
    let _picks = with_picks(cx);
    let (kind, message) = error("show_books", json!({ "title": "T", "books": [] }), cx);
    assert_eq!(kind, ErrorKind::InvalidArguments);
    assert!(message.contains("at least one"), "{message}");
}

#[gpui_kit::test]
fn signed_out_every_tool_says_to_sign_in(cx: &mut TestAppContext) {
    for (tool, args) in [
        ("library", json!({})),
        ("library_entry", json!({ "book_id": DUNE })),
        ("search", json!({ "query": "dune" })),
        ("book", json!({ "book_id": DUNE })),
        ("open_in_app", json!({ "book_id": DUNE })),
        ("reading_log", json!({})),
        ("search_notes", json!({ "query": "dune" })),
        (
            "show_books",
            json!({ "title": "T", "books": [{ "book_id": DUNE }] }),
        ),
    ] {
        let (kind, message) = error(tool, args, cx);
        assert_eq!(kind, ErrorKind::NotSignedIn, "{tool}");
        assert_eq!(message, "Sign in to Hardcover Desktop first.");
    }
}

#[gpui_kit::test]
fn a_library_still_loading_says_so(cx: &mut TestAppContext) {
    let session = SessionScope::for_tests(hardcover_core::demo::client(), None);
    cx.update(|cx| session.install(cx));
    let model = cx.new(|_| LibraryModel::new(session));
    cx.update(|cx| LibraryModel::install(&model, cx));
    let (_, message) = error("library", json!({}), cx);
    assert!(message.contains("still loading"), "{message}");
}

#[gpui_kit::test]
fn a_missing_scope_says_which_permission(cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse("scope=read:catalog").unwrap();
    let session_client = hardcover_core::demo::client_with(&faults);
    let session = SessionScope::for_tests(session_client, None);
    // The demo grant less the scope, as `app_state::startup` sets it up.
    let granted = faults.granted_scopes();
    cx.update(|cx| {
        session.set_scopes(granted, cx);
        session.install(cx);
        Catalog::init(&session, cx);
    });
    let (_, message) = error("book", json!({ "book_id": DUNE }), cx);
    assert!(message.contains("permission"), "{message}");
}

/// Every entry of the demo library and every book of its catalogue, through
/// the tools that show them: audiobooks, books with no page count or
/// edition, fractional positions, Persian text. Clients validate answers
/// against the output schemas, so none may break them.
#[gpui_kit::test]
fn every_demo_answer_keeps_to_its_schema(cx: &mut TestAppContext) {
    let model = signed_in(cx);
    answer("library", json!({ "limit": 100 }), cx);
    answer("library", json!({ "status": "ignored" }), cx);
    let books: Vec<i64> = model.read_with(cx, |m, _| {
        m.entries().iter().map(|e| e.book.id.get()).collect()
    });
    for book in books {
        answer("library_entry", json!({ "book_id": book }), cx);
    }
    let catalogue: Value = serde_json::from_str(include_str!(
        "../../../../hardcover-core/src/demo/catalogue.json"
    ))
    .unwrap();
    for book in catalogue["books"].as_array().unwrap() {
        answer("book", json!({ "book_id": book["id"] }), cx);
    }
    for kind in ["books", "authors", "series"] {
        answer("search", json!({ "query": "the", "kind": kind }), cx);
    }
}

/// A finished read on an audiobook keeps its time and length, beside an
/// open read on paper counted in pages.
#[test]
fn each_read_counts_in_its_own_edition() {
    use hardcover_core::{
        AUDIOBOOK_FORMAT_ID, BookId, BookSummary, EditionId, EditionSummary, LibraryEntry, ReadId,
        ReadSession, ReadingStatus, UserBookId, UserId,
    };
    let mut audiobook = EditionSummary::new(EditionId::new(10));
    audiobook.reading_format_id = Some(AUDIOBOOK_FORMAT_ID);
    audiobook.audio_seconds = Some(36_000);
    let mut paperback = EditionSummary::new(EditionId::new(11));
    paperback.reading_format_id = Some(1);
    paperback.pages = Some(400);
    let mut entry = LibraryEntry::new(
        UserBookId::new(1),
        UserId::new(1),
        BookSummary::new(BookId::new(1), "Synthetic"),
        ReadingStatus::Read,
    );
    entry.edition = Some(paperback.clone());
    let mut listened = ReadSession::new(ReadId::new(1));
    listened.finished_at = "2025-02-01".parse().ok();
    listened.progress_seconds = Some(36_000);
    listened.edition = Some(audiobook);
    let mut reading = ReadSession::new(ReadId::new(2));
    reading.progress_pages = Some(100);
    reading.edition = Some(paperback);
    entry.reads = vec![reading.clone(), listened.clone()];

    let past = super::shape::progress(&entry, &listened).unwrap();
    assert_eq!(past["unit"], "seconds");
    assert_eq!(past["value"], 36_000);
    assert_eq!(past["total"], 36_000);
    assert_eq!(past["percent"], 100.0);
    let now = super::shape::progress(&entry, &reading).unwrap();
    assert_eq!(now["unit"], "pages");
    assert_eq!(
        (now["value"].as_u64(), now["total"].as_u64()),
        (Some(100), Some(400))
    );

    let output = super::library::entry_output(&entry, Ok(None));
    let schema = &catalogue::tool("library_entry").unwrap().output_schema;
    catalogue::conforms(schema, &output.structured).unwrap();
    assert_eq!(output.structured["reads"][1]["progress"]["unit"], "seconds");
}
