//! What the reader sees of an assistant's change: a notification in the
//! window naming the assistant ("Claude Code rated “Dune” 4.5 stars"), with
//! Undo when the change can be taken back exactly.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Window};
use hardcover_core::mcp::link::ClientInfo;

/// What an assistant is called when it gives no usable name.
pub const UNNAMED: &str = "An AI assistant";

/// The most of a client's own name shown: it goes into a title the reader
/// trusts, so a long one is cut rather than shown whole.
const NAME_MAX: usize = 32;

/// Names of assistants as their makers write them, by the name their MCP
/// client gives, lowercased.
const KNOWN: [(&str, &str); 14] = [
    ("claude-code", "Claude Code"),
    ("claude-ai", "Claude"),
    ("claude", "Claude"),
    ("claude-desktop", "Claude"),
    ("cursor", "Cursor"),
    ("cursor-vscode", "Cursor"),
    ("codex", "Codex"),
    ("codex-mcp-client", "Codex"),
    ("gemini-cli", "Gemini CLI"),
    ("visual studio code", "VS Code"),
    ("vscode", "VS Code"),
    ("zed", "Zed"),
    ("goose", "Goose"),
    ("windsurf", "Windsurf"),
];

/// The assistant's name for the reader: "claude-code" is "Claude Code"; a
/// plain identifier is made readable ("my-agent" is "My Agent"); one that
/// gave no name, nothing printable, or one naming Hardcover, is "An AI
/// assistant".
pub fn assistant_name(client: &ClientInfo) -> String {
    let cleaned: String = client
        .name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() || cleaned == ClientInfo::unknown().name {
        return UNNAMED.to_owned();
    }
    let key = cleaned.to_lowercase();
    if let Some((_, name)) = KNOWN.iter().find(|(id, _)| *id == key) {
        return (*name).to_owned();
    }
    // A client calling itself the app (or Hardcover) would make its
    // question read as the app's own.
    if key.contains("hardcover") {
        return UNNAMED.to_owned();
    }
    let identifier = cleaned
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    let readable = if identifier {
        cleaned
            .split(['-', '_'])
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut chars = w.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(chars).collect()
                })
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        cleaned
    };
    if readable.chars().count() > NAME_MAX {
        let cut: String = readable.chars().take(NAME_MAX - 1).collect();
        format!("{}…", cut.trim_end())
    } else if readable.is_empty() {
        UNNAMED.to_owned()
    } else {
        readable
    }
}

/// The key an assistant's mode (Settings) and its rows in the activity log
/// go by: its name as the reader sees it, lowercased, so "claude",
/// "claude-ai" and "claude-desktop" are one Claude, as they read.
pub fn assistant_key(client: &ClientInfo) -> String {
    key_of(&assistant_name(client))
}

/// [`assistant_key`] of a name as shown.
pub fn key_of(name: &str) -> String {
    name.to_lowercase()
}

/// Takes an assistant's change back: `run`, while `still` holds, that is
/// while the change is still as the assistant left it, so Undo is still
/// exact. The activity log asks `still` to show Undo or not; `run` checks
/// again as it sends.
pub struct Undo {
    still: Box<dyn Fn(&App) -> bool>,
    run: UndoRun,
}

/// What an [`Undo`] sends.
type UndoRun = Box<dyn FnOnce(&mut Window, &mut App)>;

impl Undo {
    pub fn new(
        still: impl Fn(&App) -> bool + 'static,
        run: impl FnOnce(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            still: Box::new(still),
            run: Box::new(run),
        }
    }
}

/// One change's Undo, shared by its notification and its row in the
/// activity log: used once, from either.
#[derive(Clone)]
pub struct UndoHandle(Rc<RefCell<Option<Undo>>>);

impl UndoHandle {
    pub fn new(undo: Undo) -> Self {
        Self(Rc::new(RefCell::new(Some(undo))))
    }

    /// Whether Undo would still take the change back exactly: not used
    /// yet, and nothing changed it since.
    pub fn available(&self, cx: &App) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|undo| (undo.still)(cx))
    }

    /// Takes the change back, if it is still [`Self::available`]; once.
    pub fn run(&self, window: &mut Window, cx: &mut App) {
        if !self.available(cx) {
            return;
        }
        if let Some(undo) = self.0.borrow_mut().take() {
            (undo.run)(window, cx);
        }
    }
}

/// Shows `text` in the app's window, with Undo when `undo` is given; the
/// Undo, to share with the activity log.
pub fn announce(text: String, undo: Option<Undo>, cx: &mut App) -> Option<UndoHandle> {
    let undo = undo.map(UndoHandle::new);
    show(text, undo.clone(), true, cx);
    undo
}

/// [`announce`], kept until the reader closes it: a proposal's batch,
/// whose Undo takes back many changes.
pub fn announce_kept(text: String, undo: Option<Undo>, cx: &mut App) -> Option<UndoHandle> {
    let undo = undo.map(UndoHandle::new);
    show(text, undo.clone(), false, cx);
    undo
}

fn show(text: String, undo: Option<UndoHandle>, autohide: bool, cx: &mut App) {
    #[cfg(test)]
    shown::NOTES.with_borrow_mut(|notes| notes.push((text.clone(), undo.clone())));
    let Some(window) = cx.windows().into_iter().next() else {
        return;
    };
    let note = match undo {
        None => Notification::new().message(text),
        Some(undo) => Notification::new().message(text).action(move |_, _, cx| {
            let note = cx.entity().downgrade();
            let undo = undo.clone();
            Button::new("undo-assistant-change")
                .label("Undo")
                .on_click(move |_, window, cx| {
                    undo.run(window, cx);
                    let _ = note.update(cx, |note, cx| note.dismiss(window, cx));
                })
        }),
    };
    let _ = window.update(cx, |_, window, cx| {
        window.push_notification(note.autohide(autohide), cx);
    });
}

/// "Claude Code couldn't save the rating", from the app's own failure title
/// "Couldn't save the rating".
pub fn failed_for(who: &str, title: &str) -> String {
    let mut chars = title.chars();
    let title: String = match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    };
    format!("{who} {title}")
}

/// Shows a failure of an assistant's change in the app's window, titled
/// `title`, saying `message`: for a change whose call had ended, so the
/// assistant can't be told.
pub fn announce_failure(title: String, message: String, cx: &mut App) {
    #[cfg(test)]
    shown::FAILURES.with_borrow_mut(|failures| failures.push((title.clone(), message.clone())));
    let Some(window) = cx.windows().into_iter().next() else {
        return;
    };
    let _ = window.update(cx, |_, window, cx| {
        window.push_notification(Notification::error(message).title(title), cx);
    });
}

/// What was announced, for the tests: the text, and its Undo.
#[cfg(test)]
pub mod shown {
    use std::cell::RefCell;

    use super::UndoHandle;

    type Note = (String, Option<UndoHandle>);

    thread_local! {
        pub static NOTES: RefCell<Vec<Note>> = const { RefCell::new(Vec::new()) };
    }

    /// Every announcement since the last call, taken.
    pub fn take() -> Vec<Note> {
        NOTES.with_borrow_mut(std::mem::take)
    }

    thread_local! {
        pub static FAILURES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    /// Every failure shown since the last call, taken: its title and message.
    pub fn failures() -> Vec<(String, String)> {
        FAILURES.with_borrow_mut(std::mem::take)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> String {
        assistant_name(&ClientInfo {
            name: name.into(),
            version: None,
        })
    }

    #[test]
    fn assistants_are_named_readably() {
        assert_eq!(named("claude-code"), "Claude Code");
        assert_eq!(named("Claude-AI"), "Claude");
        assert_eq!(named("my-reading_agent"), "My Reading Agent");
        assert_eq!(named("Reading Buddy"), "Reading Buddy");
        assert_eq!(named(""), UNNAMED);
        assert_eq!(named("\n\t"), UNNAMED);
        assert_eq!(assistant_name(&ClientInfo::unknown()), UNNAMED);
        assert_eq!(named("Evil\nTitle"), "Evil Title");
        assert_eq!(named("Hardcover Desktop"), UNNAMED);
        assert!(named(&"x".repeat(200)).chars().count() <= NAME_MAX);
    }
}
