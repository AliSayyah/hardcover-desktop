//! `propose_changes` and `proposal_status`: a batch of changes an
//! assistant proposes, which the reader reviews on its own page in the
//! window (`view`), approving all or some, and the app applies as one job
//! with one Undo (`apply`). The page is the confirmation: none of the write
//! tools' questions is asked for a change in it, also when "Make changes
//! without asking" is on, since reviewing is this tool's contract.
//!
//! - `model`: the proposals of this run and their state machine.
//! - `plan`: what each change would do now, pure.
//! - `apply`: the job.
//! - `view`: the review page.

pub mod apply;
pub mod model;
pub mod plan;
pub mod view;

use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AsyncApp, Entity, SharedString, Task};
use hardcover_core::mcp::catalogue::{
    ProposalArgs, ProposalStatusArgs, STATUS_PAGE, Subject, encode_cursor,
};
use hardcover_core::mcp::link::{CallError, CallReply};
use hardcover_core::mcp::server::ToolOutput;
use serde_json::{Map, Value, json};

use self::model::{Counts, Outcome, ProposalsModel, State};
use self::plan::Plan;
use super::announce::assistant_name;
use super::{
    CallContext, invalid, loaded_library, main_window, not_signed_in, ready, session_for, tool,
};
use crate::catalog::navigation::{self, Page};
use crate::format::{count_text, needs_permission};
use crate::shell::raise_window;

/// How often a waiting `proposal_status` looks again.
const WAIT_POLL: Duration = Duration::from_millis(250);

fn proposals_model(cx: &App) -> Result<Entity<ProposalsModel>, CallError> {
    ProposalsModel::global(cx).ok_or_else(not_signed_in)
}

fn counts_json(counts: Counts) -> Value {
    json!({
        "total": counts.total,
        "approved": counts.approved,
        "applied": counts.applied,
        "failed": counts.failed,
        "skipped_by_reader": counts.skipped_by_reader,
        "already_done": counts.already_done,
    })
}

/// "42 changes", "1 change".
fn changes_text(n: usize) -> String {
    if n == 1 {
        "1 change".to_owned()
    } else {
        format!("{} changes", count_text(n))
    }
}

pub fn propose_changes(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    ready(propose(args, &context, cx))
}

fn propose(
    args: Map<String, Value>,
    context: &CallContext,
    cx: &mut App,
) -> Result<ToolOutput, CallError> {
    let args = ProposalArgs::parse(&args).map_err(invalid)?;
    let session = session_for(tool("propose_changes"), cx)?;
    for (ix, change) in args.changes.iter().enumerate() {
        if let Some(missing) = change.kind.scopes().iter().find(|s| !session.allows(s)) {
            return Err(CallError::failed(format!(
                "changes[{ix}] ({}): {}",
                change.kind.name(),
                needs_permission(missing)
            )));
        }
    }
    // The page shows each book as the library has it.
    loaded_library(cx)?;
    main_window(cx)?;
    let model = proposals_model(cx)?;
    let who = assistant_name(&context.client);
    let total = args.changes.len();
    let title = args.title.clone();
    let id = model.update(cx, |m, cx| m.propose(args, who.clone(), cx));
    navigation::open(Page::Proposal(id.clone()), cx);
    raise_window(cx);
    announce_proposal(&who, total, id.clone(), cx);
    let model = model.read(cx);
    let plans = model.plans(&id, cx);
    let counts = model.get(&id).map(|p| p.counts(&plans)).unwrap_or_default();
    let mut text = format!(
        "Proposed {} as “{title}” (proposal {id}). The reader reviews them in Hardcover \
         Desktop's window and applies the ones they approve; nothing changes until then. Follow \
         it with proposal_status, waiting up to 50 seconds a call.",
        changes_text(total)
    );
    if counts.already_done > 0 {
        text.push_str(&format!(
            " {} already so.",
            if counts.already_done == 1 {
                "1 is".to_owned()
            } else {
                format!("{} are", count_text(counts.already_done))
            }
        ));
    }
    Ok(ToolOutput {
        structured: json!({
            "proposal_id": id.to_string(),
            "state": State::AwaitingReview.name(),
            "counts": counts_json(counts),
        }),
        text,
    })
}

/// "Claude Code proposes 42 changes", with Review, which opens the page.
fn announce_proposal(who: &str, total: usize, id: SharedString, cx: &mut App) {
    let text = format!("{who} proposes {}", changes_text(total));
    #[cfg(test)]
    super::announce::shown::NOTES.with_borrow_mut(|notes| notes.push((text.clone(), None)));
    let Some(window) = cx.windows().into_iter().next() else {
        return;
    };
    let note = Notification::new().message(text).action(move |_, _, cx| {
        let note = cx.entity().downgrade();
        let id = id.clone();
        Button::new("review-proposal")
            .label("Review")
            .on_click(move |_, window, cx| {
                navigation::open(Page::Proposal(id.clone()), cx);
                let _ = note.update(cx, |note, cx| note.dismiss(window, cx));
            })
    });
    let _ = window.update(cx, |_, window, cx| {
        window.push_notification(note.autohide(true), cx);
    });
}

pub fn proposal_status(
    args: Map<String, Value>,
    context: CallContext,
    cx: &mut App,
) -> Task<CallReply> {
    let args = match ProposalStatusArgs::parse(&args) {
        Ok(args) => args,
        Err(e) => return ready(Err(invalid(e))),
    };
    let model = match proposals_model(cx) {
        Ok(model) => model,
        Err(e) => return ready(Err(e)),
    };
    let Some(revision) = model.read(cx).get(&args.proposal).map(|p| p.revision) else {
        return ready(Err(CallError::failed(format!(
            "There's no proposal {} in this run of Hardcover Desktop: proposals last until the \
             app quits or the reader signs out. Propose the changes again.",
            args.proposal
        ))));
    };
    cx.spawn(async move |cx: &mut AsyncApp| {
        if !args.wait.is_zero() {
            let executor = cx.background_executor().clone();
            let until = executor.now() + args.wait;
            loop {
                let moved = cx.update(|cx| {
                    model
                        .read(cx)
                        .get(&args.proposal)
                        .is_none_or(|p| p.revision != revision)
                });
                if moved || executor.now() >= until || std::time::Instant::now() >= context.deadline
                {
                    break;
                }
                executor.timer(WAIT_POLL).await;
            }
        }
        cx.update(|cx| status_answer(&model, &args, cx))
    })
}

fn status_answer(
    model: &Entity<ProposalsModel>,
    args: &ProposalStatusArgs,
    cx: &App,
) -> Result<ToolOutput, CallError> {
    let model = model.read(cx);
    let proposal = model.get(&args.proposal).ok_or_else(|| {
        CallError::failed("The proposal is gone: the reader signed out. Propose it again.")
    })?;
    let plans = model.plans(&args.proposal, cx);
    let counts = proposal.counts(&plans);
    let reviewing = proposal.state == State::AwaitingReview;
    let end = (args.offset + STATUS_PAGE).min(proposal.items.len());
    let changes: Vec<Value> = proposal
        .items
        .iter()
        .zip(&plans)
        .enumerate()
        .skip(args.offset)
        .take(STATUS_PAGE)
        .map(|(ix, (item, plan))| {
            let mut row = Map::new();
            row.insert("index".into(), json!(ix));
            row.insert("change".into(), json!(item.change.kind.name()));
            match item.change.subject {
                Subject::Book(book) => row.insert("book_id".into(), json!(book.get())),
                Subject::Series(series) => row.insert("series_id".into(), json!(series.get())),
            };
            let outcome = match (&item.outcome, plan) {
                (Outcome::Pending, Plan::Already(_)) if reviewing => "already",
                (outcome, _) => outcome.name(),
            };
            row.insert("outcome".into(), json!(outcome));
            let error = match (&item.outcome, plan) {
                (Outcome::Failed(why), _) => Some(why.clone()),
                (Outcome::Pending, Plan::Cannot(why)) => Some(format!("Can't be applied: {why}")),
                _ => None,
            };
            if let Some(error) = error {
                row.insert("error".into(), json!(error));
            }
            Value::Object(row)
        })
        .collect();
    let mut structured = json!({
        "proposal_id": proposal.id.to_string(),
        "title": proposal.title,
        "state": proposal.state.name(),
        "counts": counts_json(counts),
        "changes": changes,
    });
    if end < proposal.items.len() {
        structured["next_cursor"] = json!(encode_cursor(end));
    }
    Ok(ToolOutput {
        structured,
        text: status_text(&proposal.title, proposal.state, proposal.progress, counts),
    })
}

/// "“Import”: applying, 12 of 42 done." and the like.
fn status_text(
    title: &str,
    state: State,
    progress: Option<(usize, usize)>,
    counts: Counts,
) -> String {
    let what = match state {
        State::AwaitingReview => format!(
            "awaiting the reader's review: {} of {} checked",
            count_text(counts.approved),
            changes_text(counts.total)
        ),
        State::Applying => match progress {
            Some((done, of)) => {
                format!("applying, {} of {} done", count_text(done), count_text(of))
            }
            None => "applying".to_owned(),
        },
        State::Done => format!(
            "done: {} applied, {} failed, {} skipped by the reader, {} already so",
            count_text(counts.applied),
            count_text(counts.failed),
            count_text(counts.skipped_by_reader),
            count_text(counts.already_done)
        ),
        State::Discarded => "discarded by the reader: nothing was changed".to_owned(),
        State::Expired => {
            "expired: nobody reviewed it in 24 hours, so nothing was changed".to_owned()
        }
    };
    format!("“{title}”: {what}.")
}

#[cfg(test)]
mod tests;
