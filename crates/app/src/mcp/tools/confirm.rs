//! Asking the reader, in the window, before an assistant's change that
//! destroys something or that the app itself would ask about.
//!
//! The question is the app's own confirmation (an `Alert`, Cancel focused,
//! the result in danger when it destroys something), titled with who asks:
//! "Claude Code wants to remove “Dune” from your library". Its title and
//! body are made when it is shown, not when it is asked for, so they say
//! what is true then; the handler checks again after a yes.
//!
//! One question shows at a time. Others wait their turn in order, as do
//! they all while the reader has a dialog of their own open, each until its
//! call's `ask_by`, which leaves the write after it time within the call. A
//! question whose call is cancelled or runs out of time is closed while it
//! is the dialog in front (focus is in it); under the reader's own dialog
//! it stays, saying the request has ended, with one button that closes it,
//! and keeps later questions waiting until the reader does. One still
//! waiting is dropped. The queue owns the dialog, since a handler's task is
//! dropped when its call is cancelled.
//!
//! For an assistant set to change without asking in Settings (its own mode,
//! else "Make changes without asking": [`super::mode`]) nothing is shown:
//! the question is still made, so a change that has nothing left to ask
//! about fails as before, and the change goes ahead with only its
//! notification.

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::{AnyWindowHandle, App, AsyncApp, Global};
use hardcover_core::mcp::link::{CallError, ClientInfo, ErrorKind};
use hardcover_core::prefs::AssistantMode;

use super::CallContext;
use super::mode::mode_of;
use crate::shell::raise_window;
use crate::ui::kit::{close_alert_in_front, open_alert_dialog_closable};

/// What a question asks, in the app's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The app's own title: "Remove “Dune” from your library?".
    pub title: String,
    /// The consequence, as the app's own confirmation says it.
    pub description: String,
    /// The result's label: "Remove".
    pub ok: &'static str,
    /// The result destroys something: in danger.
    pub danger: bool,
}

impl Question {
    /// The title as asked for an assistant: "Claude Code wants to remove
    /// “Dune” from your library".
    pub fn asked_by(&self, who: &str) -> String {
        let action = self.title.trim().trim_end_matches('?');
        let mut chars = action.chars();
        let action: String = match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect(),
            None => String::new(),
        };
        format!("{who} wants to {action}")
    }
}

/// What the reader is told when they say no.
pub const DECLINED: &str = "The reader declined in Hardcover Desktop. Nothing changed.";
/// What the reader is told when the call's time runs out first.
pub const UNANSWERED: &str =
    "The reader didn't answer in Hardcover Desktop in time. Nothing changed.";

/// What the assistant is told when the window closes on a question.
pub const WINDOW_CLOSED: &str =
    "Hardcover Desktop's window closed before the reader answered. Nothing changed.";

/// How often a shown or waiting question looks at its dialog and its call.
pub const POLL: Duration = Duration::from_millis(100);

/// Makes the question when its turn comes, or says why there is none to ask
/// any more (the book left the library meanwhile).
type Prepare = Box<dyn FnOnce(&mut App) -> Result<Question, CallError>>;

struct Waiting {
    who: String,
    prepare: Prepare,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    /// The title the reader said yes to, or why there is no yes.
    answer: async_channel::Sender<Result<String, CallError>>,
}

impl Waiting {
    /// The call no longer wants an answer.
    fn gone(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) || self.answer.is_closed()
    }

    fn send(&self, answer: Result<String, CallError>) {
        let _ = self.answer.try_send(answer);
    }
}

#[derive(Default)]
struct Questions {
    waiting: VecDeque<Waiting>,
    serving: bool,
}

impl Global for Questions {}

/// Asks the reader `prepare`'s question for `who`, when its turn comes:
/// `Ok` once they confirm, noting the question in the call's `agreed`;
/// [`DECLINED`] or [`UNANSWERED`] otherwise, or `prepare`'s own error.
/// When the reader lets this assistant change without asking, `prepare`'s
/// answer is the answer, at once: nobody agreed to anything.
pub fn ask<F>(
    who: String,
    context: &CallContext,
    prepare: F,
    cx: &mut App,
) -> impl Future<Output = Result<(), CallError>> + use<F>
where
    F: FnOnce(&mut App) -> Result<Question, CallError> + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    let asked = asks_first(&context.client, cx);
    if asked {
        let questions = cx.default_global::<Questions>();
        questions.waiting.push_back(Waiting {
            who,
            prepare: Box::new(prepare),
            cancelled: context.cancelled.clone(),
            deadline: context.ask_by,
            answer: tx,
        });
        if !questions.serving {
            questions.serving = true;
            cx.spawn(async move |cx| serve(cx).await).detach();
        }
    } else {
        // Made when its turn would come, as a question is, from the models
        // as they are then.
        cx.spawn(async move |cx| {
            let _ = tx.try_send(cx.update(|cx| prepare(cx).map(|_| String::new())));
        })
        .detach();
    }
    let agreed = context.agreed.clone();
    async move {
        let title = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err(CallError::new(ErrorKind::Timeout, UNANSWERED)))?;
        if asked {
            *agreed.borrow_mut() = Some(title);
        }
        Ok(())
    }
}

/// Whether `client`'s changes wait for the reader's yes: unless they let
/// it change without asking in Settings.
fn asks_first(client: &ClientInfo, cx: &App) -> bool {
    mode_of(client, cx) != AssistantMode::WithoutAsking
}

/// The window questions show in: the app's one window.
fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.windows().into_iter().next()
}

/// Asks the waiting questions one at a time, until none is left.
async fn serve(cx: &mut AsyncApp) {
    loop {
        let next = cx.update(|cx| {
            let questions = cx.default_global::<Questions>();
            let next = questions.waiting.pop_front();
            questions.serving = next.is_some();
            next
        });
        let Some(waiting) = next else {
            return;
        };
        ask_one(waiting, cx).await;
    }
}

async fn ask_one(waiting: Waiting, cx: &mut AsyncApp) {
    let executor = cx.background_executor().clone();
    // The reader's own dialog goes first.
    let window = loop {
        if waiting.gone() {
            return;
        }
        if Instant::now() >= waiting.deadline {
            waiting.send(Err(CallError::new(ErrorKind::Timeout, UNANSWERED)));
            return;
        }
        let Some(window) = cx.update(|cx| main_window(cx)) else {
            waiting.send(Err(CallError::failed(
                "Hardcover Desktop's window isn't open, so the reader can't be asked.",
            )));
            return;
        };
        let busy = cx
            .update(|cx| window.update(cx, |_, window, cx| window.has_active_dialog(cx)))
            .unwrap_or(false);
        if !busy {
            break window;
        }
        executor.timer(POLL).await;
    };

    let Waiting {
        who,
        prepare,
        cancelled,
        deadline,
        answer,
    } = waiting;
    let send = |reply| {
        let _ = answer.try_send(reply);
    };
    let question = match cx.update(prepare) {
        Ok(question) => question,
        Err(e) => return send(Err(e)),
    };
    let confirmed = Arc::new(AtomicBool::new(false));
    // Set once the call no longer waits: the question then says so, and its
    // one button only closes it.
    let ended = Rc::new(Cell::new(false));
    let title = question.asked_by(&who);
    let opened = cx.update(|cx| {
        raise_window(cx);
        window.update(cx, |_, window, cx| {
            let title = title.clone();
            let (confirmed, ended, question) = (confirmed.clone(), ended.clone(), question.clone());
            open_alert_dialog_closable(window, cx, move |alert, _, _| {
                let alert = alert.title(title.clone());
                if ended.get() {
                    return alert.description(ENDED).ok_text("Close");
                }
                let confirmed = confirmed.clone();
                alert
                    .description(question.description.clone())
                    .confirm()
                    .ok_text(question.ok)
                    .ok_variant(if question.danger {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Primary
                    })
                    .on_ok(move |_, _, _| {
                        confirmed.store(true, Ordering::Release);
                        true
                    })
            })
        })
    });
    let Ok(shell) = opened else {
        return send(Err(CallError::failed(WINDOW_CLOSED)));
    };
    #[cfg(test)]
    shown::SHELL.with_borrow_mut(|last| last.clone_from(&shell));
    // The question closes only while it is the dialog in front (focus is
    // in it): the kit closes the newest dialog, which may be the reader's
    // own, opened over it. Otherwise it stays, saying the request ended.
    let close = |cx: &mut AsyncApp| {
        ended.set(true);
        let _ = cx.update(|cx| {
            window.update(cx, |_, window, cx| {
                let closed = shell
                    .as_ref()
                    .is_some_and(|shell| close_alert_in_front(shell, window, cx));
                if !closed {
                    window.refresh();
                }
            })
        });
    };
    loop {
        executor.timer(POLL).await;
        // A yes counts even as the call ends: the write after it finds
        // the call ended, and says so in the window (`CallContext::ended`).
        if confirmed.load(Ordering::Acquire) {
            return send(Ok(title));
        }
        // The question is the oldest dialog open (it opens only when none
        // is, and a dialog under another can't be closed), so with none
        // open it went: Cancel or Escape. A window that went is no answer.
        let open = cx.update(|cx| window.update(cx, |_, window, cx| window.has_active_dialog(cx)));
        match open {
            Err(_) => return send(Err(CallError::failed(WINDOW_CLOSED))),
            Ok(false) => return send(Err(CallError::new(ErrorKind::Declined, DECLINED))),
            Ok(true) => {}
        }
        if cancelled.load(Ordering::Acquire) || answer.is_closed() {
            return close(cx);
        }
        if Instant::now() >= deadline {
            close(cx);
            return send(Err(CallError::new(ErrorKind::Timeout, UNANSWERED)));
        }
    }
}

/// What a question says once its call stopped waiting.
pub const ENDED: &str = "This request has ended, so nothing changed.";

/// The last question's shell, for the tests.
#[cfg(test)]
pub mod shown {
    use std::cell::RefCell;

    use gpui_kit::FocusHandle;

    thread_local! {
        pub static SHELL: RefCell<Option<FocusHandle>> = const { RefCell::new(None) };
    }

    /// The shell of the question shown last.
    pub fn shell() -> FocusHandle {
        SHELL.with_borrow(|shell| shell.clone().expect("a question was shown"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_names_who_asks() {
        let question = Question {
            title: "Remove “Dune” from your library?".into(),
            description: String::new(),
            ok: "Remove",
            danger: true,
        };
        assert_eq!(
            question.asked_by("Claude Code"),
            "Claude Code wants to remove “Dune” from your library"
        );
    }
}
