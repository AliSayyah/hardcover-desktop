//! `open_in_app`: shows a book, a series, an author or a list in the window.
//! `show_books`: opens a page of the books an assistant picked.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui_kit::{App, Task};
use hardcover_core::BookId;
use hardcover_core::auth::scopes::READ_LISTS;
use hardcover_core::mcp::catalogue::{OpenTarget, ShowBooksArgs};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use serde_json::{Map, Value, json};

use super::announce::assistant_name;
use super::wait::Watch;
use super::{CallContext, invalid, library_model, not_signed_in, ready, session_for, tool};
use crate::catalog::navigation::{self, Page};
use crate::format;
use crate::lists::model::ListsModel;
use crate::picks::PicksModel;
use crate::resource::{Catalog, Demand};
use crate::shell::raise_window;

pub fn open_in_app(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let started = (|| {
        let target = OpenTarget::parse(&args).map_err(invalid)?;
        // Signed in means the workspace is there to show it.
        let session = session_for(tool("open_in_app"), cx)?;
        Ok((target, session))
    })();
    let (target, session) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    match target {
        OpenTarget::Book(id) => {
            // The page starts from the book's summary: the library's, else
            // the catalogue's, fetched first.
            let known = library_model(cx)
                .ok()
                .and_then(|m| m.read(cx).entry_for_book(id).map(|e| e.book.clone()));
            cx.spawn(async move |cx| {
                let summary = match known {
                    Some(summary) => summary,
                    None => super::catalog::details(id, context.deadline, cx)
                        .await?
                        .summary
                        .clone(),
                };
                let title = summary.title.clone();
                cx.update(|cx| {
                    navigation::open(Page::Book(summary), cx);
                    raise_window(cx);
                });
                Ok(opened("book", id.get(), Some(&title)))
            })
        }
        OpenTarget::Series(id) => {
            navigation::open(Page::Series(id), cx);
            raise_window(cx);
            ready(Ok(opened("series", id.get(), None)))
        }
        OpenTarget::Author(id) => {
            navigation::open(Page::Author(id), cx);
            raise_window(cx);
            ready(Ok(opened("author", id.get(), None)))
        }
        OpenTarget::List(id) => ready((|| {
            if !session.allows(READ_LISTS) {
                return Err(CallError::failed(format::needs_permission(READ_LISTS)));
            }
            let lists = ListsModel::global(cx).ok_or_else(super::not_signed_in)?;
            let lists = lists.read(cx);
            let Some(list) = lists.list(id) else {
                return Err(CallError::failed(if lists.has_loaded() {
                    format!("List {id} isn't one of your lists.")
                } else {
                    "Your lists are still loading. Try again in a moment.".to_owned()
                }));
            };
            let name = list.name.clone();
            navigation::open_list(id, cx);
            raise_window(cx);
            Ok(opened("list", id.get(), Some(&name)))
        })()),
    }
}

fn opened(kind: &str, id: i64, title: Option<&str>) -> ToolOutput {
    let mut structured = Map::new();
    structured.insert("opened".into(), json!(kind));
    structured.insert("id".into(), json!(id));
    if let Some(title) = title {
        structured.insert("title".into(), json!(title));
    }
    let text = match title {
        Some(title) => format!("Opened the {kind} “{title}” ({kind} {id}) in Hardcover Desktop."),
        None => format!("Opened {kind} {id} in Hardcover Desktop."),
    };
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}

/// How long `show_books` waits for the books' details before it answers
/// that they are still loading: the page fills in as they land.
const SHOW_BOOKS_WAIT: Duration = Duration::from_secs(15);

pub fn show_books(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let args = ShowBooksArgs::parse(&args).map_err(invalid)?;
        session_for(tool("show_books"), cx)?;
        let picks = PicksModel::global(cx).ok_or_else(not_signed_in)?;
        let catalog = Catalog::global(cx).ok_or_else(not_signed_in)?;
        Ok((args, picks, catalog))
    })();
    let (args, picks, catalog) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let ids: Vec<BookId> = args.books.iter().map(|p| p.book).collect();
    let title = args.title.clone();
    let assistant = assistant_name(&context.client);
    let id = picks.update(cx, |m, cx| {
        m.add(args.title, args.intro, assistant, args.books, cx)
    });
    // Asked for here, so the wait below finds it on its way; the page asks
    // too, and the store sends one request.
    catalog.request_picks(id, ids.clone(), Demand::Shown, cx);
    navigation::open(Page::Picks(id), cx);
    raise_window(cx);
    let watch = Watch::new().shared(&catalog.picks, cx);
    let until = context.deadline.min(Instant::now() + SHOW_BOOKS_WAIT);
    cx.spawn(async move |cx| {
        let landed = watch
            .until(
                until,
                cx,
                |cx| {
                    let store = catalog.picks.read(cx).resource();
                    if store.is_loading(&id) {
                        return None;
                    }
                    Some(Ok(match store.value(&id) {
                        Some(books) => Landed::Books(books.iter().map(|b| b.id).collect()),
                        None => Landed::Failed(store.failure(&id).map_or_else(
                            || "Couldn't load the books from Hardcover.".to_owned(),
                            ToString::to_string,
                        )),
                    }))
                },
                "",
            )
            .await
            .unwrap_or(Landed::Loading);
        Ok(shown(&title, &ids, landed))
    })
}

/// What became of a `show_books` page's books by the time it answered.
pub(super) enum Landed {
    /// The books Hardcover knows, by id.
    Books(HashSet<BookId>),
    Failed(String),
    Loading,
}

pub(super) fn shown(title: &str, ids: &[BookId], landed: Landed) -> ToolOutput {
    let mut structured = Map::new();
    structured.insert("opened".into(), json!(true));
    let mut text = format!("Opened the page “{title}” in Hardcover Desktop");
    match landed {
        Landed::Books(found) => {
            let unknown: Vec<i64> = ids
                .iter()
                .filter(|id| !found.contains(id))
                .map(|id| id.get())
                .collect();
            let count = ids.len() - unknown.len();
            structured.insert("shown".into(), json!(count));
            text.push_str(&format!(
                " with {count} {}.",
                if count == 1 { "book" } else { "books" }
            ));
            if !unknown.is_empty() {
                let list: Vec<String> = unknown.iter().map(ToString::to_string).collect();
                text.push_str(&if let [one] = list.as_slice() {
                    format!(" Hardcover doesn't know book {one}, so the page leaves it out.")
                } else {
                    format!(
                        " Hardcover doesn't know books {}, so the page leaves them out.",
                        list.join(", ")
                    )
                });
            }
            structured.insert("unknown".into(), json!(unknown));
        }
        Landed::Failed(why) => {
            structured.insert("shown".into(), json!(0));
            structured.insert("unknown".into(), json!([]));
            let warning = format!("The books didn't load: {why} The page says so, with Try again.");
            text.push_str(&format!(". {warning}"));
            structured.insert("warning".into(), json!(warning));
        }
        Landed::Loading => {
            structured.insert("shown".into(), json!(ids.len()));
            structured.insert("unknown".into(), json!([]));
            structured.insert("still_loading".into(), json!(true));
            text.push_str(&format!(
                " with {} books, still loading: the page fills in as they arrive.",
                ids.len()
            ));
        }
    }
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}
