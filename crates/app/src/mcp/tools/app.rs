//! `open_in_app`: shows a book, a series, an author or a list in the window.

use gpui_kit::{App, Task};
use hardcover_core::auth::scopes::READ_LISTS;
use hardcover_core::mcp::catalogue::OpenTarget;
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use serde_json::{Map, Value, json};

use super::{CallContext, invalid, library_model, ready, session_for, tool};
use crate::catalog::navigation::{self, Page};
use crate::format;
use crate::lists::model::ListsModel;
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
