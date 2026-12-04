//! The write tools beyond a library entry, through the models the views
//! write with: series follows (`FollowsModel`), lists and the Owned list
//! (`ListsModel`), reading goals (`GoalsModel`) and "Never recommend"
//! (`VibesModel`). Their failures are the tool's error; a success is a
//! notification naming the assistant, with Undo for a follow and a list's
//! book.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{App, AsyncApp, Entity, Task};
use hardcover_core::auth::scopes::{WRITE_LIBRARY, WRITE_LISTS};
use hardcover_core::mcp::catalogue::{
    GoalTargetArgs, ListBookArgs, ListEditArgs, NeverRecommendArgs, NewGoalArgs, NewListArgs,
    OwnedArgs, goal_only, list_only, metric_name, privacy_name, series_only, vibe_name,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use hardcover_core::{
    BookId, EditionId, Goal, GoalId, ListDraft, ListId, ListMembership, NewGoal, SeriesId,
    UserList, VibeKind,
};
use serde_json::{Map, Value, json};

use super::announce::{Undo, announce, assistant_name};
use super::confirm::{self, Question};
use super::writes_library::started;
use super::{
    CallContext, book_title, finishing, invalid, not_signed_in, ready, session_for, tool, until,
    when_free,
};
use crate::dates::today;
use crate::format::{goal_description, goal_period, needs_permission, retargeted_description};
use crate::goals::goal_view::delete_goal_question;
use crate::goals::model::GoalsModel;
use crate::library::model::LibraryModel;
use crate::lists::book_lists::{
    editions_beyond_own, owned_description, owned_title, remove_owned_copy,
};
use crate::lists::list_view::delete_list_question;
use crate::lists::model::ListsModel;
use crate::notify::notify_failure;
use crate::resource::{Catalog, Demand, LoadStatus};
use crate::series::follows::FollowsModel;
use crate::session::SessionScope;
use crate::vibes::model::VibesModel;
use crate::vibes::never_recommend_question;

/// “Dune”.
fn quoted(title: &str) -> String {
    format!("“{title}”")
}

/// The checks every write here starts with: the arguments and the session.
fn start<A>(
    name: &str,
    parse: impl FnOnce() -> Result<A, String>,
    cx: &App,
) -> Result<(A, SessionScope), CallError> {
    let args = parse().map_err(invalid)?;
    let session = session_for(tool(name), cx)?;
    Ok((args, session))
}

// ----- follows -----

/// A series' name: from the library, else its page in the catalogue,
/// fetched if it must be.
pub(super) async fn series_name(
    id: SeriesId,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Option<String> {
    let known = cx.update(|cx| {
        LibraryModel::global(cx).and_then(|m| {
            m.read(cx)
                .entries()
                .iter()
                .flat_map(|e| &e.series)
                .find(|s| s.id == Some(id))
                .map(|s| s.name.clone())
        })
    });
    if known.is_some() {
        return known;
    }
    let catalog = cx.update(|cx| Catalog::global(cx))?;
    cx.update(|cx| catalog.request_series(id, Demand::Shown, cx));
    until(deadline, "", cx, |cx| {
        let resource = catalog.series.read(cx).resource();
        if resource.is_loading(&id) {
            return None;
        }
        Some(Ok(resource.value(&id).map(|s| s.name.clone())))
    })
    .await
    .ok()
    .flatten()
}

pub(super) fn follows_model(cx: &App) -> Result<Entity<FollowsModel>, CallError> {
    FollowsModel::global(cx).ok_or_else(not_signed_in)
}

/// Where a model's copy stands for a call that must decide from this run's
/// (never only the last launch's saved copy, which may miss what was done
/// on the website since).
pub(super) enum ThisRun<T> {
    /// Fetched this run (or, for one item, written: its result is
    /// Hardcover's copy of it): what the call decides from.
    Known(T),
    /// A fetch is on its way, or a write whose end would drop one.
    Loading,
    /// Nothing is on its way; why the last fetch failed, if it did.
    Idle(Option<String>),
}

/// Waits until `check` finds the copy `what` names ("the series you
/// follow", "your lists") known this run; why it can't be, if it can't.
///
/// `ask` asks now for what isn't known and isn't on its way. It is called
/// at the first [`ThisRun::Idle`], so a fetch that failed before the call
/// is tried again, once per call, and again whenever a fetch ends with
/// neither a value nor a failure (a write made after it started dropped
/// it, and the model only reloads later). The call fails on a failure
/// once it has asked, and when asking sends nothing (no permission, the
/// session ended), so it never waits for what isn't coming. A failure
/// recorded before the call that a dropped fetch leaves in place counts
/// too: the last fetch did fail.
pub(super) async fn this_run<T>(
    what: &str,
    context: &CallContext,
    cx: &mut AsyncApp,
    ask: impl Fn(&mut App),
    check: impl Fn(&App) -> ThisRun<T>,
) -> Result<T, CallError> {
    let mut capitalised = what.chars();
    let what_ = capitalised.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(capitalised).collect()
    });
    let mut asked = false;
    until(
        context.deadline,
        &format!("{what_} are still loading. Try again in a moment."),
        cx,
        |cx| {
            let mut state = check(cx);
            if let ThisRun::Idle(why) = &state
                && (!asked || why.is_none())
            {
                ask(cx);
                asked = true;
                state = check(cx);
            }
            match state {
                ThisRun::Known(value) => Some(Ok(value)),
                ThisRun::Loading => None,
                ThisRun::Idle(why) => Some(Err(CallError::failed(match why {
                    Some(why) => format!("Couldn't load {what}. {why}"),
                    None => format!("Couldn't load {what}. Try again."),
                }))),
            }
        },
    )
    .await
}

/// [`ThisRun`] from a model's load status, once its copy isn't known and
/// no write is under way.
fn by_status<T>(status: LoadStatus) -> ThisRun<T> {
    match status {
        LoadStatus::Loading => ThisRun::Loading,
        LoadStatus::Failed(why) => ThisRun::Idle(Some(why.to_string())),
        LoadStatus::Idle | LoadStatus::Loaded => ThisRun::Idle(None),
    }
}

/// Waits until the followed series are known this run.
pub(super) async fn follows_known(
    model: &Entity<FollowsModel>,
    context: &CallContext,
    cx: &mut AsyncApp,
) -> Result<(), CallError> {
    this_run(
        "the series you follow",
        context,
        cx,
        |cx| {
            model.update(cx, |m, cx| {
                if !m.known_this_run() && m.status() != LoadStatus::Loading {
                    m.request(Demand::Now, cx);
                }
            });
        },
        |cx| {
            let model = model.read(cx);
            if model.known_this_run() {
                ThisRun::Known(())
            } else if model.is_saving() {
                ThisRun::Loading
            } else {
                by_status(model.status())
            }
        },
    )
    .await
}

fn follow_answer(
    id: SeriesId,
    name: Option<&str>,
    followed: bool,
    changed: bool,
    said: String,
) -> ToolOutput {
    let mut structured = Map::new();
    structured.insert("series_id".into(), json!(id.get()));
    if let Some(name) = name {
        structured.insert("name".into(), json!(name));
    }
    structured.insert("followed".into(), json!(followed));
    structured.insert("changed".into(), json!(changed));
    ToolOutput {
        structured: Value::Object(structured),
        text: said,
    }
}

pub fn follow_series(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    follow_write(true, "follow_series", args, context, cx)
}

pub fn unfollow_series(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    follow_write(false, "unfollow_series", args, context, cx)
}

/// Follows (`follow`) or unfollows series; Undo does the other.
fn follow_write(
    follow: bool,
    name: &str,
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (id, _) = started!(start(name, || series_only(&args), cx));
    let model = started!(follows_model(cx));
    let who = assistant_name(&context.client);
    finishing(cx, async move |cx| {
        // Whether the series is followed must be known: otherwise a follow
        // the reader made long ago would read as this one, and its Undo
        // would take it back.
        follows_known(&model, &context, cx).await?;
        let series = series_name(id, context.deadline, cx).await;
        let called = series
            .as_deref()
            .map_or_else(|| format!("series {id}"), quoted);
        if cx.update(|cx| model.read(cx).is_followed(id) == follow) {
            let said = if follow {
                format!("You already follow {called}.")
            } else {
                format!("You don't follow {called}.")
            };
            return Ok(follow_answer(id, series.as_deref(), follow, false, said));
        }
        let task = when_free(
            &context,
            if follow {
                "Couldn't follow the series"
            } else {
                "Couldn't unfollow the series"
            },
            cx,
            |cx| !model.read(cx).is_writing(id),
            |cx| {
                Ok({
                    model.update(cx, |m, cx| {
                        if follow {
                            m.follow(id, cx)
                        } else {
                            m.unfollow(id, cx)
                        }
                    })
                })
            },
        );
        task.await?;
        let (undo_model, check) = (model.clone(), model.clone());
        let undo = Undo::new(
            move |cx| check.read(cx).is_followed(id) == follow,
            move |window, cx| {
                if undo_model.read(cx).is_followed(id) != follow {
                    return;
                }
                let task = undo_model.update(cx, |m, cx| {
                    if follow {
                        m.unfollow(id, cx)
                    } else {
                        m.follow(id, cx)
                    }
                });
                notify_failure(task, "Couldn't undo the follow", window, cx);
            },
        );
        let said = if follow {
            format!("followed {called}")
        } else {
            format!("unfollowed {called}")
        };
        cx.update(|cx| announce(format!("{who} {said}"), Some(undo), cx));
        Ok(follow_answer(
            id,
            series.as_deref(),
            follow,
            true,
            format!("Done: {said}."),
        ))
    })
}

// ----- lists -----

pub(super) fn lists_model(cx: &App) -> Result<Entity<ListsModel>, CallError> {
    ListsModel::global(cx).ok_or_else(not_signed_in)
}

/// The list's shape in answers.
fn list_json(list: &UserList) -> Value {
    let mut map = Map::new();
    map.insert("list_id".into(), json!(list.id.get()));
    map.insert("name".into(), json!(list.name));
    if let Some(description) = list.description.as_deref().filter(|d| !d.is_empty()) {
        map.insert("description".into(), json!(description));
    }
    map.insert("ranked".into(), json!(list.ranked));
    if let Some(privacy) = list.privacy() {
        map.insert("privacy".into(), json!(privacy_name(privacy)));
    }
    map.insert("books_count".into(), json!(list.books_count));
    map.insert("owned_list".into(), json!(list.is_owned()));
    Value::Object(map)
}

/// Waits until list `id` is known this run (the lists fetched, or the list
/// written); the list then, or why not.
pub(super) async fn list_of(
    lists: &Entity<ListsModel>,
    id: ListId,
    context: &CallContext,
    cx: &mut AsyncApp,
) -> Result<UserList, CallError> {
    let list = this_run(
        "your lists",
        context,
        cx,
        // Now: a write may have stamped the saved copy fresh.
        |cx| lists.update(cx, ListsModel::fetch_lists_now),
        |cx| {
            let model = lists.read(cx);
            if model.list_known_this_run(id) {
                ThisRun::Known(model.list(id).cloned())
            } else if model.is_saving() {
                ThisRun::Loading
            } else {
                by_status(model.status())
            }
        },
    )
    .await?;
    list.ok_or_else(|| CallError::failed(format!("List {id} isn't one of your lists.")))
}

/// The lists `book` is on, once known this run
/// (`ListsModel::rows_this_run`).
pub(super) async fn rows_of(
    lists: &Entity<ListsModel>,
    book: BookId,
    context: &CallContext,
    cx: &mut AsyncApp,
) -> Result<Vec<hardcover_core::ListMembership>, CallError> {
    this_run(
        "your lists",
        context,
        cx,
        |cx| lists.update(cx, |m, cx| m.fetch_book_now(book, cx)),
        |cx| {
            let model = lists.read(cx);
            match model.rows_this_run(book) {
                Some(rows) => ThisRun::Known(rows),
                None => book_rows_pending(model, book),
            }
        },
    )
    .await
}

/// Where `book`'s rows stand while this run's aren't known.
pub(super) fn book_rows_pending<T>(model: &ListsModel, book: BookId) -> ThisRun<T> {
    if model.is_loading_for(book) || model.is_saving() {
        ThisRun::Loading
    } else {
        ThisRun::Idle(model.failure_for(book).map(|why| why.to_string()))
    }
}

fn list_answer(
    list: &UserList,
    book: Option<(BookId, bool)>,
    changed: bool,
    said: String,
) -> ToolOutput {
    let mut structured = json!({ "list": list_json(list), "changed": changed });
    if let Some((book, on)) = book {
        structured["book_id"] = json!(book.get());
        structured["on_list"] = json!(on);
    }
    ToolOutput {
        structured,
        text: said,
    }
}

/// The list as the model has it now, else as it was.
fn list_now(lists: &Entity<ListsModel>, list: &UserList, cx: &App) -> UserList {
    lists
        .read(cx)
        .list(list.id)
        .cloned()
        .unwrap_or_else(|| list.clone())
}

pub(super) fn not_owned_list(list: &UserList) -> Result<(), CallError> {
    if list.is_owned() {
        Err(CallError::failed(
            "That's the Owned list: use set_owned to put a book on it or take it off.",
        ))
    } else {
        Ok(())
    }
}

pub fn add_to_list(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    list_book_write(true, "add_to_list", args, context, cx)
}

pub fn remove_from_list(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    list_book_write(false, "remove_from_list", args, context, cx)
}

/// Puts a book on a list (`add`) or takes it off; Undo does the other, as
/// the Lists menu does, while it is still so. Taking it off asks first
/// when Undo couldn't put it back as it was ([`list_removal`]).
fn list_book_write(
    add: bool,
    name: &str,
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start(name, || ListBookArgs::parse(&args), cx));
    let lists = started!(lists_model(cx));
    let who = assistant_name(&context.client);
    let ListBookArgs { list: id, book } = args;
    finishing(cx, async move |cx| {
        let list = list_of(&lists, id, &context, cx).await?;
        not_owned_list(&list)?;
        let book_title = book_title(book, context.deadline, cx).await?;
        let title = quoted(&book_title);
        let rows = rows_on(&rows_of(&lists, book, &context, cx).await?, id);
        let name = quoted(&list.name);
        if rows.is_empty() != add {
            let said = if add {
                format!("{title} is already on {name}.")
            } else {
                format!("{title} isn't on {name}.")
            };
            return Ok(list_answer(&list, Some((book, !add)), false, said));
        }
        // Taking off: worked out again when the question shows and as the
        // change goes out, so exactly the rows the reader agreed to go.
        let removal_now = {
            let (lists, book_title) = (lists.clone(), book_title.clone());
            Rc::new(move |cx: &App| list_removal(&lists, id, book, &book_title, cx))
        };
        let agreed = if add {
            None
        } else {
            let removal = cx.update(|cx| removal_now(cx))?;
            if removal.question.is_some() {
                let shown: Rc<RefCell<Option<ListRemoval>>> = Rc::default();
                let ask = {
                    let (shown, removal_now) = (shown.clone(), removal_now.clone());
                    cx.update(|cx| {
                        confirm::ask(
                            who.clone(),
                            &context,
                            move |cx| {
                                let now = removal_now(cx)?;
                                let question =
                                    now.question.clone().ok_or_else(changed_meanwhile)?;
                                *shown.borrow_mut() = Some(now);
                                Ok(question)
                            },
                            cx,
                        )
                    })
                };
                ask.await?;
                Some(shown.take().ok_or_else(changed_meanwhile)?)
            } else {
                Some(removal)
            }
        };
        let task = when_free(
            &context,
            if add {
                "Couldn't add the book"
            } else {
                "Couldn't remove the book"
            },
            cx,
            |cx| !lists.read(cx).is_busy(book),
            |cx| match &agreed {
                None => Ok(lists.update(cx, |m, cx| m.add(id, book, None, None, cx))),
                Some(agreed) => {
                    if removal_now(cx)?.rows != agreed.rows {
                        return Err(changed_meanwhile());
                    }
                    let ids = agreed.rows.iter().map(|r| r.id).collect();
                    Ok(lists.update(cx, |m, cx| m.remove_rows(id, book, ids, cx)))
                }
            },
        );
        task.await?;
        // Back as it was: a book put on, taken off; a book taken off with no
        // question, put back as the same edition, at its place on a ranked
        // list.
        let undo = match &agreed {
            Some(removal) if removal.question.is_some() => None,
            _ => {
                let (lists, check) = (lists.clone(), lists.clone());
                let row = agreed.as_ref().and_then(|r| r.rows.first().copied());
                Some(Undo::new(
                    move |cx| check.read(cx).is_on(id, book) == Some(add),
                    move |window, cx| {
                        if lists.read(cx).is_on(id, book) != Some(add) {
                            return;
                        }
                        let task = lists.update(cx, |m, cx| match row {
                            None => m.remove(id, book, cx),
                            Some(row) => m.add(id, book, row.edition_id, row.position, cx),
                        });
                        notify_failure(task, "Couldn't change the list", window, cx);
                    },
                ))
            }
        };
        let said = if add {
            format!("added {title} to {name}")
        } else {
            format!("took {title} off {name}")
        };
        Ok(cx.update(|cx| {
            announce(format!("{who} {said}"), undo, cx);
            list_answer(
                &list_now(&lists, &list, cx),
                Some((book, add)),
                true,
                format!("Done: {said}."),
            )
        }))
    })
}

/// `rows`' rows on list `list`.
pub(super) fn rows_on(rows: &[ListMembership], list: ListId) -> Vec<ListMembership> {
    rows.iter().filter(|r| r.list_id == list).copied().collect()
}

/// What taking a book off a list does, as things are now.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ListRemoval {
    /// The book's rows on the list: every one comes off.
    pub(super) rows: Vec<ListMembership>,
    /// What the reader is asked first, when Undo couldn't put it back as it
    /// was: several editions, or a ranked list's place not known.
    pub(super) question: Option<Question>,
}

/// What taking `book` off list `list` would do now, or why it can't be told
/// (the book left the list meanwhile, or this run's rows aren't known).
pub(super) fn list_removal(
    lists: &Entity<ListsModel>,
    list: ListId,
    book: BookId,
    title: &str,
    cx: &App,
) -> Result<ListRemoval, CallError> {
    let model = lists.read(cx);
    let on = model.list(list).ok_or_else(changed_meanwhile)?;
    let rows = rows_on(
        &model.rows_this_run(book).ok_or_else(changed_meanwhile)?,
        list,
    );
    let question = match rows.as_slice() {
        [] => return Err(changed_meanwhile()),
        [row] if !on.ranked || row.position.is_some() => None,
        rows => {
            let (title, description) = remove_from_list_question(title, &on.name, rows.len());
            Some(Question {
                title,
                description: description.to_owned(),
                ok: "Remove",
                danger: true,
            })
        }
    };
    Ok(ListRemoval { rows, question })
}

/// The question before taking `count` rows of `title` off list `list` that
/// Undo couldn't put back as they were.
fn remove_from_list_question(title: &str, list: &str, count: usize) -> (String, &'static str) {
    if count == 1 {
        (
            format!("Remove “{title}” from “{list}”?"),
            "Putting it back wouldn't keep its place on the ranked list.",
        )
    } else {
        (
            format!(
                "Remove {} editions of “{title}” from “{list}”?",
                crate::format::count_text(count)
            ),
            "Every edition of the book on the list comes off.",
        )
    }
}

pub fn create_list(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start("create_list", || NewListArgs::parse(&args), cx));
    let lists = started!(lists_model(cx));
    let who = assistant_name(&context.client);
    let draft = ListDraft {
        name: args.name,
        description: args.description,
        privacy: args.privacy,
        ranked: args.ranked,
    };
    let name = quoted(&draft.name);
    finishing(cx, async move |cx| {
        let (id, _) = when_free(
            &context,
            "Couldn't create the list",
            cx,
            |cx| !lists.read(cx).is_writing(),
            |cx| Ok(lists.update(cx, |m, cx| m.create(draft, None, cx))),
        )
        .await?;
        // The write put it in the model: a fetch now could still miss it.
        let said = format!("created the list {name}");
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        let list = cx
            .update(|cx| lists.read(cx).list(id).cloned())
            .ok_or_else(|| created_unseen(&said, id))?;
        Ok(list_answer(
            &list,
            None,
            true,
            format!("Done: {said} (list {id})."),
        ))
    })
}

pub fn update_list(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start("update_list", || ListEditArgs::parse(&args), cx));
    let lists = started!(lists_model(cx));
    let who = assistant_name(&context.client);
    finishing(cx, async move |cx| {
        let list = list_of(&lists, args.list, &context, cx).await?;
        not_owned_list(&list)?;
        let draft = ListDraft {
            name: args.name.unwrap_or_else(|| list.name.clone()),
            description: args
                .description
                .unwrap_or_else(|| list.description.clone().unwrap_or_default()),
            privacy: args.privacy.or_else(|| list.privacy()),
            ranked: args.ranked.unwrap_or(list.ranked),
        };
        let unchanged = draft.name == list.name
            && draft.description == list.description.clone().unwrap_or_default()
            && draft.privacy == list.privacy()
            && draft.ranked == list.ranked;
        let name = quoted(&draft.name);
        if unchanged {
            return Ok(list_answer(
                &list,
                None,
                false,
                format!("{name} is already so."),
            ));
        }
        let task = when_free(
            &context,
            "Couldn't save the list",
            cx,
            |cx| !lists.read(cx).is_writing(),
            |cx| Ok(lists.update(cx, |m, cx| m.update(list.id, draft, cx))),
        );
        task.await?;
        let said = format!("changed the list {name}");
        Ok(cx.update(|cx| {
            announce(format!("{who} {said}"), None, cx);
            list_answer(
                &list_now(&lists, &list, cx),
                None,
                true,
                format!("Done: {said}."),
            )
        }))
    })
}

pub fn delete_list(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (id, _) = started!(start("delete_list", || list_only(&args), cx));
    let lists = started!(lists_model(cx));
    let who = assistant_name(&context.client);
    finishing(cx, async move |cx| {
        let list = list_of(&lists, id, &context, cx).await?;
        if list.is_owned() {
            return Err(CallError::failed("The Owned list can't be deleted."));
        }
        let ask = {
            let lists = lists.clone();
            cx.update(|cx| {
                confirm::ask(
                    who.clone(),
                    &context,
                    move |cx| {
                        let list = lists.read(cx).list(id).cloned().ok_or_else(|| {
                            CallError::failed("The list is gone already. Nothing changed.")
                        })?;
                        let (title, description) = delete_list_question(&list.name);
                        Ok(Question {
                            title,
                            description: description.to_owned(),
                            ok: "Delete",
                            danger: true,
                        })
                    },
                    cx,
                )
            })
        };
        ask.await?;
        let task = when_free(
            &context,
            "Couldn't delete the list",
            cx,
            |cx| !lists.read(cx).is_writing(),
            |cx| Ok(lists.update(cx, |m, cx| m.delete(id, cx))),
        );
        task.await?;
        let said = format!("deleted the list {}", quoted(&list.name));
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        Ok(ToolOutput {
            structured: json!({ "list_id": id.get(), "deleted": true }),
            text: format!("Done: {said}."),
        })
    })
}

// ----- the Owned list -----

pub fn set_owned(args: Map<String, Value>, context: CallContext, cx: &mut App) -> Task<CallReply> {
    let (args, session) = started!(start("set_owned", || OwnedArgs::parse(&args), cx));
    // Adding goes through `edition_owned`, taking off through the list.
    let scope = if args.owned {
        WRITE_LIBRARY
    } else {
        WRITE_LISTS
    };
    if !session.allows(scope) {
        return ready(Err(CallError::failed(needs_permission(scope))));
    }
    let lists = started!(lists_model(cx));
    let library = started!(super::loaded_library(cx));
    let Some(entry) = library.read(cx).entry_for_book(args.book).cloned() else {
        return ready(Err(CallError::failed(format!(
            "Book {} isn't in your library. Add it with set_status first.",
            args.book
        ))));
    };
    let who = assistant_name(&context.client);
    let (book, owned) = (args.book, args.owned);
    let title = entry.book.title.clone();
    let answer = move |changed: bool, said: String| ToolOutput {
        structured: json!({ "book_id": book.get(), "owned": owned, "changed": changed }),
        text: said,
    };
    finishing(cx, async move |cx| {
        this_run(
            "your lists",
            &context,
            cx,
            |cx| {
                lists.update(cx, |m, cx| {
                    m.fetch_lists_now(cx);
                    m.fetch_book_now(book, cx);
                });
            },
            |cx| {
                let model = lists.read(cx);
                if owned_rows(model, book).is_some() {
                    ThisRun::Known(())
                } else {
                    book_rows_pending(model, book)
                }
            },
        )
        .await?;
        // Worked out again when the question shows, after a yes, and as the
        // change goes out, so the reader agrees to exactly what is done.
        let plan_now = {
            let lists = lists.clone();
            Rc::new(move |cx: &App| owned_plan(&lists, &library, book, owned, cx))
        };
        let plan = cx.update(|cx| plan_now(cx))?;
        let Some(change) = plan else {
            let said = if owned {
                format!("{} is already on your Owned list.", quoted(&title))
            } else {
                format!("{} isn't on your Owned list.", quoted(&title))
            };
            return Ok(answer(false, said));
        };
        let agreed = if change.question.is_some() {
            let shown: Rc<RefCell<Option<OwnedChange>>> = Rc::default();
            let ask = {
                let (shown, plan_now) = (shown.clone(), plan_now.clone());
                cx.update(|cx| {
                    confirm::ask(
                        who.clone(),
                        &context,
                        move |cx| {
                            let now = plan_now(cx)?.ok_or_else(changed_meanwhile)?;
                            let question = now.question.clone().ok_or_else(changed_meanwhile)?;
                            *shown.borrow_mut() = Some(now);
                            Ok(question)
                        },
                        cx,
                    )
                })
            };
            ask.await?;
            shown.take().ok_or_else(changed_meanwhile)?
        } else {
            change
        };
        let task = when_free(
            &context,
            "Couldn't change your Owned list",
            cx,
            |cx| !lists.read(cx).is_busy(book),
            |cx| {
                if plan_now(cx)?.as_ref() != Some(&agreed) {
                    return Err(changed_meanwhile());
                }
                Ok(lists.update(cx, |m, cx| m.set_owned(book, agreed.edition, owned, cx)))
            },
        );
        task.await?;
        // The entry's own edition alone, taken off without a question, goes
        // back as the Owned list's page puts a row back.
        let undo = match agreed.rows.as_slice() {
            [row] if !owned && agreed.question.is_none() => {
                let (lists, check, row) = (lists.clone(), lists.clone(), *row);
                Some(Undo::new(
                    move |cx| check.read(cx).is_on(row.list_id, book) == Some(false),
                    move |window, cx| {
                        if lists.read(cx).is_on(row.list_id, book) != Some(false) {
                            return;
                        }
                        let task = lists.update(cx, |m, cx| {
                            m.add(row.list_id, book, row.edition_id, row.position, cx)
                        });
                        notify_failure(task, "Couldn't put the book back", window, cx);
                    },
                ))
            }
            _ => None,
        };
        let said = if owned {
            format!("added {} to your Owned list", quoted(&title))
        } else {
            format!("took {} off your Owned list", quoted(&title))
        };
        cx.update(|cx| announce(format!("{who} {said}"), undo, cx));
        Ok(answer(true, format!("Done: {said}.")))
    })
}

/// The book's rows on the Owned list, once known this run: none when there
/// is no Owned list yet.
pub(super) fn owned_rows(
    model: &ListsModel,
    book: BookId,
) -> Option<Vec<hardcover_core::ListMembership>> {
    match model.owned_rows_this_run(book) {
        Some(rows) => Some(rows),
        None if model.lists_known_this_run() && model.owned_list().is_none() => Some(Vec::new()),
        None => None,
    }
}

/// What turning Owned on or off for a book does, as things are now.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct OwnedChange {
    /// The entry's edition: what is marked owned.
    pub(super) edition: Option<EditionId>,
    /// The book's rows on the Owned list now: what taking it off takes.
    pub(super) rows: Vec<ListMembership>,
    /// What the reader is asked first, if anything.
    pub(super) question: Option<Question>,
}

/// What setting `book` owned (`owned`) would do now: `None` when it already
/// is so; an error when it can't be done or isn't known yet.
pub(super) fn owned_plan(
    lists: &Entity<ListsModel>,
    library: &Entity<LibraryModel>,
    book: BookId,
    owned: bool,
    cx: &App,
) -> Result<Option<OwnedChange>, CallError> {
    let entry = library.read(cx).entry_for_book(book).ok_or_else(|| {
        CallError::failed("The book left your library meanwhile. Nothing changed.")
    })?;
    let rows = owned_rows(lists.read(cx), book).ok_or_else(|| {
        CallError::failed("Your Owned list is still loading. Try again in a moment.")
    })?;
    if rows.is_empty() != owned {
        return Ok(None);
    }
    let title = &entry.book.title;
    let edition = entry.edition.as_ref();
    let question = if owned {
        let Some(edition) = edition else {
            return Err(CallError::failed(format!(
                "{} has no edition chosen, and Hardcover marks editions as owned, not books. \
                 Choose one with set_edition first.",
                quoted(title)
            )));
        };
        Some(Question {
            title: owned_title(title),
            description: owned_description(edition, false),
            ok: "Add",
            danger: false,
        })
    } else {
        // As the switch: only more than the entry's own edition asks; that
        // one alone has Undo.
        editions_beyond_own(&rows, edition.map(|e| e.id)).map(|count| {
            let (heading, description) = remove_owned_copy(title, count);
            Question {
                title: heading.to_string(),
                description: description.to_owned(),
                ok: "Remove",
                danger: true,
            }
        })
    };
    Ok(Some(OwnedChange {
        edition: edition.map(|e| e.id),
        rows,
        question,
    }))
}

/// A list or goal the write made, which the model doesn't show: it was
/// made all the same.
fn created_unseen(said: &str, id: impl std::fmt::Display) -> CallError {
    CallError::failed(format!(
        "Done: {said} ({id}), but Hardcover Desktop doesn't show it yet. Don't create it again."
    ))
}

fn changed_meanwhile() -> CallError {
    CallError::failed(
        "That changed while the reader was being asked, so nothing was changed. Try again.",
    )
}

// ----- goals -----

fn goals_model(cx: &App) -> Result<Entity<GoalsModel>, CallError> {
    GoalsModel::global(cx).ok_or_else(not_signed_in)
}

fn goal_json(goal: &Goal) -> Value {
    let mut map = Map::new();
    map.insert("goal_id".into(), json!(goal.id.get()));
    map.insert("metric".into(), json!(metric_name(&goal.metric)));
    map.insert("target".into(), json!(goal.target));
    map.insert(
        "progress".into(),
        json!((goal.progress * 10.0).round() / 10.0),
    );
    map.insert("start".into(), json!(goal.start.to_string()));
    map.insert("end".into(), json!(goal.end.to_string()));
    if let Some(description) = &goal.description {
        map.insert("description".into(), json!(description));
    }
    Value::Object(map)
}

fn goal_answer(goal: &Goal, changed: bool, said: String) -> ToolOutput {
    ToolOutput {
        structured: json!({ "goal": goal_json(goal), "changed": changed }),
        text: said,
    }
}

/// Waits until goal `id` is known this run (the goals fetched, or the goal
/// written); the goal then, or why not.
async fn goal_of(
    goals: &Entity<GoalsModel>,
    id: GoalId,
    context: &CallContext,
    cx: &mut AsyncApp,
) -> Result<Goal, CallError> {
    let goal = this_run(
        "your reading goals",
        context,
        cx,
        // Now: a write may have stamped the saved copy fresh.
        |cx| goals.update(cx, GoalsModel::fetch_now),
        |cx| {
            let model = goals.read(cx);
            if model.goal_known_this_run(id) {
                ThisRun::Known(model.goal(id).cloned())
            } else if model.is_writing() {
                ThisRun::Loading
            } else {
                by_status(model.status())
            }
        },
    )
    .await?;
    goal.ok_or_else(|| CallError::failed(format!("Goal {id} isn't one of your reading goals.")))
}

/// A new goal's dates, as the new-goal form's: a calendar year, this one
/// unless one date is given, then that date's year. An end on Jan 1 alone
/// ends the year before it, as Hardcover dates its year goals (Jan 1 to
/// Jan 1). Refused, with the message for the assistant, when the end isn't
/// after the start.
fn goal_dates(
    start: Option<hardcover_core::Date>,
    end: Option<hardcover_core::Date>,
    today: hardcover_core::Date,
) -> Result<(hardcover_core::Date, hardcover_core::Date), String> {
    use chrono::Datelike as _;
    let jan_1 = |year| hardcover_core::Date::from_ymd_opt(year, 1, 1);
    let start = match (start, end) {
        (Some(start), _) => Some(start),
        (None, Some(end)) if end.ordinal() == 1 => jan_1(end.year() - 1),
        (None, end) => jan_1(end.unwrap_or(today).year()),
    };
    let end =
        end.or_else(|| hardcover_core::Date::from_ymd_opt(start.unwrap_or(today).year(), 12, 31));
    let (Some(start), Some(end)) = (start, end) else {
        return Err("Give `start` and `end`.".into());
    };
    if end <= start {
        return Err("`end` must be after `start`.".into());
    }
    Ok((start, end))
}

pub fn create_goal(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start("create_goal", || NewGoalArgs::parse(&args), cx));
    let goals = started!(goals_model(cx));
    let who = assistant_name(&context.client);
    let (start, end) = match goal_dates(args.start, args.end, today()) {
        Ok(dates) => dates,
        Err(message) => return ready(Err(invalid(message))),
    };
    let description = goal_description(&args.metric, args.target, start, end);
    let goal = NewGoal {
        description: description.clone(),
        metric: args.metric,
        target: args.target,
        start,
        end,
    };
    finishing(cx, async move |cx| {
        let id = when_free(
            &context,
            "Couldn't create the goal",
            cx,
            |cx| !goals.read(cx).is_writing(),
            |cx| Ok(goals.update(cx, |m, cx| m.create(goal, cx))),
        )
        .await?;
        // The write put it in the model: a fetch now could still miss it.
        let said = format!("created a reading goal: {description}");
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        let goal = cx
            .update(|cx| goals.read(cx).goal(id).cloned())
            .ok_or_else(|| created_unseen(&said, id))?;
        Ok(goal_answer(
            &goal,
            true,
            format!("Done: {said} (goal {id})."),
        ))
    })
}

pub fn update_goal(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start("update_goal", || GoalTargetArgs::parse(&args), cx));
    let goals = started!(goals_model(cx));
    let who = assistant_name(&context.client);
    let target = args.target;
    finishing(cx, async move |cx| {
        let goal = goal_of(&goals, args.goal, &context, cx).await?;
        let period = goal_period(goal.start, goal.end);
        if goal.target == target {
            let said = format!("The {period} reading goal's target is already {target}.");
            return Ok(goal_answer(&goal, false, said));
        }
        let task = when_free(
            &context,
            "Couldn't save the goal",
            cx,
            |cx| !goals.read(cx).is_writing(),
            |cx| {
                Ok({
                    goals.update(cx, |m, cx| {
                        m.update(
                            goal.id,
                            move |g| {
                                g.description = Some(retargeted_description(g, target));
                                g.target = target;
                            },
                            cx,
                        )
                    })
                })
            },
        );
        task.await?;
        // As the write left it in the model; a fetch now could be older.
        let goal = cx
            .update(|cx| goals.read(cx).goal(goal.id).cloned())
            .unwrap_or_else(|| {
                let mut goal = goal.clone();
                goal.target = target;
                goal
            });
        let said = format!("changed the {period} reading goal's target to {target}");
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        Ok(goal_answer(&goal, true, format!("Done: {said}.")))
    })
}

pub fn delete_goal(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (id, _) = started!(start("delete_goal", || goal_only(&args), cx));
    let goals = started!(goals_model(cx));
    let who = assistant_name(&context.client);
    finishing(cx, async move |cx| {
        let goal = goal_of(&goals, id, &context, cx).await?;
        let ask = {
            let goals = goals.clone();
            cx.update(|cx| {
                confirm::ask(
                    who.clone(),
                    &context,
                    move |cx| {
                        let goal = goals.read(cx).goal(id).cloned().ok_or_else(|| {
                            CallError::failed("The goal is gone already. Nothing changed.")
                        })?;
                        let (title, description) = delete_goal_question(&goal);
                        Ok(Question {
                            title,
                            description: description.to_owned(),
                            ok: "Delete",
                            danger: true,
                        })
                    },
                    cx,
                )
            })
        };
        ask.await?;
        let task = when_free(
            &context,
            "Couldn't delete the goal",
            cx,
            |cx| !goals.read(cx).is_writing(),
            |cx| Ok(goals.update(cx, |m, cx| m.delete(id, cx))),
        );
        task.await?;
        let said = format!(
            "deleted the {} reading goal",
            goal_period(goal.start, goal.end)
        );
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        Ok(ToolOutput {
            structured: json!({ "goal_id": id.get(), "deleted": true }),
            text: format!("Done: {said}."),
        })
    })
}

// ----- never_recommend -----

pub fn never_recommend(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let (args, _) = started!(start(
        "never_recommend",
        || NeverRecommendArgs::parse(&args),
        cx
    ));
    let Some(vibes) = VibesModel::global(cx) else {
        return ready(Err(not_signed_in()));
    };
    let who = assistant_name(&context.client);
    let NeverRecommendArgs { book, vibe: kind } = args;
    let named = if kind == VibeKind::TopPicks {
        "Top picks"
    } else {
        "For you"
    };
    finishing(cx, async move |cx| {
        cx.update(|cx| vibes.update(cx, |m, cx| m.request_system(Demand::Shown, cx)));
        let vibe = until(
            context.deadline,
            "Your recommendations are still loading. Try again in a moment.",
            cx,
            |cx| {
                let model = vibes.read(cx);
                if matches!(model.system_status(), LoadStatus::Loading) {
                    return None;
                }
                if let Some(vibe) = model.system_vibe(kind) {
                    return Some(Ok(vibe.clone()));
                }
                Some(Err(CallError::failed(if model.system_loaded() {
                    format!("You have no {named} recommendations yet.")
                } else {
                    "Couldn't load your recommendations. Try again.".to_owned()
                })))
            },
        )
        .await?;
        let title = book_title(book, context.deadline, cx).await?;
        if !vibe.book_ids.contains(&book) {
            return Err(CallError::failed(format!(
                "{} isn't among your {named} recommendations.",
                quoted(&title)
            )));
        }
        let answer = |excluded| ToolOutput {
            structured: json!({ "book_id": book.get(), "vibe": vibe_name(kind), "excluded": excluded }),
            text: String::new(),
        };
        let shown = cx.update(|cx| VibesModel::shown_books(&vibe, cx).contains(&book));
        if !shown {
            let mut output = answer(true);
            output.text = format!(
                "{} is already left out of your recommendations.",
                quoted(&title)
            );
            return Ok(output);
        }
        // Asked, and sent, only while the vibe still recommends the book.
        let vibe_id = vibe.id;
        let still_shown = {
            let vibes = vibes.clone();
            Rc::new(move |cx: &App| {
                let vibe = vibes
                    .read(cx)
                    .system_vibe(kind)
                    .filter(|v| v.id == vibe_id)
                    .cloned();
                match vibe {
                    Some(vibe) if VibesModel::shown_books(&vibe, cx).contains(&book) => Ok(()),
                    _ => Err(CallError::failed(
                        "Your recommendations changed while the reader was being asked, so \
                         nothing was changed. Try again.",
                    )),
                }
            })
        };
        let ask = {
            let (still_shown, title) = (still_shown.clone(), title.clone());
            cx.update(|cx| {
                confirm::ask(
                    who.clone(),
                    &context,
                    move |cx| {
                        still_shown(cx)?;
                        let (heading, description) = never_recommend_question(&title);
                        Ok(Question {
                            title: heading,
                            description: description.to_owned(),
                            ok: "Never recommend",
                            // Nothing is destroyed: the result is primary, as in
                            // the app.
                            danger: false,
                        })
                    },
                    cx,
                )
            })
        };
        ask.await?;
        let task = when_free(
            &context,
            "Couldn't update your recommendations",
            cx,
            |cx| !vibes.read(cx).is_excluding(vibe_id, book),
            |cx| {
                still_shown(cx)?;
                Ok(vibes.update(cx, |m, cx| m.exclude(vibe_id, book, cx)))
            },
        );
        task.await?;
        let said = format!("told Hardcover never to recommend {}", quoted(&title));
        cx.update(|cx| announce(format!("{who} {said}"), None, cx));
        let mut output = answer(true);
        output.text = format!("Done: {said}.");
        Ok(output)
    })
}

#[cfg(test)]
mod tests {
    use hardcover_core::Date;

    use super::goal_dates;

    fn day(y: i32, m: u32, d: u32) -> Date {
        Date::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn a_goal_without_dates_takes_the_year_of_the_one_given() {
        let today = day(2026, 12, 4);
        assert_eq!(
            goal_dates(None, None, today),
            Ok((day(2026, 1, 1), day(2026, 12, 31)))
        );
        assert_eq!(
            goal_dates(Some(day(2027, 3, 1)), None, today),
            Ok((day(2027, 3, 1), day(2027, 12, 31)))
        );
        assert_eq!(
            goal_dates(None, Some(day(2025, 6, 30)), today),
            Ok((day(2025, 1, 1), day(2025, 6, 30)))
        );
        let both = (day(2027, 2, 1), day(2027, 5, 1));
        assert_eq!(goal_dates(Some(both.0), Some(both.1), today), Ok(both));
    }

    /// Hardcover dates its year goals Jan 1 to Jan 1: an end on Jan 1 alone
    /// ends the year before, not a one-day goal.
    #[test]
    fn an_end_on_jan_1_alone_ends_the_year_before() {
        let today = day(2026, 12, 4);
        assert_eq!(
            goal_dates(None, Some(day(2027, 1, 1)), today),
            Ok((day(2026, 1, 1), day(2027, 1, 1)))
        );
        assert_eq!(
            goal_dates(None, Some(day(2026, 12, 31)), today),
            Ok((day(2026, 1, 1), day(2026, 12, 31)))
        );
    }

    #[test]
    fn a_goal_must_end_after_it_starts() {
        let today = day(2026, 12, 4);
        let refused = Err("`end` must be after `start`.".to_owned());
        let same = day(2027, 3, 1);
        assert_eq!(goal_dates(Some(same), Some(same), today), refused);
        assert_eq!(
            goal_dates(Some(same), Some(day(2027, 2, 1)), today),
            refused
        );
        // A start on Dec 31 alone would end the same day.
        assert_eq!(goal_dates(Some(day(2027, 12, 31)), None, today), refused);
    }
}
