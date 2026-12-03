//! `lists` and `list_books`: the reader's lists, from `ListsModel`, and a
//! list's books, from the catalogue's store the list's page reads.

use gpui_kit::{App, Task};
use hardcover_core::mcp::catalogue::{LIST_BOOKS_PAGE, ListBooksQuery, status_name};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{ListBook, ReadingStatus, UserList};
use serde_json::{Map, Value, json};

use super::reads::{self, PagedStore, privacy_name};
use super::shape::put;
use super::wait::{Watch, slow};
use super::{CallContext, invalid, library_model, not_signed_in, ready, session_for, tool};
use crate::lists::model::ListsModel;
use crate::resource::{Catalog, LoadStatus};

/// The lists, once known: at once when the model holds them (this run's or
/// the last launch's), else loaded and waited for.
async fn known_lists(
    deadline: std::time::Instant,
    cx: &mut gpui_kit::AsyncApp,
) -> Result<Vec<UserList>, CallError> {
    let lists = cx
        .update(|cx| ListsModel::global(cx))
        .ok_or_else(not_signed_in)?;
    reads::loaded(
        &lists,
        deadline,
        "your lists",
        cx,
        |m, _| {
            let failed = matches!(m.status(), LoadStatus::Failed(_));
            (m.has_loaded() && (!failed || !m.lists().is_empty())).then(|| m.lists().to_vec())
        },
        |m, _| m.status(),
        ListsModel::load,
    )
    .await
}

/// The lists fetched again now, however fresh the copy (as "Try again"
/// does), and waited for until `deadline`.
async fn lists_again(
    deadline: std::time::Instant,
    cx: &mut gpui_kit::AsyncApp,
) -> Result<Vec<UserList>, CallError> {
    let model = cx
        .update(|cx| ListsModel::global(cx))
        .ok_or_else(not_signed_in)?;
    let watch = cx.update(|cx| Watch::new().model(&model, cx));
    let mut asked = false;
    watch
        .until(
            deadline,
            cx,
            |cx| {
                if !asked {
                    asked = true;
                    model.update(cx, ListsModel::retry);
                }
                let m = model.read(cx);
                match m.status() {
                    LoadStatus::Loading => None,
                    LoadStatus::Failed(why) => Some(Err(CallError::failed(format!(
                        "Couldn't check your lists on Hardcover. {why}"
                    )))),
                    _ => Some(Ok(m.lists().to_vec())),
                }
            },
            &slow("your lists"),
        )
        .await
}

/// `lists`: the reader's lists.
pub fn lists(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        (tool("lists").validate)(&args).map_err(invalid)?;
        session_for(tool("lists"), cx)
    })();
    if let Err(e) = started {
        return ready(Err(e));
    }
    cx.spawn(async move |cx| {
        let lists = known_lists(context.deadline, cx).await?;
        let username = cx.update(|cx| {
            library_model(cx)
                .ok()
                .and_then(|m| m.read(cx).user().map(|u| u.username.clone()))
        });
        Ok(lists_output(&lists, username.as_deref()))
    })
}

pub fn lists_output(lists: &[UserList], username: Option<&str>) -> ToolOutput {
    // The Owned list first, then by name, as the sidebar has them.
    let mut sorted: Vec<&UserList> = lists.iter().collect();
    sorted.sort_by_key(|l| (!l.is_owned(), crate::text::fold(&l.name)));
    let mut text = match sorted.len() {
        0 => "You have no lists.".to_owned(),
        1 => "Your list:".to_owned(),
        n => format!("Your {n} lists:"),
    };
    let rows: Vec<Value> = sorted
        .iter()
        .map(|list| {
            let mut map = Map::new();
            map.insert("list_id".into(), json!(list.id.get()));
            map.insert("name".into(), json!(list.name));
            put(&mut map, "description", list.description.clone());
            map.insert("books_count".into(), json!(list.books_count));
            map.insert("ranked".into(), json!(list.ranked));
            put(&mut map, "privacy", list.privacy().map(privacy_name));
            map.insert("owned".into(), json!(list.is_owned()));
            put(&mut map, "url", username.and_then(|u| list.web_url(u)));
            text.push_str(&format!(
                "\n- “{}” (list {}): {} {}{}{}",
                list.name,
                list.id,
                list.books_count,
                if list.books_count == 1 {
                    "book"
                } else {
                    "books"
                },
                if list.ranked { ", ranked" } else { "" },
                if list.is_owned() {
                    ", the books you own"
                } else {
                    ""
                },
            ));
            Value::Object(map)
        })
        .collect();
    ToolOutput {
        structured: json!({ "lists": rows }),
        text,
    }
}

/// `list_books`: a page of a list's books.
pub fn list_books(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let started = (|| {
        let query = ListBooksQuery::parse(&args).map_err(invalid)?;
        session_for(tool("list_books"), cx)?;
        let catalog = Catalog::global(cx).ok_or_else(not_signed_in)?;
        Ok((query, catalog))
    })();
    let (query, catalog) = match started {
        Ok(started) => started,
        Err(e) => return ready(Err(e)),
    };
    let id = query.list;
    cx.spawn(async move |cx| {
        let mut lists = known_lists(context.deadline, cx).await?;
        if !lists.iter().any(|l| l.id == id) {
            // Perhaps made on the website since the lists loaded.
            lists = lists_again(context.deadline, cx).await?;
        }
        let list = lists.iter().find(|l| l.id == id).cloned().ok_or_else(|| {
            CallError::failed(format!(
                "List {id} isn't one of your lists. `lists` gives their ids."
            ))
        })?;
        let (first, more) = (catalog.clone(), catalog.clone());
        let store = PagedStore {
            store: catalog.list_books.clone(),
            key: id,
            rows: |paged| (paged.items.as_slice(), paged.has_more),
            request: Box::new(move |demand, cx| first.request_list_books(id, demand, cx)),
            more: Box::new(move |cx| more.more_list_books(id, cx)),
        };
        let page = store
            .page(
                query.offset,
                LIST_BOOKS_PAGE,
                context.deadline,
                "the list's books",
                cx,
            )
            .await?;
        let shelf = cx.update(|cx| reads::shelves(cx));
        let rows = &page.value.items[page.offset..page.end];
        Ok(list_books_output(
            &list,
            rows,
            page.offset,
            page.next_cursor,
            shelf,
        ))
    })
}

pub fn list_books_output(
    list: &UserList,
    rows: &[ListBook],
    offset: usize,
    next_cursor: Option<String>,
    shelf: impl Fn(hardcover_core::BookId) -> Option<ReadingStatus>,
) -> ToolOutput {
    let mut text = format!(
        "“{}” (list {}), {} {}",
        list.name,
        list.id,
        list.books_count,
        if list.books_count == 1 {
            "book"
        } else {
            "books"
        }
    );
    if rows.is_empty() {
        text.push_str(if offset == 0 { "." } else { ": no more." });
    } else {
        text.push_str(&format!(": {}–{}", offset + 1, offset + rows.len()));
    }
    let books: Vec<Value> = rows
        .iter()
        .map(|row| {
            let status = shelf(row.book.id);
            let mut map = Map::new();
            map.insert("book_id".into(), json!(row.book.id.get()));
            map.insert("title".into(), json!(row.book.title));
            map.insert("authors".into(), json!(row.book.authors));
            put(&mut map, "release_year", row.book.release_year);
            put(&mut map, "position", row.position.filter(|_| list.ranked));
            put(&mut map, "edition_id", row.edition_id.map(|e| e.get()));
            put(&mut map, "status", status.map(status_name));
            let place = row
                .position
                .filter(|_| list.ranked)
                .map_or_default(|p| format!("#{p} "));
            text.push_str(&format!(
                "\n{}",
                reads::book_line(&row.book, status).replacen("- ", &format!("- {place}"), 1)
            ));
            Value::Object(map)
        })
        .collect();
    text.push_str(&reads::more_line(next_cursor.as_ref()));
    let mut structured = Map::new();
    structured.insert("list_id".into(), json!(list.id.get()));
    structured.insert("name".into(), json!(list.name));
    structured.insert("ranked".into(), json!(list.ranked));
    structured.insert("books_count".into(), json!(list.books_count));
    structured.insert("books".into(), Value::Array(books));
    put(&mut structured, "next_cursor", next_cursor);
    ToolOutput {
        structured: Value::Object(structured),
        text,
    }
}
