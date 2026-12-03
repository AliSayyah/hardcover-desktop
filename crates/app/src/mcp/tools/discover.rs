//! `recommendations`, `vibe_books`, `trending` and `books_by_tag`: what
//! Discover shows, from `VibesModel` and the session's catalogue, the
//! stores Discover, a vibe's page, Trending and the tag pages read.

use std::collections::HashSet;
use std::time::Instant;

use gpui_kit::{App, AsyncApp, Entity, Task};
use hardcover_core::mcp::catalogue::{
    RECOMMENDATIONS_SHOWN, TAG_BOOKS_PAGE, TagName, TagQuery, TrendingQuery, VIBE_BOOKS_PAGE,
    VibeBooksQuery, period_name,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{BookId, BookSummary, ReadingStatus, TagBook, TrendingBook, Vibe, VibeKind};
use serde_json::{Map, Value, json};

use super::reads::{self, PagedStore, catalogue_value, loaded};
use super::shape::{self, put};
use super::{CallContext, invalid, not_signed_in, ready, session_for, tool};
use crate::catalog::tag::{self, Tag};
use crate::dates::today;
use crate::resource::catalog::{TagBooksKey, VibeBooksKey};
use crate::resource::{Catalog, Demand};
use crate::vibes::model::VibesModel;
use crate::vibes::{age_text, days_since, vibe_name};

/// Where the reader's own vibes are built.
const BUILT_ON_HARDCOVER: &str = "Hardcover builds it when the reader opens Discover on \
    hardcover.app; until then it has no books.";

fn vibes_model(cx: &App) -> Result<Entity<VibesModel>, CallError> {
    VibesModel::global(cx).ok_or_else(not_signed_in)
}

/// A vibe in brief.
fn vibe_fields(vibe: &Vibe, books: usize) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("vibe_id".into(), json!(vibe.id.get()));
    map.insert("name".into(), json!(vibe_name(vibe)));
    put(
        &mut map,
        "built_at",
        vibe.built_at
            .filter(|_| vibe.is_built())
            .map(shape::timestamp),
    );
    map.insert("books_count".into(), json!(books));
    map.insert("built".into(), json!(vibe.is_built()));
    map.insert("url".into(), json!(vibe.web_url()));
    map
}

/// A page of `vibe`'s books, from the catalogue's store its page reads:
/// rows `offset..` of its ranked ids, less the books never to recommend.
async fn vibe_page(
    vibe: &Vibe,
    offset: usize,
    size: usize,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<(Vec<BookSummary>, Option<String>), CallError> {
    let catalog = cx
        .update(|cx| Catalog::global(cx))
        .ok_or_else(not_signed_in)?;
    let key = VibeBooksKey {
        vibe: vibe.id,
        built: vibe.built_at,
    };
    let ids = vibe.book_ids.clone();
    let (first, more) = (catalog.clone(), catalog.clone());
    let store = PagedStore {
        store: catalog.vibe_books.clone(),
        key,
        rows: |v| (v.books.items.as_slice(), v.books.has_more),
        request: Box::new(move |demand, cx| {
            first.request_vibe_books(key, ids.clone(), demand, cx);
        }),
        more: Box::new(move |cx| more.more_vibe_books(key, cx)),
    };
    let page = store
        .page(offset, size, deadline, "the vibe's books", cx)
        .await?;
    let shown: HashSet<BookId> = cx.update(|cx| {
        VibesModel::shown_books(vibe, cx)
            .into_iter()
            .collect::<HashSet<_>>()
    });
    let books = page.value.books.items[page.offset..page.end]
        .iter()
        .filter(|b| shown.contains(&b.id))
        .cloned()
        .collect();
    Ok((books, page.next_cursor))
}

fn book_rows(
    books: &[BookSummary],
    shelf: &impl Fn(BookId) -> Option<ReadingStatus>,
    text: &mut String,
) -> Value {
    Value::Array(
        books
            .iter()
            .map(|b| {
                let status = shelf(b.id);
                text.push('\n');
                text.push_str(&reads::book_line(b, status));
                Value::Object(reads::book_row(b, status))
            })
            .collect(),
    )
}

// ----- recommendations -----

/// `recommendations`: For you, Top picks and the featured vibes.
pub fn recommendations(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        (tool("recommendations").validate)(&args).map_err(invalid)?;
        session_for(tool("recommendations"), cx)?;
        vibes_model(cx)
    })();
    let model = match started {
        Ok(model) => model,
        Err(e) => return ready(Err(e)),
    };
    cx.spawn(async move |cx| {
        let deadline = context.deadline;
        let mut unavailable = Vec::new();
        let system = loaded(
            &model,
            deadline,
            "your recommendations",
            cx,
            |m, _| {
                m.system_loaded().then(|| {
                    [VibeKind::Recommendations, VibeKind::TopPicks]
                        .map(|kind| m.system_vibe(kind).cloned())
                })
            },
            |m, _| m.system_status(),
            |m, cx| m.request_system(Demand::Shown, cx),
        )
        .await;
        let featured = loaded(
            &model,
            deadline,
            "the featured vibes",
            cx,
            |m, _| m.featured_vibes().map(<[Vibe]>::to_vec),
            |m, _| m.featured_status(),
            |m, cx| m.request_featured(Demand::Shown, cx),
        )
        .await;
        let mut structured = Map::new();
        let mut text = String::new();
        let shelf = cx.update(|cx| reads::shelves(cx));
        let today = today();
        match system {
            Err(e) => unavailable.push(e.message),
            Ok(vibes) => {
                for (vibe, field) in vibes.iter().zip(["for_you", "top_picks"]) {
                    let Some(vibe) = vibe else {
                        let name = if field == "for_you" {
                            "For you"
                        } else {
                            "Top picks"
                        };
                        text.push_str(&format!(
                            "\n{name}: not made yet. Hardcover makes it when the reader opens \
                             Discover on hardcover.app."
                        ));
                        continue;
                    };
                    let count = cx.update(|cx| VibesModel::shown_books(vibe, cx).len());
                    let mut map = vibe_fields(vibe, count);
                    text.push_str(&format!("\n{} (vibe {})", vibe_name(vibe), vibe.id));
                    if !vibe.is_built() {
                        text.push_str(&format!(": not built yet. {BUILT_ON_HARDCOVER}"));
                        structured.insert(field.into(), Value::Object(map));
                        continue;
                    }
                    if let Some(built) = vibe.built_at {
                        text.push_str(&format!(
                            ", {count} books, {}:",
                            age_text(days_since(built, today)).to_lowercase()
                        ));
                    }
                    match vibe_page(vibe, 0, RECOMMENDATIONS_SHOWN, deadline, cx).await {
                        Ok((books, next)) => {
                            map.insert("books".into(), book_rows(&books, &shelf, &mut text));
                            put(&mut map, "next_cursor", next);
                        }
                        Err(e) => {
                            text.push_str(&format!(" its books couldn't be loaded: {}", e.message));
                            unavailable.push(e.message);
                        }
                    }
                    structured.insert(field.into(), Value::Object(map));
                }
            }
        }
        let featured: Vec<Value> = match featured {
            Err(e) => {
                unavailable.push(e.message);
                Vec::new()
            }
            Ok(featured) => {
                if !featured.is_empty() {
                    text.push_str("\nFeatured on Hardcover (names are third-party text):");
                }
                featured
                    .iter()
                    .map(|v| {
                        let mut map = Map::new();
                        map.insert("vibe_id".into(), json!(v.id.get()));
                        map.insert("name".into(), json!(v.title));
                        put(&mut map, "curator", v.username.clone());
                        map.insert("books_count".into(), json!(v.book_ids.len()));
                        let by = v
                            .username
                            .as_deref()
                            .map_or_default(|u| format!(" by @{u}"));
                        text.push_str(&format!(
                            "\n- “{}” (vibe {}){by}, {} books",
                            v.title,
                            v.id,
                            v.book_ids.len()
                        ));
                        Value::Object(map)
                    })
                    .collect()
            }
        };
        structured.insert("featured".into(), Value::Array(featured));
        if !unavailable.is_empty() {
            let why = unavailable.join(" ");
            text.push_str(&format!("\nNot everything could be loaded: {why}"));
            structured.insert("unavailable".into(), json!(why));
        }
        if structured.get("for_you").is_none()
            && structured.get("top_picks").is_none()
            && structured["featured"] == json!([])
            && let Some(why) = structured.get("unavailable")
        {
            return Err(CallError::failed(why.as_str().unwrap_or_default()));
        }
        Ok(ToolOutput {
            structured: Value::Object(structured),
            text: text.trim_start().to_owned(),
        })
    })
}

// ----- a vibe's books -----

/// `vibe_books`: a page of a vibe's books.
pub fn vibe_books(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let query = VibeBooksQuery::parse(&args).map_err(invalid)?;
        session_for(tool("vibe_books"), cx)?;
        Ok((query, vibes_model(cx)?))
    })();
    let (query, model) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let id = query.vibe;
    cx.spawn(async move |cx| {
        let vibe = loaded(
            &model,
            context.deadline,
            "the vibe",
            cx,
            |m, _| m.vibe(id).cloned(),
            |m, _| m.vibe_status(id),
            |m, cx| m.request_vibe(id, Demand::Shown, cx),
        )
        .await?;
        let count = cx.update(|cx| VibesModel::shown_books(&vibe, cx).len());
        let mut text = format!("{} (vibe {})", vibe_name(&vibe), vibe.id);
        if !vibe.is_built() {
            text.push_str(&format!(
                ": not built yet, so no books. {BUILT_ON_HARDCOVER}"
            ));
            return Ok(ToolOutput {
                structured: json!({ "vibe": vibe_fields(&vibe, 0), "books": [] }),
                text,
            });
        }
        let (books, next) =
            vibe_page(&vibe, query.offset, VIBE_BOOKS_PAGE, context.deadline, cx).await?;
        let shelf = cx.update(|cx| reads::shelves(cx));
        text.push_str(&format!(", {count} books"));
        if vibe.kind == VibeKind::Custom
            && let Some(user) = &vibe.username
        {
            text.push_str(&format!(" by @{user}"));
        }
        text.push(':');
        let rows = book_rows(&books, &shelf, &mut text);
        text.push_str(&reads::more_line(next.as_ref()));
        let mut structured = Map::new();
        structured.insert("vibe".into(), Value::Object(vibe_fields(&vibe, count)));
        structured.insert("books".into(), rows);
        put(&mut structured, "next_cursor", next);
        Ok(ToolOutput {
            structured: Value::Object(structured),
            text,
        })
    })
}

// ----- trending -----

/// `trending`: the books trending over a period.
pub fn trending(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let query = TrendingQuery::parse(&args).map_err(invalid)?;
        session_for(tool("trending"), cx)?;
        Ok((query, Catalog::global(cx).ok_or_else(not_signed_in)?))
    })();
    let (query, catalog) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let period = query.period;
    cx.spawn(async move |cx| {
        let request = {
            let catalog = catalog.clone();
            move |demand, cx: &mut App| catalog.request_trending(period, demand, cx)
        };
        let books = catalogue_value(
            &catalog.trending,
            period,
            request,
            context.deadline,
            "the trending books",
            cx,
        )
        .await?;
        let shelf = cx.update(|cx| reads::shelves(cx));
        Ok(trending_output(&query, &books, shelf))
    })
}

pub fn trending_output(
    query: &TrendingQuery,
    books: &[TrendingBook],
    shelf: impl Fn(BookId) -> Option<ReadingStatus>,
) -> ToolOutput {
    let name = period_name(query.period);
    let mut text = format!("Trending on Hardcover ({}):", name.replace('_', " "));
    let rows: Vec<Value> = books
        .iter()
        .take(query.limit)
        .enumerate()
        .map(|(ix, b)| {
            let status = shelf(b.book.id);
            let mut map = reads::book_row(&b.book, status);
            map.insert("rank".into(), json!(ix + 1));
            if !b.series.is_empty() {
                map.insert(
                    "series".into(),
                    Value::Array(b.series.iter().map(shape::series).collect()),
                );
            }
            text.push_str(&format!(
                "\n{}. {}",
                ix + 1,
                reads::book_line(&b.book, status).trim_start_matches("- ")
            ));
            Value::Object(map)
        })
        .collect();
    ToolOutput {
        structured: json!({ "period": name, "books": rows, "total": books.len() }),
        text,
    }
}

// ----- a tag's books -----

fn app_tag(name: TagName) -> Tag {
    match name {
        TagName::Mood(mood) => Tag::Mood(mood),
        TagName::Genre(genre) => Tag::Genre(genre),
    }
}

/// `books_by_tag`: a page of a mood's or a genre's books, as its tag page
/// shows them.
pub fn books_by_tag(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let query = TagQuery::parse(&args).map_err(invalid)?;
        session_for(tool("books_by_tag"), cx)?;
        Ok((query, Catalog::global(cx).ok_or_else(not_signed_in)?))
    })();
    let (query, catalog) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    // The same request as the tag page: the mood ranks whenever there is
    // one.
    let key: TagBooksKey = tag::request_key(app_tag(query.tag), query.within.map(app_tag));
    cx.spawn(async move |cx| {
        let (first, more) = (catalog.clone(), catalog.clone());
        let store = PagedStore {
            store: catalog.tag_books.clone(),
            key,
            rows: |p| (p.items.as_slice(), p.has_more),
            request: Box::new(move |demand, cx| first.request_tag_books(key, demand, cx)),
            more: Box::new(move |cx| more.more_tag_books(key, cx)),
        };
        let page = store
            .page(
                query.offset,
                TAG_BOOKS_PAGE,
                context.deadline,
                "the tag's books",
                cx,
            )
            .await?;
        let shelf = cx.update(|cx| reads::shelves(cx));
        let books = &page.value.items[page.offset..page.end];
        Ok(tag_output(
            &query,
            books,
            page.offset,
            page.next_cursor,
            shelf,
        ))
    })
}

pub fn tag_output(
    query: &TagQuery,
    books: &[TagBook],
    offset: usize,
    next_cursor: Option<String>,
    shelf: impl Fn(BookId) -> Option<ReadingStatus>,
) -> ToolOutput {
    let mut text = tag::intro(app_tag(query.tag), query.within.map(app_tag));
    if books.is_empty() {
        text.push_str(if offset == 0 {
            " None yet."
        } else {
            " No more."
        });
    }
    let rows: Vec<Value> = books
        .iter()
        .map(|b| {
            let status = shelf(b.book.id);
            let mut map = reads::book_row(&b.book, status);
            map.insert("votes".into(), json!(b.votes));
            text.push_str(&format!(
                "\n{}, {} votes",
                reads::book_line(&b.book, status),
                b.votes
            ));
            Value::Object(map)
        })
        .collect();
    text.push_str(&reads::more_line(next_cursor.as_ref()));
    let mut structured = Map::new();
    structured.insert("tag".into(), json!(query.tag.name()));
    put(&mut structured, "within", query.within.map(TagName::name));
    structured.insert("books".into(), Value::Array(rows));
    put(&mut structured, "next_cursor", next_cursor);
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}
