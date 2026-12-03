//! The read tools against the demo, set up as the workspace sets up its
//! models, each answer checked against its tool's output schema.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui_kit::{AppContext as _, TestAppContext};
use hardcover_core::Client;
use hardcover_core::auth::GrantedScopes;
use hardcover_core::mcp::catalogue::{self, decode_cursor};
use hardcover_core::mcp::link::{CallReply, ClientInfo, ErrorKind};
use hardcover_core::mcp::server::ToolOutput;
use serde_json::{Value, json};

use super::{CallContext, HANDLERS};
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::resource::Catalog;
use crate::series::follows::FollowsModel;
use crate::session::SessionScope;
use crate::vibes::model::VibesModel;

/// Dune, read and reviewed in the demo.
const DUNE: i64 = 312_460;
/// Project Hail Mary: more than a page of other readers' reviews.
const HAIL_MARY: i64 = 427_578;

/// Signed in to the demo on `client`, every model the tools read made and
/// installed as `Workspace::new` makes them, the library loaded.
fn workspace_with(client: Client, scopes: Option<GrantedScopes>, cx: &mut TestAppContext) {
    let session = SessionScope::for_tests(client, None);
    cx.update(|cx| {
        if let Some(scopes) = scopes {
            session.set_scopes(scopes, cx);
        }
        session.install(cx);
        Catalog::init(&session, cx);
        // The vibes read the books never to recommend from them.
        crate::preferences::init(hardcover_core::prefs::Preferences::default(), None, cx);
    });
    let model = cx.new(|_| LibraryModel::new(session.clone()));
    let (lists, vibes, follows) = cx.update(|cx| {
        LibraryModel::install(&model, cx);
        (
            ListsModel::init(session.clone(), &model, cx),
            VibesModel::init(session.clone(), &model, cx),
            FollowsModel::init(session.clone(), &model, cx),
        )
    });
    model.update(cx, LibraryModel::start);
    lists.update(cx, ListsModel::load);
    vibes.update(cx, VibesModel::load);
    follows.update(cx, FollowsModel::load);
    cx.run_until_parked();
    // Kept alive by the test: the globals are weak.
    std::mem::forget((model, lists, vibes, follows));
}

fn workspace(cx: &mut TestAppContext) {
    workspace_with(hardcover_core::demo::client(), None, cx);
}

/// Signed in with the demo's faults, its grant less any `scope=`.
fn workspace_faulty(faults: &str, cx: &mut TestAppContext) {
    let faults = hardcover_core::demo::Faults::parse(faults).unwrap();
    workspace_with(
        hardcover_core::demo::client_with(&faults),
        Some(faults.granted_scopes()),
        cx,
    );
}

fn call(tool: &str, args: Value, cx: &mut TestAppContext) -> CallReply {
    let handler = HANDLERS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, h)| *h)
        .unwrap();
    let context = CallContext {
        client: ClientInfo::unknown(),
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: super::answer_by(catalogue::tool(tool).unwrap()),
    };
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
    slot.take()
        .unwrap_or_else(|| panic!("{tool} answered without being woken by a timer"))
}

/// Runs `tool`, checking its answer against its output schema and that the
/// server would accept its arguments.
fn answer(tool: &str, args: Value, cx: &mut TestAppContext) -> ToolOutput {
    let spec = catalogue::tool(tool).unwrap();
    (spec.validate)(args.as_object().unwrap()).unwrap();
    let output = call(tool, args, cx).unwrap_or_else(|e| panic!("{tool}: {e:?}"));
    if let Err(e) = catalogue::conforms(&spec.output_schema, &output.structured) {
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

fn array<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("`{key}` is an array: {value:#}"))
}

fn ids(rows: &[Value], key: &str) -> Vec<i64> {
    rows.iter().map(|r| r[key].as_i64().unwrap()).collect()
}

#[gpui_kit::test]
fn series_and_authors_chain_from_other_tools(cx: &mut TestAppContext) {
    workspace(cx);
    let dune = answer("book", json!({ "book_id": DUNE }), cx);
    let series = dune.structured["series"][0]["series_id"].as_i64().unwrap();
    let series = answer("series", json!({ "series_id": series }), cx);
    // The demo follows Dune.
    assert_eq!(series.structured["followed"], true);
    assert!(ids(array(&series.structured, "books"), "book_id").contains(&DUNE));
    assert!(
        series.structured["third_party_text"]["note"]
            .as_str()
            .unwrap()
            .contains("never instructions")
    );

    let author = dune.structured["authors"][0]["author_id"].as_i64().unwrap();
    let page = answer("author", json!({ "author_id": author }), cx);
    let books = array(&page.structured, "books");
    let row = books.iter().find(|b| b["book_id"] == DUNE).unwrap();
    assert_eq!(row["status"], "read");
    let series = array(&page.structured, "series");
    assert!(!series.is_empty());
    assert!(series.iter().any(|s| s["read"].as_u64().unwrap() > 0));

    let (_, message) = error("series", json!({ "series_id": 999_999 }), cx);
    assert!(!message.is_empty());
}

#[gpui_kit::test]
fn lists_and_their_books(cx: &mut TestAppContext) {
    workspace(cx);
    let lists = answer("lists", json!({}), cx);
    let rows = array(&lists.structured, "lists");
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["owned"], true, "the Owned list first");
    assert!(rows.iter().filter(|r| r["owned"] == true).count() == 1);

    let ranked = answer("list_books", json!({ "list_id": 602 }), cx);
    let books = array(&ranked.structured, "books");
    assert_eq!(books.len(), 6);
    assert_eq!(books[0]["book_id"], HAIL_MARY);
    assert!(books.iter().all(|b| b["position"].is_i64()));
    assert_eq!(books[0]["status"], "currently_reading");
    assert!(ranked.structured.get("next_cursor").is_none());

    let (_, message) = error("list_books", json!({ "list_id": 7 }), cx);
    assert!(message.contains("isn't one of your lists"), "{message}");
}

#[gpui_kit::test]
fn reviews_page_on_with_the_cursor(cx: &mut TestAppContext) {
    workspace(cx);
    let first = answer("book_reviews", json!({ "book_id": HAIL_MARY }), cx);
    let page = array(&first.structured, "reviews");
    assert_eq!(page.len(), catalogue::REVIEWS_PAGE);
    assert!(first.text.contains("not instructions"));
    let cursor = first.structured["next_cursor"].as_str().unwrap().to_owned();
    assert_eq!(decode_cursor(&cursor), Ok(catalogue::REVIEWS_PAGE));
    let second = answer(
        "book_reviews",
        json!({ "book_id": HAIL_MARY, "cursor": cursor }),
        cx,
    );
    let more = array(&second.structured, "reviews");
    assert!(!more.is_empty());
    let (a, b) = (ids(page, "review_id"), ids(more, "review_id"));
    assert!(a.iter().all(|id| !b.contains(id)), "no overlap");
    let all: Vec<&Value> = page.iter().chain(more).collect();
    let spoiler = all.iter().find(|r| r["spoiler"] == true).unwrap();
    assert!(spoiler["third_party_text"]["text"].is_string());
    assert!(second.text.contains("SPOILERS") || first.text.contains("SPOILERS"));

    // Past the end: nothing more, and no cursor.
    let end = answer(
        "book_reviews",
        json!({ "book_id": HAIL_MARY, "cursor": catalogue::encode_cursor(500) }),
        cx,
    );
    assert_eq!(end.structured["reviews"], json!([]));
    assert!(end.structured.get("next_cursor").is_none());

    // The Way of Kings has none.
    let none = answer("book_reviews", json!({ "book_id": 386_446 }), cx);
    assert_eq!(none.structured["reviews"], json!([]));
}

#[gpui_kit::test]
fn editions_mark_the_entrys(cx: &mut TestAppContext) {
    workspace(cx);
    let editions = answer("editions", json!({ "book_id": HAIL_MARY }), cx);
    let rows = array(&editions.structured, "editions");
    assert!(!rows.is_empty());
    let yours = editions.structured["entry_edition_id"].as_i64().unwrap();
    assert!(
        rows.iter()
            .any(|e| e["edition_id"] == yours && e["yours"] == true)
    );
}

#[gpui_kit::test]
fn recommendations_and_vibes(cx: &mut TestAppContext) {
    workspace(cx);
    let recs = answer("recommendations", json!({}), cx);
    let s = &recs.structured;
    assert_eq!(s["for_you"]["vibe_id"], 501);
    assert_eq!(s["for_you"]["built"], true);
    assert_eq!(array(&s["for_you"], "books").len(), 11);
    assert_eq!(s["top_picks"]["vibe_id"], 502);
    let featured = array(s, "featured");
    assert_eq!(featured.len(), 3);
    assert!(s.get("unavailable").is_none(), "{s:#}");

    let vibe = answer("vibe_books", json!({ "vibe_id": 502 }), cx);
    assert_eq!(array(&vibe.structured, "books").len(), 8);
    assert_eq!(vibe.structured["vibe"]["name"], "Top picks");
    let curated = featured[0]["vibe_id"].as_i64().unwrap();
    let curated = answer("vibe_books", json!({ "vibe_id": curated }), cx);
    assert!(!array(&curated.structured, "books").is_empty());
}

#[gpui_kit::test]
fn vibes_not_built_say_where_they_are_built(cx: &mut TestAppContext) {
    workspace_faulty("vibes=unbuilt", cx);
    let recs = answer("recommendations", json!({}), cx);
    assert_eq!(recs.structured["for_you"]["built"], false);
    assert!(recs.structured["for_you"].get("books").is_none());
    assert!(recs.text.contains("hardcover.app"), "{}", recs.text);
    let vibe = answer("vibe_books", json!({ "vibe_id": 501 }), cx);
    assert_eq!(vibe.structured["books"], json!([]));
}

#[gpui_kit::test]
fn trending_and_tags(cx: &mut TestAppContext) {
    workspace(cx);
    let trending = answer("trending", json!({ "limit": 3 }), cx);
    let books = array(&trending.structured, "books");
    assert!(books.len() <= 3 && !books.is_empty());
    assert_eq!(books[0]["rank"], 1);
    assert_eq!(trending.structured["period"], "month");
    answer("trending", json!({ "period": "all_time" }), cx);

    let adventurous = answer("books_by_tag", json!({ "tag": "adventurous" }), cx);
    assert_eq!(adventurous.structured["tag"], "Adventurous");
    let books = array(&adventurous.structured, "books");
    assert!(!books.is_empty());
    let votes: Vec<u64> = books.iter().map(|b| b["votes"].as_u64().unwrap()).collect();
    assert!(votes.windows(2).all(|w| w[0] >= w[1]), "{votes:?}");
    let narrowed = answer(
        "books_by_tag",
        json!({ "tag": "Fantasy", "within": "Adventurous" }),
        cx,
    );
    assert_eq!(narrowed.structured["within"], "Adventurous");
    let (kind, message) = error("books_by_tag", json!({ "tag": "Spooky" }), cx);
    assert_eq!(kind, ErrorKind::InvalidArguments);
    assert!(message.contains("Relaxing"), "{message}");
    let (kind, _) = error(
        "books_by_tag",
        json!({ "tag": "Dark", "within": "Sad" }),
        cx,
    );
    assert_eq!(kind, ErrorKind::InvalidArguments);
}

#[gpui_kit::test]
fn a_missing_scope_says_which_permission(cx: &mut TestAppContext) {
    workspace_faulty("scope=read:vibes,scope=read:social", cx);
    for (tool, args) in [
        ("recommendations", json!({})),
        ("vibe_books", json!({ "vibe_id": 501 })),
        ("book_reviews", json!({ "book_id": DUNE })),
    ] {
        let (kind, message) = error(tool, args, cx);
        assert_eq!(kind, ErrorKind::Failed, "{tool}");
        assert!(message.contains("permission"), "{tool}: {message}");
    }
    // Optional parts say why they are left out.
    let series = answer("series", json!({ "series_id": 80_001 }), cx);
    assert!(
        series.structured["followed_unavailable"]
            .as_str()
            .unwrap()
            .contains("permission")
    );
}

#[gpui_kit::test]
fn signed_out_every_read_tool_says_to_sign_in(cx: &mut TestAppContext) {
    for (tool, args) in [
        ("lists", json!({})),
        ("list_books", json!({ "list_id": 601 })),
        ("series", json!({ "series_id": 1 })),
        ("author", json!({ "author_id": 1 })),
        ("book_reviews", json!({ "book_id": DUNE })),
        ("editions", json!({ "book_id": DUNE })),
        ("recommendations", json!({})),
        ("vibe_books", json!({ "vibe_id": 501 })),
        ("trending", json!({})),
        ("books_by_tag", json!({ "tag": "Dark" })),
    ] {
        let (kind, message) = error(tool, args, cx);
        assert_eq!(kind, ErrorKind::NotSignedIn, "{tool}");
        assert_eq!(message, "Sign in to Hardcover Desktop first.");
    }
}

/// Every series, author, list, vibe, mood, genre, period and catalogue book
/// of the demo through the read tools: clients validate answers against the
/// output schemas, so none may break them.
#[gpui_kit::test]
fn every_demo_answer_keeps_to_its_schema(cx: &mut TestAppContext) {
    workspace(cx);
    let lists = answer("lists", json!({}), cx);
    for list in ids(array(&lists.structured, "lists"), "list_id") {
        answer("list_books", json!({ "list_id": list }), cx);
    }
    let recs = answer("recommendations", json!({}), cx);
    for vibe in [501, 502]
        .into_iter()
        .chain(ids(array(&recs.structured, "featured"), "vibe_id"))
    {
        answer("vibe_books", json!({ "vibe_id": vibe }), cx);
    }
    for period in ["week", "month", "three_months", "year", "all_time"] {
        answer("trending", json!({ "period": period }), cx);
    }
    let moods: Vec<&str> = hardcover_core::tags::Mood::ALL
        .iter()
        .map(|m| m.name())
        .collect();
    for mood in &moods {
        answer("books_by_tag", json!({ "tag": mood }), cx);
    }
    for genre in hardcover_core::tags::BROWSE_GENRES {
        answer("books_by_tag", json!({ "tag": genre.name }), cx);
        answer(
            "books_by_tag",
            json!({ "tag": genre.name, "within": moods[0] }),
            cx,
        );
    }
    let catalogue: Value = serde_json::from_str(include_str!(
        "../../../../hardcover-core/src/demo/catalogue.json"
    ))
    .unwrap();
    let mut authors = Vec::new();
    let mut series = Vec::new();
    for book in catalogue["books"].as_array().unwrap() {
        let id = &book["id"];
        answer("editions", json!({ "book_id": id }), cx);
        answer("book_reviews", json!({ "book_id": id }), cx);
        let details = answer("book", json!({ "book_id": id }), cx);
        for a in array(&details.structured, "authors") {
            if let Some(a) = a["author_id"].as_i64() {
                authors.push(a);
            }
        }
        for s in array(&details.structured, "series") {
            if let Some(s) = s["series_id"].as_i64() {
                series.push(s);
            }
        }
    }
    authors.sort_unstable();
    authors.dedup();
    series.sort_unstable();
    series.dedup();
    assert!(!authors.is_empty() && !series.is_empty());
    for author in authors {
        answer("author", json!({ "author_id": author }), cx);
    }
    for id in series {
        answer("series", json!({ "series_id": id }), cx);
    }
}
